//! HUD-less colour + UI buffer for frame generation (HDR path; DLSS FG tags, FSR FG hud-less).
//!
//! How the game composes a frame (static analysis of build 25988036): with HDR on, the game finishes every frame with ONE compute
//! dispatch "composite_frame" (8x8 groups over the backbuffer): set 0 = b0 dynamic UBO
//! (CompositeFrameConstants, no UI-dependent data), b1 FP16 scene (hud-less, linear),
//! b2 RGBA8 UI colour+alpha, b3 storage = swapchain image (A2B10G10R10 PQ). No push constants.
//! Streamline wants the hud-less image in the backbuffer's colour space, so right after the
//! game's dispatch we dispatch the SAME pipeline once more with b2 = a transparent image and
//! b3 = our own A2B10G10R10 image: that is exactly the frame without UI, PQ encoded.
//! The game's UI image (b2) is tagged as UIColorAndAlpha (DLSS FG). FSR FG gets the hud-less
//! image at present (fsr.rs) and keeps the HUD of generated frames from the real frame.
//!
//! In SDR there is no composite (the UI draws straight onto the swapchain): no HUD tags then.
//! Every failure just disables this module for the session; depth/MV frame generation keeps
//! working without it.
use super::*;

// ------------------------------------------------------------------ tracked Vulkan objects
#[derive(Clone, Copy)]
struct ViewInfo {
    image: u64,
    format: u32,
}
#[derive(Clone, Copy, Default)]
struct Write {
    ty: u32,
    // image writes
    sampler: u64,
    view: u64,
    layout: u32,
    // buffer writes
    buffer: u64,
    offset: u64,
    range: u64,
}
#[derive(Clone, Copy, Default)]
struct CompositeSet {
    set: u64,
    w: [Option<Write>; 4],
    generation: u32,
}
struct Track {
    views: HashMap<u64, ViewInfo>,
    /// pipeline layout -> first descriptor set layout
    playouts: HashMap<u64, u64>,
    sets: Vec<CompositeSet>,
    generation: u32,
}
static TRACK: Mutex<Option<Track>> = Mutex::new(None);
fn track<R>(f: impl FnOnce(&mut Track) -> R) -> Option<R> {
    let mut g = TRACK.lock().ok()?;
    Some(f(g.get_or_insert_with(|| Track { views: HashMap::new(), playouts: HashMap::new(), sets: Vec::new(), generation: 0 })))
}
/// lock-free "is this descriptor set the composite set?" check for vkCmdBindDescriptorSets
/// (the game rewrites/reallocates these every frame and churns many while a map loads)
static COMPOSITE_SETS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// frames skipped because the bound composite set was not (or no longer) tracked
static MISSES: AtomicU64 = AtomicU64::new(0);
/// the command buffer that just bound the composite set (+ what it bound)
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static PENDING_CMD: AtomicUsize = AtomicUsize::new(0);
#[derive(Clone)]
struct Pending {
    cmd: usize,
    layout: u64,
    set: u64,
    dyn_offsets: Vec<u32>,
}
static DISABLED: AtomicBool = AtomicBool::new(false);
pub static SWAP_W: AtomicU32 = AtomicU32::new(0);
pub static SWAP_H: AtomicU32 = AtomicU32::new(0);
/// vkGetPhysicalDeviceMemoryProperties as resolved for the game
static GET_MEM_PROPS: AtomicUsize = AtomicUsize::new(0);

pub(super) fn disabled() -> bool {
    DISABLED.load(Relaxed)
}

thread_local! {
    /// (command buffer, compute pipeline) last bound on this thread: the overlay blend binds its
    /// own pipeline inside the game's composite and has to put the game's back afterwards
    static BOUND_CP: std::cell::Cell<(usize, u64)> = const { std::cell::Cell::new((0, 0)) };
}

fn disable(why: &str) {
    if !DISABLED.swap(true, SeqCst) {
        log(&format!("FG-HUD: disabled for this session: {why} (frame generation continues without HUD separation)"));
    }
}

// ------------------------------------------------------------------ wrappers
const H_VIEW: usize = 0;
const H_DESTROY_VIEW: usize = 1;
const H_PLAYOUT: usize = 2;
const H_UPDATE_SETS: usize = 3;
const H_BIND_SETS: usize = 4;
const H_DISPATCH: usize = 5;
const H_BIND_PIPE: usize = 6;
static HORIG: [AtomicUsize; 7] = [const { AtomicUsize::new(0) }; 7];
fn horig(i: usize) -> usize {
    HORIG[i].load(Acquire)
}

pub fn wrap(name: &str, r: Pfn) -> Option<Pfn> {
    let (slot, w) = match name {
        "vkGetPhysicalDeviceMemoryProperties" => {
            GET_MEM_PROPS.store(r, SeqCst);
            return Some(r);
        }
        "vkCreateImageView" => (H_VIEW, w_create_view as *const () as usize),
        "vkDestroyImageView" => (H_DESTROY_VIEW, w_destroy_view as *const () as usize),
        "vkCreatePipelineLayout" => (H_PLAYOUT, w_create_playout as *const () as usize),
        "vkUpdateDescriptorSets" => (H_UPDATE_SETS, w_update_sets as *const () as usize),
        "vkCmdBindDescriptorSets" => (H_BIND_SETS, w_bind_sets as *const () as usize),
        "vkCmdDispatch" => (H_DISPATCH, w_dispatch as *const () as usize),
        "vkCmdBindPipeline" => (H_BIND_PIPE, w_bind_pipeline as *const () as usize),
        _ => return None,
    };
    if r == w {
        return Some(r);
    }
    HORIG[slot].store(r, SeqCst);
    log(&format!("FG-HUD: wrapping {name} (Streamline fn {r:#x})"));
    Some(w)
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default())
}

unsafe extern "system" fn w_create_view(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateImageView, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_VIEW))(dev, ci, alloc, out) };
    if r == 0 && !DISABLED.load(Relaxed) {
        let _ = catch_unwind(|| {
            // VkImageViewCreateInfo: sType 15 @0, image @0x18, viewType @0x20, format @0x24
            let mut b = [0u8; 0x28];
            let view = safe_read_u64(out as usize).unwrap_or(0);
            if view != 0 && safe_read(ci as usize, &mut b) && u32_at(&b, 0) == 15 {
                let fmt = u32_at(&b, 0x24);
                // only the formats the composite uses
                if matches!(fmt, 37 | 64 | 97) {
                    track(|t| {
                        if t.views.len() < 100_000 {
                            t.views.insert(view, ViewInfo { image: u64_at(&b, 0x18), format: fmt });
                        }
                    });
                }
            }
        });
    }
    r
}

unsafe extern "system" fn w_destroy_view(dev: usize, view: u64, alloc: *const c_void) {
    // a destroyed view invalidates every composite set we captured that references it (the game
    // recreates its render targets on map load / resolution change; using a stale capture would
    // hand the driver a freed view)
    let _ = catch_unwind(|| {
        track(|t| {
            t.views.remove(&view);
            let refs = |c: &CompositeSet| c.w.iter().any(|w| w.map(|w| w.view == view).unwrap_or(false));
            if t.sets.iter().any(refs) {
                t.sets.retain(|c| !refs(c));
                refresh_slots(t);
            }
        })
    });
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroyImageView, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_DESTROY_VIEW))(dev, view, alloc) }
}

unsafe extern "system" fn w_create_playout(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreatePipelineLayout, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_PLAYOUT))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| {
            // VkPipelineLayoutCreateInfo: setLayoutCount @0x14, pSetLayouts @0x18
            let mut b = [0u8; 0x20];
            let pl = safe_read_u64(out as usize).unwrap_or(0);
            if pl != 0 && safe_read(ci as usize, &mut b) && u32_at(&b, 0x14) >= 1 {
                if let Some(first) = safe_read_u64(u64_at(&b, 0x18) as usize) {
                    track(|t| {
                        if t.playouts.len() < 50_000 {
                            t.playouts.insert(pl, first);
                        }
                    });
                }
            }
        });
    }
    r
}

/// VkWriteDescriptorSet (0x40 bytes): dstSet @0x10, dstBinding @0x18, count @0x20, type @0x24,
/// pImageInfo @0x28 (sampler, view, layout: 0x18 each), pBufferInfo @0x30 (buffer, offset, range).
unsafe extern "system" fn w_update_sets(dev: usize, nw: u32, pw: *const u8, nc: u32, pc: *const c_void) {
    if nw > 0 && !pw.is_null() && !DISABLED.load(Relaxed) && SWAP_FMT.load(Relaxed) == 64 {
        let _ = catch_unwind(|| scan_writes(nw, pw as usize));
    }
    type F = unsafe extern "system" fn(usize, u32, *const u8, u32, *const c_void);
    // SAFETY: Streamline's vkUpdateDescriptorSets, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_UPDATE_SETS))(dev, nw, pw, nc, pc) }
}

fn read_write(p: usize) -> Option<(u64, u32, Write)> {
    let mut b = [0u8; 0x40];
    if !safe_read(p, &mut b) {
        return None;
    }
    let (set, binding, ty) = (u64_at(&b, 0x10), u32_at(&b, 0x18), u32_at(&b, 0x24));
    let mut w = Write { ty, ..Default::default() };
    match ty {
        1..=3 => {
            let mut i = [0u8; 0x18];
            if !safe_read(u64_at(&b, 0x28) as usize, &mut i) {
                return None;
            }
            w.sampler = u64_at(&i, 0);
            w.view = u64_at(&i, 8);
            w.layout = u32_at(&i, 0x10);
        }
        6 | 8 => {
            let mut i = [0u8; 0x18];
            if !safe_read(u64_at(&b, 0x30) as usize, &mut i) {
                return None;
            }
            w.buffer = u64_at(&i, 0);
            w.offset = u64_at(&i, 8);
            w.range = u64_at(&i, 0x10);
        }
        _ => return None,
    }
    Some((set, binding, w))
}

/// b0 = uniform buffer, b1 = FP16 scene view, b2 = RGBA8 UI view, b3 = swapchain-format storage view
fn composite_ok(t: &Track, cs: &CompositeSet) -> bool {
    let fmt = |i: usize| cs.w[i].and_then(|w| t.views.get(&w.view).map(|v| v.format));
    fmt(1) == Some(97) && fmt(2) == Some(37) && fmt(3) == Some(64) && cs.w[0].map(|w| w.buffer != 0).unwrap_or(false)
}

fn refresh_slots(t: &Track) {
    for (i, slot) in COMPOSITE_SETS.iter().enumerate() {
        slot.store(t.sets.get(i).map(|c| c.set).unwrap_or(0), Relaxed);
    }
}

fn scan_writes(nw: u32, pw: usize) {
    // cheap pass: a storage-image write at binding 3 (new composite set), or a write to a set we
    // already track (the game rewrote it: merge, and drop it if it no longer looks right)
    let mut hit = false;
    let mut touched = false;
    for k in 0..nw.min(1024) as usize {
        let mut b = [0u8; 0x28];
        if !safe_read(pw + k * 0x40, &mut b) {
            continue;
        }
        let set = u64_at(&b, 0x10);
        hit |= u32_at(&b, 0x18) == 3 && u32_at(&b, 0x24) == 3;
        touched |= set != 0 && COMPOSITE_SETS.iter().any(|s| s.load(Relaxed) == set);
    }
    if !hit && !touched {
        return;
    }
    let writes: Vec<(u64, u32, Write)> = (0..nw.min(1024) as usize).filter_map(|k| read_write(pw + k * 0x40)).collect();
    track(|t| {
        if touched {
            let before = t.sets.len();
            let mut sets = std::mem::take(&mut t.sets);
            for cs in sets.iter_mut() {
                for &(s2, b2, w2) in &writes {
                    if s2 == cs.set && b2 < 4 {
                        cs.w[b2 as usize] = Some(w2);
                    }
                }
            }
            sets.retain(|cs| composite_ok(t, cs));
            t.sets = sets;
            if t.sets.len() != before {
                refresh_slots(t);
            }
        }
        for &(set, binding, w) in &writes {
            if binding != 3 || w.ty != 3 {
                continue;
            }
            // storage target must be a swapchain-format (A2B10G10R10) image
            if t.views.get(&w.view).map(|v| v.format) != Some(64) {
                continue;
            }
            let mut cs = CompositeSet { set, ..Default::default() };
            for &(s2, b2, w2) in &writes {
                if s2 == set && b2 < 4 {
                    cs.w[b2 as usize] = Some(w2);
                }
            }
            if !composite_ok(t, &cs) {
                continue;
            }
            t.generation += 1;
            cs.generation = t.generation;
            t.sets.retain(|c| c.set != set);
            t.sets.push(cs);
            if t.sets.len() > COMPOSITE_SETS.len() {
                t.sets.remove(0);
            }
            refresh_slots(t);
            if t.generation <= 16 {
                log(&format!("FG-HUD: composite descriptor set {set:#x} seen (b0 ubo, b1 FP16 scene, b2 RGBA8 UI, b3 swapchain), #{}", t.generation));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn w_bind_sets(cmd: usize, bp: u32, layout: u64, first: u32, n: u32, sets: *const u64, nd: u32, dyns: *const u32) {
    if bp == 1 && first == 0 && n >= 1 && !sets.is_null() && !DISABLED.load(Relaxed) {
        let _ = catch_unwind(|| {
            let s0 = safe_read_u64(sets as usize).unwrap_or(0);
            if s0 != 0 && COMPOSITE_SETS.iter().any(|c| c.load(Relaxed) == s0) {
                let mut d = Vec::new();
                for k in 0..nd.min(16) as usize {
                    let mut b = [0u8; 4];
                    if safe_read(dyns as usize + k * 4, &mut b) {
                        d.push(u32::from_le_bytes(b));
                    }
                }
                if let Ok(mut g) = PENDING.lock() {
                    *g = Some(Pending { cmd, layout, set: s0, dyn_offsets: d });
                }
                PENDING_CMD.store(cmd, SeqCst);
            } else if PENDING_CMD.load(Relaxed) == cmd {
                PENDING_CMD.store(0, SeqCst);
            }
        });
    }
    type F = unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32);
    // SAFETY: Streamline's vkCmdBindDescriptorSets, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BIND_SETS))(cmd, bp, layout, first, n, sets, nd, dyns) }
}

unsafe extern "system" fn w_bind_pipeline(cmd: usize, bp: u32, pipeline: u64) {
    if bp == 1 {
        let _ = BOUND_CP.try_with(|c| c.set((cmd, pipeline)));
    }
    type F = unsafe extern "system" fn(usize, u32, u64);
    // SAFETY: Streamline's vkCmdBindPipeline, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BIND_PIPE))(cmd, bp, pipeline) }
}

unsafe extern "system" fn w_dispatch(cmd: usize, x: u32, y: u32, z: u32) {
    type F = unsafe extern "system" fn(usize, u32, u32, u32);
    // FPS overlay: drawn into the game's UI image right before the composite reads it, so it is
    // composited like the HUD and tagged as UI for frame generation.
    if PENDING_CMD.load(Relaxed) == cmd && cmd != 0 && super::overlay::visible() {
        let (w, h) = (SWAP_W.load(Relaxed), SWAP_H.load(Relaxed));
        if z == 1 && w > 0 && x == w.div_ceil(8) && y == h.div_ceil(8) {
            let _ = catch_unwind(|| {
                let p = PENDING.lock().ok().and_then(|g| g.clone()).filter(|p| p.cmd == cmd)?;
                let (ui_img, layout) = track(|t| {
                    let cs = t.sets.iter().find(|c| c.set == p.set)?;
                    let w2 = cs.w[2]?;
                    Some((t.views.get(&w2.view)?.image, w2.layout))
                })??;
                let (bc, pipeline) = BOUND_CP.try_with(|c| c.get()).unwrap_or((0, 0));
                let restore = super::overlay::Restore { pipeline: if bc == cmd { pipeline } else { 0 }, layout: p.layout, set: p.set, dyns: p.dyn_offsets.clone() };
                super::overlay::draw_into_ui(cmd, ui_img, layout, w, h, &restore);
                Some(())
            });
        }
    }
    // SAFETY: Streamline's vkCmdDispatch, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_DISPATCH))(cmd, x, y, z) };
    if PENDING_CMD.load(Relaxed) == cmd && cmd != 0 {
        PENDING_CMD.store(0, SeqCst);
        let (w, h) = (SWAP_W.load(Relaxed), SWAP_H.load(Relaxed));
        if z == 1 && w > 0 && x == w.div_ceil(8) && y == h.div_ceil(8) && !DISABLED.load(Relaxed) {
            let p = PENDING.lock().ok().and_then(|g| g.clone());
            if let Some(p) = p.filter(|p| p.cmd == cmd) {
                if catch_unwind(AssertUnwindSafe(|| replay(&p, x, y))).is_err() {
                    disable("panic in replay (caught)");
                }
            }
        }
    }
}

// ------------------------------------------------------------------ our resources
pub(super) struct Dev {
    pub(super) dev: usize,
    create_image: usize,
    destroy_image: usize,
    mem_req: usize,
    pub(super) alloc_mem: usize,
    free_mem: usize,
    bind_mem: usize,
    create_view: usize,
    destroy_view: usize,
    create_pool: usize,
    alloc_sets: usize,
    clear: usize,
    pub(super) barrier: usize,
    pub(super) create_buffer: usize,
    pub(super) buf_req: usize,
    pub(super) bind_buf: usize,
    pub(super) update_buffer: usize,
    pub(super) copy_buf_img: usize,
}
static DEV: OnceLock<Option<Dev>> = OnceLock::new();
pub(super) fn dev() -> Option<&'static Dev> {
    DEV.get_or_init(|| {
        let d = crate::DEVICE.load(SeqCst);
        if d == 0 {
            return None;
        }
        let g = |n: &CStr| crate::sl_device_proc(d, n);
        let v = Dev {
            dev: d,
            create_image: g(c"vkCreateImage"),
            destroy_image: g(c"vkDestroyImage"),
            mem_req: g(c"vkGetImageMemoryRequirements"),
            alloc_mem: g(c"vkAllocateMemory"),
            free_mem: g(c"vkFreeMemory"),
            bind_mem: g(c"vkBindImageMemory"),
            create_view: g(c"vkCreateImageView"),
            destroy_view: g(c"vkDestroyImageView"),
            create_pool: g(c"vkCreateDescriptorPool"),
            alloc_sets: g(c"vkAllocateDescriptorSets"),
            clear: g(c"vkCmdClearColorImage"),
            barrier: g(c"vkCmdPipelineBarrier"),
            create_buffer: g(c"vkCreateBuffer"),
            buf_req: g(c"vkGetBufferMemoryRequirements"),
            bind_buf: g(c"vkBindBufferMemory"),
            update_buffer: g(c"vkCmdUpdateBuffer"),
            copy_buf_img: g(c"vkCmdCopyBufferToImage"),
        };
        let all = [v.create_image, v.destroy_image, v.mem_req, v.alloc_mem, v.free_mem, v.bind_mem, v.create_view, v.destroy_view, v.create_pool, v.alloc_sets, v.clear, v.barrier, v.create_buffer, v.buf_req, v.bind_buf, v.update_buffer, v.copy_buf_img];
        if all.contains(&0) || GET_MEM_PROPS.load(SeqCst) == 0 || crate::fg::PHYS_DEV.load(SeqCst) == 0 {
            log(&format!("FG-HUD: device functions missing ({all:x?}, memprops {:#x})", GET_MEM_PROPS.load(SeqCst)));
            return None;
        }
        Some(v)
    })
    .as_ref()
}

#[derive(Clone, Copy)]
struct Img {
    image: u64,
    mem: u64,
    view: u64,
}
struct Res {
    w: u32,
    h: u32,
    hudless: Img,
    clear_ui: Img,
    ui_cleared: bool,
    /// one ring of descriptor sets per game set layout (rewritten round-robin, so a set is
    /// never updated while an earlier frame's command buffer may still use it)
    rings: Vec<Ring>,
    retired: Vec<(u64, Img)>, // (frame to free at, image)
}
const RING: usize = 12;
const MAX_LAYOUTS: usize = 4;
struct Ring {
    set_layout: u64,
    sets: Vec<u64>,
    next: usize,
}
static RES: Mutex<Option<Res>> = Mutex::new(None);
/// descriptor pools live for the whole session (sets in them may still be in flight)
static POOLS: Mutex<Vec<u64>> = Mutex::new(Vec::new());
pub(super) static FRAME_NO: AtomicU64 = AtomicU64::new(0);

pub(super) fn mem_type(bits: u32) -> Option<u32> {
    // VkPhysicalDeviceMemoryProperties: typeCount u32 @0, types[32] {propertyFlags u32, heapIndex u32} @4
    let mut props = vec![0u8; 520];
    type F = unsafe extern "system" fn(usize, *mut u8);
    // SAFETY: the loader's vkGetPhysicalDeviceMemoryProperties; buffer >= sizeof (520 bytes).
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(GET_MEM_PROPS.load(SeqCst))(crate::fg::PHYS_DEV.load(SeqCst), props.as_mut_ptr()) });
    let n = u32_at(&props, 0).min(32);
    (0..n).find(|&i| bits & (1 << i) != 0 && u32_at(&props, 4 + i as usize * 8) & 1 != 0) // DEVICE_LOCAL
}

fn make_image(d: &Dev, w: u32, h: u32, format: u32, usage: u32) -> Option<Img> {
    // VkImageCreateInfo (0x58)
    let mut ci = [0u8; 0x58];
    ci[0..4].copy_from_slice(&14u32.to_le_bytes());
    ci[0x14..0x18].copy_from_slice(&1u32.to_le_bytes()); // VK_IMAGE_TYPE_2D
    ci[0x18..0x1c].copy_from_slice(&format.to_le_bytes());
    ci[0x1c..0x20].copy_from_slice(&w.to_le_bytes());
    ci[0x20..0x24].copy_from_slice(&h.to_le_bytes());
    ci[0x24..0x28].copy_from_slice(&1u32.to_le_bytes()); // depth
    ci[0x28..0x2c].copy_from_slice(&1u32.to_le_bytes()); // mips
    ci[0x2c..0x30].copy_from_slice(&1u32.to_le_bytes()); // layers
    ci[0x30..0x34].copy_from_slice(&1u32.to_le_bytes()); // samples 1
    ci[0x38..0x3c].copy_from_slice(&usage.to_le_bytes()); // tiling optimal = 0 @0x34
    type FCreate = unsafe extern "system" fn(usize, *const u8, usize, *mut u64) -> i32;
    type FReq = unsafe extern "system" fn(usize, u64, *mut u8);
    type FAlloc = unsafe extern "system" fn(usize, *const u8, usize, *mut u64) -> i32;
    type FBind = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
    type FDestroy = unsafe extern "system" fn(usize, u64, usize);
    let mut img = 0u64;
    // SAFETY (all calls below): device functions resolved through Streamline for this device,
    // documented signatures, all structs are local buffers with the documented layouts.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FCreate>(d.create_image)(d.dev, ci.as_ptr(), 0, &mut img) });
    if r != 0 || img == 0 {
        log(&format!("FG-HUD: vkCreateImage {w}x{h} fmt {format} -> {r}"));
        return None;
    }
    let mut req = [0u8; 0x18]; // size, alignment, memoryTypeBits
    in_sl(|| unsafe { std::mem::transmute::<usize, FReq>(d.mem_req)(d.dev, img, req.as_mut_ptr()) });
    let Some(mt) = mem_type(u32_at(&req, 0x10)) else {
        in_sl(|| unsafe { std::mem::transmute::<usize, FDestroy>(d.destroy_image)(d.dev, img, 0) });
        log("FG-HUD: no device-local memory type");
        return None;
    };
    let mut ai = [0u8; 0x20]; // VkMemoryAllocateInfo: sType 5, size @0x10, typeIndex @0x18
    ai[0..4].copy_from_slice(&5u32.to_le_bytes());
    ai[0x10..0x18].copy_from_slice(&req[0..8]);
    ai[0x18..0x1c].copy_from_slice(&mt.to_le_bytes());
    let mut mem = 0u64;
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FAlloc>(d.alloc_mem)(d.dev, ai.as_ptr(), 0, &mut mem) });
    let r2 = if r == 0 { in_sl(|| unsafe { std::mem::transmute::<usize, FBind>(d.bind_mem)(d.dev, img, mem, 0) }) } else { r };
    if r != 0 || r2 != 0 {
        log(&format!("FG-HUD: memory for {w}x{h} fmt {format}: alloc {r} bind {r2}"));
        free_img(d, Img { image: img, mem, view: 0 });
        return None;
    }
    // VkImageViewCreateInfo (0x50): sType 15, image @0x18, viewType 2D(1) @0x20, format @0x24,
    // components @0x28 (identity = 0), subresourceRange @0x38 (aspect COLOR, 0,1,0,1)
    let mut vi = [0u8; 0x50];
    vi[0..4].copy_from_slice(&15u32.to_le_bytes());
    vi[0x18..0x20].copy_from_slice(&img.to_le_bytes());
    vi[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
    vi[0x24..0x28].copy_from_slice(&format.to_le_bytes());
    vi[0x38..0x3c].copy_from_slice(&1u32.to_le_bytes());
    vi[0x40..0x44].copy_from_slice(&1u32.to_le_bytes());
    vi[0x48..0x4c].copy_from_slice(&1u32.to_le_bytes());
    let mut view = 0u64;
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FCreate>(d.create_view)(d.dev, vi.as_ptr(), 0, &mut view) });
    if r != 0 {
        log(&format!("FG-HUD: vkCreateImageView -> {r}"));
        free_img(d, Img { image: img, mem, view: 0 });
        return None;
    }
    Some(Img { image: img, mem, view })
}

fn free_img(d: &Dev, i: Img) {
    type FD = unsafe extern "system" fn(usize, u64, usize);
    // SAFETY: objects we created on this device; only called once the GPU is done with them.
    in_sl(|| unsafe {
        if i.view != 0 {
            std::mem::transmute::<usize, FD>(d.destroy_view)(d.dev, i.view, 0);
        }
        if i.image != 0 {
            std::mem::transmute::<usize, FD>(d.destroy_image)(d.dev, i.image, 0);
        }
        if i.mem != 0 {
            std::mem::transmute::<usize, FD>(d.free_mem)(d.dev, i.mem, 0);
        }
    });
}

/// Called once per presented frame: frees images retired at least 16 frames ago.
pub fn on_present() {
    let n = FRAME_NO.fetch_add(1, Relaxed) + 1;
    let _ = catch_unwind(|| {
        let Some(d) = dev() else { return };
        if let Ok(mut g) = RES.lock() {
            if let Some(r) = g.as_mut() {
                let (old, keep): (Vec<_>, Vec<_>) = r.retired.drain(..).partition(|(at, _)| *at <= n);
                r.retired = keep;
                for (_, i) in old {
                    free_img(d, i);
                }
            }
        }
    });
}

fn ensure_res(d: &Dev, w: u32, h: u32) -> bool {
    let Ok(mut g) = RES.lock() else { return false };
    if let Some(r) = g.as_ref() {
        if r.w == w && r.h == h {
            return true;
        }
    }
    let retire_at = FRAME_NO.load(Relaxed) + 16;
    let mut retired = Vec::new();
    let mut rings = Vec::new();
    if let Some(old) = g.take() {
        retired = old.retired;
        retired.push((retire_at, old.hudless));
        retired.push((retire_at, old.clear_ui));
        rings = old.rings;
    }
    // hud-less: STORAGE | SAMPLED | TRANSFER_SRC ; transparent UI: SAMPLED | TRANSFER_DST
    let Some(hudless) = make_image(d, w, h, 64, 0x08 | 0x04 | 0x01) else { return false };
    let Some(clear_ui) = make_image(d, w, h, 37, 0x04 | 0x02) else {
        retired.push((retire_at, hudless));
        return false;
    };
    log(&format!("FG-HUD: hud-less target {w}x{h} A2B10G10R10 + transparent UI image created"));
    *g = Some(Res { w, h, hudless, clear_ui, ui_cleared: false, rings, retired });
    true
}

// ------------------------------------------------------------------ the replay
fn image_barrier(d: &Dev, cmd: usize, image: u64, old: u32, new: u32, src_access: u32, dst_access: u32, src_stage: u32, dst_stage: u32) {
    // VkImageMemoryBarrier (0x48)
    let mut b = [0u8; 0x48];
    b[0..4].copy_from_slice(&45u32.to_le_bytes());
    b[0x10..0x14].copy_from_slice(&src_access.to_le_bytes());
    b[0x14..0x18].copy_from_slice(&dst_access.to_le_bytes());
    b[0x18..0x1c].copy_from_slice(&old.to_le_bytes());
    b[0x1c..0x20].copy_from_slice(&new.to_le_bytes());
    b[0x20..0x24].copy_from_slice(&u32::MAX.to_le_bytes()); // QUEUE_FAMILY_IGNORED
    b[0x24..0x28].copy_from_slice(&u32::MAX.to_le_bytes());
    b[0x28..0x30].copy_from_slice(&image.to_le_bytes());
    b[0x30..0x34].copy_from_slice(&1u32.to_le_bytes()); // aspect color
    b[0x38..0x3c].copy_from_slice(&1u32.to_le_bytes()); // levels
    b[0x40..0x44].copy_from_slice(&1u32.to_le_bytes()); // layers
    type F = unsafe extern "system" fn(usize, u32, u32, u32, u32, usize, u32, usize, u32, *const u8);
    // SAFETY: documented signature; barrier buffer outlives the call.
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(d.barrier)(cmd, src_stage, dst_stage, 0, 0, 0, 0, 0, 1, b.as_ptr()) });
}

fn make_ring(d: &Dev, set_layout: u64) -> Option<Ring> {
    // VkDescriptorPoolCreateInfo (0x28): flags 0 @0x10, maxSets @0x14, poolSizeCount @0x18,
    // pPoolSizes @0x20. Generous counts for every type the composite set can use.
    let n = RING as u32;
    let sizes: [[u32; 2]; 6] = [[8, 2 * n], [6, 2 * n], [1, 4 * n], [2, 4 * n], [3, 2 * n], [0, 2 * n]];
    let mut ci = [0u8; 0x28];
    ci[0..4].copy_from_slice(&33u32.to_le_bytes());
    ci[0x14..0x18].copy_from_slice(&n.to_le_bytes());
    ci[0x18..0x1c].copy_from_slice(&6u32.to_le_bytes());
    ci[0x20..0x28].copy_from_slice(&(sizes.as_ptr() as u64).to_le_bytes());
    let mut pool = 0u64;
    type FP = unsafe extern "system" fn(usize, *const u8, usize, *mut u64) -> i32;
    // SAFETY: documented signature; sizes outlive the call.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FP>(d.create_pool)(d.dev, ci.as_ptr(), 0, &mut pool) });
    if r != 0 || pool == 0 {
        log(&format!("FG-HUD: vkCreateDescriptorPool -> {r}"));
        return None;
    }
    if let Ok(mut p) = POOLS.lock() {
        p.push(pool);
    }
    // VkDescriptorSetAllocateInfo (0x28): pool @0x10, count @0x18, pSetLayouts @0x20
    let layouts = vec![set_layout; RING];
    let mut sets = vec![0u64; RING];
    let mut ai = [0u8; 0x28];
    ai[0..4].copy_from_slice(&34u32.to_le_bytes());
    ai[0x10..0x18].copy_from_slice(&pool.to_le_bytes());
    ai[0x18..0x1c].copy_from_slice(&n.to_le_bytes());
    ai[0x20..0x28].copy_from_slice(&(layouts.as_ptr() as u64).to_le_bytes());
    type FA = unsafe extern "system" fn(usize, *const u8, *mut u64) -> i32;
    // SAFETY: documented signature; layouts/sets hold RING elements and outlive the call.
    let rc = in_sl(|| unsafe { std::mem::transmute::<usize, FA>(d.alloc_sets)(d.dev, ai.as_ptr(), sets.as_mut_ptr()) });
    if rc != 0 || sets.contains(&0) {
        log(&format!("FG-HUD: vkAllocateDescriptorSets x{RING} -> {rc}"));
        return None;
    }
    log(&format!("FG-HUD: {RING} replay descriptor sets allocated for set layout {set_layout:#x}"));
    Some(Ring { set_layout, sets, next: 0 })
}

/// Picks the next set of the ring for this layout and writes the frame's bindings into it.
fn write_our_set(d: &Dev, r: &mut Res, cs: &CompositeSet, set_layout: u64) -> Option<u64> {
    if !r.rings.iter().any(|g| g.set_layout == set_layout) {
        if r.rings.len() >= MAX_LAYOUTS {
            log("FG-HUD: too many composite set layouts");
            return None;
        }
        r.rings.push(make_ring(d, set_layout)?);
    }
    let (clear_view, hud_view) = (r.clear_ui.view, r.hudless.view);
    let ring = r.rings.iter_mut().find(|g| g.set_layout == set_layout)?;
    let set = ring.sets[ring.next % RING];
    ring.next = (ring.next + 1) % RING;
    // bindings 0 (constants) and 1 (scene) are copied from the game's set as it is bound right
    // now, so they are exactly what the game's own dispatch uses (never a stale capture);
    // binding 2 = our cleared UI image, binding 3 = our hud-less target.
    let b2 = cs.w[2]?;
    let infos: [[u64; 3]; 2] = [[b2.sampler, clear_view, 5], [0, hud_view, 1]];
    let types = [b2.ty, 3];
    let mut writes = [0u8; 0x40 * 2];
    for i in 0..2 {
        let w = &mut writes[i * 0x40..(i + 1) * 0x40];
        w[0..4].copy_from_slice(&35u32.to_le_bytes());
        w[0x10..0x18].copy_from_slice(&set.to_le_bytes());
        w[0x18..0x1c].copy_from_slice(&(i as u32 + 2).to_le_bytes());
        w[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        w[0x24..0x28].copy_from_slice(&types[i].to_le_bytes());
        w[0x28..0x30].copy_from_slice(&(infos[i].as_ptr() as u64).to_le_bytes());
    }
    // VkCopyDescriptorSet (0x38): sType 36, srcSet @0x10, srcBinding @0x18, dstSet @0x20,
    // dstBinding @0x28, descriptorCount @0x30
    let mut copies = [0u8; 0x38 * 2];
    for i in 0..2 {
        let c = &mut copies[i * 0x38..(i + 1) * 0x38];
        c[0..4].copy_from_slice(&36u32.to_le_bytes());
        c[0x10..0x18].copy_from_slice(&cs.set.to_le_bytes());
        c[0x18..0x1c].copy_from_slice(&(i as u32).to_le_bytes());
        c[0x20..0x28].copy_from_slice(&set.to_le_bytes());
        c[0x28..0x2c].copy_from_slice(&(i as u32).to_le_bytes());
        c[0x30..0x34].copy_from_slice(&1u32.to_le_bytes());
    }
    type F = unsafe extern "system" fn(usize, u32, *const u8, u32, *const u8);
    // SAFETY: Streamline's vkUpdateDescriptorSets (unwrapped original), arrays outlive the call;
    // our set was last used RING frames ago; the source set is the one the game is binding on
    // this thread right now (so it is valid and not being updated concurrently) and has the same
    // set layout (our ring is keyed by the layout it is bound with).
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(horig(H_UPDATE_SETS))(d.dev, 2, writes.as_ptr(), 2, copies.as_ptr()) });
    Some(set)
}

fn replay(p: &Pending, x: u32, y: u32) {
    let Some(d) = dev() else {
        disable("device functions unavailable");
        return;
    };
    let (w, h) = (SWAP_W.load(Relaxed), SWAP_H.load(Relaxed));
    let Some((cs, set_layout, ui_img)) = track(|t| {
        let cs = *t.sets.iter().find(|c| c.set == p.set)?;
        let sl = *t.playouts.get(&p.layout)?;
        let ui = t.views.get(&cs.w[2]?.view)?.image;
        t.views.get(&cs.w[1]?.view)?;
        Some((cs, sl, ui))
    })
    .flatten() else {
        // transient (set churn during loading): skip this frame's HUD tags, keep the module on
        let n = MISSES.fetch_add(1, Relaxed) + 1;
        if n <= 3 || n % 1000 == 0 {
            log(&format!("FG-HUD: composite set {:#x} / layout {:#x} not tracked, frame skipped (#{n})", p.set, p.layout));
        }
        return;
    };
    if !ensure_res(d, w, h) {
        disable("could not create the hud-less target");
        return;
    }
    let Ok(mut g) = RES.lock() else { return };
    let Some(r) = g.as_mut() else { return };
    let Some(our_set) = write_our_set(d, r, &cs, set_layout) else {
        disable("could not set up the replay descriptor sets");
        return;
    };
    const COMPUTE: u32 = 0x800;
    const TRANSFER: u32 = 0x1000;
    const TOP: u32 = 0x1;
    const ALL: u32 = 0x10000;
    if !r.ui_cleared {
        image_barrier(d, p.cmd, r.clear_ui.image, 0, 7, 0, 0x1000, TOP, TRANSFER);
        let zero = [0f32; 4];
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        type FC = unsafe extern "system" fn(usize, u64, u32, *const f32, u32, *const u32);
        // SAFETY: documented signature; colour/range outlive the call.
        in_sl(|| unsafe { std::mem::transmute::<usize, FC>(d.clear)(p.cmd, r.clear_ui.image, 7, zero.as_ptr(), 1, range.as_ptr()) });
        image_barrier(d, p.cmd, r.clear_ui.image, 7, 5, 0x1000, 0x20, TRANSFER, COMPUTE);
        r.ui_cleared = true;
    }
    // hud-less: previous content is irrelevant (fully overwritten); wait for earlier readers (SL)
    image_barrier(d, p.cmd, r.hudless.image, 0, 1, 0, 0x40, ALL, COMPUTE);
    type FB = unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32);
    type FD = unsafe extern "system" fn(usize, u32, u32, u32);
    let ours = [our_set];
    let games = [p.set];
    // SAFETY: Streamline's (unwrapped) bind/dispatch, valid command buffer in recording state
    // (we are inside the game's own vkCmdDispatch call on it), same layout, same dynamic offsets.
    in_sl(|| unsafe {
        let bind = std::mem::transmute::<usize, FB>(horig(H_BIND_SETS));
        bind(p.cmd, 1, p.layout, 0, 1, ours.as_ptr(), p.dyn_offsets.len() as u32, p.dyn_offsets.as_ptr());
        std::mem::transmute::<usize, FD>(horig(H_DISPATCH))(p.cmd, x, y, 1);
        bind(p.cmd, 1, p.layout, 0, 1, games.as_ptr(), p.dyn_offsets.len() as u32, p.dyn_offsets.as_ptr());
    });
    // make the result visible to whatever Streamline does with it (copy or sample)
    image_barrier(d, p.cmd, r.hudless.image, 1, 1, 0x40, 0x20 | 0x800, COMPUTE, ALL);
    let hud = (r.hudless.image, r.hudless.view);
    drop(g);
    super::fsr::HUD_IMAGE.store(hud.0, Relaxed);
    super::fsr::HUD_FRAME.store(FRAME_NO.load(Relaxed), Relaxed);
    super::tag_hud(p.cmd, hud, ui_img, cs.w[2].map(|w| w.view).unwrap_or(0), w, h);
}
