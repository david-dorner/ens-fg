//! Frame generation: NVIDIA DLSS Frame Generation through Streamline, or AMD FidelityFX frame
//! generation (fg/fsr.rs) on graphics cards without DLSS-G. The menu offers Off / DLSS FG /
//! FSR FG (only what this GPU can do) and, for DLSS FG, the multiplier.
//!
//! What the game does not do by itself and this module adds:
//!   * Reflex/PCL frame markers + frame tokens (wrapped vkQueuePresentKHR, render thread)
//!   * common constants (camera matrices) and depth / motion-vector tags, once per frame, from
//!     the inputs game.rs captures at the game's upscaler call (every anti-aliasing mode)
//!   * the multiplier (menu / hotkey, default F10), automatically off whenever the frame had no
//!     usable inputs (menus, loading) and around swap-chain re-creation
//!   * HUD-less colour + UI tags (fg/hud.rs) and the FPS overlay (fg/overlay.rs)
//!   * Vulkan image facts SL needs for tagging (usage / flags / mips / layers from
//!     vkCreateImage, current layout from the game's pipeline barriers)
//!
//! Safety: every wrapper always calls the real function and returns its result; everything
//! this module adds runs inside catch_unwind and only reads game memory through safe_read.
//! Repeated Streamline errors switch FG off for the rest of the session (game keeps running).
use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

pub mod camera;
pub mod diag;
pub mod fsr;
mod gpu;
mod hud;
pub mod realsc;
mod reflex;
pub mod overlay;

// ------------------------------------------------------------------ config
pub struct FgCfg {
    pub enabled: bool,
    pub hotkey: i32,
    /// backend at start: 0 = off, 1 = DLSS FG, 2 = FSR FG
    pub start_backend: u32,
    /// DLSS FG multiplier at start: 2..6
    pub start_mult: u32,
    /// FSR frame generation may be offered (extra queues, AMD DLLs)
    pub fsr: bool,
    pub tag_copy: bool,
    pub cam_delay: bool,
    pub reflex: bool,
    /// VSync setting before frame generation forced it off, restored when FG goes Off
    /// (0 = was off; newer game builds have more than one "on" value)
    pub vsync_before: u32,
    /// the game's Reflex setting was Off before frame generation switched it On
    pub reflex_was_off: bool,
    /// FPS overlay shown at start / its toggle key
    pub overlay: bool,
    pub overlay_hotkey: i32,
    /// hud-less + UI images for frame generation (fg_hud_tags=0: none, e.g. for a mod that draws
    /// its own UI after the game's composite)
    pub hud_tags: bool,
    /// hidden test switch (camera::test_disturb)
    pub test_pause: bool,
}
pub static CFG: OnceLock<FgCfg> = OnceLock::new();
fn cfg() -> &'static FgCfg {
    CFG.get_or_init(|| FgCfg { enabled: false, hotkey: 0x79, start_backend: 0, start_mult: 2, fsr: false, tag_copy: false, cam_delay: false, reflex: true, vsync_before: 0, reflex_was_off: false, overlay: false, overlay_hotkey: 0x78, hud_tags: true, test_pause: false })
}
pub fn test_pause() -> bool {
    cfg().test_pause
}
pub fn read_fg_cfg(txt: &str) -> FgCfg {
    let get = |k: &str| txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == k).map(|(_, v)| v.trim().to_string());
    let b = |k: &str, d: bool| get(k).map(|v| v == "1").unwrap_or(d);
    let key = |k: &str, d: i32| {
        get(k)
            .and_then(|v| {
                let v = v.trim_start_matches("0x").trim_start_matches("0X");
                i32::from_str_radix(v, 16).ok()
            })
            .filter(|k| (1..=0xfe).contains(k))
            .unwrap_or(d)
    };
    let hotkey = key("fg_hotkey", 0x79);
    // fg_mode used to be "1 = off, 2..6"; now it is only the DLSS multiplier and fg_backend says
    // which frame generation is on (lib.rs derives fg_backend for old ini files)
    let mode: Option<u32> = get("fg_mode").and_then(|v| v.trim_end_matches(['x', 'X']).parse().ok()).filter(|m| (1..=6).contains(m));
    let start_backend = get("fg_backend").and_then(|v| v.parse().ok()).filter(|b| *b <= 2).unwrap_or(if mode.unwrap_or(1) > 1 || b("fg_start_on", false) { 1 } else { 0 });
    FgCfg {
        enabled: b("frame_generation", true),
        hotkey,
        start_backend,
        start_mult: mode.unwrap_or(2).max(2),
        fsr: b("fsr", true),
        tag_copy: b("fg_tag_copy", false),
        cam_delay: b("fg_cam_delay", false),
        reflex: b("fg_reflex", true),
        vsync_before: get("fg_vsync_before").and_then(|v| v.parse().ok()).filter(|v| *v <= 2).unwrap_or(0),
        reflex_was_off: b("fg_reflex_was_off", false),
        overlay: b("overlay", false),
        overlay_hotkey: key("overlay_hotkey", 0x78),
        hud_tags: b("fg_hud_tags", true),
        test_pause: b("fg_test_pause", false),
    }
}

// ------------------------------------------------------------------ SL structs (2.14.16)
#[repr(C)]
#[derive(Clone, Copy)]
struct Base {
    next: usize,
    ty: StructType,
    version: usize,
}
const fn base(ty: StructType, version: usize) -> Base {
    Base { next: 0, ty, version }
}
const G_RESOURCE: StructType = StructType { d1: 0x3a9d70cf, d2: 0x2418, d3: 0x4b72, d4: [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61] };
const G_TAG: StructType = StructType { d1: 0x4c6a5aad, d2: 0xb445, d3: 0x496c, d4: [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53] };
const G_VIEWPORT: StructType = StructType { d1: 0x171b6435, d2: 0x9b3c, d3: 0x4fc8, d4: [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4] };
const G_CONSTS: StructType = StructType { d1: 0xdcd35ad7, d2: 0x4e4a, d3: 0x4bad, d4: [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe] };
const G_DLSSG_OPT: StructType = StructType { d1: 0xfac5f1cb, d2: 0x2dfd, d3: 0x4f36, d4: [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5] };
const G_DLSSG_STATE: StructType = StructType { d1: 0xcc8ac8e1, d2: 0xa179, d3: 0x44f5, d4: [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61] };
const G_REFLEX_OPT: StructType = StructType { d1: 0xf03af81a, d2: 0x6d0b, d3: 0x4902, d4: [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34] };

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    b: Base,
    ty: u8, // eTex2d = 0
    native: u64,
    memory: usize,
    view: u64,
    state: u32,
    width: u32,
    height: u32,
    native_format: u32,
    mip_levels: u32,
    array_layers: u32,
    gpu_va: u64,
    flags: u32,
    usage: u32,
    internal_flags: u16,
    reserved: u16,
}
impl Default for Resource {
    fn default() -> Self {
        // SAFETY: plain-old-data (integers, StructType, u8) -> all-zero is valid.
        unsafe { std::mem::zeroed() }
    }
}
#[repr(C)]
#[derive(Clone, Copy)]
struct ResourceTag {
    b: Base,
    resource: *const Resource,
    ty: u32,
    lifecycle: u32,
    extent: [u32; 4], // top, left, width, height
}
#[repr(C)]
struct ViewportHandle {
    b: Base,
    value: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Constants {
    b: Base,
    view_to_clip: [f32; 16],
    clip_to_view: [f32; 16],
    clip_to_lens_clip: [f32; 16],
    clip_to_prev_clip: [f32; 16],
    prev_clip_to_clip: [f32; 16],
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    pinhole: [f32; 2],
    pos: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    fwd: [f32; 3],
    near: f32,
    far: f32,
    fov: f32,
    aspect: f32,
    mv_invalid: f32,
    depth_inverted: u8,
    camera_motion_included: u8,
    motion_vectors_3d: u8,
    reset: u8,
    ortho: u8,
    mv_dilated: u8,
    mv_jittered: u8,
    min_rel_depth_sep: f32,
}
#[repr(C)]
struct DlssgOptions {
    b: Base,
    mode: u32,
    num_frames: u32,
    flags: u32,
    dyn_w: u32,
    dyn_h: u32,
    num_back_buffers: u32,
    mvec_depth_w: u32,
    mvec_depth_h: u32,
    color_w: u32,
    color_h: u32,
    color_fmt: u32,
    mvec_fmt: u32,
    depth_fmt: u32,
    hudless_fmt: u32,
    ui_fmt: u32,
    on_error: usize,
    b_reserved15: u8,
    queue_parallelism: u32,
    ui_recomposition: u8,
    dyn_target_fps: f32,
}
#[repr(C)]
struct DlssgState {
    b: Base,
    vram: u64,
    status: u32,
    min_wh: u32,
    frames_presented: u32,
    frames_max: u32,
    b_reserved4: u8,
    vsync_ok: u8,
    fence: usize,
    fence_value: u64,
    dyn_mfg: u8,
}
#[repr(C)]
struct ReflexOptions {
    b: Base,
    mode: u32,
    frame_limit_us: u32,
    use_markers: u8,
    virtual_key: u16,
    id_thread: u32,
}
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 112);
    assert!(std::mem::size_of::<ResourceTag>() == 64);
    assert!(std::mem::size_of::<ViewportHandle>() == 40);
    assert!(std::mem::size_of::<Constants>() == 456);
    assert!(std::mem::offset_of!(Constants, jitter) == 352);
    assert!(std::mem::offset_of!(Constants, pos) == 376);
    assert!(std::mem::offset_of!(Constants, mv_invalid) == 440);
    assert!(std::mem::offset_of!(Constants, depth_inverted) == 444);
    assert!(std::mem::offset_of!(Constants, min_rel_depth_sep) == 452);
    assert!(std::mem::size_of::<DlssgOptions>() == 120);
    assert!(std::mem::offset_of!(DlssgOptions, on_error) == 96);
    assert!(std::mem::offset_of!(DlssgOptions, queue_parallelism) == 108);
    assert!(std::mem::offset_of!(DlssgOptions, dyn_target_fps) == 116);
    assert!(std::mem::offset_of!(DlssgState, fence) == 64);
    assert!(std::mem::size_of::<ReflexOptions>() == 48);
    assert!(std::mem::offset_of!(Resource, native) == 40);
    assert!(std::mem::offset_of!(Resource, state) == 64);
    assert!(std::mem::offset_of!(Resource, gpu_va) == 88);
    assert!(std::mem::offset_of!(Resource, internal_flags) == 104);
};

const BUF_DEPTH: u32 = 0;
const BUF_MVEC: u32 = 1;
const BUF_HUDLESS: u32 = 2;
const BUF_UI: u32 = 23;
const FLAG_MENU_DETECTION: u32 = 1 << 4;
/// eRetainResourcesWhenOff: "off" only pauses. Without it Streamline frees the DLSS-G feature and
/// builds it again at the next "on": a freeze of about 0.3 s after every menu.
const FLAG_RETAIN: u32 = 1 << 3;
const LIFE_ONLY_VALID_NOW: u32 = 0;
const LIFE_VALID_UNTIL_PRESENT: u32 = 1;
const PCL_SIM_START: u32 = 0;
const PCL_SIM_END: u32 = 1;
const PCL_RENDER_START: u32 = 2;
const PCL_RENDER_END: u32 = 3;
const PCL_PRESENT_START: u32 = 4;
const PCL_PRESENT_END: u32 = 5;

// ------------------------------------------------------------------ SL functions
type FnToken = unsafe extern "C" fn(*mut usize, *const u32) -> i32;
type FnSetTag = unsafe extern "C" fn(usize, *const ViewportHandle, *const ResourceTag, u32, usize) -> i32;
type FnSetConsts = unsafe extern "C" fn(*const Constants, usize, *const ViewportHandle) -> i32;
type FnGetFeat = unsafe extern "C" fn(u32, *const c_char, *mut usize) -> i32;
type FnSleep = unsafe extern "C" fn(usize) -> i32;
type FnReflexOpt = unsafe extern "C" fn(*const ReflexOptions) -> i32;
type FnMarker = unsafe extern "C" fn(u32, usize) -> i32;
type FnDlssgSet = unsafe extern "C" fn(*const ViewportHandle, *const DlssgOptions) -> i32;
type FnDlssgState = unsafe extern "C" fn(*const ViewportHandle, *mut DlssgState, *const DlssgOptions) -> i32;

struct Sl {
    token: FnToken,
    set_tag: FnSetTag,
    set_consts: FnSetConsts,
    sleep: Option<FnSleep>,
    reflex_opt: Option<FnReflexOpt>,
    marker: Option<FnMarker>,
    dlssg_set: Option<FnDlssgSet>,
    dlssg_state: Option<FnDlssgState>,
}
/// Interposer module, set by lib.rs once slInit succeeded.
pub static SL_MODULE: AtomicUsize = AtomicUsize::new(0);
static SL_FUNCS: OnceLock<Option<Sl>> = OnceLock::new();

/// Runs `f` with DEPTH raised so anything Streamline resolves through our exports meanwhile
/// goes to the real loader.
fn in_sl<R>(f: impl FnOnce() -> R) -> R {
    DEPTH.with(|d| d.set(d.get() + 1));
    let r = f();
    DEPTH.with(|d| d.set(d.get() - 1));
    r
}

fn sl() -> Option<&'static Sl> {
    if SL_DOWN.load(SeqCst) {
        return None;
    }
    SL_FUNCS
        .get_or_init(|| {
            let m = SL_MODULE.load(SeqCst) as HMODULE;
            let (t, st, sc, gf) = (proc(m, "slGetNewFrameToken"), proc(m, "slSetTagForFrame"), proc(m, "slSetConstants"), proc(m, "slGetFeatureFunction"));
            if t == 0 || st == 0 || sc == 0 || gf == 0 {
                log(&format!("FG: Streamline core functions missing (token={t:#x} tag={st:#x} consts={sc:#x} feat={gf:#x}) -> FG unavailable"));
                return None;
            }
            // SAFETY: documented sl.interposer exports with these signatures.
            let gf: FnGetFeat = unsafe { std::mem::transmute(gf) };
            let feat = |f: u32, n: &CStr| -> usize {
                let mut p = 0usize;
                let r = in_sl(|| unsafe { gf(f, n.as_ptr(), &mut p) });
                log(&format!("FG: slGetFeatureFunction({f}, {}) -> {r} {p:#x}", n.to_string_lossy()));
                if r == 0 { p } else { 0 }
            };
            let sleep = feat(K_FEATURE_REFLEX, c"slReflexSleep");
            let ropt = feat(K_FEATURE_REFLEX, c"slReflexSetOptions");
            let marker = feat(K_FEATURE_PCL, c"slPCLSetMarker");
            let dset = feat(K_FEATURE_DLSS_G, c"slDLSSGSetOptions");
            let dstate = feat(K_FEATURE_DLSS_G, c"slDLSSGGetState");
            // SAFETY (all transmutes below): non-zero pointers returned by slGetFeatureFunction
            // for exactly these documented function names / signatures.
            Some(Sl {
                token: unsafe { std::mem::transmute::<usize, FnToken>(t) },
                set_tag: unsafe { std::mem::transmute::<usize, FnSetTag>(st) },
                set_consts: unsafe { std::mem::transmute::<usize, FnSetConsts>(sc) },
                sleep: (sleep != 0).then(|| unsafe { std::mem::transmute::<usize, FnSleep>(sleep) }),
                reflex_opt: (ropt != 0).then(|| unsafe { std::mem::transmute::<usize, FnReflexOpt>(ropt) }),
                marker: (marker != 0).then(|| unsafe { std::mem::transmute::<usize, FnMarker>(marker) }),
                dlssg_set: (dset != 0).then(|| unsafe { std::mem::transmute::<usize, FnDlssgSet>(dset) }),
                dlssg_state: (dstate != 0).then(|| unsafe { std::mem::transmute::<usize, FnDlssgState>(dstate) }),
            })
        })
        .as_ref()
}

const VP: ViewportHandle = ViewportHandle { b: base(G_VIEWPORT, 1), value: 0 };

// ------------------------------------------------------------------ per-frame state
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Cam {
    pub pos: [i64; 3],
    pub q: [f32; 4],
    fov: f32,
    aspect: f32,
    near: f32,
    far: f32,
}
#[derive(Default)]
struct Frame {
    token: usize,
    n: u64,
    sim_end_sent: bool,
    evals_this_frame: u32,
    eval_streak: u32,
    /// backend the hotkey toggles back to (1 = DLSS, 2 = FSR)
    last_backend: u32,
    /// generated frames currently set in Streamline (0 = off)
    cur_frames: u32,
    /// DLSS-G is only paused (a menu): Streamline still holds its resources
    kept: bool,
    /// Streamline may hold a DLSS-G feature: set by an accepted "on", cleared only when it has
    /// certainly been released (a present after "off, released", or slFreeResources)
    loaded: bool,
    /// the options last accepted were "off, released": Streamline releases at its next present
    releasing: bool,
    /// Streamline refused "off": not sent again before this frame
    off_retry_at: u64,
    /// effective_backend() at the last present
    seen_backend: u32,
    caps_done: bool,
    resume_wait: u32,
    key_was_down: bool,
    okey_was_down: bool,
    prev_cam: Option<Cam>,
    delayed_cam: Option<Cam>,
    /// camera of the last frame with usable inputs, DLSS and FSR (for camera cuts)
    last_cam: Option<Cam>,
    last_rw: u32,
    last_rh: u32,
    errors: u32,
    dead: bool,
    state_check_in: u32,
    last_logged_rc: (i32, i32),
    detail_logged: u32,
    res: [Resource; 2],
    hud_res: [Resource; 2],
    hud_frame: u64,
    tags_set: u64,
    /// DLSSGOptions flags last sent to Streamline (re-sent when they change)
    sent_flags: u32,
    /// Streamline reported a DLSS-G error status this many times
    status_errors: u32,
    /// resume_wait runs because of this DLSS-G status
    status_wait: Option<u32>,
}
// SAFETY: plain data; raw pointers inside are never dereferenced by us.
unsafe impl Send for Frame {}
static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
/// Set once FG is wired up (wrappers handed out + SL usable); checked cheaply in hot paths.
static ACTIVE: AtomicBool = AtomicBool::new(false);
const MAX_ERRORS: u32 = 200;
/// swap-chain image format (from vkCreateSwapchainKHR)
static SWAP_FMT: AtomicU32 = AtomicU32::new(0);
fn swap_format() -> u32 {
    SWAP_FMT.load(Relaxed)
}

fn with_frame<R>(f: impl FnOnce(&mut Frame, &Sl) -> R) -> Option<R> {
    let s = sl()?;
    let mut g = FRAME.lock().ok()?;
    // Streamline may have been shut down while this thread waited for the lock
    if SL_DOWN.load(SeqCst) {
        return None;
    }
    let fr = g.get_or_insert_with(|| Frame { last_backend: cfg().start_backend.max(1), ..Default::default() });
    if fr.dead {
        return None;
    }
    Some(f(fr, s))
}

fn ensure_token(fr: &mut Frame, s: &Sl) -> bool {
    if fr.token == 0 {
        let mut t = 0usize;
        let r = in_sl(|| unsafe { (s.token)(&mut t, std::ptr::null()) });
        if r != 0 || t == 0 {
            note_err(fr, "slGetNewFrameToken", r);
            return false;
        }
        fr.token = t;
    }
    true
}
fn marker(fr: &Frame, s: &Sl, m: u32) {
    if let (Some(f), true) = (s.marker, fr.token != 0 && reflex::mod_drives()) {
        // SAFETY: valid token from slGetNewFrameToken; documented signature.
        in_sl(|| unsafe { f(m, fr.token) });
    }
}
fn note_err(fr: &mut Frame, what: &str, r: i32) {
    fr.errors += 1;
    if fr.errors <= 20 || fr.errors % 100 == 0 {
        log(&format!("FG: {what} failed -> sl::Result {r} (error #{})", fr.errors));
    }
    if fr.errors >= MAX_ERRORS && !fr.dead {
        fr.dead = true;
        log("FG: too many Streamline errors -> frame generation switched off for this session (game continues normally)");
        set_mode_raw(fr, 0, false);
    }
}

/// DLSSGOptions flags while DLSS-G is on: menu detection only while the UI buffer is tagged, and
/// not while the unlocker's check counts frames (a detected menu would look like a failure).
/// The retain flag is needed here too: Streamline itself switches a frame without constants off.
fn wanted_flags(fr: &Frame, frames: u32) -> u32 {
    let tagged = fr.hud_frame + 2 >= fr.n && fr.hud_frame > 0;
    option_flags(tagged && !mfg::unverified(frames), true)
}
fn option_flags(menu_detection: bool, keep: bool) -> u32 {
    (if menu_detection { FLAG_MENU_DETECTION } else { 0 }) | (if keep { FLAG_RETAIN } else { 0 })
}

/// What to send Streamline this frame: Some((generated frames, keep)) or None (nothing new).
/// `want` = what the user asked for, `should` = what can run now. A pause (menu, map) keeps the
/// resources; when DLSS FG is no longer wanted they are released, also if it was paused already
/// (the setting is usually changed inside a menu).
fn mode_change(cur: u32, kept: bool, want: u32, should: u32) -> Option<(u32, bool)> {
    if should != cur {
        Some((should, want > 0))
    } else if should == 0 && want == 0 && kept {
        Some((0, false))
    } else {
        None
    }
}

/// `keep` (only for frames = 0): true = pause, false = Streamline releases DLSS-G's resources at
/// its next present. Before a swap-chain re-creation it must be false: Streamline does not notice
/// a changed image format and would go on with resources made for the old one.
fn set_mode_raw(fr: &mut Frame, frames: u32, keep: bool) {
    let on = frames > 0;
    if on && fr.dead {
        return;
    }
    let Some(s) = sl() else { return };
    let Some(f) = s.dlssg_set else { return };
    let flags = if on { wanted_flags(fr, frames) } else { option_flags(false, keep) };
    let o = DlssgOptions {
        b: base(G_DLSSG_OPT, 5),
        mode: on as u32,
        num_frames: frames.max(1),
        flags,
        dyn_w: 0,
        dyn_h: 0,
        num_back_buffers: 0,
        mvec_depth_w: 0,
        mvec_depth_h: 0,
        color_w: 0,
        color_h: 0,
        // all formats filled in: left at 0 (VK_FORMAT_UNDEFINED) Streamline logged
        // "Cannot have undefined format" ~8x per frame while FG was on (run 2026-12-09 05:06)
        color_fmt: SWAP_FMT.load(Relaxed),
        mvec_fmt: fr.res[1].native_format,
        depth_fmt: fr.res[0].native_format,
        hudless_fmt: SWAP_FMT.load(Relaxed),
        ui_fmt: 37, // R8G8B8A8_UNORM
        on_error: 0,
        b_reserved15: 2,
        queue_parallelism: 0,
        ui_recomposition: 0,
        dyn_target_fps: 0.0,
    };
    mfg::before_options(frames);
    // SAFETY: documented signature; options struct outlives the call.
    let r = in_sl(|| unsafe { f(&VP, &o) });
    // eWarnOutOfVRAM (39): Streamline has applied the options, it only warns
    let ok = r == 0 || r == 39;
    log(&format!("FG: slDLSSGSetOptions(mode={}, generated frames {frames}) -> {r} at frame {}", if on { "ON" } else if keep { "off, paused" } else { "off, released" }, fr.n));
    // a refused release is not sent again every frame; a refused "on" changes nothing
    if !on {
        fr.kept = keep && ok;
        fr.releasing = !keep && ok;
        if !ok {
            fr.off_retry_at = fr.n + 60;
            fr.errors += 10;
        }
    } else if ok {
        fr.kept = false;
        fr.releasing = false;
        fr.loaded = true;
    }
    if ok {
        fr.cur_frames = frames;
        fr.sent_flags = flags;
        if on {
            fr.state_check_in = 30;
            mfg::options_accepted(frames);
        } else {
            mfg::options_off();
        }
    } else if on {
        mfg::unmark();
        fr.errors += 10;
    }
}

/// A present went through Streamline: a release asked for before it has happened now. (Not through
/// with_frame: also counts once frame generation is switched off for the session.)
fn note_streamline_present() {
    if let Ok(mut g) = FRAME.lock() {
        if let Some(fr) = g.as_mut().filter(|fr| fr.releasing) {
            fr.releasing = false;
            fr.loaded = false;
        }
    }
}

/// Releases DLSS-G now if Streamline still holds it (it only does so by itself at a present, and
/// there is none after a pause when the game quits). Must happen while the game's device and NGX
/// still exist: the game closes NGX before its device, and Streamline would then release a
/// feature that is gone. Only called when no frame is in flight on the game's side.
fn release_dlssg(why: &str) {
    let Ok(mut g) = FRAME.lock() else { return };
    let Some(fr) = g.as_mut().filter(|fr| fr.loaded) else { return };
    if SL_DOWN.load(SeqCst) || crate::DEVICE.load(SeqCst) == 0 {
        return;
    }
    let f = proc(SL_MODULE.load(SeqCst) as HMODULE, "slFreeResources");
    let (Some(v), true) = (gpu::Vk::get(), f != 0) else {
        log("FG: DLSS-G cannot be released early (slFreeResources or Vulkan functions missing)");
        return;
    };
    let t = std::time::Instant::now();
    let idle = gpu::vk!(v.wait_idle, fn(usize) -> i32, v.dev);
    if idle != 0 {
        log(&format!("FG: DLSS-G not released early: vkDeviceWaitIdle -> {idle}"));
        return;
    }
    if fr.cur_frames > 0 || fr.kept {
        set_mode_raw(fr, 0, false);
    }
    // SAFETY: documented sl.interposer export, sl::Result slFreeResources(Feature, const
    // ViewportHandle&); the device is alive and idle.
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(u32, *const ViewportHandle) -> i32>(f)(K_FEATURE_DLSS_G, &VP) });
    log(&format!("FG: DLSS-G released ({why}): slFreeResources -> {r} (0 = eOk), {} ms, frame {}", t.elapsed().as_millis(), fr.n));
    if r == 0 {
        fr.loaded = false;
        fr.kept = false;
        fr.releasing = false;
        fr.cur_frames = 0;
    }
}

fn log_state(fr: &Frame, s: &Sl) {
    let Some(f) = s.dlssg_state else { return };
    // SAFETY: zeroed POD with header filled; SL writes into it.
    let mut st: DlssgState = unsafe { std::mem::zeroed() };
    st.b = base(G_DLSSG_STATE, 4);
    let r = in_sl(|| unsafe { f(&VP, &mut st, std::ptr::null()) });
    log(&format!(
        "FG: state rc={r} status={:#x} presented/frame={} max={} minWH={} vram={}MB vsyncOK={} (frame {})",
        st.status, st.frames_presented, st.frames_max, st.min_wh, st.vram >> 20, st.vsync_ok, fr.n
    ));
}

/// DLSS-G reports an error, or the swap-chain is below its minimum size: (status, min size).
/// None = fine (or not known).
fn dlssg_problem(s: &Sl) -> Option<(u32, u32)> {
    let f = s.dlssg_state?;
    // SAFETY: zeroed POD with header filled; SL writes into it.
    let mut st: DlssgState = unsafe { std::mem::zeroed() };
    st.b = base(G_DLSSG_STATE, 4);
    let r = in_sl(|| unsafe { f(&VP, &mut st, std::ptr::null()) });
    if r != 0 {
        return None;
    }
    let small = swap_size().is_some_and(|(w, h)| st.min_wh > 0 && w.min(h) < st.min_wh);
    (st.status != 0 || small).then_some((st.status, st.min_wh))
}

/// The window is about to change (the driver said the swap-chain no longer fits it): DLSS-G
/// goes off now, before the game re-creates the swap-chain (DLSS-G guide: off before any resize,
/// minimise or fullscreen change), and stays off until the new swap-chain is settled.
fn pause_for_window(why: &str, suboptimal: bool) {
    // SUBOPTIMAL alone does not force a re-create: a game that keeps presenting through it would
    // otherwise never get frame generation back. Paused at most once per 300 frames for it.
    static LAST_SUBOPTIMAL: AtomicU64 = AtomicU64::new(0);
    let _ = catch_unwind(|| {
        with_frame(|fr, _| {
            if suboptimal {
                let last = LAST_SUBOPTIMAL.load(Relaxed);
                if last != 0 && fr.n < last + 300 {
                    return;
                }
                LAST_SUBOPTIMAL.store(fr.n.max(1), Relaxed);
            }
            if fr.cur_frames > 0 || fr.kept {
                log(&format!("FG: {why} -> frame generation off until the swap-chain is re-created"));
                set_mode_raw(fr, 0, false);
            }
            fr.resume_wait = fr.resume_wait.max(30);
        })
    });
}

/// Frames Streamline presented since the last call (once per game frame -> per frame).
fn frames_presented(s: &Sl) -> Option<u32> {
    let f = s.dlssg_state?;
    // SAFETY: zeroed POD with header filled; SL writes into it.
    let mut st: DlssgState = unsafe { std::mem::zeroed() };
    st.b = base(G_DLSSG_STATE, 4);
    let r = in_sl(|| unsafe { f(&VP, &mut st, std::ptr::null()) });
    (r == 0 && st.frames_presented > 0).then_some(st.frames_presented)
}

// ------------------------------------------------------------------ capabilities + requested mode
/// VkPhysicalDevice the game created its device on (set by lib.rs vkCreateDevice wrapper).
pub static PHYS_DEV: AtomicUsize = AtomicUsize::new(0);
/// 0 = not yet known, 1 = DLSS-G supported on this GPU/driver, 2 = not supported
pub static CAP_SUPPORTED: AtomicU32 = AtomicU32::new(0);
/// highest multiplier this GPU allows (numFramesToGenerateMax + 1), capped at 6; 0 = unknown
pub static CAP_MAX_MULT: AtomicU32 = AtomicU32::new(0);
/// DLSS FG multiplier the user asked for (menu / ini): 2..6 (0 = not set yet: ini value)
pub static REQUESTED_MULT: AtomicU32 = AtomicU32::new(0);
/// frame generation the user asked for: 0 = off, 1 = DLSS FG, 2 = FSR FG (u32::MAX = ini value)
pub static REQUESTED_BACKEND: AtomicU32 = AtomicU32::new(u32::MAX);

#[repr(C)]
struct AdapterInfo {
    b: Base,
    luid: usize,
    luid_size: u32,
    vk_physical_device: usize,
}
const G_ADAPTER: StructType = StructType { d1: 0x0677315f, d2: 0xa746, d3: 0x4492, d4: [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4] };

fn query_caps(s: &Sl) {
    let m = SL_MODULE.load(SeqCst) as HMODULE;
    let f = proc(m, "slIsFeatureSupported");
    let pd = PHYS_DEV.load(SeqCst);
    if mfg::active() {
        log(&format!("FG: MFG-Unlocker companion: {}", mfg::status()));
    }
    let supported = if f != 0 && pd != 0 {
        type F = unsafe extern "C" fn(u32, *const AdapterInfo) -> i32;
        let ai = AdapterInfo { b: base(G_ADAPTER, 1), luid: 0, luid_size: 0, vk_physical_device: pd };
        // SAFETY: documented sl.interposer export; struct outlives the call.
        let r = in_sl(|| unsafe { std::mem::transmute::<usize, F>(f)(K_FEATURE_DLSS_G, &ai) });
        log(&format!("FG: slIsFeatureSupported(DLSS-G, physical device {pd:#x}) -> {r} (0 = supported)"));
        r == 0
    } else {
        log(&format!("FG: cannot ask Streamline for support (fn {f:#x}, physical device {pd:#x}); trusting slDLSSGGetState"));
        true
    };
    let mut max_mult = 0;
    if let (true, Some(gs)) = (supported, s.dlssg_state) {
        // SAFETY: zeroed POD with header filled; SL writes into it.
        let mut st: DlssgState = unsafe { std::mem::zeroed() };
        st.b = base(G_DLSSG_STATE, 4);
        let r = in_sl(|| unsafe { gs(&VP, &mut st, std::ptr::null()) });
        if r == 0 {
            max_mult = (st.frames_max + 1).clamp(1, 6);
        }
        log(&format!("FG: capabilities: numFramesToGenerateMax={} -> multipliers up to {max_mult}x (rc {r}), vsync with FG supported={}", st.frames_max, st.vsync_ok == 1));
    }
    if mfg::active() {
        log(&format!("FG: {:?} with MFG-Unlocker: DLSS FG offered now={} up to {}x (Streamline reports {max_mult}x)", crate::gpu::game_family(), supported && !mfg::locked(), mfg::limit(max_mult)));
    }
    CAP_MAX_MULT.store(if supported { max_mult.max(2) } else { 1 }, SeqCst);
    CAP_SUPPORTED.store(if supported { 1 } else { 2 }, SeqCst);
    if !supported {
        if mfg::active() {
            log("FG: Streamline still reports DLSS Frame Generation unsupported after the MFG-Unlocker companion loaded -> option locked; check the MFG-Unlocker adapter, startup and provider log lines");
        } else {
            log("FG: this GPU/driver does not support DLSS Frame Generation (needs GeForce RTX 40 series or newer, or RTX 20 / 30 with MFG-Unlocker loaded) -> option locked");
        }
    }
}

/// Streamline's maximum again (only ever raised). `frames_max` does not reset on a query, but the
/// presented count does: at most every 300 frames, and only with MFG-Unlocker.
fn refresh_max(s: &Sl) {
    let Some(f) = s.dlssg_state else { return };
    // SAFETY: zeroed POD with header filled; SL writes into it.
    let mut st: DlssgState = unsafe { std::mem::zeroed() };
    st.b = base(G_DLSSG_STATE, 4);
    if in_sl(|| unsafe { f(&VP, &mut st, std::ptr::null()) }) != 0 {
        return;
    }
    let max = (st.frames_max.min(5) + 1).max(2);
    if max > CAP_MAX_MULT.load(Relaxed) {
        CAP_MAX_MULT.store(max, SeqCst);
        log(&format!("FG: Streamline now reports up to {max}x"));
    }
}

/// Highest multiplier to offer now: Streamline's, limited by the unlocker's menu switch on RTX 20 - 40.
pub fn max_mult() -> u32 {
    mfg::limit(CAP_MAX_MULT.load(Relaxed))
}

/// DLSS FG generated frames for this frame (0 = DLSS FG off).
fn effective_frames() -> u32 {
    if effective_backend() != 1 {
        return 0;
    }
    let max = max_mult().max(2);
    dlss_mult().clamp(2, max) - 1
}

/// Frame generation the user asked for (0 = off, 1 = DLSS FG, 2 = FSR FG).
pub fn requested_backend() -> u32 {
    match REQUESTED_BACKEND.load(Relaxed) {
        u32::MAX => cfg().start_backend,
        b => b,
    }
}
/// DLSS FG is possible on this GPU / FSR FG is possible in this session.
pub fn dlss_available() -> bool {
    enabled() && CAP_SUPPORTED.load(Relaxed) == 1 && !mfg::locked()
}
pub fn fsr_available() -> bool {
    enabled() && cfg().fsr && fsr::available()
}
/// The requested backend if this GPU / session can do it, otherwise 0 (off).
pub fn effective_backend() -> u32 {
    match requested_backend() {
        1 if dlss_available() => 1,
        2 if fsr_available() => 2,
        _ => 0,
    }
}
/// Set the requested backend (0 = off, 1 = DLSS FG, 2 = FSR FG) and remember it in the ini.
pub fn request_backend(b: u32) {
    let b = b.min(2);
    if REQUESTED_BACKEND.swap(b, SeqCst) != b {
        set_ini("fg_backend", &b.to_string(), "# frame generation: 0 = off, 1 = DLSS FG (GeForce RTX), 2 = FSR FG (most graphics cards) (set by the graphics menu / hotkey)");
    }
}
/// DLSS FG multiplier asked for (2..6).
pub fn dlss_mult() -> u32 {
    match REQUESTED_MULT.load(Relaxed) {
        0 => cfg().start_mult,
        m => m,
    }
    .clamp(2, 6)
}
/// Set the DLSS FG multiplier (2..6) and remember it in the ini.
pub fn request_mult(m: u32) {
    let m = m.clamp(2, 6);
    if REQUESTED_MULT.swap(m, SeqCst) != m {
        set_ini("fg_mode", &m.to_string(), "# DLSS frame generation multiplier: 2..6 = 2x..6x (set by the graphics menu)");
    }
}
pub fn enabled() -> bool {
    cfg().enabled && SL_MODULE.load(Relaxed) != 0
}
/// DLSS FG selected (Vulkan DLSS FG has no VSync: the menu locks VSync Off while it is on).
fn fg_selected() -> bool {
    effective_backend() == 1
}

pub enum VsyncAction {
    PassThrough,
    Lock,
    /// write this value back once
    Restore(u32),
}
static VSYNC_BEFORE: OnceLock<AtomicU32> = OnceLock::new();
fn vsync_before() -> &'static AtomicU32 {
    VSYNC_BEFORE.get_or_init(|| AtomicU32::new(cfg().vsync_before))
}
/// Decides what the VSync menu row does this UI frame (`cur` = the game's current value).
pub fn vsync_action(cur: u32) -> VsyncAction {
    if fg_selected() {
        if (1..=2).contains(&cur) && vsync_before().compare_exchange(0, cur, SeqCst, SeqCst).is_ok() {
            log("FG: VSync was on -> switched off and locked while frame generation is on (restored when it is Off)");
            set_ini("fg_vsync_before", &cur.to_string(), "# VSync setting before frame generation locked it (restored automatically)");
        }
        VsyncAction::Lock
    } else {
        match vsync_before().swap(0, SeqCst) {
            0 => VsyncAction::PassThrough,
            v => {
                log("FG: frame generation Off -> VSync restored");
                set_ini("fg_vsync_before", "0", "");
                VsyncAction::Restore(v)
            }
        }
    }
}

pub enum ReflexRow {
    PassThrough,
    /// frame generation on: the mod runs Reflex, so "Off" is not offered
    NoOff,
    /// frame generation went Off: put the user's "Off" back once
    RestoreOff,
}
static REFLEX_WAS_OFF: OnceLock<AtomicBool> = OnceLock::new();
/// Decides what the NVIDIA Reflex menu row does this UI frame (`cur` = the game's current value:
/// 0 Off, 1 On, 2 On + Boost).
pub fn reflex_row(cur: u32) -> ReflexRow {
    let was_off = REFLEX_WAS_OFF.get_or_init(|| AtomicBool::new(cfg().reflex_was_off));
    if enabled() && cfg().reflex && effective_backend() != 0 {
        if cur == 0 && !was_off.swap(true, SeqCst) {
            log("FG: Reflex was off -> switched on while frame generation is on (restored when it is Off)");
            set_ini("fg_reflex_was_off", "1", "# the game's Reflex was off before frame generation switched it on (restored automatically)");
        }
        ReflexRow::NoOff
    } else if was_off.swap(false, SeqCst) {
        set_ini("fg_reflex_was_off", "0", "");
        // anything but the plain "On" we set is the user's own later choice and stays
        if cur != 1 {
            return ReflexRow::PassThrough;
        }
        log("FG: frame generation Off -> Reflex back to Off");
        ReflexRow::RestoreOff
    } else {
        ReflexRow::PassThrough
    }
}

pub(crate) fn set_ini(key: &str, value: &str, comment: &str) {
    let p = dirs().1.join("ens-fg.ini");
    // called from the menu and the present path: one read-change-write at a time
    static WRITING: Mutex<()> = Mutex::new(());
    let _one = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let txt = match crate::read_ini(&p) {
        Ok((t, _)) => t,
        Err(e) => {
            // never replace a file that could not be read: every other setting would be lost
            log(&format!("ens-fg.ini cannot be read ({e}): {key}={value} not saved"));
            return;
        }
    };
    let mut found = false;
    let mut out: Vec<String> = txt
        .lines()
        .map(|l| {
            if l.split_once('=').map(|(k, _)| k.trim() == key).unwrap_or(false) {
                found = true;
                format!("{key}={value}")
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        if !comment.is_empty() {
            out.push(comment.into());
        }
        out.push(format!("{key}={value}"));
    }
    let _ = std::fs::write(&p, out.join("\r\n") + "\r\n");
}

pub(crate) fn foreground_is_ours() -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetForegroundWindow() -> usize;
        fn GetWindowThreadProcessId(w: usize, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
    }
    let mut pid = 0u32;
    // SAFETY: plain queries.
    unsafe {
        let w = GetForegroundWindow();
        w != 0 && GetWindowThreadProcessId(w, &mut pid) != 0 && pid == GetCurrentProcessId()
    }
}
fn key_down(vk: i32) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(vk: i32) -> i16;
    }
    // SAFETY: plain query.
    (unsafe { GetAsyncKeyState(vk) } as u16 & 0x8000) != 0
}
/// Our hotkeys are plain key presses: with Shift / Ctrl / Alt held the key belongs to something
/// else (another mod's or overlay's shortcut, Alt+F4 ...).
fn hotkey_down(vk: i32) -> bool {
    let modifier = |k: i32| matches!(k, 0x10..=0x12 | 0xa0..=0xa5);
    key_down(vk) && (modifier(vk) || ![0x10, 0x11, 0x12].iter().any(|m| key_down(*m)))
}

fn pre_present() {
    with_frame(|fr, s| {
        reflex::sync(s);
        if !ensure_token(fr, s) {
            return;
        }
        begin_render_markers(fr, s);
        // the upscaler runs on this thread before this present, so everything queued belongs to
        // this frame: its first (main) view is used and the rest dropped. Consuming only one per
        // present let a single extra entry put every later frame one frame behind for good
        // (previous frame's camera with this frame's depth / motion vectors).
        let queued = QUEUE.lock().ok().and_then(|mut q| {
            let first = q.pop_front();
            if !q.is_empty() {
                static EXTRA: AtomicU32 = AtomicU32::new(0);
                let n = EXTRA.fetch_add(1, Relaxed);
                if n < 5 || n % 1000 == 0 {
                    log(&format!("FG: {} more upscaler input(s) this frame ignored (only the first is used; #{})", q.len(), n + 1));
                }
                q.clear();
            }
            first
        });
        if let Some(inp) = queued {
            if fsr::active() {
                fsr_stash(fr, &inp);
            } else {
                submit(fr, s, &inp, 0, "upscaler hook");
            }
        }
        // hud-less / UI were tagged before but not in the last frames (HUD replay / SDR copy missed,
        // HUD separation off): set them to null so Streamline never reads an older UI image. A single
        // missed frame is left alone: switching the tags off and on every few frames (a frame
        // where the composite was recorded on another thread, a loading hitch) makes the HUD of
        // generated frames flicker; the tagged images stay valid (the game reuses them).
        if !fsr::active() && fr.hud_frame > 0 && fr.hud_frame + 2 < fr.n {
            null_hud_tags(fr, s);
        }
        marker(fr, s, PCL_RENDER_END);
        // hotkey (edge), only while the game window has focus
        if !fr.caps_done {
            fr.caps_done = true;
            query_caps(s);
        }
        let down = hotkey_down(cfg().hotkey);
        if down && !fr.key_was_down && foreground_is_ours() {
            let cur = effective_backend();
            if cur != 0 {
                fr.last_backend = cur;
                request_backend(0);
                log("FG: hotkey -> off");
            } else {
                // back to the last one used, else whatever this GPU can do (DLSS first)
                let next = [fr.last_backend, 1, 2].into_iter().find(|b| (*b == 1 && dlss_available()) || (*b == 2 && fsr_available()));
                match next {
                    None => log("FG: hotkey ignored: no frame generation available on this graphics card / session"),
                    Some(1) if crate::game::game_vsync() == Some(true) => {
                        log("FG: hotkey ignored: VSync is on in the game settings (turn it off, or pick DLSS FG in the menu, which does that)")
                    }
                    Some(b) => {
                        request_backend(b);
                        log(&format!("FG: hotkey -> {}", if b == 1 { "DLSS FG" } else { "FSR FG" }));
                    }
                }
            }
        }
        fr.key_was_down = down;
        let odown = hotkey_down(cfg().overlay_hotkey);
        if odown && !fr.okey_was_down && foreground_is_ours() {
            let on = !overlay::visible();
            overlay::init(on);
            overlay::reset();
            set_ini("overlay", if on { "1" } else { "0" }, "# FPS overlay (game fps / shown fps), toggled with overlay_hotkey");
            log(&format!("OVERLAY: {}", if on { "on" } else { "off" }));
        }
        fr.okey_was_down = odown;
        // Streamline's count resets on every query: asked once per frame for all who need it
        let checking = fr.cur_frames > 0 && mfg::checking();
        let presented = if fr.cur_frames > 0 && (checking || overlay::visible()) { frames_presented(s) } else { None };
        if checking {
            // on failure max_mult() / dlss_available() change: the wanted state follows below
            mfg::check(foreground_is_ours(), presented);
        }
        // with MFG-Unlocker: its higher maximum can appear after the first query
        if fr.n % 300 == 0 && fr.n <= 6000 && CAP_SUPPORTED.load(Relaxed) == 1 && CAP_MAX_MULT.load(Relaxed) < 6 && mfg::may_raise_limit() {
            refresh_max(s);
        }
        if overlay::visible() {
            let shown = if fr.cur_frames > 0 {
                presented
            } else if fsr::active() {
                fsr::shown()
            } else {
                None
            };
            overlay::on_frame(shown);
        }
        // automatic gating: FG only while the game evaluates DLSS every frame
        let miss = diag::take_miss();
        let miss = (fr.evals_this_frame == 0).then_some(miss);
        if fr.evals_this_frame > 0 {
            fr.eval_streak = fr.eval_streak.saturating_add(1);
        } else {
            fr.eval_streak = 0;
        }
        if fr.resume_wait > 0 {
            fr.resume_wait -= 1;
        }
        if fr.resume_wait == 0 {
            fr.status_wait = None;
        }
        let miss = miss.or_else(|| fr.status_wait.map(diag::Miss::Status));
        // switched on just now: a few frames for the hud-less image, which is not made while it is off
        let backend = effective_backend();
        if backend != 0 && fr.seen_backend == 0 {
            fr.resume_wait = fr.resume_wait.max(3);
        }
        fr.seen_backend = backend;
        // too many errors during this very present: it must not be switched on again
        let want = if fr.dead { 0 } else { effective_frames() };
        // never while the FidelityFX swap-chain is still the game's (switching FSR -> DLSS):
        // Streamline does not present it, and the re-create right after switches DLSS-G off again
        let ready = fr.eval_streak >= 3 && fr.resume_wait == 0 && fr.tags_set > 0 && !fsr::active();
        let should = if ready { want } else { 0 };
        // FSR FG: same gating (inputs every frame, not right after a swap-chain re-creation)
        let fsr_on = effective_backend() == 2 && fsr::active() && fr.eval_streak >= 3 && fr.resume_wait == 0;
        fsr::set_generate(fsr_on);
        diag::state(should > 0 || fsr_on, !fr.dead && (want > 0 || (backend == 2 && fsr::active())), miss.as_ref(), fr.resume_wait, (backend != 2).then_some(fr.kept));
        if let Some((frames, keep)) = mode_change(fr.cur_frames, fr.kept, want, should) {
            if frames > 0 || fr.n >= fr.off_retry_at {
                set_mode_raw(fr, frames, keep);
            }
        }
        // menu detection needs the UI buffer: the flags follow whether it is tagged
        if fr.cur_frames > 0 && wanted_flags(fr, fr.cur_frames) != fr.sent_flags {
            let n = fr.cur_frames;
            set_mode_raw(fr, n, true);
        }
        // DLSS-G guide: a status other than OK (or a swap-chain below its minimum size) means
        // DLSS-G must be off. Checked every 60 frames once it has run 30 frames; off for 600.
        if fr.cur_frames > 0 && fr.state_check_in == 0 && fr.n % 60 == 0 {
            if let Some((status, min_wh)) = dlssg_problem(s) {
                fr.status_errors += 1;
                if fr.status_errors <= 10 || fr.status_errors % 100 == 0 {
                    log(&format!(
                        "FG: Streamline reports DLSS-G status {status:#x} (minimum size {min_wh}, swap-chain {:?}) -> frame generation off for 600 frames (#{})",
                        swap_size(),
                        fr.status_errors
                    ));
                }
                set_mode_raw(fr, 0, false);
                fr.resume_wait = 600;
                fr.status_wait = Some(status);
            }
        }
        if fr.cur_frames > 0 && fr.state_check_in > 0 {
            fr.state_check_in -= 1;
            if fr.state_check_in == 0 {
                log_state(fr, s);
            }
        }
        if fr.cur_frames > 0 && fr.n % 3600 == 0 {
            log_state(fr, s);
        }
        marker(fr, s, PCL_PRESENT_START);
    });
}

fn post_present() {
    let _ = catch_unwind(diag::list_mods_later);
    hud::on_present();
    // are our game hooks still reached? (another mod may hook the same calls later)
    let _ = catch_unwind(crate::patch::watch);
    with_frame(|fr, s| {
        marker(fr, s, PCL_PRESENT_END);
        fr.n += 1;
        fr.evals_this_frame = 0;
        fr.sim_end_sent = false;
        fr.token = 0;
        if !ensure_token(fr, s) {
            return;
        }
        reflex::sync(s);
        if let Some(f) = s.sleep.filter(|_| reflex::mod_drives()) {
            // SAFETY: valid token; documented signature.
            let t = std::time::Instant::now();
            let r = in_sl(|| unsafe { f(fr.token) });
            diag::note_sleep(t.elapsed());
            if r != 0 && fr.n < 5 {
                log(&format!("FG: slReflexSleep -> {r}"));
            }
        }
        marker(fr, s, PCL_SIM_START);
    });
}

// ------------------------------------------------------------------ matrices (row-vector, row-major)
type M = [[f64; 4]; 4];
fn mul(a: &M, b: &M) -> M {
    let mut r = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    r
}
fn inverse(m: &M) -> Option<M> {
    let mut a = *m;
    let mut inv: M = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    for c in 0..4 {
        let p = (c..4).max_by(|&x, &y| a[x][c].abs().total_cmp(&a[y][c].abs()))?;
        if a[p][c].abs() < 1e-12 {
            return None;
        }
        a.swap(c, p);
        inv.swap(c, p);
        let d = a[c][c];
        for j in 0..4 {
            a[c][j] /= d;
            inv[c][j] /= d;
        }
        for r in 0..4 {
            if r != c {
                let f = a[r][c];
                if f != 0.0 {
                    for j in 0..4 {
                        a[r][j] -= f * a[c][j];
                        inv[r][j] -= f * inv[c][j];
                    }
                }
            }
        }
    }
    Some(inv)
}
fn flat(m: &M) -> [f32; 16] {
    let mut o = [0f32; 16];
    for i in 0..4 {
        for j in 0..4 {
            o[i * 4 + j] = m[i][j] as f32;
        }
    }
    o
}
/// (right, up, forward) world axes of quaternion q = (x, y, z, w)
fn axes(q: [f32; 4]) -> [[f64; 3]; 3] {
    let n = (q.iter().map(|v| (*v as f64).powi(2)).sum::<f64>()).sqrt().max(1e-9);
    let (x, y, z, w) = (q[0] as f64 / n, q[1] as f64 / n, q[2] as f64 / n, q[3] as f64 / n);
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y + w * z), 2.0 * (x * z - w * y)],
        [2.0 * (x * y - w * z), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z + w * x)],
        [2.0 * (x * z + w * y), 2.0 * (y * z - w * x), 1.0 - 2.0 * (x * x + y * y)],
    ]
}
/// camera-relative world -> view: V[i][j] = axis_j[i]
fn view_rot(ax: &[[f64; 3]; 3]) -> M {
    let mut v = [[0.0; 4]; 4];
    for i in 0..3 {
        for j in 0..3 {
            v[i][j] = ax[j][i];
        }
    }
    v[3][3] = 1.0;
    v
}
/// reverse-Z infinite projection, row-vector: clip = (x f/a, y f, near, z)
fn proj(c: &Cam) -> M {
    let f = 1.0 / (c.fov as f64 * 0.5).tan();
    [[f / c.aspect as f64, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [0.0, 0.0, c.near as f64, 0.0]]
}
fn transpose(m: &M) -> M {
    let mut r = [[0.0; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            r[i][j] = m[j][i];
        }
    }
    r
}

fn build_constants(cur: &Cam, prev: &Cam, jitter: [f32; 2], mvs: [f32; 2], reset: bool) -> Option<Constants> {
    const K: f64 = 1.0 / 4294967296.0;
    let ac = axes(cur.q);
    let ap = axes(prev.q);
    let pc = proj(cur);
    let pp = proj(prev);
    let vc = view_rot(&ac);
    let vp = view_rot(&ap);
    // camera-centred: previous camera position relative to the current one, in metres
    let d: Vec<f64> = (0..3).map(|i| prev.pos[i].wrapping_sub(cur.pos[i]) as f64 * K).collect();
    let mut t = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    t[3][0] = -d[0];
    t[3][1] = -d[1];
    t[3][2] = -d[2];
    let clip_to_view = inverse(&pc)?;
    let view_to_view_prev = mul(&mul(&transpose(&vc), &t), &vp);
    let clip_to_prev = mul(&mul(&clip_to_view, &view_to_view_prev), &pp);
    let prev_to_clip = inverse(&clip_to_prev)?;
    let id = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let v3 = |a: [f64; 3]| [a[0] as f32, a[1] as f32, a[2] as f32];
    Some(Constants {
        b: base(G_CONSTS, 2),
        view_to_clip: flat(&pc),
        clip_to_view: flat(&clip_to_view),
        clip_to_lens_clip: flat(&id),
        clip_to_prev_clip: flat(&clip_to_prev),
        prev_clip_to_clip: flat(&prev_to_clip),
        jitter,
        mvec_scale: mvs,
        pinhole: [0.0, 0.0],
        pos: [(cur.pos[0] as f64 * K) as f32, (cur.pos[1] as f64 * K) as f32, (cur.pos[2] as f64 * K) as f32],
        up: v3(ac[1]),
        right: v3(ac[0]),
        fwd: v3(ac[2]),
        near: cur.near,
        far: cur.far,
        fov: cur.fov,
        aspect: cur.aspect,
        mv_invalid: 3.402_823_5e38,
        depth_inverted: 1,
        camera_motion_included: 1,
        motion_vectors_3d: 0,
        reset: reset as u8,
        ortho: 0,
        mv_dilated: 0,
        mv_jittered: 0,
        min_rel_depth_sep: 40.0,
    })
}

// ------------------------------------------------------------------ image facts
#[derive(Clone, Copy)]
struct ImgInfo {
    flags: u32,
    format: u32,
    w: u32,
    h: u32,
    mips: u32,
    layers: u32,
    usage: u32,
}
static IMAGES: Mutex<Option<HashMap<u64, ImgInfo>>> = Mutex::new(None);
/// images whose layout we follow (depth, motion vectors) and their last barrier layout
static WATCH: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static LAYOUT: [AtomicU32; 2] = [AtomicU32::new(u32::MAX), AtomicU32::new(u32::MAX)];

fn note_barrier_image(image: u64, new_layout: u32) {
    for i in 0..2 {
        if image != 0 && WATCH[i].load(Relaxed) == image {
            LAYOUT[i].store(new_layout, Relaxed);
        }
    }
}

// ------------------------------------------------------------------ wrappers
const W_PRESENT: usize = 0;
const W_CREATE_IMAGE: usize = 1;
const W_DESTROY_IMAGE: usize = 2;
const W_BARRIER: usize = 3;
const W_BARRIER2: usize = 4;
const W_BARRIER2KHR: usize = 5;
const W_CREATE_SWAPCHAIN: usize = 6;
const W_DESTROY_DEVICE: usize = 7;
const W_ACQUIRE: usize = 8;
const W_GET_IMAGES: usize = 9;
const W_DESTROY_SWAPCHAIN: usize = 10;
const W_GET_QUEUE: usize = 11;
const W_GET_QUEUE2: usize = 12;
const W_WAIT_PRESENT2: usize = 13;
const W_WAIT_PRESENT: usize = 14;
const W_SET_HDR: usize = 15;
const W_DESTROY_SURFACE: usize = 16;
static ORIG: [AtomicUsize; 17] = [const { AtomicUsize::new(0) }; 17];
const VK_SUBOPTIMAL_KHR: i32 = 1000001003;
const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1000001004;

/// Called for every function Streamline resolves for the game: returns our wrapper for the few
/// we need (remembering Streamline's function), otherwise `r` unchanged.
pub fn wrap(name: &str, r: Pfn) -> Pfn {
    if r == 0 || !cfg().enabled || SL_MODULE.load(Relaxed) == 0 {
        return r;
    }
    if crate::in_own_module(r) {
        static LOGGED: AtomicU32 = AtomicU32::new(0);
        if LOGGED.fetch_add(1, Relaxed) < 8 {
            log(&format!("FG: {name} resolved to a function of this mod itself ({r:#x}): not wrapped again"));
        }
        return r;
    }
    if let Some(w) = hud::wrap(name, r) {
        return w;
    }
    if let Some(w) = reflex::wrap(name, r) {
        return w;
    }
    let (slot, w) = match name {
        "vkQueuePresentKHR" => (W_PRESENT, w_present as *const () as usize),
        "vkCreateImage" => (W_CREATE_IMAGE, w_create_image as *const () as usize),
        "vkDestroyImage" => (W_DESTROY_IMAGE, w_destroy_image as *const () as usize),
        "vkCmdPipelineBarrier" => (W_BARRIER, w_barrier as *const () as usize),
        "vkCmdPipelineBarrier2" => (W_BARRIER2, w_barrier2 as *const () as usize),
        "vkCmdPipelineBarrier2KHR" => (W_BARRIER2KHR, w_barrier2khr as *const () as usize),
        "vkCreateSwapchainKHR" => (W_CREATE_SWAPCHAIN, w_create_swapchain as *const () as usize),
        "vkDestroyDevice" => (W_DESTROY_DEVICE, w_destroy_device as *const () as usize),
        // swap-chain functions: FidelityFX's replacements while the swap-chain is a FSR one
        "vkAcquireNextImageKHR" => (W_ACQUIRE, w_acquire as *const () as usize),
        "vkGetSwapchainImagesKHR" => (W_GET_IMAGES, w_get_images as *const () as usize),
        "vkDestroySwapchainKHR" => (W_DESTROY_SWAPCHAIN, w_destroy_swapchain as *const () as usize),
        "vkGetDeviceQueue" => (W_GET_QUEUE, w_get_queue as *const () as usize),
        "vkGetDeviceQueue2" => (W_GET_QUEUE2, w_get_queue2 as *const () as usize),
        "vkWaitForPresent2KHR" => (W_WAIT_PRESENT2, w_wait_present2 as *const () as usize),
        "vkWaitForPresentKHR" => (W_WAIT_PRESENT, w_wait_present as *const () as usize),
        "vkSetHdrMetadataEXT" => (W_SET_HDR, w_set_hdr as *const () as usize),
        "vkDestroySurfaceKHR" => (W_DESTROY_SURFACE, w_destroy_surface as *const () as usize),
        _ => return r,
    };
    if r == w {
        return r;
    }
    ORIG[slot].store(r, SeqCst);
    if slot == W_PRESENT {
        ACTIVE.store(true, SeqCst);
    }
    if verbose() {
        log(&format!("FG: wrapping {name} (Streamline fn {r:#x})"));
    }
    w
}

fn orig(slot: usize) -> usize {
    ORIG[slot].load(Acquire)
}

/// Set once Streamline has been shut down: nothing may call into it afterwards.
static SL_DOWN: AtomicBool = AtomicBool::new(false);

/// slShutdown, while the game's device still exists (NVIDIA: "call slShutdown() before
/// destroying devices"). Without it the DLSS FG plugin releases its GPU objects when the process
/// unloads it, long after the device is gone, and the driver crashes on every exit.
fn shutdown_streamline(dev: usize) {
    // only for the device the game renders with (the one it made swap-chains on)
    if dev != crate::DEVICE.load(SeqCst) || SWAP_FMT.load(SeqCst) == 0 {
        return;
    }
    let f = proc(SL_MODULE.load(SeqCst) as HMODULE, "slShutdown");
    if f == 0 {
        log("FG: slShutdown not found");
        return;
    }
    diag::summary();
    // held across the call so no other thread is inside a Streamline function meanwhile
    let frame = FRAME.lock();
    if SL_DOWN.swap(true, SeqCst) {
        return;
    }
    ACTIVE.store(false, SeqCst);
    if frame.as_ref().is_ok_and(|g| g.as_ref().is_some_and(|fr| fr.loaded)) {
        log("FG: DLSS-G is still loaded at shutdown");
    }
    log("FG: the game destroys its device: shutting Streamline down first");
    // SAFETY: documented sl.interposer export, sl::Result slShutdown().
    let r = in_sl(|| unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> i32>(f)() });
    log(&format!("FG: slShutdown -> {r} (0 = eOk)"));
}

/// The game destroys its device only on an orderly shutdown (never after a crash): a session
/// that ends this way is not a crash, even if it lasted less than the guard's 15 s.
unsafe extern "system" fn w_destroy_device(dev: usize, alloc: *const c_void) {
    let game_dev = crate::DEVICE.load(SeqCst);
    if dev == 0 || (game_dev != 0 && dev != game_dev) {
        // not the game's device (a tool's): nothing of ours is on it
        // SAFETY: Streamline's vkDestroyDevice, original arguments.
        return unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void)>(orig(W_DESTROY_DEVICE))(dev, alloc) };
    }
    let _ = catch_unwind(crate::guard_clean_exit);
    let _ = catch_unwind(|| flush_deferred("the game destroys its device"));
    // a FidelityFX swap-chain still alive (the game did not destroy it): it goes first
    if fsr::active() {
        fsr::teardown(dev, "the game destroys its device");
    }
    let _ = catch_unwind(|| fsr::flush_retired("the game destroys its device"));
    let _ = catch_unwind(|| shutdown_streamline(dev));
    // handle values of this device are meaningless from now on (and may come back on a new one)
    let _ = catch_unwind(|| {
        if let Ok(mut g) = LIVE_SC.lock() {
            g.clear();
        }
        if let Ok(mut g) = DEAD.lock() {
            g.clear();
        }
        realsc::forget_device(dev);
    });
    // SAFETY: Streamline's vkDestroyDevice, original arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void)>(orig(W_DESTROY_DEVICE))(dev, alloc) };
    // a later device of the game is the game's device again
    crate::DEVICE.store(0, SeqCst);
}

/// A present of the game's frame: one of the swap-chains the game made through us (or a
/// FidelityFX one, or one we destroyed for it). Anything else (a tool's window presenting
/// through the same function) is not a game frame and is passed on untouched.
fn game_present(sc: u64) -> bool {
    sc != 0 && (swapchain_alive(sc) || is_dead(sc) || catch_unwind(|| fsr::owns(sc)).unwrap_or(false) || LIVE_SC.lock().map(|g| g.is_empty()).unwrap_or(true))
}

unsafe extern "system" fn w_present(queue: usize, info: *const c_void) -> i32 {
    // VkPresentInfoKHR: swapchainCount @0x20, pSwapchains @0x28
    let sc = safe_read_u64(info as usize + 0x28).and_then(|p| safe_read_u64(p as usize)).unwrap_or(0);
    if !game_present(sc) {
        // SAFETY: Streamline's vkQueuePresentKHR, original arguments.
        return unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void) -> i32>(orig(W_PRESENT))(queue, info) };
    }
    let begin = std::time::Instant::now();
    let _ = catch_unwind(pre_present);
    let _ = catch_unwind(|| fsr::note_present_queue(queue));
    let call = std::time::Instant::now();
    let mut through_sl = false;
    let r = if is_dead(sc) {
        note_dead_use("vkQueuePresentKHR", sc);
        VK_ERROR_OUT_OF_DATE_KHR
    } else if catch_unwind(|| fsr::owns(sc)).unwrap_or(false) {
        // a FidelityFX swap-chain must never reach Streamline / the driver
        match catch_unwind(|| fsr::present(queue, info, sc)) {
            Ok(Some(r)) => r,
            _ => {
                fsr::fail("present failed");
                VK_ERROR_OUT_OF_DATE_KHR
            }
        }
    } else {
        through_sl = true;
        // SAFETY: Streamline's vkQueuePresentKHR (non-zero: stored before the wrapper is handed out).
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void) -> i32>(orig(W_PRESENT))(queue, info) }
    };
    let called = std::time::Instant::now();
    if through_sl && (r == 0 || r == VK_SUBOPTIMAL_KHR) {
        let _ = catch_unwind(note_streamline_present);
    }
    let _ = catch_unwind(post_present);
    note_window_change("vkQueuePresentKHR", r);
    let _ = catch_unwind(|| diag::frame_end(begin, call, called));
    r
}

// ------------------------------------------------------------------ swap-chain routing (FSR)
/// swap-chains we destroyed ourselves while switching backends; the game still destroys them
/// later, which must then do nothing
static DEAD: Mutex<Vec<u64>> = Mutex::new(Vec::new());
fn dead_take(sc: u64) -> bool {
    let Ok(mut g) = DEAD.lock() else { return false };
    match g.iter().position(|d| *d == sc) {
        Some(i) => {
            g.remove(i);
            true
        }
        None => false,
    }
}
/// `sc` is a swap-chain we destroyed for the game (it must never reach Streamline / the driver).
fn is_dead(sc: u64) -> bool {
    sc != 0 && DEAD.lock().map(|g| g.contains(&sc)).unwrap_or(false)
}
/// A new swap-chain got this handle value (drivers reuse them): an older DEAD entry with the
/// same value would make the game's later destroy of the NEW one a no-op (window stays busy).
fn dead_forget(h: u64) {
    if let Ok(mut g) = DEAD.lock() {
        let n = g.len();
        g.retain(|&x| x != h);
        if g.len() != n {
            log(&format!("FG: new swap-chain {h:#x} reuses the handle value of one we destroyed earlier: tracking reset"));
        }
    }
}
/// The game used a swap-chain we already destroyed: answered without reaching the driver.
fn note_dead_use(what: &str, sc: u64) {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Relaxed);
    if n < 10 || n % 1000 == 0 {
        log(&format!("FG: the game called {what} on swap-chain {sc:#x}, which was already destroyed -> VK_ERROR_OUT_OF_DATE_KHR (call #{})", n + 1));
    }
}

/// Streamline's vkDestroySwapchainKHR. Skipped (false) if it is not known yet, or if the real
/// swap-chain under `h` is already gone (a second destroy would reach the driver).
fn sl_destroy_sc(dev: usize, h: u64, alloc: *const c_void) -> bool {
    let f = orig(W_DESTROY_SWAPCHAIN);
    if f == 0 || h == 0 {
        return false;
    }
    if realsc::real_destroyed(h) {
        log(&format!("FG: swap-chain {h:#x}: its real swap-chain is already destroyed -> not destroyed again"));
        return false;
    }
    type FD = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroySwapchainKHR (non-zero) on a swap-chain created on `dev`
    // whose real swap-chain has not been destroyed yet; callers ensure nobody presents to it.
    unsafe { std::mem::transmute::<usize, FD>(f)(dev, h, alloc) };
    true
}

/// acquires to wait before asking the game for another swap-chain re-creation
static SWITCH_COOLDOWN: AtomicU32 = AtomicU32::new(0);

/// Does the current swap-chain belong to the wrong backend? Then the game is asked (once) to
/// re-create it, and vkCreateSwapchainKHR makes it with the right one.
fn switch_wanted() -> bool {
    let cd = SWITCH_COOLDOWN.load(Relaxed);
    if cd > 0 {
        SWITCH_COOLDOWN.store(cd - 1, Relaxed);
        return false;
    }
    let (cur, want) = (fsr::active(), fsr::want_chain(effective_backend()));
    if cur != want {
        SWITCH_COOLDOWN.store(120, Relaxed);
        log(&format!("FG: swap-chain backend {} -> {}: asking the game to re-create its swap-chain", if cur { "FidelityFX" } else { "Streamline" }, if want { "FidelityFX" } else { "Streamline" }));
        return true;
    }
    false
}

unsafe extern "system" fn w_acquire(dev: usize, sc: u64, timeout: u64, sem: u64, fence: u64, idx: *mut u32) -> i32 {
    if is_dead(sc) {
        note_dead_use("vkAcquireNextImageKHR", sc);
        return VK_ERROR_OUT_OF_DATE_KHR;
    }
    let r = if fsr::owns(sc) {
        catch_unwind(|| fsr::acquire(dev, sc, timeout, sem, fence, idx)).ok().flatten().unwrap_or(VK_ERROR_OUT_OF_DATE_KHR)
    } else {
        type F = unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
        // SAFETY: Streamline's vkAcquireNextImageKHR, original arguments.
        unsafe { std::mem::transmute::<usize, F>(orig(W_ACQUIRE))(dev, sc, timeout, sem, fence, idx) }
    };
    // VK_SUBOPTIMAL_KHR is a success code (the image IS acquired): the game renders and presents
    // this frame normally, then re-creates its swap-chain (0x140fae035)
    if r == 0 && catch_unwind(switch_wanted).unwrap_or(false) {
        pause_for_window("swap-chain re-creation requested for a backend switch", false);
        return VK_SUBOPTIMAL_KHR;
    }
    note_window_change("vkAcquireNextImageKHR", r);
    r
}

/// Acquire / present said the swap-chain no longer fits the window (resize, minimise,
/// fullscreen change): DLSS-G off before the game re-creates it.
fn note_window_change(what: &str, r: i32) {
    if r == VK_ERROR_OUT_OF_DATE_KHR {
        pause_for_window(&format!("{what}: out of date"), false);
    } else if r == VK_SUBOPTIMAL_KHR {
        pause_for_window(&format!("{what}: suboptimal"), true);
    }
}

unsafe extern "system" fn w_get_images(dev: usize, sc: u64, count: *mut u32, images: *mut u64) -> i32 {
    if is_dead(sc) {
        note_dead_use("vkGetSwapchainImagesKHR", sc);
        return VK_ERROR_OUT_OF_DATE_KHR;
    }
    let r = if fsr::owns(sc) {
        catch_unwind(|| fsr::get_images(dev, sc, count, images)).ok().flatten().unwrap_or(VK_ERROR_OUT_OF_DATE_KHR)
    } else {
        type F = unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
        // SAFETY: Streamline's vkGetSwapchainImagesKHR, original arguments.
        unsafe { std::mem::transmute::<usize, F>(orig(W_GET_IMAGES))(dev, sc, count, images) }
    };
    // the images the game renders its frames into (SDR HUD separation finds its passes by them)
    if (r == 0 || r == 5) && !images.is_null() && dev == crate::DEVICE.load(SeqCst) {
        let _ = catch_unwind(|| {
            let n = safe_read_u64(count as usize).map(|v| v as u32).unwrap_or(0).min(16) as usize;
            let imgs: Vec<u64> = (0..n).filter_map(|k| safe_read_u64(images as usize + k * 8)).collect();
            hud::note_backbuffers(&imgs);
        });
    }
    r
}

/// Streamline swap-chains the game created and has not destroyed yet (a retired one the game
/// leaves alive keeps the window "in use": a new swap-chain without oldSwapchain then fails).
static LIVE_SC: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn swapchain_alive(sc: u64) -> bool {
    LIVE_SC.lock().map(|g| g.contains(&sc)).unwrap_or(false)
}

fn live_remove(sc: u64) {
    if let Ok(mut g) = LIVE_SC.lock() {
        g.retain(|&x| x != sc);
    }
}

/// Destroys every Streamline swap-chain still alive (switch / recovery: the window must be free
/// for a swap-chain created without oldSwapchain). The game's own later destroy of them is a
/// no-op (DEAD).
fn destroy_leftovers(dev: usize, alloc: *const c_void, why: &str) {
    let left = LIVE_SC.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
    for h in left {
        // a swap-chain the game created and no longer presents to (it is re-creating its
        // swap-chain; GPU idle). Streamline's own state only refers to the current swap-chain.
        let done = sl_destroy_sc(dev, h, alloc);
        if let Ok(mut g) = DEAD.lock() {
            g.push(h);
        }
        if done {
            log(&format!("FG: destroyed the leftover swap-chain {h:#x} ({why})"));
        }
    }
}

/// The real swap-chain an old FidelityFX swap-chain left holding the window (see
/// fsr::teardown_keep_window), if it belongs to `dev`; one of another device is destroyed.
fn take_real_old(dev: usize) -> Option<(usize, u64)> {
    let (d, sc) = fsr::take_retired()?;
    if d == dev {
        return Some((d, sc));
    }
    fsr::destroy_real(d, sc, "it belongs to another device");
    None
}

/// One log line with everything that decides whether a new swap-chain can take the window:
/// backend wanted / active, the FidelityFX swap-chain, the game's Streamline swap-chains still
/// alive, the one held back for oldSwapchain, the ones we destroyed for the game, and every real
/// (driver) swap-chain with where it came from. Logged at each backend switch, when FidelityFX
/// fails, and at the start of a streak of refused creates, so a frozen switch can be read from
/// the log instead of guessed.
pub(crate) fn log_swapchain_state(why: &str) {
    let _ = catch_unwind(|| {
        // try_lock: never wait here (called from inside swap-chain calls)
        let game = LIVE_SC.try_lock().map(|g| format!("{:x?}", *g)).unwrap_or_else(|_| "(busy)".into());
        let dead = DEAD.try_lock().map(|g| format!("{:x?}", *g)).unwrap_or_else(|_| "(busy)".into());
        let held = match DEFERRED.try_lock() {
            Ok(g) => g.as_ref().map(|d| format!("{:#x}", d.sc)).unwrap_or_else(|| "none".into()),
            Err(_) => "(busy)".into(),
        };
        let backend = ["Off", "DLSS FG", "FSR FG"][effective_backend().min(2) as usize];
        let ffx = fsr::chain_handle();
        log(&format!(
            "SWAPCHAIN STATE ({why}): selected {backend}, swap-chain backend wanted {} / active {}, FidelityFX swap-chain {ffx:#x}{}, \
             game's Streamline swap-chains alive {game}, held back for oldSwapchain {held} (old FidelityFX real one: {}), destroyed by us (game's destroy ignored) {dead}, \
             real swap-chains: {}",
            if fsr::want_chain(effective_backend()) { "FidelityFX" } else { "Streamline" },
            if fsr::active() { "FidelityFX" } else { "Streamline" },
            if fsr::failed() { " (FSR switched off for this session)" } else { "" },
            fsr::retired_handle(),
            realsc::describe()
        ));
    });
}

// ------------------------------------------------------------------ deferred destroy
// Under Streamline, destroying the swap-chain and then creating a new one WITHOUT oldSwapchain
// can leave the window unusable: the driver refuses every new swap-chain (the game build of
// 2026-12 does exactly this for its SDR -> HDR switch at start-up and could not start; the
// same pattern froze some FG backend switches). Creating the new swap-chain WITH the old one as
// oldSwapchain (what the earlier game build did) always worked. So the game's destroy of a
// Streamline swap-chain is held back until its next vkCreateSwapchainKHR, which then retires it
// through oldSwapchain and destroys it right after. Anything else that needs it gone first
// (backend switch, vkDestroyDevice, vkDestroySurfaceKHR) destroys it at that point.
struct Deferred {
    sc: u64,
    dev: usize,
    alloc: usize,
}
static DEFERRED: Mutex<Option<Deferred>> = Mutex::new(None);

fn take_deferred() -> Option<Deferred> {
    DEFERRED.lock().ok().and_then(|mut g| g.take())
}

fn destroy_now(d: &Deferred, why: &str) {
    // the swap-chain the game itself asked to destroy (it no longer uses it), on the device and
    // with the allocator the game passed then
    if sl_destroy_sc(d.dev, d.sc, d.alloc as *const c_void) {
        log(&format!("FG: swap-chain {:#x} destroyed now ({why})", d.sc));
    }
}

/// Destroys a held-back swap-chain, if any.
fn flush_deferred(why: &str) {
    if let Some(d) = take_deferred() {
        destroy_now(&d, why);
    }
}

unsafe extern "system" fn w_destroy_surface(instance: usize, surface: u64, alloc: *const c_void) {
    // the game is quitting: the last moment at which everything DLSS-G needs still exists
    if realsc::is_game_surface(surface) {
        let _ = catch_unwind(|| release_dlssg("the game destroys the window surface"));
    }
    // a swap-chain must be destroyed before its surface
    let _ = catch_unwind(|| flush_deferred("the game destroys the window surface"));
    let _ = catch_unwind(|| fsr::flush_retired("the game destroys the window surface"));
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroySurfaceKHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_DESTROY_SURFACE))(instance, surface, alloc) }
}

unsafe extern "system" fn w_destroy_swapchain(dev: usize, sc: u64, alloc: *const c_void) {
    if sc != 0 {
        let known = LIVE_SC.lock().map(|g| g.contains(&sc)).unwrap_or(false);
        if known {
            live_remove(sc);
            log(&format!("FG: the game destroys swap-chain {sc:#x}"));
        }
    }
    // ours first: a DEAD entry with the same (reused) handle value must not swallow it
    if fsr::owns(sc) {
        let _ = catch_unwind(|| dead_take(sc));
        // its real swap-chain keeps the window until the game's next swap-chain takes it over
        fsr::teardown_keep_window(dev, "the game destroyed its swap-chain");
        return;
    }
    if sc != 0 && catch_unwind(|| dead_take(sc)).unwrap_or(false) {
        log(&format!("FG: swap-chain {sc:#x} was already destroyed when switching backends"));
        return;
    }
    if sc != 0 && orig(W_CREATE_SWAPCHAIN) != 0 {
        // hold it back for the next create (see above); an older held-back one goes now
        let prev = DEFERRED.lock().ok().and_then(|mut g| g.replace(Deferred { sc, dev, alloc: alloc as usize }));
        if let Some(p) = prev {
            destroy_now(&p, "a newer swap-chain is held back");
        }
        log(&format!("FG: the game destroys swap-chain {sc:#x}: held back until its next swap-chain, which replaces it"));
        return;
    }
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroySwapchainKHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_DESTROY_SWAPCHAIN))(dev, sc, alloc) }
}

unsafe extern "system" fn w_get_queue(dev: usize, family: u32, index: u32, out: *mut usize) {
    type F = unsafe extern "system" fn(usize, u32, u32, *mut usize);
    // SAFETY: Streamline's vkGetDeviceQueue, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_GET_QUEUE))(dev, family, index, out) };
    let _ = catch_unwind(|| fsr::note_queue(safe_read_u64(out as usize).unwrap_or(0) as usize, family));
}

unsafe extern "system" fn w_get_queue2(dev: usize, info: *const c_void, out: *mut usize) {
    type F = unsafe extern "system" fn(usize, *const c_void, *mut usize);
    // SAFETY: Streamline's vkGetDeviceQueue2, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_GET_QUEUE2))(dev, info, out) };
    // VkDeviceQueueInfo2: queueFamilyIndex @0x14
    let _ = catch_unwind(|| {
        let mut b = [0u8; 4];
        if safe_read(info as usize + 0x14, &mut b) {
            fsr::note_queue(safe_read_u64(out as usize).unwrap_or(0) as usize, u32::from_le_bytes(b));
        }
    });
}

/// Present-wait: the FidelityFX swap-chain paces its own presents (and has no present ids).
unsafe extern "system" fn w_wait_present2(dev: usize, sc: u64, info: *const c_void) -> i32 {
    if is_dead(sc) {
        return VK_ERROR_OUT_OF_DATE_KHR;
    }
    if fsr::owns(sc) {
        return 0;
    }
    type F = unsafe extern "system" fn(usize, u64, *const c_void) -> i32;
    // SAFETY: Streamline's vkWaitForPresent2KHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_WAIT_PRESENT2))(dev, sc, info) }
}
unsafe extern "system" fn w_wait_present(dev: usize, sc: u64, id: u64, timeout: u64) -> i32 {
    if is_dead(sc) {
        return VK_ERROR_OUT_OF_DATE_KHR;
    }
    if fsr::owns(sc) {
        return 0;
    }
    type F = unsafe extern "system" fn(usize, u64, u64, u64) -> i32;
    // SAFETY: Streamline's vkWaitForPresentKHR, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_WAIT_PRESENT))(dev, sc, id, timeout) }
}

unsafe extern "system" fn w_set_hdr(dev: usize, n: u32, scs: *const u64, metas: *const u8) {
    type F = unsafe extern "system" fn(usize, u32, *const u64, *const u8);
    // one swap-chain at a time, so ours goes to FidelityFX and any other to Streamline
    for i in 0..n.min(16) as usize {
        let sc = safe_read_u64(scs as usize + i * 8).unwrap_or(0);
        // VkHdrMetadataEXT is 0x40 bytes
        let meta = (metas as usize + i * 0x40) as *const u8;
        let _ = catch_unwind(|| fsr::remember_hdr(meta as *const c_void));
        if catch_unwind(|| fsr::set_hdr(dev, sc, meta as *const c_void)).unwrap_or(false) || is_dead(sc) {
            continue;
        }
        // SAFETY: Streamline's vkSetHdrMetadataEXT with one of the game's own entries.
        unsafe { std::mem::transmute::<usize, F>(orig(W_SET_HDR))(dev, 1, (scs as usize + i * 8) as *const u64, meta) };
    }
}

unsafe extern "system" fn w_create_image(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateImage, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(orig(W_CREATE_IMAGE))(dev, ci, alloc, out) };
    if r == 0 {
        let _ = catch_unwind(|| {
            let mut b = [0u8; 0x40];
            let img = safe_read_u64(out as usize).unwrap_or(0);
            if img == 0 || !safe_read(ci as usize, &mut b) || u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()) != 14 {
                return;
            }
            let u = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
            let info = ImgInfo { flags: u(16), format: u(24), w: u(28), h: u(32), mips: u(40), layers: u(44), usage: u(56) };
            // render targets only (colour / depth attachment or storage)
            if info.usage & (0x08 | 0x10 | 0x20) == 0 {
                return;
            }
            if let Ok(mut g) = IMAGES.lock() {
                let m = g.get_or_insert_with(HashMap::new);
                if m.len() < 200_000 {
                    m.insert(img, info);
                }
            }
        });
    }
    r
}

unsafe extern "system" fn w_destroy_image(dev: usize, img: u64, alloc: *const c_void) {
    let _ = catch_unwind(|| overlay::on_destroy_image(img));
    forget_texture(img);
    let _ = catch_unwind(|| {
        if let Ok(mut g) = IMAGES.lock() {
            if let Some(m) = g.as_mut() {
                m.remove(&img);
            }
        }
        for i in 0..2 {
            let _ = WATCH[i].compare_exchange(img, 0, Relaxed, Relaxed);
        }
    });
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    // SAFETY: Streamline's vkDestroyImage, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_DESTROY_IMAGE))(dev, img, alloc) }
}

#[allow(clippy::too_many_arguments)]
const LAYOUT_PRESENT: u32 = 1000001002;
unsafe extern "system" fn w_barrier(cmd: usize, src: u32, dst: u32, dep: u32, nm: u32, pm: *const c_void, nb: u32, pb: *const c_void, ni: u32, pi: *const u8) {
    let watch = (WATCH[0].load(Relaxed) | WATCH[1].load(Relaxed)) != 0;
    if ni > 0 && !pi.is_null() && (watch || overlay::visible()) {
        let _ = catch_unwind(|| {
            for k in 0..ni.min(4096) as usize {
                // VkImageMemoryBarrier: 0x48 bytes, oldLayout @0x18, newLayout @0x1c, image @0x28
                let mut b = [0u8; 0x30];
                if safe_read(pi as usize + k * 0x48, &mut b) {
                    let img = u64::from_le_bytes(b[0x28..0x30].try_into().unwrap_or_default());
                    let old = u32::from_le_bytes(b[0x18..0x1c].try_into().unwrap_or_default());
                    let new = u32::from_le_bytes(b[0x1c..0x20].try_into().unwrap_or_default());
                    note_barrier_image(img, new);
                    if new == LAYOUT_PRESENT && old != LAYOUT_PRESENT {
                        overlay::on_present_barrier(cmd, img, old);
                    }
                }
            }
        });
    }
    type F = unsafe extern "system" fn(usize, u32, u32, u32, u32, *const c_void, u32, *const c_void, u32, *const u8);
    // SAFETY: Streamline's vkCmdPipelineBarrier, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig(W_BARRIER))(cmd, src, dst, dep, nm, pm, nb, pb, ni, pi) }
}

fn scan_dep_info(cmd: usize, dep: usize) {
    if (WATCH[0].load(Relaxed) | WATCH[1].load(Relaxed)) == 0 && !overlay::visible() {
        return;
    }
    let _ = catch_unwind(|| {
        // VkDependencyInfo: imageMemoryBarrierCount @0x30, pImageMemoryBarriers @0x38
        let mut d = [0u8; 0x40];
        if !safe_read(dep, &mut d) {
            return;
        }
        let n = u32::from_le_bytes(d[0x30..0x34].try_into().unwrap_or_default()) as usize;
        let p = u64::from_le_bytes(d[0x38..0x40].try_into().unwrap_or_default()) as usize;
        for k in 0..n.min(4096) {
            // VkImageMemoryBarrier2: 0x60 bytes, oldLayout @0x30, newLayout @0x34, image @0x40
            let mut b = [0u8; 0x48];
            if p != 0 && safe_read(p + k * 0x60, &mut b) {
                let img = u64::from_le_bytes(b[0x40..0x48].try_into().unwrap_or_default());
                let old = u32::from_le_bytes(b[0x30..0x34].try_into().unwrap_or_default());
                let new = u32::from_le_bytes(b[0x34..0x38].try_into().unwrap_or_default());
                note_barrier_image(img, new);
                if new == LAYOUT_PRESENT && old != LAYOUT_PRESENT {
                    overlay::on_present_barrier(cmd, img, old);
                }
            }
        }
    });
}
unsafe extern "system" fn w_barrier2(cmd: usize, dep: *const c_void) {
    scan_dep_info(cmd, dep as usize);
    // SAFETY: Streamline's vkCmdPipelineBarrier2, original arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void)>(orig(W_BARRIER2))(cmd, dep) }
}
unsafe extern "system" fn w_barrier2khr(cmd: usize, dep: *const c_void) {
    scan_dep_info(cmd, dep as usize);
    // SAFETY: Streamline's vkCmdPipelineBarrier2KHR, original arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const c_void)>(orig(W_BARRIER2KHR))(cmd, dep) }
}

unsafe extern "system" fn w_create_swapchain(dev: usize, ci: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    // the game's window surface: the real swap-chain book-keeping only looks at swap-chains on it
    // (VkSwapchainCreateInfoKHR.surface @0x18)
    let _ = catch_unwind(|| realsc::note_game_surface(safe_read_u64(ci as usize + 0x18).unwrap_or(0)));
    // DLSS-G guide: frame generation must be off while the swap-chain is re-created
    let _ = catch_unwind(|| {
        with_frame(|fr, _| {
            if fr.cur_frames > 0 || fr.kept {
                log("FG: swap-chain re-created -> FG off for a moment");
                set_mode_raw(fr, 0, false);
            }
            fr.resume_wait = 30;
            fr.status_wait = None;
        })
    });
    let _ = catch_unwind(diag::new_swapchain);
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: Streamline's vkCreateSwapchainKHR, original arguments.
    let _ = catch_unwind(|| {
        // VkSwapchainCreateInfoKHR: sType 1000001000 @0, imageFormat @0x24, imageColorSpace @0x28
        let mut b = [0u8; 0x2c];
        if safe_read(ci as usize, &mut b) && u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()) == 1000001000 {
            let fmt = u32::from_le_bytes(b[0x24..0x28].try_into().unwrap_or_default());
            SWAP_FMT.store(fmt, Relaxed);
            hud::note_swapchain(fmt, u32::from_le_bytes(b[0x28..0x2c].try_into().unwrap_or_default()));
            let mut e = [0u8; 8];
            if safe_read(ci as usize + 0x2c, &mut e) {
                hud::SWAP_W.store(u32::from_le_bytes(e[0..4].try_into().unwrap_or_default()), Relaxed);
                hud::SWAP_H.store(u32::from_le_bytes(e[4..8].try_into().unwrap_or_default()), Relaxed);
            }
        }
    });
    // Vulkan DLSS-FG has no VSync: while frame generation is selected the swap-chain always
    // presents IMMEDIATE (the menu also shows VSync locked Off). VkSwapchainCreateInfoKHR is
    // 0x68 bytes, presentMode @0x58.
    // The FPS overlay's SDR path copies into swap-chain images: ask for TRANSFER_DST too
    // (imageUsage @0x38). If the driver refuses the changed swap-chain, the game's own create
    // info is used unchanged.
    let mut copy = [0u64; 13];
    let mut ci_used = ci;
    let mut added_dst = false;
    // SAFETY: copy is 0x68 bytes; safe_read validates the source range.
    let bytes = unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr() as *mut u8, 0x68) };
    if safe_read(ci as usize, bytes) && u32::from_le_bytes(bytes[0..4].try_into().unwrap_or_default()) == 1000001000 {
        let usage = u32::from_le_bytes(bytes[0x38..0x3c].try_into().unwrap_or_default());
        if usage & 0x2 == 0 {
            bytes[0x38..0x3c].copy_from_slice(&(usage | 0x2).to_le_bytes());
            added_dst = true;
            ci_used = copy.as_ptr() as *const c_void;
        }
        // an oldSwapchain we already destroyed for the game must not reach Streamline / the driver
        let old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
        if is_dead(old) {
            bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
            ci_used = copy.as_ptr() as *const c_void;
            log(&format!("FG: the game names {old:#x} as oldSwapchain, which was already destroyed -> left out"));
        }
        if catch_unwind(fg_selected).unwrap_or(false) {
            let pm = u32::from_le_bytes(bytes[0x58..0x5c].try_into().unwrap_or_default());
            if pm != 0 {
                bytes[0x58..0x5c].copy_from_slice(&0u32.to_le_bytes());
                ci_used = copy.as_ptr() as *const c_void;
                log(&format!("FG: swap-chain present mode {pm} -> IMMEDIATE (frame generation on, no VSync with Vulkan FG)"));
            }
        }
    }
    let mut switching = false;
    // the real swap-chain of a FidelityFX swap-chain the game dropped (fsr::teardown_keep_window):
    // the new swap-chain takes the window over from it, then it is destroyed
    let mut real_old: Option<(usize, u64)> = None;
    // FSR FG: FidelityFX makes the swap-chain (or a switch away from FidelityFX is due). A window
    // has only one swap-chain. Towards FidelityFX, the Streamline swap-chain holding the window
    // is NOT destroyed first: the driver then sometimes never frees the window (every later
    // create fails: frozen picture). It is handed over as oldSwapchain of FidelityFX's real
    // swap-chain and destroyed right after. Everything else is destroyed first (GPU idle). The
    // game's own later destroy of an old one does nothing (DEAD).
    if u32::from_le_bytes(bytes[0..4].try_into().unwrap_or_default()) == 1000001000 {
        let old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
        let want_ffx = catch_unwind(|| fsr::want_chain(effective_backend())).unwrap_or(false);
        let old_ffx = fsr::owns(old);
        if want_ffx || old_ffx {
            switching = true;
            log_swapchain_state(&format!(
                "backend switch towards {}: before; game's create names oldSwapchain {old:#x}, pNext sTypes {:?}",
                if want_ffx { "FidelityFX" } else { "Streamline" },
                realsc::pnext_types(u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()))
            ));
            // FidelityFX's own threads still submit and present until it is torn down: stop them
            // before waiting for the device (vkDeviceWaitIdle needs every queue left alone)
            if old_ffx {
                fsr::teardown_keep_window(dev, "the game re-creates its swap-chain");
            }
            if let Some(v) = gpu::Vk::get() {
                gpu::vk!(v.wait_idle, fn(usize) -> i32, v.dev);
            }
            // no present reaches Streamline while FidelityFX has the window: DLSS-G would stay
            // loaded all that time
            if want_ffx {
                let _ = catch_unwind(|| release_dlssg("switch to FSR FG"));
            }
            // the Streamline swap-chain that holds the window: the one the game names, else the
            // one it destroyed just before (held back, see "deferred destroy")
            let mut holder: Option<Deferred> = None;
            if old != 0 {
                if !old_ffx {
                    holder = Some(Deferred { sc: old, dev, alloc: alloc as usize });
                }
                if let Ok(mut g) = DEAD.lock() {
                    g.push(old);
                }
                live_remove(old);
            }
            if let Some(d) = take_deferred() {
                if holder.is_none() && d.dev == dev {
                    holder = Some(d);
                } else {
                    destroy_now(&d, "backend switch");
                }
            }
            // handed over only towards FidelityFX, and only if it is a real swap-chain of this
            // surface; otherwise destroyed now
            let surface = u64::from_le_bytes(bytes[0x18..0x20].try_into().unwrap_or_default());
            if holder.as_ref().is_some_and(|h| !want_ffx || !realsc::is_live(h.sc, surface)) {
                if let Some(h) = holder.take() {
                    destroy_now(&h, "backend switch: the window must be free");
                }
            }
            // a FidelityFX real swap-chain kept alive (now or at the game's earlier destroy) holds
            // the window: it is the one handed over; a Streamline holder besides it goes now
            real_old = take_real_old(dev);
            if real_old.is_some() {
                if let Some(h) = holder.take() {
                    destroy_now(&h, "the old FidelityFX swap-chain hands the window over instead");
                }
            }
            let keep: Vec<u64> = holder.iter().map(|h| h.sc).chain(real_old.map(|r| r.1)).collect();
            // older swap-chains the game retired but never destroyed would keep the window busy
            destroy_leftovers(dev, alloc, "backend switch: the window must be free");
            // and any real swap-chain below them that nobody destroyed (fg/realsc.rs)
            let n = catch_unwind(|| realsc::destroy_orphans(&keep, "backend switch")).unwrap_or(0);
            log(&format!("FG: backend switch: {n} orphaned real swap-chain(s) destroyed, to be handed over: {keep:x?}, recorded: {:x?}", realsc::live_list()));
            bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
            ci_used = copy.as_ptr() as *const c_void;
            if want_ffx {
                let mut c13 = [0u64; 13];
                for (k, w) in c13.iter_mut().enumerate() {
                    *w = u64::from_le_bytes(bytes[k * 8..k * 8 + 8].try_into().unwrap_or_default());
                }
                fsr::hand_over(keep.first().copied().unwrap_or(0));
                let made = fsr::create_chain(dev, &c13);
                // a swap-chain passed as oldSwapchain is retired even if that create failed: it
                // can then not be handed over a second time
                let used = fsr::hand_over_used();
                if let Some((d, sc)) = real_old {
                    if made.is_some() || used {
                        real_old = None;
                        fsr::destroy_real(d, sc, if made.is_some() { "retired by the new FidelityFX swap-chain" } else { "retired by the failed FidelityFX create" });
                    } else {
                        log(&format!("FG: real swap-chain {sc:#x} kept for the Streamline fallback (passed as its oldSwapchain)"));
                    }
                }
                if let Some(h) = holder.take() {
                    if made.is_some() || used {
                        // retired by FidelityFX's real create (or its failed attempt)
                        destroy_now(&h, if made.is_some() { "replaced by the FidelityFX swap-chain" } else { "retired by the failed FidelityFX create" });
                    } else if let Ok(mut g) = DEFERRED.lock() {
                        // FidelityFX failed: the window is still held by it. Destroying it before
                        // the Streamline fallback can leave the window busy for good (every later
                        // create: NATIVE_WINDOW_IN_USE, frozen game), so the fallback below
                        // retires it through oldSwapchain like any other re-creation.
                        log(&format!("FG: swap-chain {:#x} kept for the Streamline fallback (passed as its oldSwapchain)", h.sc));
                        if let Some(p) = g.replace(h) {
                            destroy_now(&p, "a newer swap-chain is held back");
                        }
                    } else {
                        destroy_now(&h, "the FidelityFX swap-chain failed");
                    }
                }
                if let Some(h) = made {
                    dead_forget(h);
                    if !out.is_null() {
                        // SAFETY: the game's output pointer for the new swap-chain handle.
                        unsafe { out.write_unaligned(h) };
                    }
                    // FidelityFX keeps our TRANSFER_DST in the image usage (FPS overlay)
                    overlay::SWAP_HAS_DST.store(added_dst || (u32::from_le_bytes(bytes[0x38..0x3c].try_into().unwrap_or_default()) & 2) != 0, SeqCst);
                    log(&format!("FG: vkCreateSwapchainKHR -> FidelityFX swap-chain {h:#x}"));
                    return 0;
                }
                log("FG: FidelityFX swap-chain failed -> Streamline swap-chain");
                log_swapchain_state("FidelityFX swap-chain failed, before the Streamline fallback");
            }
        }
    }
    let f = unsafe { std::mem::transmute::<usize, F>(orig(W_CREATE_SWAPCHAIN)) };
    // a FidelityFX real swap-chain still holding the window (FidelityFX -> Streamline, or the
    // fallback after a failed FidelityFX create) is retired through oldSwapchain, then destroyed
    if real_old.is_none() {
        real_old = take_real_old(dev);
    }
    if let Some((d, sc)) = real_old {
        let full = u32::from_le_bytes(bytes[0..4].try_into().unwrap_or_default()) == 1000001000;
        let old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
        if full && old == 0 {
            bytes[0x60..0x68].copy_from_slice(&sc.to_le_bytes());
            ci_used = copy.as_ptr() as *const c_void;
            log(&format!("FG: new Streamline swap-chain takes the window over from the old FidelityFX real swap-chain {sc:#x} (passed as oldSwapchain)"));
        } else {
            real_old = None;
            fsr::destroy_real(d, sc, "the new swap-chain names its own oldSwapchain");
        }
    }
    // the swap-chain the game destroyed just before is retired through oldSwapchain (see
    // "deferred destroy"), then destroyed
    let mut retire: Option<Deferred> = None;
    if let Some(d) = take_deferred() {
        let full = u32::from_le_bytes(bytes[0..4].try_into().unwrap_or_default()) == 1000001000;
        let old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
        let surface = u64::from_le_bytes(bytes[0x18..0x20].try_into().unwrap_or_default());
        // oldSwapchain must belong to the same window (a new surface: the old one goes first)
        if full && old == 0 && d.dev == dev && !realsc::on_other_surface(d.sc, surface) {
            bytes[0x60..0x68].copy_from_slice(&d.sc.to_le_bytes());
            ci_used = copy.as_ptr() as *const c_void;
            log(&format!("FG: new swap-chain replaces {:#x} (passed as oldSwapchain)", d.sc));
            retire = Some(d);
        } else {
            destroy_now(&d, "the new swap-chain names its own oldSwapchain");
        }
    }
    // the swap-chain this create replaces (the game's or ours): never "discarded" below
    let first_old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
    // Streamline may leave the output untouched when it fails: a stale value there (often the
    // game's current swap-chain) must never be taken for a new one
    let clear_out = || {
        if !out.is_null() && crate::writable(out as usize, 8) {
            // SAFETY: the game's output pointer for the new handle, checked writable.
            unsafe { out.write_unaligned(0) };
        }
    };
    clear_out();
    // SAFETY: Streamline's vkCreateSwapchainKHR; ci_used is the game's struct or our full copy.
    let mut before = realsc::create_counts();
    let mut r = unsafe { f(dev, ci_used, alloc, out) };
    if let Some((d, sc)) = real_old.take() {
        // retired (or the create failed): destroyed either way, later attempts go without it
        fsr::destroy_real(d, sc, if r == 0 { "retired by the new Streamline swap-chain" } else { "the new Streamline swap-chain failed" });
        bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
    }
    if let Some(d) = retire.take() {
        // retired (or the create failed): destroy it either way, later attempts go without it
        destroy_now(&d, if r == 0 { "retired by the new swap-chain" } else { "the new swap-chain failed" });
        bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
    }
    let mut has_dst = r == 0;
    if r != 0 && added_dst {
        log(&format!("FG: vkCreateSwapchainKHR with TRANSFER_DST -> {r}; retrying with the game's usage flags"));
        let u = u32::from_le_bytes(bytes[0x38..0x3c].try_into().unwrap_or_default()) & !0x2;
        bytes[0x38..0x3c].copy_from_slice(&u.to_le_bytes());
        // the failed create retired its oldSwapchain: it must not be named a second time
        bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
        clear_out();
        before = realsc::create_counts();
        r = unsafe { f(dev, ci_used, alloc, out) };
        has_dst = false;
    }
    // Streamline builds its buffers from the real swap-chain's images and crashes on a real
    // swap-chain without images (seen once right after a failed FidelityFX attempt). Check the new
    // swap-chain with the real loader first; re-create it a few times, then report a failure
    // rather than handing it to Streamline.
    if r == 0 && !out.is_null() {
        // Streamline's vkDestroySwapchainKHR on the handle it just returned, before the game ever
        // saw it. Never on 0, on the swap-chain this create replaces, or on a handle that is a
        // live real swap-chain of someone else (the output may hold a stale value).
        let destroy = |h: u64, before: (u64, u64)| {
            if h == 0 || h == first_old || (realsc::masked_failure(before) && realsc::is_live_any(h)) {
                log(&format!("FG: unusable swap-chain handle {h:#x} is not a new one -> not destroyed"));
                return;
            }
            let _ = sl_destroy_sc(dev, h, alloc);
        };
        // Streamline can report success although the real create below it failed (seen with
        // -3 on a fullscreen resolution change and with NATIVE_WINDOW_IN_USE). Such a handle is
        // never handed to the game: its first vkGetSwapchainImagesKHR crashed in the Steam
        // overlay's layer. Checked by the real create counters first (exact), image count second.
        let bad = |h: u64, before: (u64, u64)| {
            if realsc::masked_failure(before) {
                return Some("the real create failed during Streamline's call".to_string());
            }
            match fsr::native_image_count(dev, h) {
                Some((rc, n)) if rc < 0 || n == 0 => Some(format!("no images: real vkGetSwapchainImagesKHR -> {rc}, count {n}")),
                _ => None,
            }
        };
        let mut attempt = 0u32;
        loop {
            // SAFETY: the output pointer Streamline just wrote.
            let h = unsafe { out.read_unaligned() };
            let Some(why) = bad(h, before) else { break };
            attempt += 1;
            let streak = realsc::fail_streak();
            if realsc::log_failure(streak.max(1)) {
                log(&format!(
                    "FG: Streamline returned swap-chain {h:#x} as created, but it is unusable ({why}; real create failed {streak} time(s) in a row), attempt {attempt}: discarded before the game sees it"
                ));
            }
            destroy(h, before);
            destroy_leftovers(dev, alloc, "unusable new swap-chain: the window may be held by it");
            let _ = catch_unwind(|| realsc::destroy_orphans(&[], "the new swap-chain was unusable"));
            // the game's oldSwapchain is retired by the failed create (and may just have been
            // destroyed above): the retries go without it
            if u32::from_le_bytes(bytes[0..4].try_into().unwrap_or_default()) == 1000001000 {
                bytes[0x60..0x68].copy_from_slice(&0u64.to_le_bytes());
                ci_used = copy.as_ptr() as *const c_void;
            }
            if attempt > 3 {
                // SAFETY: the game's output pointer.
                unsafe { out.write_unaligned(0) };
                r = -3; // VK_ERROR_INITIALIZATION_FAILED
                if realsc::log_failure(realsc::fail_streak()) {
                    log("FG: no usable swap-chain could be created -> VK_ERROR_INITIALIZATION_FAILED to the game");
                }
                break;
            }
            if let Some(v) = gpu::Vk::get() {
                gpu::vk!(v.wait_idle, fn(usize) -> i32, v.dev);
            }
            std::thread::sleep(std::time::Duration::from_millis(100 * attempt as u64));
            clear_out();
            before = realsc::create_counts();
            // SAFETY: as above.
            r = unsafe { f(dev, ci_used, alloc, out) };
            if r != 0 {
                break;
            }
        }
    }
    if r == 0 && !out.is_null() {
        // SAFETY: the output pointer Streamline just wrote.
        let h = unsafe { out.read_unaligned() };
        let old = u64::from_le_bytes(bytes[0x60..0x68].try_into().unwrap_or_default());
        dead_forget(h);
        reflex::new_swapchain();
        if let Ok(mut g) = LIVE_SC.lock() {
            if h != 0 && !g.contains(&h) {
                g.push(h);
            }
            log(&format!("FG: swap-chain {h:#x} created (oldSwapchain {old:#x}); alive: {:x?}", *g));
        }
    }
    overlay::SWAP_HAS_DST.store(has_dst, SeqCst);
    let streak = realsc::fail_streak();
    if r == 0 || realsc::log_failure(streak) {
        log(&format!("FG: vkCreateSwapchainKHR -> {r} ({})", realsc::vk_result_name(r)));
    }
    if switching {
        log_swapchain_state(&format!("backend switch: after, result {r}"));
    }
    r
}

// ------------------------------------------------------------------ DLSS evaluate hook
/// Called by hud.rs right after the replayed composite: tag hud-less (ours) + the game's UI.
/// hud-less (+ UI image, 0 = none: SDR has no separate UI image) for this frame.
fn tag_hud(cmd: usize, hudless: hud::HudImg, ui_img: u64, ui_view: u64, w: u32, h: u32) {
    if fsr::active() {
        return; // FidelityFX takes the hud-less image at present (fsr.rs), Streamline is idle
    }
    let ui_info = if ui_img == 0 { None } else { IMAGES.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&ui_img).copied())) };
    with_frame(|fr, s| {
        if !ensure_token(fr, s) {
            return;
        }
        let res = |img: u64, view: u64, state: u32, fmt: u32, usage: u32, flags: u32| Resource {
            b: base(G_RESOURCE, 1),
            ty: 0,
            native: img,
            memory: 0,
            view,
            state,
            width: w,
            height: h,
            native_format: fmt,
            mip_levels: 1,
            array_layers: 1,
            gpu_va: 0,
            flags,
            usage,
            internal_flags: 0,
            reserved: 0,
        };
        let (ui_usage, ui_flags) = ui_info.map(|i| (i.usage, i.flags)).unwrap_or((0x01 | 0x04 | 0x08 | 0x10, 0));
        // the UI buffer must have the back buffer's size (DLSS-G checklist); in the frames around
        // a resize it may not: then it is left out (null) rather than read out of bounds
        let ui_fits = ui_img != 0 && ui_info.is_none_or(|i| i.w == w && i.h == h);
        if !ui_fits && ui_img != 0 {
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Relaxed) < 5 {
                log(&format!("FG-HUD: UI image {:?} does not match the swap-chain {w}x{h} -> UI not tagged this frame", ui_info.map(|i| (i.w, i.h))));
            }
        }
        fr.hud_res = [res(hudless.image, hudless.view, hudless.layout, hudless.fmt, hudless.usage, 0), res(ui_img, ui_view, 5, 37, ui_usage, ui_flags)];
        let ext = [0, 0, w, h];
        let tags = [
            ResourceTag { b: base(G_TAG, 1), resource: &fr.hud_res[0], ty: BUF_HUDLESS, lifecycle: LIFE_VALID_UNTIL_PRESENT, extent: ext },
            ResourceTag {
                b: base(G_TAG, 1),
                resource: if ui_fits { &fr.hud_res[1] } else { std::ptr::null() },
                ty: BUF_UI,
                lifecycle: LIFE_VALID_UNTIL_PRESENT,
                extent: if ui_fits { ext } else { [0; 4] },
            },
        ];
        // SAFETY: documented signature; tags/resources live in `fr` (static) past the call.
        let rc = in_sl(|| unsafe { (s.set_tag)(fr.token, &VP, tags.as_ptr(), 2, cmd) });
        if rc != 0 {
            note_err(fr, "slSetTagForFrame(hud-less/UI)", rc);
        } else {
            if fr.hud_frame == 0 {
                log(&format!("FG-HUD: hud-less + UI tagged ({w}x{h}, hud-less img {:#x} format {}, UI img {ui_img:#x}{}, UI usage {ui_usage:#x})", hudless.image, hudless.fmt, if ui_img == 0 { " (none: SDR)" } else { "" }));
            }
            fr.hud_frame = fr.n.max(1);
        }
    });
}

/// Sets the hud-less and UI tags of this frame to null (DLSS-G guide: tags whose resources are
/// not valid must be null).
fn null_hud_tags(fr: &mut Frame, s: &Sl) {
    // Streamline refused null tags once: not tried again (would count as errors every frame)
    static REFUSED: AtomicBool = AtomicBool::new(false);
    if REFUSED.load(Relaxed) || !ensure_token(fr, s) {
        return;
    }
    let tags = [
        ResourceTag { b: base(G_TAG, 1), resource: std::ptr::null(), ty: BUF_HUDLESS, lifecycle: LIFE_VALID_UNTIL_PRESENT, extent: [0; 4] },
        ResourceTag { b: base(G_TAG, 1), resource: std::ptr::null(), ty: BUF_UI, lifecycle: LIFE_VALID_UNTIL_PRESENT, extent: [0; 4] },
    ];
    // SAFETY: documented signature; a null resource clears the tag; the tags outlive the call.
    let rc = in_sl(|| unsafe { (s.set_tag)(fr.token, &VP, tags.as_ptr(), 2, 0) });
    if rc != 0 {
        REFUSED.store(true, Relaxed);
        log(&format!("FG: slSetTagForFrame(null hud-less/UI) -> {rc}: Streamline refuses null tags, not tried again"));
    }
}

/// One texture as Streamline needs it.
#[derive(Clone, Copy, Default)]
pub struct Tex {
    pub img: u64,
    pub view: u64,
    pub fmt: u32,
    pub w: u32,
    pub h: u32,
    pub mips: u32,
    pub layers: u32,
}
/// Everything frame generation needs from one rendered frame.
#[derive(Clone, Copy)]
pub struct Inputs {
    pub depth: Tex,
    pub mv: Tex,
    pub jitter: [f32; 2],
    pub rw: u32,
    pub rh: u32,
    pub mvs: [f32; 2],
    pub reset: bool,
    pub cam: Option<Cam>,
    /// camera came from the frame's own view (true) or the camera-build hook (false)
    pub view_cam: bool,
}

/// Frames captured at the upscaler hook, consumed (oldest first) at present.
static QUEUE: Mutex<std::collections::VecDeque<Inputs>> = Mutex::new(std::collections::VecDeque::new());
static INPUT_PROBLEMS: AtomicU32 = AtomicU32::new(0);

pub fn wants_inputs() -> bool {
    ACTIVE.load(Relaxed)
}
pub fn push_inputs(i: Inputs) {
    if let Ok(mut q) = QUEUE.lock() {
        q.push_back(i);
        while q.len() > 4 {
            q.pop_front();
        }
    }
}
/// The game destroyed this image or view: queued inputs that use it are dropped, so a stale
/// handle never reaches Streamline, FidelityFX or a descriptor write.
pub(crate) fn forget_texture(handle: u64) {
    if handle == 0 {
        return;
    }
    let _ = catch_unwind(|| {
        if let Ok(mut q) = QUEUE.lock() {
            let n = q.len();
            q.retain(|i| ![i.depth.img, i.depth.view, i.mv.img, i.mv.view].contains(&handle));
            let dropped = q.len() < n;
            drop(q);
            if dropped {
                diag::miss(diag::Miss::Dropped);
            }
        }
        fsr::forget_texture(handle);
    });
}

pub fn note_input_problem(what: &str) {
    let n = INPUT_PROBLEMS.fetch_add(1, Relaxed);
    if n < 5 || n % 1000 == 0 {
        log(&format!("FG: input problem #{}: {what}", n + 1));
    }
}
pub fn swap_size() -> Option<(u32, u32)> {
    let (w, h) = (hud::SWAP_W.load(Relaxed), hud::SWAP_H.load(Relaxed));
    (w > 0 && h > 0).then_some((w, h))
}

/// Layout of a watched image (depth = slot 0, motion vectors = slot 1) as the game's last
/// barrier left it; SHADER_READ_ONLY_OPTIMAL until a barrier said otherwise.
fn tracked_layout(slot: usize, img: u64) -> u32 {
    if WATCH[slot].swap(img, Relaxed) != img {
        LAYOUT[slot].store(u32::MAX, Relaxed);
    }
    match LAYOUT[slot].load(Relaxed) {
        u32::MAX => 5,
        l => l,
    }
}

/// Remembers the frame's camera; true = it jumped since the last one.
fn camera_cut(fr: &mut Frame, cam: &Cam) -> bool {
    let old = fr.last_cam.replace(*cam);
    let cut = old.filter(|o| camera::is_cut(o, cam));
    if let Some(o) = &cut {
        diag::cut(o, cam);
    }
    cut.is_some()
}

/// FSR FG: this frame's inputs go to fsr.rs (used at present) instead of Streamline.
fn fsr_stash(fr: &mut Frame, inp: &Inputs) {
    let mut inp = *inp;
    if let Some(c) = &inp.cam {
        fr.evals_this_frame += 1;
        inp.reset |= camera_cut(fr, c);
    }
    let depth_fmt = IMAGES.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&inp.depth.img).map(|i| i.format))).unwrap_or(0);
    let (dl, ml) = (tracked_layout(0, inp.depth.img), tracked_layout(1, inp.mv.img));
    fsr::stash(inp, depth_fmt, dl, ml);
}

fn make_resource(slot: usize, t: &Tex, default_usage: u32) -> Resource {
    if WATCH[slot].swap(t.img, Relaxed) != t.img {
        LAYOUT[slot].store(u32::MAX, Relaxed);
    }
    let info = IMAGES.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&t.img).copied()));
    let layout = match LAYOUT[slot].load(Relaxed) {
        u32::MAX => 5, // SHADER_READ_ONLY_OPTIMAL until a barrier told us otherwise
        l => l,
    };
    let (flags, usage, mips, layers, iw, ih, ifmt) = match info {
        Some(i) => (i.flags, i.usage, i.mips, i.layers, i.w, i.h, i.format),
        None => (0, default_usage, t.mips, t.layers, t.w, t.h, t.fmt),
    };
    Resource {
        b: base(G_RESOURCE, 1),
        ty: 0,
        native: t.img,
        memory: 0,
        view: t.view,
        state: layout,
        width: iw,
        height: ih,
        native_format: ifmt,
        mip_levels: mips,
        array_layers: layers,
        gpu_va: 0,
        flags,
        usage,
        internal_flags: 0,
        reserved: 0,
    }
}

/// Constants + depth/MV tags for the frame of `fr.token`. cmd = 0 is allowed (all tags are
/// eValidUntilPresent; the layout passed is the one at present time).
fn submit(fr: &mut Frame, s: &Sl, inp: &Inputs, cmd: usize, src: &str) {
    fr.evals_this_frame += 1;
    let Some(now) = inp.cam else {
        fr.evals_this_frame = 0; // keeps FG gated off
        return;
    };
    let cur = if cfg().cam_delay { fr.delayed_cam.replace(now).unwrap_or(now) } else { now };
    let (rw, rh) = (inp.rw, inp.rh);
    let resized = (rw, rh) != (fr.last_rw, fr.last_rh);
    if resized {
        log(&format!("FG: render size {}x{} -> {rw}x{rh}", fr.last_rw, fr.last_rh));
        fr.last_rw = rw;
        fr.last_rh = rh;
    }
    let cut = camera_cut(fr, &cur);
    let prev = fr.prev_cam.filter(|_| !cut).unwrap_or(cur);
    // while DLSS-G is off: the first frame after a menu must not be blended with the one before it
    let reset = inp.reset || cut || resized || fr.prev_cam.is_none() || fr.cur_frames == 0;
    fr.prev_cam = Some(cur);
    let Some(c) = build_constants(&cur, &prev, inp.jitter, inp.mvs, reset) else {
        // like a missing camera; the next frame must not be compared with this one
        fr.prev_cam = None;
        fr.evals_this_frame = 0;
        diag::miss(diag::Miss::Matrix);
        return;
    };
    // SAFETY: documented signature; constants live on our stack for the call (SL copies them).
    let rc_c = in_sl(|| unsafe { (s.set_consts)(&c, fr.token, &VP) });
    let d = make_resource(0, &inp.depth, 0x01 | 0x04 | 0x20);
    let m = make_resource(1, &inp.mv, 0x04 | 0x08 | 0x10);
    fr.res = [d, m];
    let life = if cfg().tag_copy && cmd != 0 { LIFE_ONLY_VALID_NOW } else { LIFE_VALID_UNTIL_PRESENT };
    let ext = [0, 0, rw, rh];
    let tags = [
        ResourceTag { b: base(G_TAG, 1), resource: &fr.res[0], ty: BUF_DEPTH, lifecycle: life, extent: ext },
        ResourceTag { b: base(G_TAG, 1), resource: &fr.res[1], ty: BUF_MVEC, lifecycle: life, extent: ext },
    ];
    // SAFETY: documented signature; tags/resources live in `fr` (static) past the call.
    let rc_t = in_sl(|| unsafe { (s.set_tag)(fr.token, &VP, tags.as_ptr(), 2, cmd) });
    if rc_c != 0 {
        note_err(fr, "slSetConstants", rc_c);
    }
    if rc_t != 0 {
        note_err(fr, "slSetTagForFrame", rc_t);
    } else {
        fr.tags_set += 1;
    }
    if fr.detail_logged < 3 || (rc_c, rc_t) != fr.last_logged_rc {
        fr.detail_logged += 1;
        fr.last_logged_rc = (rc_c, rc_t);
        log(&format!(
            "FG: {src} frame {} tid={} render {rw}x{rh} jitter=({:.3},{:.3}) mvScale=({:.3},{:.3}) reset={reset} \
             depth img={:#x} fmt={} {}x{} layout={} usage={:#x} | mv img={:#x} fmt={} {}x{} layout={} usage={:#x} | cam({}) pos=({:.2},{:.2},{:.2}) fov={:.3} aspect={:.3} near={} far={} -> consts={rc_c} tags={rc_t}",
            fr.n, current_tid(), inp.jitter[0], inp.jitter[1], inp.mvs[0], inp.mvs[1],
            d.native, d.native_format, d.width, d.height, d.state, d.usage,
            m.native, m.native_format, m.width, m.height, m.state, m.usage,
            if inp.view_cam { "frame view" } else { "camera hook" },
            c.pos[0], c.pos[1], c.pos[2], c.fov, c.aspect, c.near, c.far
        ));
    }
}

fn begin_render_markers(fr: &mut Frame, s: &Sl) {
    if !fr.sim_end_sent {
        marker(fr, s, PCL_SIM_END);
        marker(fr, s, PCL_RENDER_START);
        fr.sim_end_sent = true;
    }
}

pub fn tid() -> u32 {
    current_tid()
}
fn current_tid() -> u32 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentThreadId() -> u32;
    }
    // SAFETY: plain query.
    unsafe { GetCurrentThreadId() }
}

// ------------------------------------------------------------------ offline checks
pub fn selftest() -> bool {
    // identity camera, then a camera moved 1 m along +X: a point straight ahead must reproject
    let cam = Cam { pos: [0, 0, 0], q: [0.0, 0.0, 0.0, 1.0], fov: 1.0, aspect: 16.0 / 9.0, near: 0.01, far: 10000.0 };
    let Some(c0) = build_constants(&cam, &cam, [0.0; 2], [1.0; 2], false) else { return false };
    let ident = c0.clip_to_prev_clip.iter().enumerate().all(|(i, v)| (v - if i % 5 == 0 { 1.0 } else { 0.0 }).abs() < 1e-4);
    let mut prev = cam;
    prev.pos[0] = -(1i64 << 32); // previous camera 1 m to the left
    let Some(c1) = build_constants(&cam, &prev, [0.0; 2], [1.0; 2], false) else { return false };
    // point 10 m ahead on the axis: view (0,0,10) -> clip (0,0,near,10) -> ndc x = 0
    let clip = [0.0f64, 0.0, 0.01, 10.0];
    let m = &c1.clip_to_prev_clip;
    let pr: Vec<f64> = (0..4).map(|j| (0..4).map(|k| clip[k] * m[k * 4 + j] as f64).sum()).collect();
    let ndc_x = pr[0] / pr[3];
    // previous camera was 1 m to the left -> the point appeared right of centre: x_view=+1 at z=10
    let f = 1.0 / (0.5f64).tan();
    let expect = 1.0 / 10.0 * f / (16.0 / 9.0);
    let ok_move = (ndc_x - expect).abs() < 1e-3 && (pr[3] - 10.0).abs() < 1e-3;
    log(&format!("SELFTEST fg: identity={ident} moved ndc_x={ndc_x:.5} expect={expect:.5} w={:.4} -> {ok_move}", pr[3]));
    let hud = hud::selftest();
    ident && ok_move && hud
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_pauses_and_settings_release() {
        // on; menu opens (still wanted): paused; menu closes: on again
        assert_eq!(mode_change(0, false, 1, 1), Some((1, true)));
        assert_eq!(mode_change(1, false, 1, 0), Some((0, true)));
        assert_eq!(mode_change(0, true, 1, 0), None);
        assert_eq!(mode_change(0, true, 1, 1), Some((1, true)));
        // switched off while running / while paused: released, once
        assert_eq!(mode_change(1, false, 0, 0), Some((0, false)));
        assert_eq!(mode_change(0, true, 0, 0), Some((0, false)));
        assert_eq!(mode_change(0, false, 0, 0), None);
        // another multiplier while running; nothing to do while it stays
        assert_eq!(mode_change(1, false, 3, 3), Some((3, true)));
        assert_eq!(mode_change(3, false, 3, 3), None);
    }

    #[test]
    fn retain_flag() {
        assert_eq!(option_flags(false, true), 8);
        assert_eq!(option_flags(true, true), 24);
        assert_eq!(option_flags(false, false), 0);
    }
}
