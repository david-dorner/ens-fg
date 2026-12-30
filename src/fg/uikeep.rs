//! DLSS FG: menus and lists on generated frames.
//!
//! DLSS-G gets the frame, the frame without UI and the UI image, and still moves the UI itself
//! from one frame to the next by comparing pictures. In a list that scrolls quickly it guesses
//! wrong and the text falls apart (measured; no option or tag changes it). FSR FG and XeSS FG put
//! the UI of the real frame on the generated one instead. This does the same where it matters:
//!
//!  * Per game frame, before Streamline gets the present, ui_mark.comp looks for UI panels (at
//!    least 3x3 tiles of 16x16 pixels) in which the UI changed and keeps the finished frame's
//!    pixels of those tiles.
//!  * Streamline shows its images from a thread of its own, through the real vkQueuePresentKHR it
//!    looked up here (realsc.rs). On a generated one ui_put.comp writes the kept pixels first.
//!
//! Real frames are never touched, nor is UI that stands still or small things that move over the
//! scene (names, markers): DLSS-G does those well.
//!
//! Which game frame a generated image belongs to follows from Streamline's own semaphores: a value
//! signalled inside the game's present call belongs to that frame, so does everything signalled by
//! a thread after it waited for such a value. Streamline's present thread waits for the "generated"
//! value right before it presents that image, and for none before a real frame. That is so when
//! Streamline paces the images itself. When the graphics card does (flip metering: a window that
//! has the screen to itself), one thread generates and presents all images of a frame, the real
//! one last, and only the first has a wait. In both cases the first present of a frame says how
//! many images it has (VkSetPresentConfigNV); that is what counts. If Streamline drops a late one,
//! the real frame gets its own pixels once more, which changes nothing. No match = the
//! image is shown as Streamline made it.
use super::*;
use gpu::{vk, Desc, Img, Pipe, Ring, Vk};
use std::cell::Cell;
use std::panic::AssertUnwindSafe;

static MARK_SPV: &[u8] = include_bytes!("../../shaders/ui_mark.spv");
static PUT_SPV: &[u8] = include_bytes!("../../shaders/ui_put.spv");

/// game frames whose kept pixels can be in use at the same time
const SLOTS: usize = 3;
/// command buffers for presents (at most 5 generated images per game frame)
const PUTS: usize = 16;
/// a compute dispatch may have 65535 groups on every device
const MAX_TILES: u32 = 65535;
const PRESENT_SRC: u32 = 1_000_001_002;
const GENERAL: u32 = 1;
const ST_INDIRECT: u32 = 0x2;
const A_INDIRECT: u32 = 0x1;
/// VkSetPresentConfigNV: numFramesPerBatch @0x10, presentConfigFeedback @0x14
pub const ST_PRESENT_CONFIG: u32 = 1_000_613_000;

/// DLSS-G is generating (set once per frame by pre_present).
static ON: AtomicBool = AtomicBool::new(false);
static DISABLED: AtomicBool = AtomicBool::new(false);
fn disable(why: &str) {
    if !DISABLED.swap(true, SeqCst) {
        log(&format!("FG-UI: {why} -> generated frames keep the UI as DLSS makes it (this session)"));
    }
}
pub fn set_on(on: bool) {
    #[cfg(feature = "testhooks")]
    let on = on && std::env::var_os("ENS_NO_UIKEEP").is_none();
    let on = on && !DISABLED.load(Relaxed);
    let was = ON.swap(on, SeqCst);
    if !on {
        // paused or off for a while: give the video memory back
        static OFF: AtomicU32 = AtomicU32::new(0);
        if was {
            OFF.store(0, Relaxed);
        } else if OFF.fetch_add(1, Relaxed) == 600 {
            release();
        }
    }
}

// ------------------------------------------------------------------ which frame is it
thread_local! {
    /// the game frame whose present call this thread is in (0 = none)
    static IN_PRESENT: Cell<u64> = const { Cell::new(0) };
    /// newest game frame this thread waited for
    static CURRENT: Cell<u64> = const { Cell::new(0) };
    /// ... since its last present (0 = none)
    static FRESH: Cell<u64> = const { Cell::new(0) };
    /// flip metering: generated images of the batch this thread still has to present
    static BATCH: Cell<u32> = const { Cell::new(0) };
    /// the game frame whose real image this thread presented last
    static SHOWN: Cell<u64> = const { Cell::new(0) };
}
#[derive(Clone, Copy)]
struct Tag {
    sem: u64,
    value: u64,
    frame: u64,
}
struct Tags {
    t: [Tag; 64],
    next: usize,
}
static TAGS: Mutex<Tags> = Mutex::new(Tags { t: [Tag { sem: 0, value: 0, frame: 0 }; 64], next: 0 });
impl Tags {
    fn find(&self, sem: u64, value: u64) -> Option<u64> {
        self.t.iter().find(|t| t.sem == sem && t.value == value && t.frame != 0).map(|t| t.frame)
    }
    fn put(&mut self, sem: u64, value: u64, frame: u64) {
        let i = self.t.iter().position(|t| t.sem == sem && t.value == value).unwrap_or(self.next);
        if i == self.next {
            self.next = (self.next + 1) % self.t.len();
        }
        self.t[i] = Tag { sem, value, frame };
    }
}

/// What a thread learns from one submit: `waits` and `signals` are (semaphore, value).
fn follow(tags: &mut Tags, waits: &[(u64, u64)], signals: &[(u64, u64)]) {
    for (s, v) in waits {
        if let Some(f) = tags.find(*s, *v) {
            CURRENT.set(CURRENT.get().max(f));
            FRESH.set(FRESH.get().max(f));
        }
    }
    let frame = if IN_PRESENT.get() != 0 { IN_PRESENT.get() } else { CURRENT.get() };
    if frame != 0 {
        for (s, v) in signals {
            tags.put(*s, *v, frame);
        }
    }
}

/// The game frame a present of this thread shows a generated image of (0 = none: a real frame).
/// `batch` = the images a metered batch that starts here has, the real one included.
fn generated_of(batch: Option<u32>) -> u64 {
    let fresh = FRESH.replace(0);
    if let Some(n) = batch {
        BATCH.set(n.clamp(1, 16) - 1);
    }
    if BATCH.get() > 0 {
        BATCH.set(BATCH.get() - 1);
        return CURRENT.get();
    }
    fresh
}
/// A present without a generated image: true = the second one of its game frame, so one of them
/// was a generated image that was not recognised.
fn second_real() -> bool {
    let f = CURRENT.get();
    f != 0 && SHOWN.replace(f) == f
}

fn sem_list(p: u64, n: u32) -> Vec<(u64, u64)> {
    // VkSemaphoreSubmitInfo (0x30): semaphore @0x10, value @0x18
    let mut b = vec![0u8; 0x30 * n.min(16) as usize];
    if b.is_empty() || !safe_read(p as usize, &mut b) {
        return Vec::new();
    }
    let u = |b: &[u8], o: usize| u64_at(&b, o);
    b.chunks_exact(0x30).map(|c| (u(c, 0x10), u(c, 0x18))).collect()
}

/// realsc.rs: Streamline submits work (vkQueueSubmit2), about to reach the driver.
pub fn on_submit(n: u32, infos: *const c_void) {
    if !ON.load(Relaxed) {
        return;
    }
    let _ = catch_unwind(|| {
        for i in 0..n.min(16) as usize {
            // VkSubmitInfo2 (0x40): waits @0x14 / @0x18, signals @0x30 / @0x38
            let mut b = [0u8; 0x40];
            if !safe_read(infos as usize + i * 0x40, &mut b) {
                return;
            }
            let u32_at = |o: usize| u32_at(&b, o);
            let u64_at = |o: usize| u64_at(&b, o);
            let (w, s) = (sem_list(u64_at(0x18), u32_at(0x14)), sem_list(u64_at(0x38), u32_at(0x30)));
            if let Ok(mut t) = TAGS.lock() {
                follow(&mut t, &w, &s);
            }
        }
    });
}

// ------------------------------------------------------------------ what the hooks report
/// This frame's images: hud-less (view, layout) and, in HDR, the game's UI image view.
#[derive(Clone, Copy, Default)]
struct Hud {
    frame_no: u64,
    view: u64,
    layout: u32,
    ui_view: u64,
    w: u32,
    h: u32,
}
static HUD: Mutex<Hud> = Mutex::new(Hud { frame_no: 0, view: 0, layout: 0, ui_view: 0, w: 0, h: 0 });
pub fn note_hud(view: u64, layout: u32, ui_view: u64, w: u32, h: u32) {
    if let Ok(mut g) = HUD.lock() {
        *g = Hud { frame_no: hud::FRAME_NO.load(Relaxed), view, layout, ui_view, w, h };
    }
}
/// The images of the game's swap-chain, in index order.
static BACK: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static BACK_CHANGED: AtomicBool = AtomicBool::new(false);
pub fn note_backbuffers(images: &[u64]) {
    if let Ok(mut g) = BACK.lock() {
        *g = images.to_vec();
    }
    BACK_CHANGED.store(true, SeqCst);
}
/// A real swap-chain of the game's window, below Streamline.
struct RealSc {
    sc: u64,
    fmt: u32,
    w: u32,
    h: u32,
    usage: u32,
    /// (image, view or 0)
    images: Vec<(u64, u64)>,
}
static REAL: Mutex<Vec<RealSc>> = Mutex::new(Vec::new());
pub fn real_created(sc: u64, ci: &SwapchainInfo) {
    if let Ok(mut g) = REAL.lock() {
        g.retain(|r| r.sc != sc);
        if g.len() < 8 {
            g.push(RealSc { sc, fmt: ci.format, w: ci.w, h: ci.h, usage: ci.usage, images: Vec::new() });
        }
    }
}
pub fn real_images(sc: u64, images: &[u64]) {
    if let Ok(mut g) = REAL.lock() {
        if let Some(r) = g.iter_mut().find(|r| r.sc == sc) {
            for i in images {
                if !r.images.iter().any(|(x, _)| x == i) {
                    r.images.push((*i, 0));
                }
            }
        }
    }
}
/// The real swap-chain is about to be destroyed: our views of its images go first.
pub fn real_destroyed(sc: u64) {
    let gone = REAL.lock().ok().and_then(|mut g| g.iter().position(|r| r.sc == sc).map(|i| g.remove(i)));
    let Some(r) = gone.filter(|r| r.images.iter().any(|(_, v)| *v != 0)) else { return };
    let (Some(v), Ok(mut g)) = (Vk::get(), GPU.lock()) else { return };
    if g.as_mut().is_some_and(|g| g.put.as_mut().is_some_and(|p| !p.ring.drain(v))) {
        return disable("the graphics card did not finish in time");
    }
    for (_, view) in r.images.iter().filter(|(_, v)| *v != 0) {
        vk!(v.destroy_view, fn(usize, u64, usize), v.dev, *view, 0);
    }
}

// ------------------------------------------------------------------ GPU objects
struct Slot {
    keep: Img,
    /// tile list; starts with the arguments of the indirect dispatch
    list: u64,
    frame: u64,
    fresh: bool,
    /// command buffers of `Put` that read it
    used: Vec<usize>,
}
struct Put {
    family: u32,
    pipe: Pipe,
    ring: Ring,
}
struct Gpu {
    family: u32,
    mark: Pipe,
    ring: Ring,
    sampler: u64,
    tiles: u64,
    slots: Vec<Slot>,
    next: usize,
    last: [Img; 2],
    last_fresh: bool,
    have_last: bool,
    w: u32,
    h: u32,
    fmt: u32,
    hdr: bool,
    back: Vec<(u64, u64)>,
    put: Option<Put>,
}
static GPU: Mutex<Option<Gpu>> = Mutex::new(None);
static FRAMES: AtomicU64 = AtomicU64::new(0);
static MARKED: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);
static MISSED: AtomicU64 = AtomicU64::new(0);

fn make_gpu(v: &Vk, family: u32) -> Option<Gpu> {
    let (ci, si, sb) = (gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE, gpu::DT_STORAGE_BUFFER);
    let mark = gpu::compute_pipeline(v, "UI on generated frames (find)", MARK_SPV, &[ci, ci, ci, si, si, sb, sb, si], 28, SLOTS as u32 + 1)?;
    let ring = gpu::make_ring(v, family, SLOTS + 1)?;
    let sampler = gpu::make_sampler(v, false)?;
    // STORAGE; the lists also TRANSFER_DST | INDIRECT
    let tiles = gpu::make_buffer(v, MAX_TILES as u64 * 8, 0x20)?;
    let mut slots = Vec::new();
    for _ in 0..SLOTS {
        slots.push(Slot { keep: Img::default(), list: gpu::make_buffer(v, MAX_TILES as u64 * 4 + 16, 0x20 | 0x2 | 0x100)?, frame: 0, fresh: true, used: Vec::new() });
    }
    Some(Gpu { family, mark, ring, sampler, tiles, slots, next: 0, last: Default::default(), last_fresh: true, have_last: false, w: 0, h: 0, fmt: 0, hdr: false, back: Vec::new(), put: None })
}

impl Gpu {
    fn drain(&mut self, v: &Vk) -> bool {
        self.ring.drain(v) && self.put.as_mut().is_none_or(|p| p.ring.drain(v))
    }
    /// Only with the GPU done with them (`drain`).
    fn free_images(&mut self, v: &Vk) {
        for s in &mut self.slots {
            gpu::free_image(v, std::mem::take(&mut s.keep));
            s.frame = 0;
            s.fresh = true;
            s.used.clear();
        }
        for i in &mut self.last {
            gpu::free_image(v, std::mem::take(i));
        }
        self.free_back(v);
        (self.last_fresh, self.have_last, self.w, self.h) = (true, false, 0, 0);
    }
    fn free_back(&mut self, v: &Vk) {
        for (_, view) in self.back.drain(..) {
            vk!(v.destroy_view, fn(usize, u64, usize), v.dev, view, 0);
        }
    }
    fn size(&mut self, v: &Vk, w: u32, h: u32, fmt: u32, hdr: bool) -> Option<()> {
        if (self.w, self.h, self.fmt, self.hdr) == (w, h, fmt, hdr) {
            return Some(());
        }
        if !self.drain(v) {
            return None;
        }
        self.free_images(v);
        const STORAGE: u32 = 8;
        const SAMPLED: u32 = 4;
        for s in &mut self.slots {
            // 10 bit HDR as it is, 8 bit SDR in RGBA order (what the shader reads and writes)
            s.keep = gpu::make_image(v, w, h, if fmt == 64 { 64 } else { 37 }, STORAGE | SAMPLED)?;
        }
        self.last[0] = gpu::make_image(v, w, h, 98, STORAGE)?; // R32_UINT
        self.last[1] = if hdr { gpu::make_image(v, 1, 1, 98, STORAGE)? } else { gpu::make_image(v, w, h, 98, STORAGE)? };
        (self.w, self.h, self.fmt, self.hdr) = (w, h, fmt, hdr);
        log(&format!("FG-UI: scrolling lists and panels of generated frames come from the real frame ({w}x{h} format {fmt}, {})", if hdr { "HDR" } else { "SDR" }));
        Some(())
    }
}

/// Frees the images (not the small objects). Also called when DLSS FG gives way to another one.
pub fn release() {
    let _ = catch_unwind(|| {
        let (Some(v), Ok(mut g)) = (Vk::get(), GPU.lock()) else { return };
        if let Some(g) = g.as_mut().filter(|g| g.w != 0) {
            if g.drain(v) {
                g.free_images(v);
                log(&format!("FG-UI: released ({} game frames looked at, {} generated images done, {} skipped, {} not recognised)", MARKED.load(Relaxed), DONE.load(Relaxed), SKIPPED.load(Relaxed), MISSED.load(Relaxed)));
            }
        }
    });
}

/// End, submit: waits for `sems` and signals the same ones again, so the present that follows
/// needs no change.
fn submit(v: &Vk, ring: &mut Ring, i: usize, queue: usize, sems: &[u64]) -> i32 {
    ring.submit_with(v, i, queue, sems, sems)
}

/// The semaphores a VkPresentInfoKHR waits for (@0x10, @0x18). None = more than expected.
fn present_waits(info: *const c_void) -> Option<Vec<u64>> {
    let mut b = [0u8; 0x20];
    if !safe_read(info as usize, &mut b) {
        return None;
    }
    let n = u32_at(&b, 0x10);
    if n > 8 {
        return None;
    }
    let p = u64_at(&b, 0x18) as usize;
    (0..n as usize).map(|i| safe_read_u64(p + i * 8)).collect()
}
/// (swap-chain, image index) of a present with one swap-chain.
fn present_image(info: *const c_void) -> Option<(u64, u32)> {
    let mut b = [0u8; 0x38];
    if !safe_read(info as usize, &mut b) || b[0x20..0x24] != 1u32.to_le_bytes() {
        return None;
    }
    let p = |o: usize| u64_at(&b, o) as usize;
    let mut i = [0u8; 4];
    safe_read(p(0x30), &mut i).then_some((safe_read_u64(p(0x28))?, u32::from_le_bytes(i)))
}

/// The images of the metered batch that starts with this present, if one does.
fn present_batch(info: *const c_void) -> Option<u32> {
    present_config(info).map(|(n, _)| n)
}
/// (images of the batch, the driver's presentConfigFeedback: 0 = it paces them) of a present.
fn present_config(info: *const c_void) -> Option<(u32, u32)> {
    let mut next = safe_read_u64(info as usize + 8)? as usize;
    for _ in 0..8 {
        let mut b = [0u8; 0x18];
        if next == 0 || !safe_read(next, &mut b) {
            break;
        }
        if u32_at(&b, 0) == ST_PRESENT_CONFIG {
            return Some((u32_at(&b, 0x10), u32_at(&b, 0x14)));
        }
        next = u64_at(&b, 8) as usize;
    }
    None
}

/// After the real present: for the log, does the graphics card pace the images? Asked until it has
/// said so 30 times in a row.
pub fn real_presented(info: *const c_void) {
    static METERED: AtomicU32 = AtomicU32::new(0);
    if !ON.load(Relaxed) || METERED.load(Relaxed) > 30 {
        return;
    }
    match present_config(info) {
        Some((n, 0)) if n >= 3 => {
            if METERED.fetch_add(1, Relaxed) == 30 {
                log("FG-UI: the graphics card paces the images (flip metering), they come in batches");
            }
        }
        Some((n, _)) if n >= 3 => METERED.store(0, Relaxed),
        _ => {}
    }
}

// ------------------------------------------------------------------ the game's present
/// Around Streamline's vkQueuePresentKHR for a game frame: what is submitted inside belongs to it.
pub struct InPresent(());
impl Drop for InPresent {
    fn drop(&mut self) {
        IN_PRESENT.set(0);
    }
}
/// The game presents a frame through Streamline: keep its UI pixels, if DLSS-G is on.
pub fn game_present(queue: usize, info: *const c_void) -> InPresent {
    if ON.load(Relaxed) && !DISABLED.load(Relaxed) {
        let n = FRAMES.fetch_add(1, Relaxed) + 1;
        IN_PRESENT.set(n);
        if catch_unwind(AssertUnwindSafe(|| keep(queue, info, n))).is_err() {
            disable("internal error (find)");
        }
        let (m, d) = (MARKED.load(Relaxed), DONE.load(Relaxed));
        if d == 0 && m == 300 {
            log("FG-UI: no generated image recognised in 300 frames: they keep the UI as DLSS makes it");
        }
    } else if let Ok(Some(g)) = GPU.try_lock().as_deref_mut() {
        g.have_last = false;
    }
    InPresent(())
}

fn keep(queue: usize, info: *const c_void, n: u64) -> Option<()> {
    let v = Vk::get()?;
    let mut guard = GPU.lock().ok()?;
    let hud = *HUD.lock().ok()?;
    let fmt = SWAP.format();
    let index = present_image(info)?.1 as usize;
    let image = *BACK.lock().ok()?.get(index)?;
    let (w, h) = (hud.w, hud.h);
    let (tw, th) = (w.div_ceil(16), h.div_ceil(16));
    let usable = hud.frame_no == hud::FRAME_NO.load(Relaxed) && hud.view != 0 && swap_size() == Some((w, h)) && matches!(fmt, 37 | 44 | 64) && tw * th <= MAX_TILES;
    if !usable {
        if let Some(g) = guard.as_mut() {
            g.have_last = false;
        }
        return None;
    }
    let family = fsr::family_of(queue)?;
    if guard.is_none() {
        *guard = make_gpu(v, family);
        if guard.is_none() {
            disable("its GPU objects cannot be created");
        }
    }
    let g = guard.as_mut()?;
    if g.family != family {
        disable("the game presents on another kind of queue");
        return None;
    }
    if BACK_CHANGED.swap(false, SeqCst) {
        if !g.ring.drain(v) {
            disable("the graphics card did not finish in time");
            return None;
        }
        g.free_back(v);
    }
    let hdr = hud.ui_view != 0 && fmt == 64;
    if g.size(v, w, h, fmt, hdr).is_none() {
        if g.w == 0 {
            g.free_images(v); // the ones made before the one that failed; nothing uses them yet
        }
        disable("no video memory for it");
        return None;
    }
    let view = match g.back.iter().find(|b| b.0 == image) {
        Some(b) => b.1,
        None => {
            let view = gpu::make_view(v, image, fmt)?;
            if view == 0 {
                disable("the game's frame cannot be read");
                return None;
            }
            g.back.push((image, view));
            view
        }
    };
    let have_last = std::mem::replace(&mut g.have_last, false);
    let sems = present_waits(info)?;
    // the slot used longest ago; a present may still read it when the GPU is far behind
    let si = g.next % SLOTS;
    if let Some(p) = &g.put {
        if g.slots[si].used.iter().any(|i| p.ring.busy(v, *i)) {
            SKIPPED.fetch_add(1, Relaxed);
            return None;
        }
    }
    g.slots[si].used.clear();
    g.slots[si].frame = 0;
    let Some((ri, cmd)) = g.ring.begin(v) else {
        SKIPPED.fetch_add(1, Relaxed);
        return None;
    };
    g.next += 1;
    let set = g.mark.sets[ri];
    let s = &g.slots[si];
    let (ci, st, sb) = (gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE, gpu::DT_STORAGE_BUFFER);
    let whole = u64::MAX;
    gpu::write_set(
        v,
        set,
        &[
            Desc::Image(0, ci, g.sampler, view, 5),
            Desc::Image(1, ci, g.sampler, hud.view, hud.layout),
            if hdr { Desc::Image(2, ci, g.sampler, hud.ui_view, 5) } else { Desc::Image(2, ci, g.sampler, hud.view, hud.layout) },
            Desc::Image(3, st, 0, g.last[0].view, GENERAL),
            Desc::Image(4, st, 0, g.last[1].view, GENERAL),
            Desc::Buffer(5, sb, g.tiles, 0, whole),
            Desc::Buffer(6, sb, s.list, 0, whole),
            Desc::Image(7, st, 0, s.keep.view, GENERAL),
        ],
    );
    let head = [0u32, 1, 1, 0];
    vk!(v.update_buffer, fn(usize, u64, u64, u64, *const u32), cmd, s.list, 0, 16, head.as_ptr());
    let (rw, all) = (gpu::A_SHADER_READ | gpu::A_SHADER_WRITE, gpu::A_MEM_READ | gpu::A_MEM_WRITE);
    if g.last_fresh {
        for i in &g.last {
            gpu::barrier(v, cmd, i.image, 0, GENERAL, 0, rw, gpu::ST_ALL, gpu::ST_COMPUTE, None);
        }
    }
    if s.fresh {
        gpu::barrier(v, cmd, s.keep.image, 0, GENERAL, 0, rw, gpu::ST_ALL, gpu::ST_COMPUTE, None);
    }
    gpu::barrier(v, cmd, image, PRESENT_SRC, 5, all, gpu::A_SHADER_READ, gpu::ST_ALL, gpu::ST_COMPUTE, Some((all, rw)));
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, g.mark.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32), cmd, 1, g.mark.layout, 0, 1, &set, 0, std::ptr::null());
    #[cfg(feature = "testhooks")]
    let times = std::env::var("ENS_REPEAT").ok().and_then(|v| v.parse().ok()).unwrap_or(1u32);
    #[cfg(not(feature = "testhooks"))]
    let times = 1u32;
    for step in (0..times).flat_map(|_| 0..3u32) {
        let push = [w, h, tw, th, step, hdr as u32, have_last as u32];
        vk!(v.push, fn(usize, u64, u32, u32, u32, *const u32), cmd, g.mark.layout, 0x20, 0, 28, push.as_ptr());
        let (x, y) = if step == 1 { (tw.div_ceil(16), th.div_ceil(16)) } else { (tw, th) };
        vk!(v.dispatch, fn(usize, u32, u32, u32), cmd, x, y, 1);
        gpu::barrier(v, cmd, 0, 0, 0, 0, 0, gpu::ST_COMPUTE, gpu::ST_COMPUTE | ST_INDIRECT, Some((gpu::A_SHADER_WRITE, rw | A_INDIRECT)));
    }
    gpu::barrier(v, cmd, image, 5, PRESENT_SRC, gpu::A_SHADER_READ, all, gpu::ST_COMPUTE, gpu::ST_ALL, Some((gpu::A_SHADER_WRITE, all)));
    let r = submit(v, &mut g.ring, ri, queue, &sems);
    if r != 0 {
        disable(&format!("vkQueueSubmit -> {r}"));
        return None;
    }
    g.last_fresh = false;
    g.have_last = true;
    g.slots[si].fresh = false;
    g.slots[si].frame = n;
    MARKED.fetch_add(1, Relaxed);
    Some(())
}

// ------------------------------------------------------------------ Streamline's presents
/// realsc.rs: a real present is about to reach the driver.
pub fn real_present(queue: usize, info: *const c_void) {
    if IN_PRESENT.get() != 0 || !ON.load(Relaxed) || DISABLED.load(Relaxed) {
        FRESH.set(0);
        BATCH.set(0);
        return;
    }
    let batch = present_batch(info);
    let frame = generated_of(batch);
    if frame == 0 {
        if second_real() && MISSED.fetch_add(1, Relaxed) == 100 {
            log("FG-UI: 100 images were shown whose game frame is not known: they keep the UI as DLSS makes it");
        }
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| put(queue, info, frame))).is_err() {
        disable("internal error (put)");
    }
}

fn put(queue: usize, info: *const c_void, frame: u64) -> Option<()> {
    let v = Vk::get()?;
    let (sc, index) = present_image(info)?;
    let sems = present_waits(info)?;
    let mut guard = GPU.lock().ok()?;
    let g = guard.as_mut()?;
    let si = g.slots.iter().position(|s| s.frame == frame)?;
    let (image, view) = {
        let mut r = REAL.lock().ok()?;
        let r = r.iter_mut().find(|r| r.sc == sc)?;
        if (r.w, r.h, r.fmt) != (g.w, g.h, g.fmt) {
            return None;
        }
        if r.usage & 8 == 0 {
            disable("the images on the screen cannot be written (no storage usage)");
            return None;
        }
        let i = r.images.get_mut(index as usize)?;
        if i.1 == 0 {
            i.1 = gpu::make_view(v, i.0, r.fmt)?;
            if i.1 == 0 {
                disable("the images on the screen cannot be written (no view)");
                return None;
            }
        }
        *i
    };
    let Some(family) = queue_family(queue) else {
        disable("Streamline presents on an unknown queue");
        return None;
    };
    if g.put.is_none() {
        let made = || {
            let pipe = gpu::compute_pipeline(v, "UI on generated frames (put)", PUT_SPV, &[gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE, gpu::DT_STORAGE_BUFFER], 8, PUTS as u32)?;
            Some(Put { family, pipe, ring: gpu::make_ring(v, family, PUTS)? })
        };
        g.put = made();
        if g.put.is_none() {
            disable("its GPU objects cannot be created");
        }
    }
    let p = g.put.as_mut()?;
    if p.family != family {
        disable("Streamline presents on another kind of queue");
        return None;
    }
    let Some((i, cmd)) = p.ring.begin(v) else {
        SKIPPED.fetch_add(1, Relaxed);
        return None;
    };
    let s = &mut g.slots[si];
    let set = p.pipe.sets[i];
    gpu::write_set(
        v,
        set,
        &[
            Desc::Image(0, gpu::DT_COMBINED, g.sampler, s.keep.view, GENERAL),
            Desc::Image(1, gpu::DT_STORAGE_IMAGE, 0, view, GENERAL),
            Desc::Buffer(2, gpu::DT_STORAGE_BUFFER, s.list, 0, u64::MAX),
        ],
    );
    let all = gpu::A_MEM_READ | gpu::A_MEM_WRITE;
    gpu::barrier(v, cmd, image, PRESENT_SRC, GENERAL, all, gpu::A_SHADER_WRITE, gpu::ST_ALL, gpu::ST_COMPUTE, None);
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, p.pipe.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32), cmd, 1, p.pipe.layout, 0, 1, &set, 0, std::ptr::null());
    let push = [g.w, g.h];
    vk!(v.push, fn(usize, u64, u32, u32, u32, *const u32), cmd, p.pipe.layout, 0x20, 0, 8, push.as_ptr());
    vk!(v.dispatch_indirect, fn(usize, u64, u64), cmd, s.list, 0);
    gpu::barrier(v, cmd, image, GENERAL, PRESENT_SRC, gpu::A_SHADER_WRITE, all, gpu::ST_COMPUTE, gpu::ST_ALL, None);
    let r = submit(v, &mut p.ring, i, queue, &sems);
    if r != 0 {
        disable(&format!("vkQueueSubmit (present) -> {r}"));
        return None;
    }
    s.used.push(i);
    if DONE.fetch_add(1, Relaxed) == 0 {
        log(&format!("FG-UI: first generated image done (Streamline presents on queue {queue:#x} of family {family})"));
    }
    Some(())
}

/// Queues Streamline got from the driver, with their family.
static QUEUES: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
pub fn note_queue(queue: usize, family: u32) {
    if let Ok(mut g) = QUEUES.lock() {
        if queue != 0 && g.len() < 64 && !g.iter().any(|(q, _)| *q == queue) {
            g.push((queue, family));
        }
    }
}
fn queue_family(queue: usize) -> Option<u32> {
    QUEUES.lock().ok()?.iter().find(|(q, _)| *q == queue).map(|(_, f)| *f).or_else(|| fsr::family_of(queue))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The submits of one game frame at 3x, as Streamline 2.14.16 makes them (three threads).
    #[test]
    fn images_find_their_frame() {
        let mut tags = Tags { t: [Tag { sem: 0, value: 0, frame: 0 }; 64], next: 0 };
        let (game, generated, shown) = (0x62, 0x2a, 0x2c);
        for f in 1..200u64 {
            let k = f * 6;
            // the game's thread, inside its present
            IN_PRESENT.set(f);
            follow(&mut tags, &[(0x69, 1)], &[]);
            follow(&mut tags, &[], &[(game, f)]);
            IN_PRESENT.set(0);
            FRESH.set(0);
            // the thread that generates; it waits for the last image of the frame before
            CURRENT.set(f - 1);
            follow(&mut tags, &[(game, f)], &[]);
            follow(&mut tags, &[(shown, k - 4)], &[]);
            follow(&mut tags, &[], &[(generated, k)]);
            follow(&mut tags, &[], &[(generated, k + 1)]);
            // the thread that presents: two generated images, then the real one
            CURRENT.set(f - 1);
            FRESH.set(0);
            for (i, want) in [(0, f), (1, f), (2, 0)] {
                if i < 2 {
                    follow(&mut tags, &[(generated, k + i)], &[]);
                }
                follow(&mut tags, &[(0x63, 7)], &[(0x64, 7)]);
                follow(&mut tags, &[], &[(shown, k + i)]);
                assert_eq!(generated_of(None), want);
            }
        }
        // unknown values: not a generated image we know
        follow(&mut tags, &[(generated, 5)], &[]);
        assert_eq!(generated_of(None), 0);
    }

    /// The same at 5x with flip metering: one thread generates and presents, one wait for the lot.
    #[test]
    fn metered_batches_find_their_frame() {
        let mut tags = Tags { t: [Tag { sem: 0, value: 0, frame: 0 }; 64], next: 0 };
        let (game, generated) = (0x62, 0x2a);
        for f in 1..200u64 {
            let k = f * 6;
            IN_PRESENT.set(f);
            follow(&mut tags, &[], &[(game, f)]);
            IN_PRESENT.set(0);
            // the thread that generates and presents
            CURRENT.set(f - 1);
            FRESH.set(0);
            follow(&mut tags, &[(game, f)], &[]);
            for i in 0..5 {
                if i < 4 {
                    follow(&mut tags, &[], &[(generated, k + i)]);
                }
                follow(&mut tags, &[(0x63, 7)], &[(0x64, 7)]);
                assert_eq!(generated_of((i == 0).then_some(5)), if i < 4 { f } else { 0 });
            }
            assert!(!second_real());
        }
        assert!(second_real());
        // a batch that was cut short does not run into the next frame's real image
        CURRENT.set(300);
        assert_eq!(generated_of(Some(4)), 300);
        CURRENT.set(301);
        assert_eq!(generated_of(Some(2)), 301);
        assert_eq!(generated_of(None), 0);
    }
}
