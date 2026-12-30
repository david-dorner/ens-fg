//! DLSS 5 Neural Rendering: an NVIDIA network that reworks light, shading and surfaces of the
//! finished picture, before the HUD is drawn. It works with every anti-aliasing mode and with or
//! without frame generation: its inputs are the frame's picture without UI and the depth and motion
//! vectors the game prepares for its upscaler (game.rs).
//!
//! It is NGX feature 18 (`nvngx_dlssnr.dll` in our folder). Streamline and the game have NGX
//! initialised with that folder already, so the feature is made through the entry points of NVIDIA's
//! NGX core in the process (`_nvngx.dll`, a part of the driver).
//!
//!   * SDR: the back buffer right before the first UI pass (hud.rs `capture`) is copied out, reworked
//!     and copied back.
//!   * HDR: the scene image the game's composite reads (hud.rs `w_dispatch`) goes through
//!     nr_encode.comp (an ordinary 0..1 sRGB picture), the network and nr_decode.comp (the change put
//!     onto the scene); the composite then reads our image instead.
//!
//! Without the frame's depth and motion vectors (menus, loading) the picture is left alone. Any
//! failure does the same, and a repeated one switches this off for the session.
use super::gpu::{self, vk, Desc, Vk};
use super::*;
use std::time::Instant;

pub const FILE: &str = "nvngx_dlssnr.dll";

// ------------------------------------------------------------------ settings
/// A number in the ini, set by the graphics menu.
pub struct Setting {
    pub key: &'static str,
    default: u32,
    max: u32,
    value: AtomicU32,
}
impl Setting {
    const fn new(key: &'static str, default: u32, max: u32) -> Setting {
        Setting { key, default, max, value: AtomicU32::new(default) }
    }
    pub fn get(&self) -> u32 {
        self.value.load(Relaxed)
    }
    pub fn set(&self, v: u32) {
        let v = v.min(self.max);
        if self.value.swap(v, SeqCst) != v {
            log(&format!("MENU: {} -> {v}", self.key));
            set_ini(self.key, &v.to_string(), crate::ini_comment(self.key));
        }
    }
    fn read(&self, txt: &str) {
        let v = txt.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| k.trim() == self.key).and_then(|(_, v)| v.trim().trim_end_matches('%').trim().parse().ok());
        self.value.store(v.filter(|v| *v <= self.max).unwrap_or(self.default), SeqCst);
    }
    fn part(&self) -> f32 {
        self.get() as f32 / 100.0
    }
}
/// the defaults are NVIDIA's own (RTX Remix)
pub static SWITCH: Setting = Setting::new("neural_rendering", 0, 1);
pub static INTENSITY: Setting = Setting::new("nr_intensity", 100, 100);
pub static STRUCTURE: Setting = Setting::new("nr_structure", 70, 100);
pub static TONE: Setting = Setting::new("nr_tone", 30, 100);
pub static CHARACTER: Setting = Setting::new("nr_character", 50, 100);
pub static AUTO_MASK: Setting = Setting::new("nr_auto_mask", 1, 1);
pub static MODEL: Setting = Setting::new("nr_model", 0, 2);

/// The file was in our folder when the mod started (NGX looks for it only once, at its start).
static PRESENT: AtomicBool = AtomicBool::new(false);
/// The oldest card generation the file says it runs on (NVAPI architecture id), RTX 50 if it does not say.
static MIN_ARCH: AtomicU32 = AtomicU32::new(RTX_50);
const RTX_50: u32 = 0x1b0;
/// given up for this session
static DEAD: AtomicBool = AtomicBool::new(false);
/// what NGX says: 0 = not known yet, 1 = this card and driver can do it, 2 = they cannot
static ANSWER: AtomicU32 = AtomicU32::new(0);

pub fn read_cfg(txt: &str, folder: &Path) {
    for s in [&SWITCH, &INTENSITY, &STRUCTURE, &TONE, &CHARACTER, &AUTO_MASK, &MODEL] {
        s.read(txt);
    }
    let file = folder.join(FILE);
    PRESENT.store(file.is_file(), SeqCst);
    let said = std::fs::File::open(&file).ok().and_then(|mut f| declared_arch(&mut f));
    MIN_ARCH.store(said.unwrap_or(RTX_50), SeqCst);
}

/// The architecture an NGX feature DLL declares: its export NVSDK_NGX_GetGPUArchitecture is
/// `mov eax, <id>; ret`. Read from the file, not asked in the process, where other tools change such
/// answers (MFG-Unlocker does for DLSS FG).
fn declared_arch(f: &mut (impl std::io::Read + std::io::Seek)) -> Option<u32> {
    let mut read = |at: u32, n: usize| -> Option<Vec<u8>> {
        let mut b = vec![0u8; n];
        f.seek(std::io::SeekFrom::Start(at as u64)).ok()?;
        f.read_exact(&mut b).ok()?;
        Some(b)
    };
    let u16_at = |b: &[u8], i: usize| Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize);
    let u32_at = |b: &[u8], i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    // PE32+: section count @6, size of the optional header @20, export directory @24 + 112
    let pe = u32_at(&read(0, 64)?, 60)?;
    let head = read(pe, 24 + 120)?;
    if head[..4] != *b"PE\0\0" || u16_at(&head, 24)? != 0x20b {
        return None;
    }
    let sections = read(pe.checked_add(24 + u16_at(&head, 20)? as u32)?, u16_at(&head, 6)? * 40)?;
    // address in memory -> place in the file
    let place = |rva: u32| {
        sections.chunks_exact(40).find_map(|s| {
            let (va, size, raw) = (u32_at(s, 12)?, u32_at(s, 16)?, u32_at(s, 20)?);
            (rva >= va && rva - va < size).then(|| raw.checked_add(rva - va)).flatten()
        })
    };
    let dir = read(place(u32_at(&head, 24 + 112)?)?, 40)?;
    let count = u32_at(&dir, 24)?.min(4096) as usize;
    let (functions, names, ordinals) = (place(u32_at(&dir, 28)?)?, read(place(u32_at(&dir, 32)?)?, count * 4)?, read(place(u32_at(&dir, 36)?)?, count * 2)?);
    const NAME: &[u8] = b"NVSDK_NGX_GetGPUArchitecture\0";
    let i = (0..count).find(|&i| u32_at(&names, i * 4).and_then(place).and_then(|p| read(p, NAME.len())).is_some_and(|n| n == NAME))?;
    let entry = functions.checked_add(u16_at(&ordinals, i * 2)? as u32 * 4)?;
    let function = u32_at(&read(entry, 4)?, 0)?;
    let code = read(place(function)?, 6)?;
    (code[0] == 0xb8 && code[5] == 0xc3).then(|| u32_at(&code, 1)).flatten()
}
/// Does the file run on this card?
fn fits(card: crate::gpu::Family, min_arch: u32) -> bool {
    card.arch().is_some_and(|a| a >= min_arch)
}

/// Switched on and able to run, as far as is known: asked at every render pass.
pub(super) fn on() -> bool {
    SWITCH.get() == 1 && PRESENT.load(Relaxed) && !DEAD.load(Relaxed) && ANSWER.load(Relaxed) != 2
}
fn die(why: &str) {
    if !DEAD.swap(true, SeqCst) {
        log(&format!("NR: DLSS 5 Neural Rendering is off for this session: {why}"));
    }
}

/// What the graphics menu shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Row {
    /// no row: not a card for it
    None,
    Ready,
    FileMissing,
    Unsupported,
    Failed,
}
pub fn row() -> Row {
    let fits = fits(crate::gpu::game_family(), MIN_ARCH.load(Relaxed));
    let present = PRESENT.load(Relaxed);
    if fits && present && ANSWER.load(Relaxed) == 0 {
        with_core(|_| ());
    }
    row_for(fits, present, ANSWER.load(Relaxed), DEAD.load(Relaxed))
}
fn row_for(fits: bool, present: bool, answer: u32, dead: bool) -> Row {
    match (fits, present, answer, dead) {
        (false, ..) => Row::None,
        (_, false, ..) => Row::FileMissing,
        (_, _, 2, _) => Row::Unsupported,
        (_, _, _, true) => Row::Failed,
        _ => Row::Ready,
    }
}

// ------------------------------------------------------------------ NGX
/// NVSDK_NGX_Parameter: a C++ object; its virtual functions in the order of nvsdk_ngx_params.h.
#[derive(Clone, Copy)]
struct Params(usize);
macro_rules! virtual_fn {
    ($p:expr, $i:expr, $t:ty, $k:expr, $v:expr) => {{
        type F = unsafe extern "system" fn(usize, *const c_char, $t) -> i32;
        // SAFETY: a live parameter object of NGX (made by it, never freed by us): its first field is
        // the table of its virtual functions; $i has this signature; the key is NUL-terminated.
        unsafe {
            let table = *($p as *const *const usize);
            std::mem::transmute::<usize, F>(*table.add($i))($p, $k.as_ptr(), $v)
        }
    }};
}
impl Params {
    fn ptr(self, k: &CStr, v: *const c_void) {
        virtual_fn!(self.0, 0, *const c_void, k, v);
    }
    fn int(self, k: &CStr, v: i32) {
        virtual_fn!(self.0, 3, i32, k, v);
    }
    fn uint(self, k: &CStr, v: u32) {
        virtual_fn!(self.0, 4, u32, k, v);
    }
    fn float(self, k: &CStr, v: f32) {
        virtual_fn!(self.0, 6, f32, k, v);
    }
    fn get_int(self, k: &CStr) -> Option<i32> {
        let mut v = 0i32;
        (virtual_fn!(self.0, 11, *mut i32, k, &mut v) == NGX_OK).then_some(v)
    }
}
const NGX_OK: i32 = 1;
const FEATURE: u32 = 18;

struct Core {
    create: usize,
    evaluate: usize,
    release: usize,
    params: Params,
}
static CORE: Mutex<Option<Core>> = Mutex::new(None);

/// Runs `f` with NVIDIA's NGX core, None while it is not there (or Neural Rendering cannot run).
fn with_core<R>(f: impl FnOnce(&Core) -> R) -> Option<R> {
    let mut g = CORE.lock().ok()?;
    if g.is_none() {
        // asked again at most once per second until NGX is initialised
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().ok()?;
        if ANSWER.load(Relaxed) != 0 || crate::DEVICE.load(SeqCst) == 0 || last.is_some_and(|t| t.elapsed().as_millis() < 1000) {
            return None;
        }
        *last = Some(Instant::now());
        *g = find_core();
    }
    g.as_ref().map(f)
}

fn find_core() -> Option<Core> {
    let module = ["_nvngx.dll", "nvngx.dll"].iter().find_map(|n| {
        // SAFETY: NUL-terminated name.
        let m = unsafe { GetModuleHandleW(wide(Path::new(n)).as_ptr()) };
        (!m.is_null()).then_some(m)
    })?;
    let f = |n: &str| proc(module, n);
    let capabilities = f("NVSDK_NGX_VULKAN_GetCapabilityParameters");
    let (create, evaluate, release) = (f("NVSDK_NGX_VULKAN_CreateFeature1"), f("NVSDK_NGX_VULKAN_EvaluateFeature"), f("NVSDK_NGX_VULKAN_ReleaseFeature"));
    if [capabilities, create, evaluate, release].contains(&0) {
        ANSWER.store(2, SeqCst);
        log("NR: the driver's NGX has not all functions needed: no Neural Rendering");
        return None;
    }
    let mut p = 0usize;
    // SAFETY: documented signature (nvsdk_ngx_vk.h); p is written with an object NGX owns.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(*mut usize) -> i32>(capabilities)(&mut p) });
    if r != NGX_OK || p == 0 {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            log(&format!("NR: NGX is not initialised yet ({r:#x}), asked again later"));
        }
        return None;
    }
    let params = Params(p);
    let get = |k| params.get_int(k);
    let available = get(c"DLSSNR.Available") == Some(1);
    // NGX runs its networks through these; without them the driver would fail in the middle of a frame
    let dev = crate::DEVICE.load(SeqCst);
    let launch = crate::sys_gdpa(dev, c"vkCmdCuLaunchKernelNVX".as_ptr()) != 0;
    ANSWER.store(if available && launch { 1 } else { 2 }, SeqCst);
    log(&format!(
        "NR: {FILE} {}: available={available} (init result {:#x}, needs a newer driver {:?}, at least {:?}.{:?}), kernel launch={launch}",
        crate::dlss::file_version(&dirs().1.join(FILE)).map_or("?".into(), |v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)),
        get(c"DLSSNR.FeatureInitResult").unwrap_or(0),
        get(c"DLSSNR.NeedsUpdatedDriver"),
        get(c"DLSSNR.MinDriverVersionMajor"),
        get(c"DLSSNR.MinDriverVersionMinor"),
    ));
    (available && launch).then_some(Core { create, evaluate, release, params })
}

/// NVSDK_NGX_Resource_VK with an image view
#[repr(C)]
struct NgxImage {
    view: u64,
    image: u64,
    /// aspect, first mip, mips, first layer, layers
    range: [u32; 5],
    format: u32,
    w: u32,
    h: u32,
    ty: u32,
    writable: bool,
}
const _: () = assert!(size_of::<NgxImage>() == 56 && std::mem::offset_of!(NgxImage, format) == 36 && std::mem::offset_of!(NgxImage, ty) == 48 && std::mem::offset_of!(NgxImage, writable) == 52);

// ------------------------------------------------------------------ the frame's inputs
/// The first inputs of a frame, with the frame (`hud::FRAME_NO`) they belong to.
static INPUTS: Mutex<Option<(u64, Inputs)>> = Mutex::new(None);

pub(super) fn push_inputs(i: &Inputs) {
    if on() {
        let frame = hud::FRAME_NO.load(Relaxed);
        if let Ok(mut g) = INPUTS.lock() {
            // the main view comes first
            if g.is_none_or(|(f, _)| f != frame) {
                *g = Some((frame, *i));
            }
        }
    }
}
pub(super) fn forget_texture(handle: u64) {
    if let Ok(mut g) = INPUTS.lock() {
        if g.is_some_and(|(_, i)| [i.depth.img, i.depth.view, i.mv.img, i.mv.view].contains(&handle)) {
            *g = None;
        }
    }
}

// ------------------------------------------------------------------ our objects
#[derive(Clone, Copy, PartialEq, Debug)]
struct Shape {
    w: u32,
    h: u32,
    /// VkFormat of the pictures
    fmt: u32,
}
/// The NGX feature for one picture size, and its pictures.
struct Made {
    shape: Shape,
    /// NVSDK_NGX_Handle*
    feature: usize,
    before: gpu::Img,
    after: gpu::Img,
    /// HDR: the scene as the game's composite reads it
    scene: gpu::Img,
}
struct Hdr {
    encode: gpu::Pipe,
    decode: gpu::Pipe,
    sampler: u64,
}
#[derive(Default)]
struct Nr {
    made: Option<Made>,
    /// a picture shape seen since this frame
    asked: Option<(Shape, u64)>,
    hdr: Option<Hdr>,
    last_frame: u64,
    last_cam: Option<Cam>,
    /// failures in a row, and when to try again after one
    fails: u32,
    retry_at: u64,
    frames: u64,
    missed: u64,
    /// no longer used by us, perhaps still by the GPU
    old: Vec<(u64, Instant, Made)>,
}
static NR: Mutex<Option<Nr>> = Mutex::new(None);

const GENERAL: u32 = 1;
const SRC: u32 = 6;
const DST: u32 = 7;
pub(super) const READ_ONLY: u32 = 5;
const RGBA16F: u32 = 97;
/// frames a new window size must stay before the feature is made for it (0.1 s of the game's time)
const SETTLE: u64 = 10;

/// Do inputs noted at frame `noted` belong to the picture made now? The present of the frame before may
/// come between the two (the game records a frame while the last one is presented).
fn fresh(noted: u64, now: u64) -> bool {
    noted == now || noted + 1 == now
}

impl Nr {
    fn failed(&mut self, what: &str) {
        self.fails += 1;
        self.retry_at = hud::FRAME_NO.load(Relaxed) + 300;
        log(&format!("NR: {what} (failure {} of 3)", self.fails));
        if self.fails >= 3 {
            die("it failed 3 times in a row");
        }
    }

    /// This frame's inputs if everything is ready for a picture of this shape; true = forget the
    /// earlier frames.
    fn begin(&mut self, v: &Vk, cmd: usize, core: &Core, shape: Shape) -> Option<(Inputs, bool)> {
        let frame = hud::FRAME_NO.load(Relaxed);
        if frame < self.retry_at || gpu::lost() {
            return None;
        }
        let Some((_, i)) = INPUTS.lock().ok()?.filter(|(f, _)| fresh(*f, frame)) else {
            self.missed += 1;
            self.last_frame = 0; // the next picture starts anew
            if self.missed == 1 || self.missed % 3000 == 0 {
                log(&format!("NR: no depth / motion vectors for this picture (a menu or loading screen): left as it is (#{})", self.missed));
            }
            return None;
        };
        if self.made.as_ref().is_none_or(|m| m.shape != shape) {
            match self.asked {
                Some((s, since)) if s == shape => {
                    if frame.wrapping_sub(since) < SETTLE {
                        return None;
                    }
                }
                _ => {
                    self.asked = Some((shape, frame));
                    return None;
                }
            }
            self.retire();
            self.made = make(v, cmd, core, shape);
            if self.made.is_none() {
                self.failed("the feature could not be made");
                return None;
            }
            self.last_frame = 0;
        }
        let cut = match (&self.last_cam, &i.cam) {
            (Some(a), Some(b)) => camera::is_cut(a, b),
            _ => false,
        };
        let reset = i.reset || cut || self.last_frame == 0 || frame > self.last_frame + 2;
        self.last_cam = i.cam.or(self.last_cam);
        self.last_frame = frame;
        Some((i, reset))
    }

    fn retire(&mut self) {
        if let Some(m) = self.made.take() {
            self.old.push((hud::FRAME_NO.load(Relaxed), Instant::now(), m));
        }
    }

    /// The result of `evaluate`: counted, and false = do not use the picture.
    fn done(&mut self, r: i32, shape: Shape, i: &Inputs) -> bool {
        if r != NGX_OK {
            self.last_frame = 0;
            self.failed(&format!("evaluating failed ({r:#x})"));
            return false;
        }
        self.fails = 0;
        self.frames += 1;
        if self.frames == 1 {
            log(&format!(
                "NR: DLSS 5 Neural Rendering runs: picture {}x{} format {}, depth {}x{} format {}, motion vectors {}x{} format {}, render size {}x{}",
                shape.w, shape.h, shape.fmt, i.depth.w, i.depth.h, i.depth.fmt, i.mv.w, i.mv.h, i.mv.fmt, i.rw, i.rh
            ));
        } else if self.frames == 120 || self.frames % 20_000 == 0 {
            log(&format!("NR: {} pictures done, {} without depth / motion vectors left as they were", self.frames, self.missed));
        }
        true
    }
}

fn make(v: &Vk, cmd: usize, core: &Core, shape: Shape) -> Option<Made> {
    let t = Instant::now();
    let mut m = Made { shape, feature: 0, before: Default::default(), after: Default::default(), scene: Default::default() };
    let image = || gpu::make_image(v, shape.w, shape.h, shape.fmt, 0x1 | 0x2 | 0x4 | 0x8); // copied from / to, sampled, storage
    let made = (|| {
        m.before = image()?;
        m.after = image()?;
        if shape.fmt == RGBA16F {
            m.scene = image()?;
        }
        let p = core.params;
        p.uint(c"CreationNodeMask", 1);
        p.uint(c"VisibilityNodeMask", 1);
        p.uint(c"DLSSNR.Width", shape.w);
        p.uint(c"DLSSNR.Height", shape.h);
        p.int(c"DLSSNR.Hint.Render.Preset", 2); // B, the light network, as NVIDIA uses it
        type F = unsafe extern "C" fn(usize, usize, u32, usize, *mut usize) -> i32;
        // SAFETY: documented signature (nvsdk_ngx_vk.h); the game's command buffer in recording state,
        // outside a render pass.
        let r = in_sl(|| unsafe { std::mem::transmute::<usize, F>(core.create)(v.dev, cmd, FEATURE, p.0, &mut m.feature) });
        if r != NGX_OK || m.feature == 0 {
            log(&format!("NR: making the feature for {}x{} -> {r:#x}", shape.w, shape.h));
            m.feature = 0;
            return None;
        }
        Some(())
    })();
    if made.is_none() {
        free(v, None, m); // nothing of it was used by the GPU
        return None;
    }
    log(&format!("NR: feature made for {}x{} format {} in {} ms", shape.w, shape.h, shape.fmt, t.elapsed().as_millis()));
    Some(m)
}

/// Only once the GPU is done with it.
fn free(v: &Vk, core: Option<&Core>, m: Made) {
    if let Some(core) = core.filter(|_| m.feature != 0) {
        // SAFETY: documented signature; a feature of ours, released once.
        let r = in_sl(|| unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(usize) -> i32>(core.release)(m.feature) });
        if r != NGX_OK {
            log(&format!("NR: releasing the feature -> {r:#x}"));
        }
    }
    for i in [m.before, m.after, m.scene] {
        gpu::free_image(v, i);
    }
}

/// After every present: frees what is no longer needed, all of it once this was switched off.
pub(super) fn on_present() {
    let Ok(mut g) = NR.try_lock() else { return };
    let Some(nr) = g.as_mut() else { return };
    if !on() {
        nr.retire();
    }
    let now = hud::FRAME_NO.load(Relaxed);
    if nr.old.first().is_some_and(|(f, t, _)| now >= f + 16 && t.elapsed().as_secs() >= 1) && !gpu::lost() {
        if let Some(v) = Vk::get() {
            let (_, _, m) = nr.old.remove(0);
            with_core(|c| free(v, Some(c), m));
        }
    }
}

/// The game destroys its device; NGX is closed already or about to be.
pub(super) fn device_gone() {
    if NR.lock().is_ok_and(|mut g| g.take().is_some()) {
        die("the game destroys its device");
    }
}

// ------------------------------------------------------------------ one picture
/// Can a shader read an image that is in this VkImageLayout?
fn readable(layout: u32) -> bool {
    matches!(layout, 1 | 4 | 5 | 1000117000 | 1000117001 | 1000241001 | 1000314000)
}
/// Aspect of a format for reading it, and for its barriers.
fn aspects(fmt: u32) -> (u32, u32) {
    match fmt {
        124..=126 => (2, 2),
        128..=130 => (2, 6),
        _ => (1, 1),
    }
}

/// Records the network: `before` -> `after`, both in GENERAL. The result of NGX.
fn evaluate(v: &Vk, cmd: usize, core: &Core, m: &Made, i: &Inputs, reset: bool) -> i32 {
    let Shape { w, h, fmt } = m.shape;
    let picture = |p: &gpu::Img, writable| NgxImage { view: p.view, image: p.image, range: [1, 0, 1, 0, 1], format: fmt, w, h, ty: 0, writable };
    let texture = |t: &Tex| NgxImage { view: t.view, image: t.img, range: [aspects(t.fmt).0, 0, 1, 0, 1], format: t.fmt, w: t.w, h: t.h, ty: 0, writable: false };
    let (color, output, depth, mv) = (picture(&m.before, false), picture(&m.after, true), texture(&i.depth), texture(&i.mv));
    // the game leaves both readable for its own passes; anything else is changed for our read only
    let layouts = [(&i.depth, tracked_layout(0, i.depth.img)), (&i.mv, tracked_layout(1, i.mv.img))];
    let odd = || layouts.iter().filter(|(_, l)| !readable(*l) && *l != 0);
    for (t, l) in odd() {
        gpu::barrier_of(v, cmd, t.img, aspects(t.fmt).1, *l, READ_ONLY, gpu::A_MEM_WRITE, gpu::A_SHADER_READ, gpu::ST_ALL, gpu::ST_COMPUTE, None);
    }
    let p = core.params;
    let of = |x: &NgxImage| x as *const NgxImage as *const c_void;
    p.ptr(c"DLSSNR.Color", of(&color));
    p.ptr(c"DLSSNR.Output", of(&output));
    p.ptr(c"DLSSNR.MVec", of(&mv));
    p.ptr(c"DLSSNR.Depth", of(&depth));
    p.ptr(c"DLSSNR.ControlMask", std::ptr::null());
    let (rw, rh) = (i.rw.min(i.depth.w).min(i.mv.w), i.rh.min(i.depth.h).min(i.mv.h));
    for (k, n) in [
        (c"DLSSNR.ColorSubrectWidth", w),
        (c"DLSSNR.ColorSubrectHeight", h),
        (c"DLSSNR.OutputSubrectWidth", w),
        (c"DLSSNR.OutputSubrectHeight", h),
        (c"DLSSNR.MVecSubrectWidth", rw),
        (c"DLSSNR.MVecSubrectHeight", rh),
        (c"DLSSNR.DepthSubrectWidth", rw),
        (c"DLSSNR.DepthSubrectHeight", rh),
        (c"DLSSNR.ColorSubrectBaseX", 0),
        (c"DLSSNR.ColorSubrectBaseY", 0),
        (c"DLSSNR.OutputSubrectBaseX", 0),
        (c"DLSSNR.OutputSubrectBaseY", 0),
        (c"DLSSNR.MVecSubrectBaseX", 0),
        (c"DLSSNR.MVecSubrectBaseY", 0),
        (c"DLSSNR.DepthSubrectBaseX", 0),
        (c"DLSSNR.DepthSubrectBaseY", 0),
        (c"DLSSNR.Reset", reset as u32),
        (c"DLSSNR.DepthInverted", 1),
        (c"DLSSNR.Enabled", 1),
        (c"DLSSNR.Style", MODEL.get()),
        (c"DLSSNR.UseAutoMask", AUTO_MASK.get()),
    ] {
        p.uint(k, n);
    }
    for (k, x) in [
        (c"DLSSNR.Intensity", INTENSITY.part()),
        (c"DLSSNR.LocalStructureStrength", STRUCTURE.part()),
        (c"DLSSNR.LocalToneStrength", TONE.part()),
        (c"DLSSNR.SkinStructureStrength", if AUTO_MASK.get() == 1 { CHARACTER.part() } else { 0.0 }),
        // the game's motion vectors are in parts of the picture, the network wants pixels
        (c"DLSSNR.MVecScaleX", rw as f32 * i.mvs[0]),
        (c"DLSSNR.MVecScaleY", rh as f32 * i.mvs[1]),
        (c"Jitter.Offset.X", i.jitter[0]),
        (c"Jitter.Offset.Y", i.jitter[1]),
    ] {
        p.float(k, x);
    }
    type F = unsafe extern "C" fn(usize, usize, usize, usize) -> i32;
    // SAFETY: documented signature (nvsdk_ngx_vk.h); the four images live until the call returns,
    // their Vulkan objects until this command buffer is done.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, F>(core.evaluate)(cmd, m.feature, p.0, 0) });
    for (t, l) in odd() {
        gpu::barrier_of(v, cmd, t.img, aspects(t.fmt).1, READ_ONLY, *l, gpu::A_SHADER_READ, gpu::A_MEM_READ | gpu::A_MEM_WRITE, gpu::ST_COMPUTE, gpu::ST_ALL, None);
    }
    r
}

/// The format our copies of a back buffer have, None = not a picture for the network.
fn copy_format(fmt: u32) -> Option<u32> {
    match fmt {
        37 | 43 => Some(37), // R8G8B8A8, UNORM and SRGB
        44 | 50 => Some(44), // B8G8R8A8
        _ => None,
    }
}

const RW: u32 = gpu::A_MEM_READ | gpu::A_MEM_WRITE;

/// SDR: reworks the back buffer `img` (in `layout`) in place. Called in front of the frame's first UI
/// pass, outside a render pass.
pub(super) fn sdr(cmd: usize, img: u64, layout: u32, w: u32, h: u32, fmt: u32) {
    let Some(fmt) = copy_format(fmt) else {
        die(&format!("back buffer format {fmt} is not supported"));
        return;
    };
    let shape = Shape { w, h, fmt };
    let (Some(v), Ok(mut g)) = (Vk::get(), NR.lock()) else { return };
    let nr = g.get_or_insert_with(Nr::default);
    with_core(|core| {
        let (i, reset) = nr.begin(v, cmd, core, shape)?;
        let m = nr.made.as_ref()?;
        let (all, transfer) = (gpu::ST_ALL, gpu::ST_TRANSFER);
        gpu::barrier(v, cmd, img, layout, SRC, gpu::A_MEM_WRITE, gpu::A_MEM_READ, all, transfer, None);
        // what our images held is not needed; earlier frames are done with them first
        gpu::barrier(v, cmd, m.before.image, 0, DST, 0, gpu::A_TRANSFER_WRITE, all, transfer, None);
        gpu::copy_image(v, cmd, img, m.before.image, w, h);
        // with the game's earlier writes to depth and motion vectors
        gpu::barrier(v, cmd, m.before.image, DST, GENERAL, gpu::A_TRANSFER_WRITE, gpu::A_MEM_READ, all, all, Some((gpu::A_MEM_WRITE, gpu::A_MEM_READ)));
        gpu::barrier(v, cmd, m.after.image, 0, GENERAL, 0, RW, all, all, None);
        let r = evaluate(v, cmd, core, m, &i, reset);
        let (before, after) = (m.before.image, m.after.image);
        // on a failure the picture goes back as it was
        let result = if nr.done(r, shape, &i) { after } else { before };
        gpu::barrier(v, cmd, result, GENERAL, SRC, gpu::A_MEM_WRITE, gpu::A_MEM_READ, all, transfer, None);
        gpu::barrier(v, cmd, img, SRC, DST, gpu::A_MEM_READ, gpu::A_TRANSFER_WRITE, transfer, transfer, None);
        gpu::copy_image(v, cmd, result, img, w, h);
        gpu::barrier(v, cmd, img, DST, layout, gpu::A_TRANSFER_WRITE, RW, transfer, all, None);
        Some(())
    });
}

/// What the game's HDR composite reads (hud.rs).
pub(super) struct Scene {
    /// its constants: buffer, offset
    pub constants: (u64, u64),
    pub view: u64,
    pub layout: u32,
}

static ENCODE_SPV: &[u8] = include_bytes!("../../shaders/nr_encode.spv");
static DECODE_SPV: &[u8] = include_bytes!("../../shaders/nr_decode.spv");
fn make_hdr(v: &Vk) -> Option<Hdr> {
    const SETS: u32 = 12;
    let (ubo, tex, img) = (gpu::DT_UNIFORM, gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE);
    Some(Hdr {
        encode: gpu::compute_pipeline(v, "Neural Rendering before", ENCODE_SPV, &[ubo, tex, img], 0, SETS)?,
        decode: gpu::compute_pipeline(v, "Neural Rendering after", DECODE_SPV, &[ubo, tex, tex, tex, img], 0, SETS)?,
        sampler: gpu::make_sampler(v, true)?,
    })
}
fn run(v: &Vk, cmd: usize, p: &mut gpu::Pipe, descs: &[Desc], w: u32, h: u32) {
    let set = p.sets[p.next % p.sets.len()];
    p.next += 1;
    gpu::write_set(v, set, descs);
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, p.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, usize), cmd, 1, p.layout, 0, 1, &set, 0, 0);
    vk!(v.dispatch, fn(usize, u32, u32, u32), cmd, w.div_ceil(8), h.div_ceil(8), 1);
}

/// HDR: the scene reworked, as the view of an image in READ_ONLY layout the composite can read in place
/// of its own (same encoding). Changes the command buffer's compute pipeline and set 0.
pub(super) fn hdr(cmd: usize, scene: &Scene, w: u32, h: u32) -> Option<u64> {
    let shape = Shape { w, h, fmt: RGBA16F };
    let v = Vk::get()?;
    let mut g = NR.lock().ok()?;
    let nr = g.get_or_insert_with(Nr::default);
    with_core(|core| {
        let (i, reset) = nr.begin(v, cmd, core, shape)?;
        if nr.hdr.is_none() {
            nr.hdr = make_hdr(v);
        }
        let Some(hdr) = nr.hdr.as_mut() else {
            die("its shaders could not be made");
            return None;
        };
        let m = nr.made.as_ref()?;
        let (ubo, tex, storage) = (gpu::DT_UNIFORM, gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE);
        let (all, compute) = (gpu::ST_ALL, gpu::ST_COMPUTE);
        let constants = || Desc::Buffer(0, ubo, scene.constants.0, scene.constants.1, 0x30);
        let input = || Desc::Image(1, tex, hdr.sampler, scene.view, scene.layout);
        // the game has the scene ready for its own compute shader; with its earlier writes to depth and
        // motion vectors
        gpu::barrier(v, cmd, m.before.image, 0, GENERAL, 0, gpu::A_SHADER_WRITE, all, all, Some((gpu::A_MEM_WRITE, gpu::A_MEM_READ)));
        run(v, cmd, &mut hdr.encode, &[constants(), input(), Desc::Image(2, storage, 0, m.before.view, GENERAL)], w, h);
        gpu::barrier(v, cmd, m.before.image, GENERAL, GENERAL, gpu::A_SHADER_WRITE, gpu::A_MEM_READ, compute, all, None);
        gpu::barrier(v, cmd, m.after.image, 0, GENERAL, 0, RW, all, all, None);
        let r = evaluate(v, cmd, core, m, &i, reset);
        gpu::barrier(v, cmd, m.after.image, GENERAL, GENERAL, gpu::A_MEM_WRITE, gpu::A_SHADER_READ, all, compute, None);
        if r == NGX_OK {
            gpu::barrier(v, cmd, m.scene.image, 0, GENERAL, 0, gpu::A_SHADER_WRITE, all, compute, None);
            let own = |b, i: &gpu::Img| Desc::Image(b, tex, hdr.sampler, i.view, GENERAL);
            run(v, cmd, &mut hdr.decode, &[constants(), input(), own(2, &m.before), own(3, &m.after), Desc::Image(4, storage, 0, m.scene.view, GENERAL)], w, h);
            gpu::barrier(v, cmd, m.scene.image, GENERAL, READ_ONLY, gpu::A_SHADER_WRITE, gpu::A_SHADER_READ, compute, compute, None);
        }
        let view = m.scene.view;
        nr.done(r, shape, &i).then_some(view)
    })
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_from_the_ini() {
        let s = Setting::new("nr_tone", 30, 100);
        for (txt, want) in [("nr_tone=55", 55), ("nr_tone = 40 %", 40), ("nr_tone=101", 30), ("nr_tone=x", 30), ("nr_tones=5", 30), ("", 30), ("a=1\r\nnr_tone=0\r\n", 0)] {
            s.read(txt);
            assert_eq!(s.get(), want, "{txt}");
        }
    }

    #[test]
    fn cards_the_file_runs_on() {
        use crate::gpu::Family::*;
        assert_eq!([Other, Turing, Ampere, Ada, Native].map(|f| fits(f, 0x1b0)), [false, false, false, false, true]);
        assert_eq!([Other, Turing, Ampere, Ada, Native].map(|f| fits(f, 0x190)), [false, false, false, true, true]);
        // a DLL with one section (0x1000 in memory, 0x200 in the file) and two exports
        let mut b = vec![0u8; 0x400];
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(60, &0x40u32.to_le_bytes());
        put(0x40, b"PE\0\0");
        put(0x46, &1u16.to_le_bytes());
        put(0x54, &240u16.to_le_bytes());
        put(0x58, &0x20bu16.to_le_bytes());
        put(0x58 + 112, &0x1000u32.to_le_bytes());
        for (at, v) in [(12, 0x1000u32), (16, 0x200), (20, 0x200)] {
            put(0x58 + 240 + at, &v.to_le_bytes());
        }
        for (at, v) in [(24, 2u32), (28, 0x1040), (32, 0x1050), (36, 0x1060), (0x40, 0x1100), (0x44, 0x1110), (0x50, 0x1080), (0x54, 0x1090)] {
            put(0x200 + at, &v.to_le_bytes());
        }
        put(0x260, &[1, 0, 0, 0]); // the names' functions are the second and the first
        put(0x280, b"Another\0");
        put(0x290, b"NVSDK_NGX_GetGPUArchitecture\0");
        put(0x300, &[0xb8, 0x90, 1, 0, 0, 0xc3]);
        assert_eq!(declared_arch(&mut std::io::Cursor::new(&b)), Some(0x190));
        b[0x305] = 0x90;
        assert_eq!(declared_arch(&mut std::io::Cursor::new(&b)), None);
        assert_eq!(declared_arch(&mut std::io::Cursor::new(&b[..0x100])), None);
        // NVIDIA's own file, where it was downloaded
        if let Ok(mut f) = std::fs::File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("third_party").join(FILE)) {
            assert_eq!(declared_arch(&mut f), Some(RTX_50));
        }
    }

    #[test]
    fn menu_row() {
        assert_eq!(row_for(false, true, 1, false), Row::None);
        assert_eq!(row_for(true, false, 0, false), Row::FileMissing);
        assert_eq!(row_for(true, true, 0, false), Row::Ready);
        assert_eq!(row_for(true, true, 1, false), Row::Ready);
        assert_eq!(row_for(true, true, 2, true), Row::Unsupported);
        assert_eq!(row_for(true, true, 1, true), Row::Failed);
    }

    #[test]
    fn inputs_of_the_frame() {
        assert!(fresh(7, 7) && fresh(6, 7) && !fresh(5, 7) && !fresh(8, 7));
    }

    #[test]
    fn layouts_and_formats() {
        assert!(readable(5) && readable(1) && readable(4) && !readable(2) && !readable(3) && !readable(7));
        assert_eq!((aspects(126), aspects(130), aspects(100), aspects(83)), ((2, 2), (2, 6), (1, 1), (1, 1)));
        assert_eq!((copy_format(44), copy_format(43), copy_format(64)), (Some(44), Some(37), None));
    }
}
