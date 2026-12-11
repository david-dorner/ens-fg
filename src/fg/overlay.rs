//! FPS overlay: "X/Y" in the top-left corner, X = frames the game renders per second, Y = frames
//! shown per second after frame generation (Streamline's numFramesActuallyPresented summed over
//! the game's frames; equal to X while frame generation is off). Updated once per second,
//! toggled with a hotkey (default F9), visibility remembered in the ini.
//!
//! Drawing: the text is rasterised on the CPU into a small pixel block (5x7 bitmap digits) and
//! recorded into the game's own command buffer with vkCmdUpdateBuffer (data is copied at record
//! time, so no host-visible memory is shared with the GPU):
//!   * HDR: BLENDED over the game's UI image right before the composite pass reads it (hud.rs,
//!     compute shader shaders/overlay_blend.comp), so menus / HUD under the box stay visible
//!     through it and the overlay is part of the UI that frame generation keeps sharp. The
//!     game's composite pipeline + descriptor set are bound again afterwards. If the blend
//!     cannot be set up, the box is copied in instead (older behaviour);
//!   * otherwise: copied into the swap-chain image right before the game transitions it for
//!     present (vkCmdCopyBufferToImage; needs TRANSFER_DST on the swap-chain, added in
//!     vkCreateSwapchainKHR with a fallback).
//!
//! Any failure turns the overlay off for the session; the game and frame generation keep going.
use super::gpu::{self, vk, Desc, Vk};
use super::hud::{dev, mem_type, Dev, FRAME_NO};
use super::*;

static VISIBLE: AtomicBool = AtomicBool::new(false);
static DEAD: AtomicBool = AtomicBool::new(false);
/// swap-chain was created with TRANSFER_DST, so the present-barrier path may draw into it
pub static SWAP_HAS_DST: AtomicBool = AtomicBool::new(false);
/// FRAME_NO of the frame whose overlay already went into the UI image
static DRAWN_UI: AtomicU64 = AtomicU64::new(u64::MAX);

pub fn visible() -> bool {
    VISIBLE.load(Relaxed) && !DEAD.load(Relaxed)
}
pub fn init(on: bool) {
    VISIBLE.store(on, SeqCst);
}
fn die(why: &str) {
    if !DEAD.swap(true, SeqCst) {
        log(&format!("OVERLAY: disabled for this session: {why}"));
    }
}

// ------------------------------------------------------------------ counting
struct Stats {
    start: Option<std::time::Instant>,
    game_frames: u32,
    shown_frames: u32,
    /// text currently displayed
    text: String,
}
static STATS: Mutex<Stats> = Mutex::new(Stats { start: None, game_frames: 0, shown_frames: 0, text: String::new() });

/// Once per game frame (present thread). `shown` = frames actually presented for this game frame
/// (None = frame generation off -> 1).
pub fn on_frame(shown: Option<u32>) {
    let Ok(mut s) = STATS.lock() else { return };
    let now = std::time::Instant::now();
    let Some(start) = s.start else {
        *s = Stats { start: Some(now), game_frames: 0, shown_frames: 0, text: "-/-".into() };
        return;
    };
    s.game_frames += 1;
    s.shown_frames += shown.unwrap_or(1).min(8);
    let el = now.duration_since(start).as_secs_f64();
    if el >= 1.0 {
        let x = (s.game_frames as f64 / el).round() as u32;
        let y = (s.shown_frames as f64 / el).round() as u32;
        s.text = format!("{}/{}", x.min(9999), y.min(9999));
        s.start = Some(now);
        s.game_frames = 0;
        s.shown_frames = 0;
    }
}
/// Restart the measurement (overlay just switched on).
pub fn reset() {
    if let Ok(mut s) = STATS.lock() {
        *s = Stats { start: None, game_frames: 0, shown_frames: 0, text: String::new() };
    }
}

// ------------------------------------------------------------------ rasteriser
/// 5x7 glyphs, one byte per row, bit 4 = leftmost pixel.
fn glyph(c: char) -> [u8; 7] {
    match c {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        _ => [0; 7],
    }
}

/// PQ (SMPTE ST 2084) code value 0..1023 for a luminance in nits.
fn pq10(nits: f64) -> u32 {
    let (m1, m2, c1, c2, c3) = (0.1593017578125, 78.84375, 0.8359375, 18.8515625, 18.6875);
    let l = (nits / 10000.0).clamp(0.0, 1.0).powf(m1);
    let v = ((c1 + c2 * l) / (1.0 + c3 * l)).powf(m2);
    (v * 1023.0).round() as u32
}

/// Pixel bytes (4 per pixel) for text/background in `fmt`; None = format not handled.
fn colours(fmt: u32, ui: bool) -> Option<([u8; 4], [u8; 4])> {
    if ui {
        // game UI image (RGBA8): white text, translucent black box
        return Some(([255, 255, 255, 255], [0, 0, 0, 150]));
    }
    match fmt {
        37 | 43 => Some(([255, 255, 255, 255], [0, 0, 0, 255])),
        44 | 50 => Some(([255, 255, 255, 255], [0, 0, 0, 255])),
        64 => {
            // A2B10G10R10, PQ-encoded HDR10: ~200 nits white on black
            let w = pq10(200.0);
            let px = (3u32 << 30) | (w << 20) | (w << 10) | w;
            Some((px.to_le_bytes(), (3u32 << 30).to_le_bytes()))
        }
        _ => None,
    }
}

/// Rasterise the current text: (pixels, width, height). Size kept <= 65536 bytes
/// (vkCmdUpdateBuffer limit).
fn raster(text: &str, screen_h: u32, fg: [u8; 4], bg: [u8; 4]) -> Option<(Vec<u8>, u32, u32)> {
    let n = text.chars().count().max(1) as u32;
    let mut s = (screen_h / 360).clamp(2, 6);
    let dims = |s: u32| (2 * 2 * s + n * 6 * s - s, 2 * 2 * s + 7 * s);
    while s > 1 && dims(s).0 * dims(s).1 * 4 > 65536 {
        s -= 1;
    }
    let (w, h) = dims(s);
    if w * h * 4 > 65536 {
        return None;
    }
    let mut px = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..w * h {
        px.extend_from_slice(&bg);
    }
    let pad = 2 * s;
    for (ci, c) in text.chars().enumerate() {
        let g = glyph(c);
        let x0 = pad + ci as u32 * 6 * s;
        for (row, bits) in g.iter().enumerate() {
            for col in 0..5u32 {
                if bits & (0x10 >> col) == 0 {
                    continue;
                }
                for dy in 0..s {
                    for dx in 0..s {
                        let (x, y) = (x0 + col * s + dx, pad + row as u32 * s + dy);
                        let o = ((y * w + x) * 4) as usize;
                        px[o..o + 4].copy_from_slice(&fg);
                    }
                }
            }
        }
    }
    Some((px, w, h))
}

// ------------------------------------------------------------------ GPU side
const SLOT: u64 = 65536;
const SLOTS: u64 = 4;
struct Buf {
    buf: u64,
    next: u64,
}
static BUF: Mutex<Option<Buf>> = Mutex::new(None);

fn make_buffer(d: &Dev) -> Option<u64> {
    // VkBufferCreateInfo (0x38): sType 12, size @0x18, usage @0x20 (TRANSFER_SRC|TRANSFER_DST)
    let mut ci = [0u8; 0x38];
    ci[0..4].copy_from_slice(&12u32.to_le_bytes());
    ci[0x18..0x20].copy_from_slice(&(SLOT * SLOTS).to_le_bytes());
    ci[0x20..0x24].copy_from_slice(&3u32.to_le_bytes());
    type FC = unsafe extern "system" fn(usize, *const u8, usize, *mut u64) -> i32;
    type FReq = unsafe extern "system" fn(usize, u64, *mut u8);
    type FAlloc = unsafe extern "system" fn(usize, *const u8, usize, *mut u64) -> i32;
    type FBind = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
    let mut buf = 0u64;
    // SAFETY (all calls): device functions resolved through Streamline for this device,
    // documented signatures, local structs with the documented layouts.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FC>(d.create_buffer)(d.dev, ci.as_ptr(), 0, &mut buf) });
    if r != 0 || buf == 0 {
        log(&format!("OVERLAY: vkCreateBuffer -> {r}"));
        return None;
    }
    let mut req = [0u8; 0x18];
    in_sl(|| unsafe { std::mem::transmute::<usize, FReq>(d.buf_req)(d.dev, buf, req.as_mut_ptr()) });
    let bits = u32::from_le_bytes(req[0x10..0x14].try_into().ok()?);
    let mt = mem_type(bits)?;
    let mut ai = [0u8; 0x20];
    ai[0..4].copy_from_slice(&5u32.to_le_bytes());
    ai[0x10..0x18].copy_from_slice(&req[0..8]);
    ai[0x18..0x1c].copy_from_slice(&mt.to_le_bytes());
    let mut mem = 0u64;
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, FAlloc>(d.alloc_mem)(d.dev, ai.as_ptr(), 0, &mut mem) });
    let r2 = if r == 0 { in_sl(|| unsafe { std::mem::transmute::<usize, FBind>(d.bind_buf)(d.dev, buf, mem, 0) }) } else { r };
    if r != 0 || r2 != 0 {
        // the (small) buffer/memory are leaked on this error path; the overlay is off afterwards
        log(&format!("OVERLAY: buffer memory: alloc {r} bind {r2}"));
        return None;
    }
    log("OVERLAY: 256 KiB device buffer created");
    Some(buf)
}

#[allow(clippy::too_many_arguments)]
fn barrier(d: &Dev, cmd: usize, image: u64, old: u32, new: u32, src_access: u32, dst_access: u32, src_stage: u32, dst_stage: u32, mem: Option<(u32, u32)>) {
    let mut ib = [0u8; 0x48];
    ib[0..4].copy_from_slice(&45u32.to_le_bytes());
    ib[0x10..0x14].copy_from_slice(&src_access.to_le_bytes());
    ib[0x14..0x18].copy_from_slice(&dst_access.to_le_bytes());
    ib[0x18..0x1c].copy_from_slice(&old.to_le_bytes());
    ib[0x1c..0x20].copy_from_slice(&new.to_le_bytes());
    ib[0x20..0x24].copy_from_slice(&u32::MAX.to_le_bytes());
    ib[0x24..0x28].copy_from_slice(&u32::MAX.to_le_bytes());
    ib[0x28..0x30].copy_from_slice(&image.to_le_bytes());
    ib[0x30..0x34].copy_from_slice(&1u32.to_le_bytes());
    ib[0x38..0x3c].copy_from_slice(&1u32.to_le_bytes());
    ib[0x40..0x44].copy_from_slice(&1u32.to_le_bytes());
    // VkMemoryBarrier (0x18): sType 46, src @0x10, dst @0x14
    let mut mb = [0u8; 0x18];
    mb[0..4].copy_from_slice(&46u32.to_le_bytes());
    let nm = if let Some((s, t)) = mem {
        mb[0x10..0x14].copy_from_slice(&s.to_le_bytes());
        mb[0x14..0x18].copy_from_slice(&t.to_le_bytes());
        1
    } else {
        0
    };
    type F = unsafe extern "system" fn(usize, u32, u32, u32, u32, *const u8, u32, usize, u32, *const u8);
    // SAFETY: Streamline's (unwrapped) vkCmdPipelineBarrier; barrier buffers outlive the call.
    in_sl(|| unsafe { std::mem::transmute::<usize, F>(d.barrier)(cmd, src_stage, dst_stage, 0, nm, mb.as_ptr(), 0, 0, 1, ib.as_ptr()) });
}

/// Records: overlay pixels -> image at (margin, margin). `layout` = the image's current layout,
/// restored afterwards.
fn record(cmd: usize, image: u64, layout: u32, fmt: u32, ui: bool, screen_w: u32, screen_h: u32) {
    let Some(d) = dev() else {
        die("device functions unavailable");
        return;
    };
    let Some((fgc, bgc)) = colours(fmt, ui) else { return };
    let text = STATS.lock().ok().map(|s| s.text.clone()).unwrap_or_default();
    if text.is_empty() {
        return;
    }
    let Some((px, w, h)) = raster(&text, screen_h, fgc, bgc) else { return };
    let margin = (screen_h / 120).max(4);
    if w + margin > screen_w || h + margin > screen_h {
        return;
    }
    let Ok(mut g) = BUF.lock() else { return };
    if g.is_none() {
        match make_buffer(d) {
            Some(buf) => *g = Some(Buf { buf, next: 0 }),
            None => {
                die("could not create the overlay buffer");
                return;
            }
        }
    }
    let Some(b) = g.as_mut() else { return };
    let off = (b.next % SLOTS) * SLOT;
    b.next += 1;
    let buf = b.buf;
    drop(g);
    const TRANSFER: u32 = 0x1000;
    const ALL: u32 = 0x10000;
    const T_READ: u32 = 0x800;
    const T_WRITE: u32 = 0x1000;
    const M_READ: u32 = 0x8000;
    const M_WRITE: u32 = 0x10000;
    // earlier copies out of this slot are done before we overwrite it; image -> TRANSFER_DST
    barrier(d, cmd, image, layout, 7, M_READ | M_WRITE, T_WRITE, ALL, TRANSFER, Some((T_READ, T_WRITE)));
    type FU = unsafe extern "system" fn(usize, u64, u64, u64, *const u8);
    // SAFETY: documented signature; size <= 65536 and a multiple of 4, data copied at record time.
    in_sl(|| unsafe { std::mem::transmute::<usize, FU>(d.update_buffer)(cmd, buf, off, px.len() as u64, px.as_ptr()) });
    // buffer write -> copy read (memory barrier only; the image stays in TRANSFER_DST)
    barrier(d, cmd, image, 7, 7, T_WRITE, T_WRITE, TRANSFER, TRANSFER, Some((T_WRITE, T_READ)));
    // VkBufferImageCopy (56 bytes)
    let mut rg = [0u8; 56];
    rg[0..8].copy_from_slice(&off.to_le_bytes());
    rg[16..20].copy_from_slice(&1u32.to_le_bytes()); // aspect colour
    rg[28..32].copy_from_slice(&1u32.to_le_bytes()); // layerCount
    rg[32..36].copy_from_slice(&margin.to_le_bytes());
    rg[36..40].copy_from_slice(&margin.to_le_bytes());
    rg[44..48].copy_from_slice(&w.to_le_bytes());
    rg[48..52].copy_from_slice(&h.to_le_bytes());
    rg[52..56].copy_from_slice(&1u32.to_le_bytes());
    type FCopy = unsafe extern "system" fn(usize, u64, u64, u32, u32, *const u8);
    // SAFETY: documented signature; region inside the image (checked above), buffer slot holds
    // w*h*4 bytes.
    in_sl(|| unsafe { std::mem::transmute::<usize, FCopy>(d.copy_buf_img)(cmd, buf, image, 7, 1, rg.as_ptr()) });
    barrier(d, cmd, image, 7, layout, T_WRITE, M_READ | M_WRITE, TRANSFER, ALL, None);
}

/// What the game had bound for its composite dispatch (restored after our blend).
pub struct Restore {
    /// the game's compute pipeline (0 = unknown: no blend, copy instead)
    pub pipeline: u64,
    pub layout: u64,
    pub set: u64,
    pub dyns: Vec<u32>,
}

/// HDR path (hud.rs, inside the game's composite dispatch, before it runs).
pub fn draw_into_ui(cmd: usize, ui_img: u64, layout: u32, w: u32, h: u32, restore: &Restore) {
    if !visible() || layout == 0 {
        return;
    }
    let blended = restore.pipeline != 0 && !BLEND_DEAD.load(Relaxed) && catch_unwind(AssertUnwindSafe(|| blend(cmd, ui_img, layout, w, h, restore))).unwrap_or_else(|_| {
        blend_die("panic while recording (caught)");
        false
    });
    if !blended {
        record(cmd, ui_img, layout, 37, true, w, h);
    }
    DRAWN_UI.store(FRAME_NO.load(Relaxed), Relaxed);
}

// ------------------------------------------------------------------ blend (HDR UI image)
static BLEND_DEAD: AtomicBool = AtomicBool::new(false);
fn blend_die(why: &str) {
    if !BLEND_DEAD.swap(true, SeqCst) {
        log(&format!("OVERLAY: blending switched off for this session ({why}); the box is copied in instead"));
    }
}
struct Blend {
    pipe: gpu::Pipe,
    buf: u64,
    next: u64,
    /// our storage views of the game's UI images: (image, view), least recently used first.
    /// The game rotates between several UI images, so each one keeps its view while it lives.
    views: Vec<(u64, u64)>,
}
/// Cache limit, well above the number of frames in flight: the view dropped to make room has
/// not been used for that many frames.
const UI_VIEWS: usize = 8;
static BLEND: Mutex<Option<Blend>> = Mutex::new(None);
static BLEND_SPV: &[u8] = include_bytes!("../../shaders/overlay_blend.spv");

/// The game is destroying `image`: our view of it goes first.
pub fn on_destroy_image(image: u64) {
    let Ok(mut g) = BLEND.lock() else { return };
    let Some(b) = g.as_mut() else { return };
    if let Some(i) = b.views.iter().position(|e| e.0 == image) {
        let (_, view) = b.views.remove(i);
        if let Some(v) = Vk::get() {
            vk!(v.destroy_view, fn(usize, u64, usize), v.dev, view, 0);
        }
    }
}

/// The cached storage view of `image`, created on first use.
fn ui_view(v: &Vk, b: &mut Blend, image: u64) -> Option<u64> {
    if let Some(i) = b.views.iter().position(|e| e.0 == image) {
        let e = b.views.remove(i);
        b.views.push(e);
        return Some(e.1);
    }
    let view = gpu::make_view(v, image, 37).filter(|&view| view != 0)?;
    if b.views.len() >= UI_VIEWS {
        let (_, old) = b.views.remove(0);
        vk!(v.destroy_view, fn(usize, u64, usize), v.dev, old, 0);
    }
    b.views.push((image, view));
    Some(view)
}

fn blend(cmd: usize, ui_img: u64, layout: u32, screen_w: u32, screen_h: u32, rs: &Restore) -> bool {
    let Some(v) = Vk::get() else {
        blend_die("device functions unavailable");
        return false;
    };
    let text = STATS.lock().ok().map(|s| s.text.clone()).unwrap_or_default();
    if text.is_empty() {
        return true;
    }
    let Some((fgc, bgc)) = colours(37, true) else { return false };
    let Some((px, w, h)) = raster(&text, screen_h, fgc, bgc) else { return true };
    let margin = (screen_h / 120).max(4);
    if w + margin > screen_w || h + margin > screen_h {
        return true;
    }
    let Ok(mut g) = BLEND.lock() else { return false };
    if g.is_none() {
        let made = (|| {
            let pipe = gpu::compute_pipeline(v, "overlay blend", BLEND_SPV, &[gpu::DT_STORAGE_IMAGE, gpu::DT_STORAGE_BUFFER], 20, 12)?;
            let buf = gpu::make_buffer(v, SLOT * SLOTS, 0x02 | 0x20)?; // TRANSFER_DST | STORAGE_BUFFER
            Some(Blend { pipe, buf, next: 0, views: Vec::new() })
        })();
        match made {
            Some(b) => *g = Some(b),
            None => {
                blend_die("pipeline / buffer could not be created");
                return false;
            }
        }
    }
    let Some(b) = g.as_mut() else { return false };
    let Some(view) = ui_view(v, b, ui_img) else {
        blend_die("storage view of the UI image could not be created");
        return false;
    };
    let off = (b.next % SLOTS) * SLOT;
    b.next += 1;
    let set = b.pipe.sets[b.pipe.next % b.pipe.sets.len()];
    b.pipe.next += 1;
    gpu::write_set(v, set, &[Desc::Image(0, gpu::DT_STORAGE_IMAGE, 0, view, 1),Desc::Buffer(1, gpu::DT_STORAGE_BUFFER, b.buf, 0, SLOT * SLOTS)]);
    // earlier shader reads of this slot are done before we overwrite it
    gpu::barrier(v, cmd, 0, 0, 0, 0, 0, gpu::ST_ALL, gpu::ST_TRANSFER, Some((gpu::A_SHADER_READ, gpu::A_TRANSFER_WRITE)));
    vk!(v.update_buffer, fn(usize, u64, u64, u64, *const u8), cmd, b.buf, off, px.len() as u64, px.as_ptr());
    // buffer write -> shader read; UI image -> GENERAL for storage access
    gpu::barrier(v, cmd, ui_img, layout, 1, gpu::A_MEM_WRITE, gpu::A_SHADER_READ | gpu::A_SHADER_WRITE, gpu::ST_ALL, gpu::ST_COMPUTE, Some((gpu::A_TRANSFER_WRITE, gpu::A_SHADER_READ)));
    let pc: [u32; 5] = [margin, margin, w, h, (off / 4) as u32];
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, b.pipe.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, usize), cmd, 1, b.pipe.layout, 0, 1, &set, 0, 0);
    vk!(v.push, fn(usize, u64, u32, u32, u32, *const u32), cmd, b.pipe.layout, 0x20, 0, 20, pc.as_ptr());
    vk!(v.dispatch, fn(usize, u32, u32, u32), cmd, w.div_ceil(8), h.div_ceil(8), 1);
    gpu::barrier(v, cmd, ui_img, 1, layout, gpu::A_SHADER_WRITE, gpu::A_SHADER_READ | gpu::A_MEM_READ, gpu::ST_COMPUTE, gpu::ST_ALL, None);
    // the game's composite dispatch comes next: give it back its pipeline and set 0 (the
    // composite uses set 0 only and no push constants, see hud.rs)
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, rs.pipeline);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, *const u32), cmd, 1, rs.layout, 0, 1, &rs.set, rs.dyns.len() as u32, rs.dyns.as_ptr());
    true
}

/// Swap-chain path: the game is about to transition `image` from `old` to PRESENT_SRC_KHR.
pub fn on_present_barrier(cmd: usize, image: u64, old: u32) {
    if !visible() || old == 0 || !SWAP_HAS_DST.load(Relaxed) || DRAWN_UI.load(Relaxed) == FRAME_NO.load(Relaxed) {
        return;
    }
    let (w, h) = (super::hud::SWAP_W.load(Relaxed), super::hud::SWAP_H.load(Relaxed));
    if w == 0 || h == 0 {
        return;
    }
    if catch_unwind(|| record(cmd, image, old, SWAP_FMT.load(Relaxed), false, w, h)).is_err() {
        die("panic while recording (caught)");
    }
}

pub fn selftest() -> bool {
    let ok_pq = (pq10(200.0) as i32 - 594).abs() <= 2 && pq10(10000.0) == 1023 && pq10(0.0) == 0;
    let r = raster("144/288", 1440, [255; 4], [0; 4]);
    let ok_r = r.as_ref().map(|(p, w, h)| p.len() as u32 == w * h * 4 && p.len() <= 65536 && p.iter().any(|&b| b == 255)).unwrap_or(false);
    let big = raster("9999/9999", 2160, [255; 4], [0; 4]).map(|(p, _, _)| p.len() <= 65536).unwrap_or(false);
    log(&format!("SELFTEST overlay: pq200={} raster={ok_r} 4k-fits={big}", pq10(200.0)));
    ok_pq && ok_r && big
}
