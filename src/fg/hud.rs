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
//! In SDR there is no composite (static analysis of build 27410447): the frame system composites
//! only when the swap-chain colour space is not sRGB (frame object +0xdd8 = swap-chain +0x11,
//! PrepareFrameCompositing 0x140912f70); in sRGB the scene and UI targets ARE the back buffer:
//! post-processing writes it, then the UI renderer ("UiRenderPass#%d", 0x1411c88d0) draws onto
//! it in render passes that LOAD it. So in SDR the frame without UI exists exactly once: right
//! before the first render pass that loads a back-buffer image. There we copy it into our own
//! image (same format) = the hud-less colour (section "SDR" below). There is no UI image in SDR.
//! With a game resolution below the swap-chain's, the driver stretches the picture (present scaling:
//! the swap-chain has the game's resolution then, nothing differs), or, where the driver cannot
//! (Intel Arc), the game does: everything above goes into a smaller image of its own that stands in
//! for the back buffer, and right before the present one vkCmdBlitImage stretches it into the
//! swap-chain image (0x14102eb30). Our hud-less image is made in the small size then and stretched
//! by the same blit (section "the game's own scaling" below).
//! DLSS 5 Neural Rendering (nr.rs) reworks the picture at the same two places, before the hud-less
//! image is made, so that has it too; it works without frame generation as well.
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
    /// descriptor set layouts seen: true = shaped like the composite (exactly bindings 0..=3,
    /// one descriptor each, b3 a storage image), the only kind the replay may allocate from
    set_layouts: HashMap<u64, bool>,
}
static TRACK: Mutex<Option<Track>> = Mutex::new(None);
fn track<R>(f: impl FnOnce(&mut Track) -> R) -> Option<R> {
    let mut g = TRACK.lock().ok()?;
    Some(f(g.get_or_insert_with(|| Track { views: HashMap::new(), playouts: HashMap::new(), sets: Vec::new(), generation: 0, set_layouts: HashMap::new() })))
}
/// lock-free "is this descriptor set the composite set?" check for vkCmdBindDescriptorSets
/// (the game rewrites/reallocates these every frame and churns many while a map loads)
static COMPOSITE_SETS: [AtomicU64; 64] = [const { AtomicU64::new(0) }; 64];
/// frames skipped because the bound composite set was not (or no longer) tracked
static MISSES: AtomicU64 = AtomicU64::new(0);
/// command buffers that just bound the composite set (+ what they bound): one entry per command
/// buffer, so a mod or a second thread recording its own compute pass in between cannot make the
/// replay use another command buffer's binding
const NPEND: usize = 8;
static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
/// lock-free copy of the command buffers in PENDING (checked on every bind / dispatch)
static PENDING_CMDS: [AtomicUsize; NPEND] = [const { AtomicUsize::new(0) }; NPEND];
fn pending_refresh(v: &[Pending]) {
    for (i, c) in PENDING_CMDS.iter().enumerate() {
        c.store(v.get(i).map(|p| p.cmd).unwrap_or(0), SeqCst);
    }
}
fn pending_has(cmd: usize) -> bool {
    cmd != 0 && PENDING_CMDS.iter().any(|c| c.load(Relaxed) == cmd)
}
fn pending_put(p: Pending) {
    if let Ok(mut v) = PENDING.lock() {
        v.retain(|q| q.cmd != p.cmd);
        if v.len() >= NPEND {
            v.remove(0);
        }
        v.push(p);
        pending_refresh(&v);
    }
}
fn pending_get(cmd: usize) -> Option<Pending> {
    PENDING.lock().ok()?.iter().find(|p| p.cmd == cmd).cloned()
}
fn pending_take(cmd: usize) -> Option<Pending> {
    let mut v = PENDING.lock().ok()?;
    let i = v.iter().position(|p| p.cmd == cmd)?;
    let p = v.remove(i);
    pending_refresh(&v);
    Some(p)
}
#[derive(Clone)]
struct Pending {
    cmd: usize,
    layout: u64,
    set: u64,
    dyn_offsets: Vec<u32>,
}
static DISABLED: AtomicBool = AtomicBool::new(false);
/// hud-less target creation failed: retried from this frame on (FRAME_NO), given up after 3 tries
static RES_RETRY_AT: AtomicU64 = AtomicU64::new(0);
static RES_FAILS: AtomicU32 = AtomicU32::new(0);
/// vkGetPhysicalDeviceMemoryProperties as resolved for the game
static GET_MEM_PROPS: AtomicUsize = AtomicUsize::new(0);

/// No hud-less / UI images this session (failure, or fg_hud_tags=0 in the ini).
pub(super) fn disabled() -> bool {
    DISABLED.load(Relaxed) || !super::cfg().hud_tags
}

thread_local! {
    /// (command buffer, compute pipeline) last bound on this thread: the overlay blend binds its
    /// own pipeline inside the game's composite and has to put the game's back afterwards
    static BOUND_CP: std::cell::Cell<(usize, u64)> = const { std::cell::Cell::new((0, 0)) };
}

/// Does anybody need the game's views and descriptor sets followed?
fn tracking() -> bool {
    !DISABLED.load(Relaxed) || super::nr::on()
}
/// Hud-less images are wanted: HUD separation works, and a frame generation is selected.
fn separating() -> bool {
    !disabled() && effective_backend() != Backend::Off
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
const H_SET_LAYOUT: usize = 7;
const H_UPDATE_TMPL: usize = 8;
const H_UPDATE_TMPL_KHR: usize = 9;
const H_RP: usize = 10;
const H_RP2: usize = 11;
const H_RP2K: usize = 12;
const H_RP_DESTROY: usize = 13;
const H_FB: usize = 14;
const H_FB_DESTROY: usize = 15;
const H_BEGIN_RP: usize = 16;
const H_BEGIN_RP2: usize = 17;
const H_BEGIN_RP2K: usize = 18;
const H_BEGIN_R: usize = 19;
const H_BEGIN_RK: usize = 20;
const H_BLIT: usize = 21;
const H_SURFACE_CAPS: usize = 22;
static HORIG: [AtomicUsize; 23] = [const { AtomicUsize::new(0) }; 23];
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
        "vkCreateDescriptorSetLayout" => (H_SET_LAYOUT, w_create_set_layout as *const () as usize),
        "vkUpdateDescriptorSetWithTemplate" => (H_UPDATE_TMPL, w_update_tmpl as *const () as usize),
        "vkUpdateDescriptorSetWithTemplateKHR" => (H_UPDATE_TMPL_KHR, w_update_tmpl_khr as *const () as usize),
        // SDR: render passes / framebuffers (which pass loads a back-buffer image, in which layout)
        "vkCreateRenderPass" => (H_RP, w_create_rp as *const () as usize),
        "vkCreateRenderPass2" => (H_RP2, w_create_rp2 as *const () as usize),
        "vkCreateRenderPass2KHR" => (H_RP2K, w_create_rp2k as *const () as usize),
        "vkDestroyRenderPass" => (H_RP_DESTROY, w_destroy_rp as *const () as usize),
        "vkCreateFramebuffer" => (H_FB, w_create_fb as *const () as usize),
        "vkDestroyFramebuffer" => (H_FB_DESTROY, w_destroy_fb as *const () as usize),
        "vkCmdBeginRenderPass" => (H_BEGIN_RP, w_begin_rp as *const () as usize),
        "vkCmdBeginRenderPass2" => (H_BEGIN_RP2, w_begin_rp2 as *const () as usize),
        "vkCmdBeginRenderPass2KHR" => (H_BEGIN_RP2K, w_begin_rp2k as *const () as usize),
        "vkCmdBeginRendering" => (H_BEGIN_R, w_begin_r as *const () as usize),
        "vkCmdBeginRenderingKHR" => (H_BEGIN_RK, w_begin_rk as *const () as usize),
        // a game resolution below the swap-chain's, stretched by the game
        "vkCmdBlitImage" => (H_BLIT, w_blit as *const () as usize),
        "vkGetPhysicalDeviceSurfaceCapabilities2KHR" if super::cfg().test_own_scaling => (H_SURFACE_CAPS, w_surface_caps as *const () as usize),
        _ => return None,
    };
    // our own function (another layer handed one of ours back): wrapping it would loop
    if r == w || crate::in_own_module(r) {
        return Some(r);
    }
    if slot == H_DISPATCH && !super::cfg().hud_tags {
        log("FG-HUD: off (fg_hud_tags=0 in ens-fg.ini): no hud-less / UI images for frame generation");
    }
    HORIG[slot].store(r, SeqCst);
    log(&format!("FG-HUD: wrapping {name} (Streamline fn {r:#x})"));
    Some(w)
}

unsafe extern "system" fn w_create_view(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateImageView, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_VIEW))(dev, ci, alloc, out) };
    if r == 0 && tracking() {
        let _ = catch_unwind(|| {
            // VkImageViewCreateInfo: sType 15 @0, image @0x18, viewType @0x20, format @0x24
            let mut b = [0u8; 0x28];
            let view = safe_read_u64(out as usize).unwrap_or(0);
            if view != 0 && safe_read(ci as usize, &mut b) && u32_at(&b, 0) == 15 {
                sdr_note_view(view, u64_at(&b, 0x18));
                let fmt = u32_at(&b, 0x24);
                // only the formats the composite uses, and the swap-chain's (an image that stands in for
                // the back buffer is known as one only later)
                if matches!(fmt, 37 | 64 | 97) || fmt == SWAP.format() {
                    track(|t| {
                        if t.views.len() < 100_000 {
                            t.views.insert(view, ViewInfo { image: u64_at(&b, 0x18), format: fmt });
                        } else {
                            cap_hit("image views");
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
        sdr_forget_view(view);
        track(|t| {
            t.views.remove(&view);
            let refs = |c: &CompositeSet| c.w.iter().any(|w| w.map(|w| w.view == view).unwrap_or(false));
            if t.sets.iter().any(refs) {
                t.sets.retain(|c| !refs(c));
                refresh_slots(t);
            }
        })
    });
    // frame-generation inputs queued with this view are dropped too
    super::forget_texture(view);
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
                        } else {
                            cap_hit("pipeline layouts");
                        }
                    });
                }
            }
        });
    }
    r
}

fn cap_hit(what: &str) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Relaxed) {
        log(&format!("FG-HUD: tracking limit reached ({what}): newer ones are not tracked, HUD separation may skip frames"));
    }
}

/// VkDescriptorSetLayoutCreateInfo: flags @0x10, bindingCount @0x14, pBindings @0x18;
/// VkDescriptorSetLayoutBinding (0x18): binding @0, type @4, count @8.
unsafe extern "system" fn w_create_set_layout(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateDescriptorSetLayout, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_SET_LAYOUT))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| {
            let Some(sl) = safe_read_u64(out as usize).filter(|v| *v != 0) else { return };
            let mut b = [0u8; 0x20];
            let ok = safe_read(ci as usize, &mut b) && composite_shaped(u32_at(&b, 0x10), u32_at(&b, 0x14), u64_at(&b, 0x18) as usize);
            track(|t| {
                if t.set_layouts.len() < 50_000 {
                    t.set_layouts.insert(sl, ok);
                } else {
                    cap_hit("descriptor set layouts");
                }
            });
        });
    }
    r
}

/// Bindings 0, 1, 2, 3 with one descriptor each (b0 a uniform buffer, b1/b2 sampled images, b3 a
/// storage image), no layout flags (push descriptors / update-after-bind), and at most a few more
/// bindings that are immutable samplers: only then does our replay set (2 bindings copied, 2
/// written) fill every binding of the layout.
fn composite_shaped(flags: u32, n: u32, pb: usize) -> bool {
    if flags != 0 || !(4..=8).contains(&n) || pb == 0 {
        return false;
    }
    let mut ty = [u32::MAX; 4];
    for k in 0..n as usize {
        let mut e = [0u8; 0x18];
        if !safe_read(pb + k * 0x18, &mut e) {
            return false;
        }
        let (bi, t, c) = (u32_at(&e, 0) as usize, u32_at(&e, 4), u32_at(&e, 8));
        if bi >= 4 {
            // VK_DESCRIPTOR_TYPE_SAMPLER with pImmutableSamplers: needs no write
            if t != 0 || u64_at(&e, 0x10) == 0 {
                return false;
            }
            continue;
        }
        if c != 1 || ty[bi] != u32::MAX {
            return false;
        }
        ty[bi] = t;
    }
    matches!(ty[0], 6 | 8) && matches!(ty[1], 1 | 2) && matches!(ty[2], 1 | 2) && ty[3] == 3
}

/// The game (or a mod) rewrote a tracked composite set in a way we do not parse: forget it.
fn forget_set(set: u64) {
    if set == 0 || !COMPOSITE_SETS.iter().any(|s| s.load(Relaxed) == set) {
        return;
    }
    track(|t| {
        t.sets.retain(|c| c.set != set);
        refresh_slots(t);
    });
}

unsafe extern "system" fn w_update_tmpl(dev: usize, set: u64, tmpl: u64, data: *const c_void) {
    let _ = catch_unwind(|| forget_set(set));
    type F = unsafe extern "system" fn(usize, u64, u64, *const c_void);
    // SAFETY: Streamline's vkUpdateDescriptorSetWithTemplate, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_UPDATE_TMPL))(dev, set, tmpl, data) }
}
unsafe extern "system" fn w_update_tmpl_khr(dev: usize, set: u64, tmpl: u64, data: *const c_void) {
    let _ = catch_unwind(|| forget_set(set));
    type F = unsafe extern "system" fn(usize, u64, u64, *const c_void);
    // SAFETY: Streamline's vkUpdateDescriptorSetWithTemplateKHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_UPDATE_TMPL_KHR))(dev, set, tmpl, data) }
}

/// VkWriteDescriptorSet (0x40 bytes): dstSet @0x10, dstBinding @0x18, count @0x20, type @0x24,
/// pImageInfo @0x28 (sampler, view, layout: 0x18 each), pBufferInfo @0x30 (buffer, offset, range).
unsafe extern "system" fn w_update_sets(dev: usize, nw: u32, pw: *const u8, nc: u32, pc: *const c_void) {
    if nw > 0 && !pw.is_null() && tracking() && SWAP.format() == 64 {
        let _ = catch_unwind(|| scan_writes(nw, pw as usize));
    }
    // VkCopyDescriptorSet (0x38): dstSet @0x20, dstBinding @0x28 -- a copy into a tracked set
    // changes it behind our back
    if nc > 0 && !pc.is_null() && tracking() {
        let _ = catch_unwind(|| {
            for k in 0..nc.min(1024) as usize {
                let mut b = [0u8; 0x30];
                if safe_read(pc as usize + k * 0x38, &mut b) && u32_at(&b, 0x28) < 4 {
                    forget_set(u64_at(&b, 0x20));
                }
            }
        });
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
    if bp == 1 && first == 0 && n >= 1 && !sets.is_null() && tracking() {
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
                SEEN_BINDS.fetch_add(1, Relaxed);
                pending_put(Pending { cmd, layout, set: s0, dyn_offsets: d });
            } else if pending_has(cmd) {
                pending_take(cmd);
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
    let bound = if pending_has(cmd) { pending_get(cmd) } else { None };
    // the picture's size; `small`: it goes into the image that stands in for the back buffer
    let (w, h, small) = bound.as_ref().map(composite_size).unwrap_or_default();
    // FPS overlay: drawn into the game's UI image right before the composite reads it, so it is
    // composited like the HUD and tagged as UI for frame generation. (Not into a picture that gets
    // stretched: the overlay goes into the swap-chain image then.)
    if let Some(p) = bound.filter(|_| !small && super::overlay::visible()) {
        if z == 1 && w > 0 && x == w.div_ceil(8) && y == h.div_ceil(8) {
            let _ = catch_unwind(|| {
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
    let pending = if pending_has(cmd) { pending_take(cmd) } else { None };
    let seen = pending.is_some();
    let composite = pending.filter(|_| z == 1 && w > 0 && x == w.div_ceil(8) && y == h.div_ceil(8));
    if seen && composite.is_none() {
        SEEN_SIZE.store((x.min(0xffff) as u64) << 32 | (y.min(0xffff) as u64) << 16 | z.min(0xffff) as u64, Relaxed);
    }
    // Neural Rendering: the composite reads our scene image instead of its own
    let ours = composite.as_ref().filter(|_| super::nr::on()).and_then(|p| catch_unwind(AssertUnwindSafe(|| rework(p, w, h))).unwrap_or(None));
    // SAFETY: Streamline's vkCmdDispatch, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_DISPATCH))(cmd, x, y, z) };
    if let Some(p) = composite {
        if separating() && catch_unwind(AssertUnwindSafe(|| replay(&p, ours, (w, h, small)))).is_err() {
            disable("panic in replay (caught)");
        }
        if ours.is_some() {
            bind_set(&p, p.set);
        }
    }
}

/// The size of the image a composite set writes: the swap-chain's, or that of the image that stands in
/// for the back buffer (then with true).
fn composite_size(p: &Pending) -> (u32, u32, bool) {
    let image = track(|t| t.views.get(&t.sets.iter().find(|c| c.set == p.set)?.w[3]?.view).map(|v| v.image)).flatten();
    match image.and_then(stand_in) {
        Some(s) => (s.w, s.h, true),
        None => (SWAP.size().0, SWAP.size().1, false),
    }
}

/// Set 0 of the game's composite on its command buffer.
fn bind_set(p: &Pending, set: u64) {
    type F = unsafe extern "system" fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32);
    let set = [set];
    // SAFETY: Streamline's (unwrapped) function; we are inside the game's own vkCmdDispatch on this
    // command buffer; a set of the layout it has bound there, with the same dynamic offsets.
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(horig(H_BIND_SETS))(p.cmd, 1, p.layout, 0, 1, set.as_ptr(), p.dyn_offsets.len() as u32, p.dyn_offsets.as_ptr()) });
}

/// HDR, just before the game's composite: the scene goes through Neural Rendering. The set that is
/// bound now (the game's with our scene image), None = the game's own as before.
fn rework(p: &Pending, w: u32, h: u32) -> Option<u64> {
    // the game's pipeline has to be put back afterwards
    let (_, pipeline) = BOUND_CP.try_with(|c| c.get()).ok().filter(|(cmd, pipeline)| *cmd == p.cmd && *pipeline != 0)?;
    let d = dev()?;
    let (cs, set_layout) = track(|t| {
        let cs = *t.sets.iter().find(|c| c.set == p.set)?;
        let sl = *t.playouts.get(&p.layout)?;
        (t.set_layouts.get(&sl) == Some(&true) && composite_ok(t, &cs)).then_some((cs, sl))
    })??;
    let (constants, scene) = (cs.w[0]?, cs.w[1]?);
    let offset = constants.offset + if constants.ty == 8 { *p.dyn_offsets.first()? as u64 } else { 0 };
    let view = super::nr::hdr(p.cmd, &super::nr::Scene { constants: (constants.buffer, offset), view: scene.view, layout: scene.layout }, w, h);
    type F = unsafe extern "system" fn(usize, u32, u64);
    // SAFETY: Streamline's (unwrapped) vkCmdBindPipeline; the pipeline the game had bound.
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(horig(H_BIND_PIPE))(p.cmd, 1, pipeline) });
    let set = view.and_then(|view| {
        let set = next_set(d, set_layout)?;
        fill_set(d, set, p.set, &[0, 2, 3], &[(1, scene.ty, [scene.sampler, view, super::nr::READ_ONLY as u64])]);
        Some(set)
    });
    bind_set(p, set.unwrap_or(p.set));
    set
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
    copy_image: usize,
    blit: usize,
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
            copy_image: g(c"vkCmdCopyImage"),
            blit: g(c"vkCmdBlitImage"),
        };
        let all = [v.create_image, v.destroy_image, v.mem_req, v.alloc_mem, v.free_mem, v.bind_mem, v.create_view, v.destroy_view, v.create_pool, v.alloc_sets, v.clear, v.barrier, v.create_buffer, v.buf_req, v.bind_buf, v.update_buffer, v.copy_buf_img, v.copy_image, v.blit];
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
    /// format of `hudless`: A2B10G10R10 (HDR replay) or the SDR swap-chain format (SDR copy)
    fmt: u32,
    hudless: Img,
    clear_ui: Img,
    ui_cleared: bool,
}
/// images of ours the GPU may still use: (frame to free at, image)
static RETIRED: Mutex<Vec<(u64, Img)>> = Mutex::new(Vec::new());
fn retire(images: &[Img]) {
    if let Ok(mut g) = RETIRED.lock() {
        g.extend(images.iter().map(|i| (FRAME_NO.load(Relaxed) + 16, *i)));
    }
}
/// up to 2 sets per frame (Neural Rendering's and the replay's)
const RING: usize = 24;
const MAX_LAYOUTS: usize = 4;
/// One ring of descriptor sets per set layout of the game's composite (rewritten round-robin, so a set
/// is never updated while an earlier frame's command buffer may still use it).
static RINGS: Mutex<Vec<Ring>> = Mutex::new(Vec::new());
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
    let _ = catch_unwind(sdr_watch);
    let _ = catch_unwind(hdr_watch);
    let _ = catch_unwind(super::nr::on_present);
    let n = FRAME_NO.fetch_add(1, Relaxed) + 1;
    let _ = catch_unwind(|| {
        let Some(d) = dev() else { return };
        if let Ok(mut g) = RETIRED.lock() {
            let (old, keep): (Vec<_>, Vec<_>) = g.drain(..).partition(|(at, _)| *at <= n);
            *g = keep;
            for (_, i) in old {
                free_img(d, i);
            }
        }
    });
}

fn ensure_res(d: &Dev, w: u32, h: u32, fmt: u32) -> bool {
    let Ok(mut g) = RES.lock() else { return false };
    if let Some(r) = g.as_ref() {
        if r.w == w && r.h == h && r.fmt == fmt {
            return true;
        }
    }
    // hud-less HDR: STORAGE | SAMPLED | TRANSFER_SRC (our compute pass writes it); SDR: TRANSFER_DST
    // | SAMPLED | TRANSFER_SRC (a copy writes it; no storage: optional for SDR formats);
    // transparent UI: SAMPLED | TRANSFER_DST
    let usage = if fmt == 64 { 0x08 | 0x04 | 0x01 } else { 0x02 | 0x04 | 0x01 };
    let Some(hudless) = make_image(d, w, h, fmt, usage) else { return false };
    let Some(clear_ui) = make_image(d, w, h, 37, 0x04 | 0x02) else {
        free_img(d, hudless); // never used by the GPU
        return false;
    };
    // the old ones are only given up now: after a failure above they stay known (and freed later)
    if let Some(old) = g.take() {
        retire(&[old.hudless, old.clear_ui]);
    }
    log(&format!("FG-HUD: hud-less target {w}x{h} format {fmt} ({}) + transparent UI image created", if fmt == 64 { "HDR" } else { "SDR" }));
    *g = Some(Res { w, h, fmt, hudless, clear_ui, ui_cleared: false });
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

/// The next set of the ring for this set layout.
fn next_set(d: &Dev, set_layout: u64) -> Option<u64> {
    let mut g = RINGS.lock().ok()?;
    if !g.iter().any(|r| r.set_layout == set_layout) {
        if g.len() >= MAX_LAYOUTS {
            log("FG-HUD: too many composite set layouts");
            return None;
        }
        g.push(make_ring(d, set_layout)?);
    }
    let ring = g.iter_mut().find(|r| r.set_layout == set_layout)?;
    let set = ring.sets[ring.next % RING];
    ring.next = (ring.next + 1) % RING;
    Some(set)
}

/// Fills one of our sets: the bindings `copied` from the set `from` (which the composite uses right now,
/// so they are exactly what the game's own dispatch reads, never a stale capture), and images of our
/// own (binding, descriptor type, sampler / view / layout).
fn fill_set(d: &Dev, set: u64, from: u64, copied: &[u32], images: &[(u32, u32, [u64; 3])]) {
    let mut writes = vec![0u8; 0x40 * images.len()];
    for (w, (binding, ty, info)) in writes.chunks_exact_mut(0x40).zip(images) {
        w[0..4].copy_from_slice(&35u32.to_le_bytes());
        w[0x10..0x18].copy_from_slice(&set.to_le_bytes());
        w[0x18..0x1c].copy_from_slice(&binding.to_le_bytes());
        w[0x20..0x24].copy_from_slice(&1u32.to_le_bytes());
        w[0x24..0x28].copy_from_slice(&ty.to_le_bytes());
        w[0x28..0x30].copy_from_slice(&(info.as_ptr() as u64).to_le_bytes());
    }
    // VkCopyDescriptorSet (0x38): sType 36, srcSet @0x10, srcBinding @0x18, dstSet @0x20,
    // dstBinding @0x28, descriptorCount @0x30
    let mut copies = vec![0u8; 0x38 * copied.len()];
    for (c, binding) in copies.chunks_exact_mut(0x38).zip(copied) {
        c[0..4].copy_from_slice(&36u32.to_le_bytes());
        c[0x10..0x18].copy_from_slice(&from.to_le_bytes());
        c[0x18..0x1c].copy_from_slice(&binding.to_le_bytes());
        c[0x20..0x28].copy_from_slice(&set.to_le_bytes());
        c[0x28..0x2c].copy_from_slice(&binding.to_le_bytes());
        c[0x30..0x34].copy_from_slice(&1u32.to_le_bytes());
    }
    type F = unsafe extern "system" fn(usize, u32, *const u8, u32, *const u8);
    // SAFETY: Streamline's vkUpdateDescriptorSets (unwrapped original), arrays outlive the call; our
    // set was last used many frames ago; the source set is bound on this thread right now (so it is
    // valid and not being updated concurrently) and has the same set layout (our ring is keyed by it).
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(horig(H_UPDATE_SETS))(d.dev, images.len() as u32, writes.as_ptr(), copied.len() as u32, copies.as_ptr()) });
}

/// Right after the game's composite: once more without the UI, into our image. `scene` = the set that
/// composite was done with instead of the game's own (Neural Rendering). `size`: `composite_size`.
fn replay(p: &Pending, scene: Option<u64>, (w, h, small): (u32, u32, bool)) {
    let Some(d) = dev() else {
        disable("device functions unavailable");
        return;
    };
    if FRAME_NO.load(Relaxed) < RES_RETRY_AT.load(Relaxed) {
        return; // the hud-less target failed recently: no HUD tags until the retry
    }
    let mut odd_layout = None;
    let Some((cs, set_layout, ui_img)) = track(|t| {
        let cs = *t.sets.iter().find(|c| c.set == p.set)?;
        let sl = *t.playouts.get(&p.layout)?;
        // our replay set is allocated with this layout: it must be exactly the composite's shape
        // (else some binding of it would stay unwritten -> undefined GPU reads)
        if t.set_layouts.get(&sl) != Some(&true) {
            odd_layout = Some((sl, t.set_layouts.get(&sl).copied()));
            return None;
        }
        let ui = t.views.get(&cs.w[2]?.view)?.image;
        t.views.get(&cs.w[1]?.view)?;
        Some((cs, sl, ui))
    })
    .flatten() else {
        if let Some((sl, seen)) = odd_layout {
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Relaxed) < 3 {
                log(&format!("FG-HUD: composite set layout {sl:#x} {} -> frame skipped (no replay)", if seen.is_some() { "is not the expected 4 bindings" } else { "was never seen created" }));
            }
            return;
        }
        // transient (set churn during loading): skip this frame's HUD tags, keep the module on
        let n = MISSES.fetch_add(1, Relaxed) + 1;
        if n <= 3 || n % 1000 == 0 {
            log(&format!("FG-HUD: composite set {:#x} / layout {:#x} not tracked, frame skipped (#{n})", p.set, p.layout));
        }
        return;
    };
    if !ensure_res(d, w, h, 64) {
        // often transient (out of video memory while a map loads): retried a few times
        let n = RES_FAILS.fetch_add(1, Relaxed) + 1;
        if n >= 3 {
            disable("could not create the hud-less target (3 tries)");
        } else {
            RES_RETRY_AT.store(FRAME_NO.load(Relaxed) + 600, Relaxed);
            log(&format!("FG-HUD: hud-less target could not be created (try {n}/3): HUD separation off for ~600 frames, then retried"));
        }
        return;
    }
    RES_FAILS.store(0, Relaxed);
    let Ok(mut g) = RES.lock() else { return };
    let Some(r) = g.as_mut() else { return };
    let (Some(b2), Some(our_set)) = (cs.w[2], next_set(d, set_layout)) else {
        disable("could not set up the replay descriptor sets");
        return;
    };
    // the frame's constants and scene, our cleared UI image, our hud-less target
    fill_set(d, our_set, scene.unwrap_or(p.set), &[0, 1], &[(2, b2.ty, [b2.sampler, r.clear_ui.view, 5]), (3, 3, [0, r.hudless.view, 1])]);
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
    type FD = unsafe extern "system" fn(usize, u32, u32, u32);
    bind_set(p, our_set);
    // SAFETY: Streamline's (unwrapped) dispatch, valid command buffer in recording state (we are inside
    // the game's own vkCmdDispatch call on it), the same pipeline.
    in_sl(|| unsafe { std::mem::transmute::<usize, FD>(horig(H_DISPATCH))(p.cmd, w.div_ceil(8), h.div_ceil(8), 1) });
    bind_set(p, p.set);
    // make the result visible to whatever Streamline does with it (copy or sample)
    image_barrier(d, p.cmd, r.hudless.image, 1, 1, 0x40, 0x20 | 0x800, COMPUTE, ALL);
    let hud = HudImg { image: r.hudless.image, view: r.hudless.view, fmt: 64, layout: 1, usage: 0x01 | 0x04 | 0x08 };
    drop(g);
    if small {
        note_small(hud, cs.w[2].map(|w| (ui_img, w.view)));
        return;
    }
    publish(hud);
    super::tag_hud(p.cmd, hud, ui_img, cs.w[2].map(|w| w.view).unwrap_or(0), w, h);
}

/// The hud-less image of this frame as handed to Streamline / FidelityFX.
#[derive(Clone, Copy)]
pub(super) struct HudImg {
    pub image: u64,
    pub view: u64,
    /// VkFormat
    pub fmt: u32,
    /// VkImageLayout it is left in (GENERAL after the HDR replay, SHADER_READ_ONLY after the SDR copy)
    pub layout: u32,
    /// VkImageUsageFlags it was created with
    pub usage: u32,
}
/// The hud-less image last written, and the frame (FRAME_NO) it belongs to.
static WRITTEN: Mutex<Option<(u64, HudImg)>> = Mutex::new(None);
fn publish(h: HudImg) {
    if let Ok(mut g) = WRITTEN.lock() {
        *g = Some((FRAME_NO.load(Relaxed), h));
    }
}
/// The hud-less image of the frame being presented, if it was written for this very frame
/// (Streamline got it as a tag already: `tag_hud`).
pub(super) fn current() -> Option<HudImg> {
    WRITTEN.lock().ok()?.filter(|(frame, _)| *frame == FRAME_NO.load(Relaxed)).map(|(_, h)| h)
}

#[cfg(feature = "testhooks")]
pub(super) fn test_publish(cmd: usize, h: HudImg, ui: u64, ui_view: u64, w: u32, ht: u32) {
    publish(h);
    super::tag_hud(cmd, h, ui, ui_view, w, ht);
}

// ------------------------------------------------------------------ SDR
// The swap-chain images the game renders to (from vkGetSwapchainImagesKHR as the game got them:
// Streamline's or our FidelityFX swap-chain's), their views, and the framebuffers / dynamic
// rendering passes that use those views. Right before the first pass of a frame that LOADS a
// back-buffer image, the image is copied into our hud-less image. Lock-free slot arrays keep the
// per-render-pass check cheap; the maps are only touched for back-buffer passes.

/// current swap-chain is SDR (colour space sRGB non-linear: the game does not composite)
static SDR: AtomicBool = AtomicBool::new(false);
#[derive(Clone, Copy)]
struct BbImage {
    image: u64,
    w: u32,
    h: u32,
    fmt: u32,
}
static BB: Mutex<Vec<BbImage>> = Mutex::new(Vec::new());
const NSLOT: usize = 64;
/// views of back-buffer images (+ the image of each)
static BB_VIEWS: [AtomicU64; NSLOT] = [const { AtomicU64::new(0) }; NSLOT];
static BB_VIEW_IMG: [AtomicU64; NSLOT] = [const { AtomicU64::new(0) }; NSLOT];
/// framebuffers with a back-buffer view among their attachments
static BB_FBS: [AtomicU64; NSLOT] = [const { AtomicU64::new(0) }; NSLOT];
/// imageless framebuffers (their views come with each vkCmdBeginRenderPass)
static IMAGELESS_FBS: [AtomicU64; NSLOT] = [const { AtomicU64::new(0) }; NSLOT];

/// Reads the top-level struct the game passes to a Vulkan command it is calling right now. The
/// driver reads the same memory right after us (the Vulkan spec requires it to be valid), so this
/// is exactly as safe as the call itself, without a ReadProcessMemory per render pass.
fn api_read<const N: usize>(p: usize) -> Option<[u8; N]> {
    if p < 0x10000 {
        return None;
    }
    let mut b = [0u8; N];
    // SAFETY: see above; `p` is the pointer argument of the Vulkan call being made; N never
    // exceeds the size of the documented struct read with it.
    unsafe { std::ptr::copy_nonoverlapping(p as *const u8, b.as_mut_ptr(), N) };
    Some(b)
}
/// render pass -> per attachment (loadOp, initialLayout); framebuffer -> (views, imageless)
struct SdrTrack {
    rps: HashMap<u64, Vec<(u32, u32)>>,
    fbs: HashMap<u64, Vec<u64>>,
}
static SDR_TRACK: Mutex<Option<SdrTrack>> = Mutex::new(None);
fn sdr_track<R>(f: impl FnOnce(&mut SdrTrack) -> R) -> Option<R> {
    let mut g = SDR_TRACK.lock().ok()?;
    Some(f(g.get_or_insert_with(|| SdrTrack { rps: HashMap::new(), fbs: HashMap::new() })))
}
/// FRAME_NO of the last SDR copy (one per frame)
static SDR_DONE: AtomicU64 = AtomicU64::new(u64::MAX);
/// SDR copies skipped because the pass did not look right (logged a few times)
static SDR_SKIPS: AtomicU32 = AtomicU32::new(0);

const VK_LOAD: u32 = 0;
const LAYOUT_UNDEFINED: u32 = 0;
const LAYOUT_PREINIT: u32 = 8;

fn slot_has(a: &[AtomicU64; NSLOT], v: u64) -> Option<usize> {
    if v == 0 {
        return None;
    }
    a.iter().position(|s| s.load(Relaxed) == v)
}
fn slot_put(a: &[AtomicU64; NSLOT], v: u64) -> Option<usize> {
    if let Some(i) = slot_has(a, v) {
        return Some(i);
    }
    let i = a.iter().position(|s| s.compare_exchange(0, v, SeqCst, Relaxed).is_ok());
    if i.is_none() {
        cap_hit("SDR back-buffer slots");
    }
    i
}
fn slot_clear(a: &[AtomicU64; NSLOT], v: u64) {
    if let Some(i) = slot_has(a, v) {
        let _ = a[i].compare_exchange(v, 0, SeqCst, Relaxed);
    }
}

/// fg.rs: the game's swap-chain was (re)created with this format / colour space / size.
pub(super) fn note_swapchain(fmt: u32, colour_space: u32) {
    let sdr = colour_space == 0 && super::fsr::surface_format(fmt) != 0 && fmt != 64;
    if SDR.swap(sdr, SeqCst) != sdr || !LOGGED_MODE.swap(true, Relaxed) {
        log(&format!("FG-HUD: swap-chain format {fmt} colour space {colour_space} -> {}", if sdr { "SDR: hud-less image copied before the game's first UI pass" } else if fmt == 64 { "HDR: hud-less image from the game's composite pass" } else { "no HUD separation for this format" }));
    }
}
static LOGGED_MODE: AtomicBool = AtomicBool::new(false);

/// fg.rs: the images of a swap-chain as the game receives them.
pub(super) fn note_backbuffers(images: &[u64]) {
    let ((w, h), fmt) = (SWAP.size(), SWAP.format());
    if let Ok(mut g) = BB.lock() {
        // the images of an older swap-chain stay known until their handle value comes back for
        // something else (forget_backbuffer)
        g.retain(|b| !images.contains(&b.image));
        for &i in images.iter().filter(|i| **i != 0) {
            g.push(BbImage { image: i, w, h, fmt });
        }
        let n = g.len();
        if n > 32 {
            g.drain(..n - 32);
        }
    }
}

/// `image` is a new image of the game, or gone: no back buffer (any more). The driver gives the
/// handle value of a destroyed swap-chain image to the next image; taken for a back buffer it would
/// be copied in the size of the swap-chain, whatever its own size is.
pub(super) fn forget_backbuffer(image: u64) {
    let known = BB.lock().map(|mut g| {
        let n = g.len();
        g.retain(|b| b.image != image);
        g.len() != n
    });
    let stood_in = image != 0 && STAND_IN.lock().is_ok_and(|mut g| g.take_if(|s| s.image == image).is_some());
    if known.unwrap_or(false) || stood_in {
        for (view, img) in BB_VIEWS.iter().zip(&BB_VIEW_IMG) {
            if img.load(SeqCst) == image {
                img.store(0, SeqCst);
                view.store(0, SeqCst);
            }
        }
    }
}

/// Is it an image of the game's swap-chain?
pub(super) fn is_backbuffer(image: u64) -> bool {
    swap_image(image).is_some()
}

fn swap_image(image: u64) -> Option<BbImage> {
    BB.lock().ok()?.iter().find(|b| b.image == image).copied()
}
/// An image the game's picture ends in: the swap-chain's, or the one that stands in for them.
fn bb_image(image: u64) -> Option<BbImage> {
    swap_image(image).or_else(|| stand_in(image))
}

fn sdr_note_view(view: u64, image: u64) {
    if bb_image(image).is_some() {
        if let Some(i) = slot_put(&BB_VIEWS, view) {
            BB_VIEW_IMG[i].store(image, SeqCst);
        }
    }
}
fn sdr_forget_view(view: u64) {
    if let Some(i) = slot_has(&BB_VIEWS, view) {
        BB_VIEW_IMG[i].store(0, SeqCst);
        let _ = BB_VIEWS[i].compare_exchange(view, 0, SeqCst, Relaxed);
    }
}
fn view_image(view: u64) -> Option<u64> {
    let i = slot_has(&BB_VIEWS, view)?;
    Some(BB_VIEW_IMG[i].load(SeqCst)).filter(|i| *i != 0)
}

/// VkRenderPassCreateInfo: attachmentCount @0x14, pAttachments @0x18, VkAttachmentDescription
/// 0x24 bytes (loadOp @0xc, initialLayout @0x1c); ...2: VkAttachmentDescription2 0x38 bytes
/// (loadOp @0x1c, initialLayout @0x2c).
fn note_rp(rp: u64, ci: usize, v2: bool) {
    let mut b = [0u8; 0x20];
    if rp == 0 || !safe_read(ci, &mut b) {
        return;
    }
    let (n, pa) = (u32_at(&b, 0x14).min(16) as usize, u64_at(&b, 0x18) as usize);
    let (size, lo, il) = if v2 { (0x38, 0x1c, 0x2c) } else { (0x24, 0xc, 0x1c) };
    let mut atts = Vec::with_capacity(n);
    for k in 0..n {
        let mut e = [0u8; 0x38];
        if !safe_read(pa + k * size, &mut e[..size]) {
            return;
        }
        atts.push((u32_at(&e, lo), u32_at(&e, il)));
    }
    sdr_track(|t| {
        if t.rps.len() < 20_000 {
            t.rps.insert(rp, atts);
        } else {
            cap_hit("render passes");
        }
    });
}

unsafe extern "system" fn w_create_rp(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateRenderPass, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_RP))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| note_rp(safe_read_u64(out as usize).unwrap_or(0), ci as usize, false));
    }
    r
}
unsafe extern "system" fn w_create_rp2(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateRenderPass2, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_RP2))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| note_rp(safe_read_u64(out as usize).unwrap_or(0), ci as usize, true));
    }
    r
}
unsafe extern "system" fn w_create_rp2k(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateRenderPass2KHR, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_RP2K))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| note_rp(safe_read_u64(out as usize).unwrap_or(0), ci as usize, true));
    }
    r
}
unsafe extern "system" fn w_destroy_rp(dev: usize, rp: u64, alloc: *const c_void) {
    let _ = catch_unwind(|| sdr_track(|t| t.rps.remove(&rp)));
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroyRenderPass, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_RP_DESTROY))(dev, rp, alloc) }
}

/// VkFramebufferCreateInfo: flags @0x10 (1 = imageless), attachmentCount @0x20, pAttachments @0x28.
unsafe extern "system" fn w_create_fb(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateFramebuffer, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_FB))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| {
            let fb = safe_read_u64(out as usize).unwrap_or(0);
            let mut b = [0u8; 0x30];
            if fb == 0 || !safe_read(ci as usize, &mut b) {
                return;
            }
            if u32_at(&b, 0x10) & 1 != 0 {
                slot_put(&IMAGELESS_FBS, fb); // the views come with vkCmdBeginRenderPass
                return;
            }
            let (n, pa) = (u32_at(&b, 0x20).min(16) as usize, u64_at(&b, 0x28) as usize);
            let views: Vec<u64> = (0..n).filter_map(|k| safe_read_u64(pa + k * 8)).collect();
            if views.len() != n {
                return;
            }
            let ours = views.iter().any(|v| slot_has(&BB_VIEWS, *v).is_some());
            if ours {
                slot_put(&BB_FBS, fb);
            }
            // of an image that may turn out to stand in for the back buffer (note_stand_in)
            if ours || track(|t| views.iter().any(|v| t.views.get(v).is_some_and(|i| i.format == SWAP.format()))) == Some(true) {
                sdr_track(|t| if ours || t.fbs.len() < 4096 { t.fbs.insert(fb, views) } else { None });
            }
        });
    }
    r
}
unsafe extern "system" fn w_destroy_fb(dev: usize, fb: u64, alloc: *const c_void) {
    let _ = catch_unwind(|| {
        slot_clear(&BB_FBS, fb);
        sdr_track(|t| t.fbs.remove(&fb));
        slot_clear(&IMAGELESS_FBS, fb);
    });
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroyFramebuffer, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_FB_DESTROY))(dev, fb, alloc) }
}

/// SDR, for the log: what the game's render passes did while no HUD-less image came.
static SEEN_PASSES: AtomicU32 = AtomicU32::new(0);
/// ... those on a back-buffer image, by load operation: load, clear, don't care, anything else
static SEEN_LOADS: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
/// At the end of each frame: says once in a while why the HUD-less image is missing.
fn sdr_watch() {
    static MISSED: AtomicU32 = AtomicU32::new(0);
    static LINES: AtomicU32 = AtomicU32::new(0);
    if !SDR.load(Relaxed) || disabled() || effective_backend() == Backend::Off {
        return;
    }
    if SDR_DONE.load(Relaxed) == FRAME_NO.load(Relaxed) {
        MISSED.store(0, Relaxed);
        return;
    }
    let missed = MISSED.fetch_add(1, Relaxed) + 1;
    if missed == 1 {
        SEEN_PASSES.store(0, Relaxed);
        SEEN_LOADS.iter().for_each(|c| c.store(0, Relaxed));
    }
    if (missed == 300 || missed == 3000) && LINES.fetch_add(1, Relaxed) < 10 {
        let used = |a: &[AtomicU64; NSLOT]| a.iter().filter(|s| s.load(Relaxed) != 0).count();
        let l: Vec<u32> = SEEN_LOADS.iter().map(|c| c.load(Relaxed)).collect();
        let ((w, h), known) = (SWAP.size(), BB.lock().map(|g| g.iter().map(|b| format!("{}x{} format {}", b.w, b.h, b.fmt)).collect::<Vec<_>>()).unwrap_or_default());
        log(&format!(
            "FG-HUD: SDR: no hud-less image for {missed} frames. Render passes begun: {}, on a back buffer: {} load, {} clear, {} don't care, {} other. Known: {} views, {} framebuffers, {} without images; swap-chain {w}x{h}, back buffers [{}], the game stretches {:?}",
            SEEN_PASSES.load(Relaxed), l[0], l[1], l[2], l[3], used(&BB_VIEWS), used(&BB_FBS), used(&IMAGELESS_FBS), known.join(", "), stand_in_size()
        ));
    }
}

/// HDR, for the log: how often a known composite set was bound, and the size of the last dispatch with
/// one that was not the composite's (x, y, z)
static SEEN_BINDS: AtomicU32 = AtomicU32::new(0);
static SEEN_SIZE: AtomicU64 = AtomicU64::new(0);
/// The same as `sdr_watch` for HDR.
fn hdr_watch() {
    static MISSED: AtomicU32 = AtomicU32::new(0);
    static LINES: AtomicU32 = AtomicU32::new(0);
    if SWAP.format() != 64 || !separating() {
        return;
    }
    if current().is_some() {
        MISSED.store(0, Relaxed);
        return;
    }
    let missed = MISSED.fetch_add(1, Relaxed) + 1;
    if missed == 1 {
        SEEN_BINDS.store(0, Relaxed);
        SEEN_SIZE.store(0, Relaxed);
    }
    if (missed == 300 || missed == 3000) && LINES.fetch_add(1, Relaxed) < 10 {
        let ((w, h), size) = (SWAP.size(), SEEN_SIZE.load(Relaxed));
        let (sets, found, views) = track(|t| (t.sets.len(), t.generation, t.views.len())).unwrap_or_default();
        log(&format!(
            "FG-HUD: HDR: no hud-less image for {missed} frames. Composite sets known: {sets} ({found} found so far, {views} views), bound {} times, last dispatch of another size {}x{}x{}; swap-chain {w}x{h}, the game stretches {:?}",
            SEEN_BINDS.load(Relaxed), size >> 32, size >> 16 & 0xffff, size & 0xffff, stand_in_size()
        ));
    }
}

/// Only while it can matter: SDR swap-chain, somebody wants the picture without UI, and it was not
/// there yet this frame.
fn sdr_armed() -> bool {
    let armed = SDR.load(Relaxed) && SDR_DONE.load(Relaxed) != FRAME_NO.load(Relaxed) && (separating() || super::nr::on());
    if armed {
        SEEN_PASSES.fetch_add(1, Relaxed);
    }
    armed
}

/// VkRenderPassBeginInfo: pNext @8, renderPass @0x10, framebuffer @0x18; pNext may carry
/// VkRenderPassAttachmentBeginInfo (sType 1000108003: count @0x10, pAttachments @0x18).
/// The back-buffer image this render pass begin uses, with (loadOp, layout at begin).
fn begin_rp(info: usize) -> Option<(u64, u32, u32)> {
    let b = api_read::<0x20>(info)?;
    if u32_at(&b, 0) != 43 {
        return None;
    }
    let (rp, fb) = (u64_at(&b, 0x10), u64_at(&b, 0x18));
    // views: from the framebuffer, or (imageless) from the begin info; any other framebuffer has
    // no back-buffer view: nothing more is read
    let views: Vec<u64> = if slot_has(&BB_FBS, fb).is_some() {
        sdr_track(|t| t.fbs.get(&fb).cloned()).flatten()?
    } else if slot_has(&IMAGELESS_FBS, fb).is_none() {
        return None;
    } else {
        let mut next = u64_at(&b, 8) as usize;
        let mut found = Vec::new();
        for _ in 0..8 {
            let mut h = [0u8; 0x20];
            if next == 0 || !safe_read(next, &mut h) {
                break;
            }
            if u32_at(&h, 0) == 1000108003 {
                let (n, pa) = (u32_at(&h, 0x10).min(16) as usize, u64_at(&h, 0x18) as usize);
                found = (0..n).filter_map(|k| safe_read_u64(pa + k * 8)).collect();
                break;
            }
            next = u64_at(&h, 8) as usize;
        }
        if !found.iter().any(|v| slot_has(&BB_VIEWS, *v).is_some()) {
            return None;
        }
        found
    };
    let Some(atts) = sdr_track(|t| t.rps.get(&rp).cloned()).flatten() else {
        sdr_skip(&format!("render pass {rp:#x} not tracked"));
        return None;
    };
    views.iter().enumerate().find_map(|(k, v)| {
        let img = view_image(*v)?;
        let &(load, layout) = atts.get(k)?;
        Some((img, load, layout))
    })
}

/// VkRenderingInfo (sType 1000044000): flags @0x10 (RESUMING = 4), colorAttachmentCount @0x2c,
/// pColorAttachments @0x30; VkRenderingAttachmentInfo 0x48 bytes: imageView @0x10,
/// imageLayout @0x18, loadOp @0x2c.
/// The back-buffer image this dynamic-rendering begin uses, with (loadOp, imageLayout).
fn begin_r(info: usize) -> Option<(u64, u32, u32)> {
    let b = api_read::<0x38>(info)?;
    if u32_at(&b, 0) != 1000044000 || u32_at(&b, 0x10) & 4 != 0 {
        return None;
    }
    let (n, pa) = (u32_at(&b, 0x2c).min(8) as usize, u64_at(&b, 0x30) as usize);
    (0..n).find_map(|k| {
        // pColorAttachments[k] of the same call (see api_read)
        let a = api_read::<0x30>(pa + k * 0x48)?;
        Some((view_image(u64_at(&a, 0x10))?, u32_at(&a, 0x2c), u32_at(&a, 0x18)))
    })
}

fn sdr_skip(why: &str) {
    let n = SDR_SKIPS.fetch_add(1, Relaxed) + 1;
    if n <= 3 || n % 1000 == 0 {
        log(&format!("FG-HUD: SDR: {why} -> no hud-less image this frame (#{n})"));
    }
}

/// A pass on back-buffer image `img`: if it LOADS the image, what is in it now is the frame
/// without UI -> copy it (once per frame). `layout` = the image's layout right now (the render
/// pass's initialLayout / the dynamic-rendering imageLayout).
fn capture(cmd: usize, img: u64, load: u32, layout: u32) {
    SEEN_LOADS[load.min(3) as usize].fetch_add(1, Relaxed);
    if load != VK_LOAD {
        return; // the game clears / overwrites the back buffer here: not the UI yet
    }
    let Some(bb) = bb_image(img) else { return };
    // the image that stands in for the back buffer has a size of its own
    let small = !is_backbuffer(img);
    let (w, h) = if small { (bb.w, bb.h) } else { SWAP.size() };
    if layout == LAYOUT_UNDEFINED || layout == LAYOUT_PREINIT || bb.w != w || bb.h != h || w == 0 {
        sdr_skip(&format!("back buffer {img:#x} {}x{} layout {layout} (swap-chain {w}x{h})", bb.w, bb.h));
        return;
    }
    let frame = FRAME_NO.load(Relaxed);
    let prev = SDR_DONE.load(Relaxed);
    if prev == frame || SDR_DONE.compare_exchange(prev, frame, SeqCst, Relaxed).is_err() {
        return; // another pass of this frame already took it
    }
    if super::nr::on() && (if small { image_info(img).is_some_and(|i| i.usage & 2 != 0) } else { SWAP.has_dst.load(Relaxed) }) {
        let _ = catch_unwind(|| super::nr::sdr(cmd, img, layout, w, h, bb.fmt));
    }
    if !separating() {
        return;
    }
    if FRAME_NO.load(Relaxed) < RES_RETRY_AT.load(Relaxed) {
        return;
    }
    let Some(d) = dev() else {
        disable("device functions unavailable");
        return;
    };
    if !ensure_res(d, w, h, bb.fmt) {
        let n = RES_FAILS.fetch_add(1, Relaxed) + 1;
        if n >= 3 {
            disable("could not create the SDR hud-less image (3 tries)");
        } else {
            RES_RETRY_AT.store(FRAME_NO.load(Relaxed) + 600, Relaxed);
            log(&format!("FG-HUD: SDR hud-less image could not be created (try {n}/3): retried in ~600 frames"));
        }
        return;
    }
    RES_FAILS.store(0, Relaxed);
    let Ok(g) = RES.lock() else { return };
    let Some(r) = g.as_ref() else { return };
    let hud = r.hudless;
    drop(g);
    const ALL: u32 = 0x10000;
    const TRANSFER: u32 = 0x1000;
    const MEM_R: u32 = 0x8000;
    const MEM_W: u32 = 0x10000;
    const T_READ: u32 = 0x800;
    const T_WRITE: u32 = 0x1000;
    const SHADER_READ: u32 = 0x20;
    // back buffer: everything written so far (post-processing) -> copy source, and back again
    image_barrier(d, cmd, img, layout, 6, MEM_W, T_READ, ALL, TRANSFER);
    // ours: previous contents irrelevant; wait for last frame's readers (Streamline / FidelityFX)
    image_barrier(d, cmd, hud.image, LAYOUT_UNDEFINED, 7, 0, T_WRITE, ALL, TRANSFER);
    // VkImageCopy (0x44): srcSubresource @0 (aspect, mip, layer, count), srcOffset @0x10,
    // dstSubresource @0x1c, dstOffset @0x2c, extent @0x38
    let mut region = [0u32; 17];
    region[0] = 1;
    region[3] = 1;
    region[7] = 1;
    region[10] = 1;
    region[14] = w;
    region[15] = h;
    region[16] = 1;
    type FC = unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const u32);
    // SAFETY: Streamline's vkCmdCopyImage for this device; command buffer in recording state outside
    // a render pass (we are in front of the game's vkCmdBeginRenderPass/Rendering on it); same
    // format and size (our image was made from the swap-chain's); region outlives the call.
    in_sl(|| unsafe { std::mem::transmute::<usize, FC>(d.copy_image)(cmd, img, 6, hud.image, 7, 1, region.as_ptr()) });
    image_barrier(d, cmd, img, 6, layout, T_READ, MEM_R | MEM_W, TRANSFER, ALL);
    image_barrier(d, cmd, hud.image, 7, 5, T_WRITE, SHADER_READ | T_READ, TRANSFER, ALL);
    let hi = HudImg { image: hud.image, view: hud.view, fmt: bb.fmt, layout: 5, usage: 0x01 | 0x02 | 0x04 };
    static FIRST: AtomicBool = AtomicBool::new(false);
    if !FIRST.swap(true, Relaxed) {
        log(&format!("FG-HUD: SDR: hud-less image copied before the first UI pass ({w}x{h} format {}, back buffer layout {layout})", bb.fmt));
    }
    if small {
        note_small(hi, None);
        return;
    }
    publish(hi);
    super::tag_hud(cmd, hi, 0, 0, w, h);
}

// ------------------------------------------------------------------ the game's own scaling
// Where the driver has no present scaling, the game draws a lower resolution into one smaller image
// (0x1410053b0, "scaling intermediate texture") as if it was the back buffer, and stretches it into the
// swap-chain image in a command buffer of its own at the end of the frame. That blit tells us which
// image it is; from the next frame on it counts as a back buffer above.

/// The image that stands in for the back buffer: the source of the last such blit.
static STAND_IN: Mutex<Option<BbImage>> = Mutex::new(None);
fn stand_in(image: u64) -> Option<BbImage> {
    STAND_IN.lock().ok()?.filter(|s| s.image == image)
}
/// for the log
fn stand_in_size() -> Option<(u32, u32)> {
    STAND_IN.lock().ok()?.map(|s| (s.w, s.h))
}
/// The hud-less image in the size of the stand-in, the frame (FRAME_NO) it belongs to and, in HDR,
/// the game's UI image (image, view).
type Small = (u64, HudImg, Option<(u64, u64)>);
static SMALL: Mutex<Option<Small>> = Mutex::new(None);
fn note_small(h: HudImg, ui: Option<(u64, u64)>) {
    if let Ok(mut g) = SMALL.lock() {
        *g = Some((FRAME_NO.load(Relaxed), h, ui));
    }
}
/// Our hud-less image in the swap-chain's size: width, height, format, image.
static STRETCHED: Mutex<Option<(u32, u32, u32, Img)>> = Mutex::new(None);

/// `image` is stretched into the swap-chain: from now on it is treated like a back buffer.
fn note_stand_in(image: u64) {
    if image == 0 || is_backbuffer(image) || stand_in(image).is_some() {
        return;
    }
    let Some(i) = image_info(image).filter(|i| i.usage & 1 != 0 && i.w > 0 && i.h > 0) else { return };
    let old = STAND_IN.lock().ok().and_then(|g| *g);
    if let Some(old) = old {
        forget_backbuffer(old.image);
    }
    if let Ok(mut g) = STAND_IN.lock() {
        *g = Some(BbImage { image, w: i.w, h: i.h, fmt: i.format });
    }
    // its views and framebuffers were made before anybody knew
    let views: Vec<u64> = track(|t| t.views.iter().filter(|(_, v)| v.image == image).map(|(v, _)| *v).collect()).unwrap_or_default();
    views.iter().for_each(|v| sdr_note_view(*v, image));
    let fbs: Vec<u64> = sdr_track(|t| t.fbs.iter().filter(|(_, b)| b.iter().any(|v| views.contains(v))).map(|(fb, _)| *fb).collect()).unwrap_or_default();
    for fb in fbs {
        slot_put(&BB_FBS, fb);
    }
    let (w, h) = SWAP.size();
    log(&format!("FG-HUD: the game stretches its picture itself: {}x{} format {} -> swap-chain {w}x{h} ({} views)", i.w, i.h, i.format, views.len()));
}

/// VkImageBlit (0x50): srcSubresource @0, srcOffsets @0x10, dstSubresource @0x28, dstOffsets @0x38
type Region = [u8; 0x50];
/// Does one of the regions fill a target of this size?
fn fills(regions: &[Region], w: u32, h: u32) -> bool {
    regions.iter().any(|r| {
        let o = |k: usize| u32_at(r, 0x38 + 4 * k);
        (o(0), o(1), o(3), o(4)) == (0, 0, w, h)
    })
}

/// The game has just stretched its picture into a swap-chain image: the same with our hud-less one.
fn stretch(cmd: usize, regions: &[Region], filter: u32) {
    let small = SMALL.lock().ok().and_then(|mut g| g.take()).filter(|(frame, ..)| *frame == FRAME_NO.load(Relaxed));
    let (Some((_, small, ui)), Some(d)) = (small, dev()) else { return };
    let ((w, h), fmt) = (SWAP.size(), SWAP.format());
    if FRAME_NO.load(Relaxed) < RES_RETRY_AT.load(Relaxed) {
        return;
    }
    let Ok(mut g) = STRETCHED.lock() else { return };
    if !g.is_some_and(|(sw, sh, sf, _)| (sw, sh, sf) == (w, h, fmt)) {
        // TRANSFER_DST | SAMPLED | TRANSFER_SRC
        let Some(image) = make_image(d, w, h, fmt, 0x02 | 0x04 | 0x01) else {
            RES_RETRY_AT.store(FRAME_NO.load(Relaxed) + 600, Relaxed);
            log("FG-HUD: the stretched hud-less image could not be created: retried in ~600 frames");
            return;
        };
        if let Some((.., old)) = g.replace((w, h, fmt, image)) {
            retire(&[old]);
        }
        log(&format!("FG-HUD: hud-less image stretched to {w}x{h} format {fmt} like the game's picture"));
    }
    let Some((.., big)) = *g else { return };
    drop(g);
    const ALL: u32 = 0x10000;
    const TRANSFER: u32 = 0x1000;
    const T_READ: u32 = 0x800;
    const T_WRITE: u32 = 0x1000;
    const MEM: u32 = 0x8000 | 0x10000;
    const SHADER_READ: u32 = 0x20;
    image_barrier(d, cmd, small.image, small.layout, 6, MEM, T_READ, ALL, TRANSFER);
    // previous contents irrelevant; wait for last frame's readers (Streamline / FidelityFX)
    image_barrier(d, cmd, big.image, LAYOUT_UNDEFINED, 7, 0, T_WRITE, ALL, TRANSFER);
    if !fills(regions, w, h) {
        // black bars, as on the screen
        let black = [0f32, 0.0, 0.0, 1.0];
        let range: [u32; 5] = [1, 0, 1, 0, 1];
        type FC = unsafe extern "system" fn(usize, u64, u32, *const f32, u32, *const u32);
        // SAFETY: documented signature; colour/range outlive the call.
        in_sl(|| unsafe { std::mem::transmute::<usize, FC>(d.clear)(cmd, big.image, 7, black.as_ptr(), 1, range.as_ptr()) });
        image_barrier(d, cmd, big.image, 7, 7, T_WRITE, T_WRITE, TRANSFER, TRANSFER);
    }
    // SAFETY: Streamline's vkCmdBlitImage for this device, on the command buffer the game has just
    // recorded the same blit on; our images have the sizes and formats of the game's two (which were
    // good for this blit); the regions outlive the call.
    in_sl(|| unsafe { std::mem::transmute::<usize, FBlit>(d.blit)(cmd, small.image, 6, big.image, 7, regions.len() as u32, regions.as_ptr() as *const c_void, filter) });
    image_barrier(d, cmd, small.image, 6, small.layout, T_READ, MEM, TRANSFER, ALL);
    image_barrier(d, cmd, big.image, 7, 5, T_WRITE, SHADER_READ | T_READ, TRANSFER, ALL);
    let hi = HudImg { image: big.image, view: big.view, fmt, layout: 5, usage: 0x01 | 0x02 | 0x04 };
    publish(hi);
    // DLSS FG alone takes the UI image; without one it has to guess what is see-through, as in SDR
    let ui = ui.filter(|_| !super::fsr::active() && !super::xefg::owns_output()).and_then(|ui| stretch_ui(d, cmd, ui, regions, w, h));
    super::tag_hud(cmd, hi, ui.map_or(0, |u| u.image), ui.map_or(0, |u| u.view), w, h);
}

/// The game's UI image in the swap-chain's size. It cannot be the source of a blit (no TRANSFER_SRC).
struct BigUi {
    pipe: super::gpu::Pipe,
    sampler: u64,
    size: (u32, u32),
    img: Option<Img>,
}
static BIG_UI: Mutex<Option<BigUi>> = Mutex::new(None);
static UI_STRETCH_DEAD: AtomicBool = AtomicBool::new(false);
static UI_STRETCH_SPV: &[u8] = include_bytes!("../../shaders/ui_stretch.spv");
fn stretch_ui(d: &Dev, cmd: usize, (image, view): (u64, u64), regions: &[Region], w: u32, h: u32) -> Option<Img> {
    use super::gpu::{self, vk, Desc};
    let info = image_info(image)?;
    let o = |k: usize| regions.first().map_or(0, |r| u32_at(r, k));
    // one region, from the whole picture
    if UI_STRETCH_DEAD.load(Relaxed) || regions.len() != 1 || (o(0x10), o(0x14), o(0x1c), o(0x20)) != (0, 0, info.w, info.h) {
        return None;
    }
    let to = [o(0x38), o(0x3c), o(0x44), o(0x48)];
    if to[2] <= to[0] || to[3] <= to[1] || to[2] > w || to[3] > h {
        return None;
    }
    let v = gpu::Vk::get()?;
    let die = |why: &str| {
        if !UI_STRETCH_DEAD.swap(true, SeqCst) {
            log(&format!("FG-HUD: the UI image is not stretched ({why}): DLSS FG goes without it (this session)"));
        }
    };
    let mut g = BIG_UI.lock().ok()?;
    if g.is_none() {
        let made = gpu::compute_pipeline(v, "UI stretch", UI_STRETCH_SPV, &[gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE], 16, RING as u32).zip(gpu::make_sampler(v, true));
        let Some((pipe, sampler)) = made else {
            die("no pipeline");
            return None;
        };
        *g = Some(BigUi { pipe, sampler, size: (0, 0), img: None });
    }
    let b = g.as_mut()?;
    if b.img.is_none() || b.size != (w, h) {
        // TRANSFER_SRC | SAMPLED | STORAGE | COLOR_ATTACHMENT, as `tag_hud` tells Streamline
        let Some(new) = make_image(d, w, h, 37, 0x01 | 0x04 | 0x08 | 0x10) else {
            die("no video memory");
            return None;
        };
        retire(b.img.replace(new).as_slice());
        b.size = (w, h);
        log(&format!("FG-HUD: the game's UI image is stretched too: {}x{} -> {w}x{h}", info.w, info.h));
    }
    let big = b.img?;
    let set = b.pipe.sets[b.pipe.next % b.pipe.sets.len()];
    b.pipe.next += 1;
    gpu::write_set(v, set, &[Desc::Image(0, gpu::DT_COMBINED, b.sampler, view, 5), Desc::Image(1, gpu::DT_STORAGE_IMAGE, 0, big.view, 1)]);
    let all = Some((gpu::A_MEM_WRITE, gpu::A_SHADER_READ));
    gpu::barrier(v, cmd, big.image, LAYOUT_UNDEFINED, 1, 0, gpu::A_SHADER_WRITE, gpu::ST_ALL, gpu::ST_COMPUTE, all);
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, b.pipe.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, usize), cmd, 1, b.pipe.layout, 0, 1, &set, 0, 0);
    vk!(v.push, fn(usize, u64, u32, u32, u32, *const u32), cmd, b.pipe.layout, 0x20, 0, 16, to.as_ptr());
    vk!(v.dispatch, fn(usize, u32, u32, u32), cmd, w.div_ceil(8), h.div_ceil(8), 1);
    gpu::barrier(v, cmd, big.image, 1, 5, gpu::A_SHADER_WRITE, gpu::A_SHADER_READ | gpu::A_MEM_READ, gpu::ST_COMPUTE, gpu::ST_ALL, None);
    Some(big)
}
#[cfg(feature = "testhooks")]
pub(super) fn test_ui() -> u64 {
    BIG_UI.lock().ok().and_then(|g| g.as_ref()?.img).map_or(0, |i| i.image)
}

type FBlit = unsafe extern "system" fn(usize, u64, u32, u64, u32, u32, *const c_void, u32);
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn w_blit(cmd: usize, src: u64, src_layout: u32, dst: u64, dst_layout: u32, n: u32, regions: *const c_void, filter: u32) {
    // SAFETY: Streamline's vkCmdBlitImage, original arguments.
    unsafe { std::mem::transmute::<usize, FBlit>(horig(H_BLIT))(cmd, src, src_layout, dst, dst_layout, n, regions, filter) };
    if !tracking() {
        return;
    }
    let r = catch_unwind(|| {
        let (w, h) = SWAP.size();
        if !swap_image(dst).is_some_and(|b| (b.w, b.h) == (w, h)) {
            return;
        }
        note_stand_in(src);
        if separating() && stand_in(src).is_some() && (1..=4).contains(&n) {
            let r: Option<Vec<Region>> = (0..n as usize).map(|k| api_read(regions as usize + k * 0x50)).collect();
            r.inspect(|r| stretch(cmd, r, filter));
        }
    });
    if r.is_err() {
        disable("panic while stretching (caught)");
    }
}

/// fg_test_own_scaling=1: the driver seems to have no present scaling, so the game stretches the picture
/// itself on every graphics card (as on Intel Arc).
unsafe extern "system" fn w_surface_caps(pd: usize, info: *const c_void, out: *mut c_void) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *mut c_void) -> i32;
    // SAFETY: the original function and arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(horig(H_SURFACE_CAPS))(pd, info, out) };
    // VkSurfaceCapabilities2KHR { sType, pNext @8, .. }
    let mut next = api_read::<0x10>(out as usize).map_or(0, |b| u64_at(b, 8) as usize);
    for _ in 0..16 {
        let Some(b) = api_read::<0x10>(next) else { break };
        // VkSurfacePresentScalingCapabilitiesEXT: supportedPresentScaling @0x10
        if u32_at(b, 0) == 1000274001 {
            // SAFETY: the game's own output structure, which the call above has just filled.
            unsafe { ((next + 0x10) as *mut u32).write(0) };
            static ONCE: AtomicBool = AtomicBool::new(false);
            if !ONCE.swap(true, Relaxed) {
                log("TEST: the game is told that the driver has no present scaling (fg_test_own_scaling=1)");
            }
        }
        next = u64_at(b, 8) as usize;
    }
    r
}

unsafe extern "system" fn w_begin_rp(cmd: usize, info: *const c_void, contents: u32) {
    if sdr_armed() {
        let _ = catch_unwind(|| begin_rp(info as usize).map(|(i, l, y)| capture(cmd, i, l, y)));
    }
    type F = unsafe extern "system" fn(usize, *const c_void, u32);
    // SAFETY: Streamline's vkCmdBeginRenderPass, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BEGIN_RP))(cmd, info, contents) }
}
unsafe extern "system" fn w_begin_rp2(cmd: usize, info: *const c_void, sub: *const c_void) {
    if sdr_armed() {
        let _ = catch_unwind(|| begin_rp(info as usize).map(|(i, l, y)| capture(cmd, i, l, y)));
    }
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void);
    // SAFETY: Streamline's vkCmdBeginRenderPass2, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BEGIN_RP2))(cmd, info, sub) }
}
unsafe extern "system" fn w_begin_rp2k(cmd: usize, info: *const c_void, sub: *const c_void) {
    if sdr_armed() {
        let _ = catch_unwind(|| begin_rp(info as usize).map(|(i, l, y)| capture(cmd, i, l, y)));
    }
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void);
    // SAFETY: Streamline's vkCmdBeginRenderPass2KHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BEGIN_RP2K))(cmd, info, sub) }
}
unsafe extern "system" fn w_begin_r(cmd: usize, info: *const c_void) {
    if sdr_armed() {
        let _ = catch_unwind(|| begin_r(info as usize).map(|(i, l, y)| capture(cmd, i, l, y)));
    }
    type F = unsafe extern "system" fn(usize, *const c_void);
    // SAFETY: Streamline's vkCmdBeginRendering, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BEGIN_R))(cmd, info) }
}
unsafe extern "system" fn w_begin_rk(cmd: usize, info: *const c_void) {
    if sdr_armed() {
        let _ = catch_unwind(|| begin_r(info as usize).map(|(i, l, y)| capture(cmd, i, l, y)));
    }
    type F = unsafe extern "system" fn(usize, *const c_void);
    // SAFETY: Streamline's vkCmdBeginRenderingKHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(horig(H_BEGIN_RK))(cmd, info) }
}

/// Set-layout shape rule (composite_shaped) on hand-made VkDescriptorSetLayoutBinding arrays.
pub(super) fn selftest() -> bool {
    // (binding, type, count, immutable samplers)
    let mk = |v: &[(u32, u32, u32, u64)]| -> Vec<u8> {
        let mut b = vec![0u8; v.len() * 0x18];
        for (i, &(bi, t, c, imm)) in v.iter().enumerate() {
            let e = &mut b[i * 0x18..(i + 1) * 0x18];
            e[0..4].copy_from_slice(&bi.to_le_bytes());
            e[4..8].copy_from_slice(&t.to_le_bytes());
            e[8..12].copy_from_slice(&c.to_le_bytes());
            e[0x10..0x18].copy_from_slice(&imm.to_le_bytes());
        }
        b
    };
    let check = |v: &[(u32, u32, u32, u64)], flags: u32| {
        let b = mk(v);
        composite_shaped(flags, v.len() as u32, b.as_ptr() as usize)
    };
    let game = [(0, 8, 1, 0), (1, 2, 1, 0), (2, 2, 1, 0), (3, 3, 1, 0)];
    let shuffled = [(3, 3, 1, 0), (1, 1, 1, 0), (0, 6, 1, 0), (2, 1, 1, 0)];
    let ok = check(&game, 0)
        && check(&shuffled, 0)
        && check(&[(0, 8, 1, 0), (1, 2, 1, 0), (2, 2, 1, 0), (3, 3, 1, 0), (4, 0, 1, 0x1000)], 0)
        && !check(&[(0, 8, 1, 0), (1, 2, 1, 0), (2, 2, 1, 0), (3, 3, 1, 0), (4, 2, 1, 0)], 0)
        && !check(&[(0, 8, 1, 0), (1, 2, 1, 0), (2, 2, 2, 0), (3, 3, 1, 0)], 0)
        && !check(&[(0, 8, 1, 0), (1, 2, 1, 0), (1, 2, 1, 0), (3, 3, 1, 0)], 0)
        && !check(&[(0, 8, 1, 0), (1, 2, 1, 0), (2, 2, 1, 0)], 0)
        && !check(&game, 1);
    log(&format!("SELFTEST hud: set-layout shape={ok}"));
    let sdr = selftest_sdr();
    log(&format!("SELFTEST hud: SDR pass parsing={sdr}"));
    ok && sdr
}

/// SDR: render-pass / framebuffer / dynamic-rendering structs as the driver gets them -> the
/// back-buffer image, its loadOp and layout (fake handles; nothing is recorded).
fn selftest_sdr() -> bool {
    let (view, img, rp, rp2, fb) = (0x5d0_0001u64, 0x5d0_0002u64, 0x5d0_0003u64, 0x5d0_0004u64, 0x5d0_0005u64);
    let Some(i) = slot_put(&BB_VIEWS, view) else { return false };
    BB_VIEW_IMG[i].store(img, SeqCst);
    // render pass 1: attachment 0 depth-ish (CLEAR, UNDEFINED), attachment 1 = back buffer (LOAD, COLOR_ATTACHMENT)
    let mut a1 = [0u8; 0x24 * 2];
    a1[0xc..0x10].copy_from_slice(&1u32.to_le_bytes());
    a1[0x24 + 0xc..0x24 + 0x10].copy_from_slice(&0u32.to_le_bytes());
    a1[0x24 + 0x1c..0x24 + 0x20].copy_from_slice(&2u32.to_le_bytes());
    let mut ci = [0u8; 0x20];
    ci[0..4].copy_from_slice(&38u32.to_le_bytes());
    ci[0x14..0x18].copy_from_slice(&2u32.to_le_bytes());
    ci[0x18..0x20].copy_from_slice(&(a1.as_ptr() as u64).to_le_bytes());
    note_rp(rp, ci.as_ptr() as usize, false);
    // render pass 2 (VkAttachmentDescription2): back buffer at 0, DONT_CARE
    let mut a2 = [0u8; 0x38];
    a2[0x1c..0x20].copy_from_slice(&2u32.to_le_bytes());
    a2[0x2c..0x30].copy_from_slice(&2u32.to_le_bytes());
    ci[0x14..0x18].copy_from_slice(&1u32.to_le_bytes());
    ci[0x18..0x20].copy_from_slice(&(a2.as_ptr() as u64).to_le_bytes());
    note_rp(rp2, ci.as_ptr() as usize, true);
    let fbviews = [0x5d0_0099u64, view];
    slot_put(&BB_FBS, fb);
    sdr_track(|t| t.fbs.insert(fb, fbviews.to_vec()));
    let mut bi = [0u8; 0x40];
    bi[0..4].copy_from_slice(&43u32.to_le_bytes());
    bi[0x10..0x18].copy_from_slice(&rp.to_le_bytes());
    bi[0x18..0x20].copy_from_slice(&fb.to_le_bytes());
    let classic = begin_rp(bi.as_ptr() as usize) == Some((img, 0, 2));
    // a framebuffer without back-buffer views: nothing
    bi[0x18..0x20].copy_from_slice(&0x5d0_0077u64.to_le_bytes());
    let other = begin_rp(bi.as_ptr() as usize).is_none();
    // dynamic rendering: attachment 1 = back buffer (LOAD, COLOR_ATTACHMENT_OPTIMAL)
    let mut atts = [0u8; 0x48 * 2];
    atts[0x48 + 0x10..0x48 + 0x18].copy_from_slice(&view.to_le_bytes());
    atts[0x48 + 0x18..0x48 + 0x1c].copy_from_slice(&2u32.to_le_bytes());
    atts[0x48 + 0x2c..0x48 + 0x30].copy_from_slice(&0u32.to_le_bytes());
    let mut ri = [0u8; 0x48];
    ri[0..4].copy_from_slice(&1000044000u32.to_le_bytes());
    ri[0x2c..0x30].copy_from_slice(&2u32.to_le_bytes());
    ri[0x30..0x38].copy_from_slice(&(atts.as_ptr() as u64).to_le_bytes());
    let dynamic = begin_r(ri.as_ptr() as usize) == Some((img, 0, 2));
    ri[0x10..0x14].copy_from_slice(&4u32.to_le_bytes()); // RESUMING: not a new pass
    let resumed = begin_r(ri.as_ptr() as usize).is_none();
    let v2 = sdr_track(|t| t.rps.get(&rp2).cloned()).flatten() == Some(vec![(2, 2)]);
    // clean up
    sdr_forget_view(view);
    slot_clear(&BB_FBS, fb);
    sdr_track(|t| {
        t.fbs.remove(&fb);
        t.rps.remove(&rp);
        t.rps.remove(&rp2);
    });
    let gone = begin_r({
        ri[0x10..0x14].copy_from_slice(&0u32.to_le_bytes());
        ri.as_ptr() as usize
    })
    .is_none();
    classic && other && dynamic && resumed && v2 && gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_handle_is_no_back_buffer() {
        note_backbuffers(&[0x71, 0x72]);
        sdr_note_view(0x81, 0x71);
        sdr_note_view(0x82, 0x72);
        assert_eq!(view_image(0x81), Some(0x71));
        // 0x71 comes back as another image of the game
        forget_backbuffer(0x71);
        sdr_note_view(0x83, 0x71);
        assert!(bb_image(0x71).is_none() && view_image(0x81).is_none() && view_image(0x83).is_none());
        assert_eq!(view_image(0x82), Some(0x72));
        sdr_forget_view(0x82);
        forget_backbuffer(0x72);
    }

    #[test]
    fn black_bars() {
        let region = |o: [u32; 6]| {
            let mut r: Region = [0; 0x50];
            r[0x38..].chunks_exact_mut(4).zip(o).for_each(|(b, v)| b.copy_from_slice(&v.to_le_bytes()));
            r
        };
        assert!(fills(&[region([0, 0, 0, 1920, 1200, 1])], 1920, 1200));
        assert!(!fills(&[region([0, 60, 0, 1920, 1140, 1])], 1920, 1200));
        assert!(!fills(&[], 1920, 1200));
    }

    #[test]
    fn an_image_that_stands_in() {
        *STAND_IN.lock().unwrap() = Some(BbImage { image: 0x91, w: 960, h: 600, fmt: 37 });
        sdr_note_view(0x92, 0x91);
        assert_eq!(view_image(0x92), Some(0x91));
        // the picture ends in it, but nothing of ours is drawn into it as into a swap-chain image
        assert!(bb_image(0x91).is_some() && !is_backbuffer(0x91));
        forget_backbuffer(0x91);
        assert!(bb_image(0x91).is_none() && view_image(0x92).is_none());
    }
}
