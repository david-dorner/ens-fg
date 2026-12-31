//! Frame generation: NVIDIA DLSS Frame Generation through Streamline, or AMD FidelityFX frame
//! generation (fg/fsr.rs) on graphics cards without DLSS-G. The menu offers Off / DLSS FG /
//! FSR FG (only what this GPU can do) and, for DLSS FG, the multiplier.
//!
//! This file has what happens once per frame (`pre_present`, `post_present`) and the wrappers around
//! the game's Vulkan functions; which frame generation runs is decided in fg/selection.rs, Streamline
//! is in fg/dlssg.rs, FidelityFX in fg/fsr.rs, XeSS FG in fg/xefg.rs, the swap-chain in fg/swapchain.rs.
//!
//! What the game does not do by itself and this module adds:
//!   * Reflex/PCL frame markers + frame tokens (wrapped vkQueuePresentKHR, render thread)
//!   * common constants (camera matrices) and depth / motion-vector tags, once per frame, from
//!     the inputs game.rs captures at the game's upscaler call (every anti-aliasing mode)
//!   * the multiplier (menu / hotkey, default F10), automatically off whenever the frame had no
//!     usable inputs (menus, loading) and around swap-chain re-creation
//!   * HUD-less colour + UI tags (fg/hud.rs) and the FPS overlay (fg/overlay.rs)
//!   * DLSS 5 Neural Rendering on the picture without HUD (fg/nr.rs), also without frame generation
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
mod dlssg;
pub mod fsr;
mod gpu;
mod hud;
mod images;
mod matrix;
pub mod nr;
pub mod overlay;
pub mod realsc;
pub(crate) mod reflex;
mod selection;
mod swapchain;
#[cfg(feature = "testhooks")]
mod testhooks;
mod uikeep;
pub mod xefg;
// one name space for this file and all of src/fg
pub use dlssg::*;
use images::*;
use matrix::*;
pub use selection::*;
pub use swapchain::*;

// ------------------------------------------------------------------ config
pub struct FgCfg {
    pub enabled: bool,
    pub hotkey: i32,
    /// backend at start: 0 = off, 1 = DLSS FG, 2 = FSR FG
    pub start_backend: Backend,
    /// DLSS FG multiplier at start: 2..6
    pub start_mult: u32,
    pub dlssg: bool,
    /// FSR frame generation may be offered (extra queues, AMD DLLs)
    pub fsr: bool,
    pub cam_delay: bool,
    pub reflex: bool,
    /// VSync setting before frame generation forced it off, restored when FG goes Off
    /// (0 = was off; newer game builds have more than one "on" value)
    pub vsync_before: u32,
    /// the game's Reflex setting was Off before frame generation switched it On
    pub reflex_was_off: bool,
    pub xess_limit: u32,
    /// xefg_ui: the HUD and menus of the rendered frame on every generated image (else interpolated)
    pub xess_ui: bool,
    pub xess: bool,
    /// FPS overlay shown at start / its toggle key
    pub overlay: bool,
    pub overlay_hotkey: i32,
    /// hud-less + UI images for frame generation (fg_hud_tags=0: none, e.g. for a mod that draws
    /// its own UI after the game's composite)
    pub hud_tags: bool,
    /// hidden test switch (camera::test_disturb)
    pub test_pause: bool,
    /// hidden test switch: every this many frames another frame generation is selected (0 = never)
    pub test_cycle: u32,
    pub test_toggle: u32,
    /// hidden test switch (hud::w_surface_caps)
    pub test_own_scaling: bool,
}
pub static CFG: OnceLock<FgCfg> = OnceLock::new();
fn cfg() -> &'static FgCfg {
    CFG.get_or_init(|| FgCfg { enabled: false, hotkey: 0x79, start_backend: Backend::Off, start_mult: 2, dlssg: true, fsr: false, cam_delay: false, reflex: true, vsync_before: 0, reflex_was_off: false, xess: false, xess_limit: 0, xess_ui: true, overlay: false, overlay_hotkey: 0x78, hud_tags: true, test_pause: false, test_cycle: 0, test_toggle: 0, test_own_scaling: false })
}
/// `xess=0` in the ini: ensxefg_bridge.dll and Intel's DLLs are not loaded.
pub fn xess_allowed() -> bool {
    cfg().xess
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
    let start_backend = get("fg_backend").and_then(|v| v.parse().ok()).and_then(Backend::from_number).unwrap_or(if mode.unwrap_or(1) > 1 || b("fg_start_on", false) { Backend::Dlss } else { Backend::Off });
    FgCfg {
        enabled: b("frame_generation", true),
        hotkey,
        start_backend,
        start_mult: mode.unwrap_or(2).max(2),
        dlssg: b("dlssg", true),
        fsr: b("fsr", true),
        cam_delay: b("fg_cam_delay", false),
        reflex: b("fg_reflex", true),
        vsync_before: get("fg_vsync_before").and_then(|v| v.parse().ok()).filter(|v| *v <= 2).unwrap_or(0),
        reflex_was_off: b("fg_reflex_was_off", false),
        // checked (and reported) by the bridge, which accepts 0 or 20..1000
        xess: b("xess", true),
        xess_limit: get("xefg_limit").and_then(|v| v.parse().ok()).unwrap_or(0),
        xess_ui: b("xefg_ui", true),
        overlay: b("overlay", false),
        overlay_hotkey: key("overlay_hotkey", 0x78),
        hud_tags: b("fg_hud_tags", true),
        test_pause: b("fg_test_pause", false),
        test_cycle: get("fg_test_cycle").and_then(|v| v.parse().ok()).unwrap_or(0),
        test_toggle: get("fg_test_toggle").and_then(|v| v.parse().ok()).unwrap_or(0),
        test_own_scaling: b("fg_test_own_scaling", false),
    }
}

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
    /// ... or "on" / other flags
    on_retry_at: u64,
    /// effective_backend() at the last present
    seen_backend: Option<Backend>,
    caps_done: bool,
    resume_wait: u32,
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

fn with_frame<R>(f: impl FnOnce(&mut Frame, &Sl) -> R) -> Option<R> {
    with_any_frame(|fr, s| (!fr.dead).then(|| f(fr, s))).flatten()
}
/// Also after frame generation was given up for this session (`Frame::dead`).
fn with_any_frame<R>(f: impl FnOnce(&mut Frame, &Sl) -> R) -> Option<R> {
    let s = sl()?;
    let mut g = FRAME.lock().ok()?;
    // Streamline may have been shut down while this thread waited for the lock
    if SL_DOWN.load(SeqCst) {
        return None;
    }
    Some(f(g.get_or_insert_with(Frame::default), s))
}

fn note_err(fr: &mut Frame, what: &str, r: i32) {
    fr.errors += 1;
    if fr.errors <= 20 || fr.errors % 100 == 0 {
        log(&format!("FG: {what} failed -> sl::Result {r} (error #{})", fr.errors));
    }
    give_up_if_hopeless(fr);
}
/// `Frame::dead` for those without the lock: DLSS FG and FSR FG are not offered any more (XeSS FG
/// needs nothing from Streamline).
static GAVE_UP: AtomicBool = AtomicBool::new(false);
fn give_up_if_hopeless(fr: &mut Frame) {
    if fr.errors >= MAX_ERRORS && !fr.dead {
        fr.dead = true;
        GAVE_UP.store(true, SeqCst);
        log("FG: too many Streamline errors -> DLSS FG and FSR FG switched off for this session (game continues normally)");
        set_mode_raw(fr, 0, false);
    }
}

// ------------------------------------------------------------------ every present of the game

fn pre_present() {
    hotkeys();
    let running = with_frame(|fr, s| {
        #[cfg(feature = "testhooks")]
        if fr.n == 300 && std::env::var_os("ENS_GIVE_UP").is_some() {
            fr.errors = MAX_ERRORS;
            give_up_if_hopeless(fr);
        }
        reflex::sync(s);
        if !ensure_token(fr, s) {
            return;
        }
        begin_render_markers(fr, s);
        if let Some(inp) = take_inputs() {
            if fsr::active() {
                fsr_stash(fr, &inp);
            } else if s.dlssg_set.is_some() {
                submit(fr, s, &inp);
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
        // again if the first answer came while XeSS FG had the window (Streamline had no swap-chain)
        if !fr.caps_done || CAPS_EARLY.swap(false, SeqCst) {
            fr.caps_done = true;
            query_caps(s);
        }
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
        if backend != Backend::Off && fr.seen_backend.is_none_or(|b| b == Backend::Off) {
            fr.resume_wait = fr.resume_wait.max(3);
        }
        fr.seen_backend = Some(backend);
        // too many errors during this very present: it must not be switched on again
        let want = if fr.dead { 0 } else { effective_frames() };
        // never while the FidelityFX swap-chain is still the game's (switching FSR -> DLSS):
        // Streamline does not present it, and the re-create right after switches DLSS-G off again
        let ready = fr.eval_streak >= 3 && fr.resume_wait == 0 && fr.tags_set > 0 && !fsr::active();
        let should = if ready { want } else { 0 };
        // FSR FG: same gating (inputs every frame, not right after a swap-chain re-creation)
        let fsr_on = effective_backend() == Backend::Fsr && fsr::active() && fr.eval_streak >= 3 && fr.resume_wait == 0;
        fsr::set_generate(fsr_on);
        let how = match (backend, fr.kept) {
            (Backend::Fsr, _) => "FSR FG",
            (_, true) => "DLSS FG stayed loaded",
            (_, false) => "DLSS FG was released meanwhile",
        };
        diag::state(should > 0 || fsr_on, !fr.dead && (want > 0 || (backend == Backend::Fsr && fsr::active())), miss.as_ref(), fr.resume_wait, how);
        if let Some((frames, keep)) = mode_change(fr.cur_frames, fr.kept, want, should) {
            if fr.n >= if frames > 0 { fr.on_retry_at } else { fr.off_retry_at } {
                set_mode_raw(fr, frames, keep);
            }
        }
        // menu detection needs the UI buffer: the flags follow whether it is tagged
        if fr.cur_frames > 0 && fr.n >= fr.on_retry_at && wanted_flags(fr, fr.cur_frames) != fr.sent_flags {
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
        uikeep::set_on(fr.cur_frames > 0);
        marker(fr, s, PCL_PRESENT_START);
    });
    if running.is_none() {
        // given up: only what does not need Streamline goes on
        uikeep::set_on(false);
        fsr::set_generate(false);
        if overlay::visible() {
            overlay::on_frame(None);
        }
        with_any_frame(|_, s| reflex::sync(s)); // the game gets its own Reflex back
    }
}

/// After every present, whichever swap-chain showed the frame, and after its hud-less image was
/// used (`hud::on_present` begins the next frame).
fn end_present() {
    let _ = catch_unwind(diag::list_mods_later);
    hud::on_present();
    // are our game hooks still reached? (another mod may hook the same calls later)
    let _ = catch_unwind(crate::patch::watch);
}

fn post_present() {
    end_present();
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
        #[cfg(feature = "testhooks")]
        let no_sleep = std::env::var_os("ENS_NO_SLEEP").is_some();
        #[cfg(not(feature = "testhooks"))]
        let no_sleep = false;
        if let Some(f) = s.sleep.filter(|_| reflex::mod_drives() && !no_sleep) {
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
    xefg::hook(name, wrap_fg(name, r))
}

fn wrap_fg(name: &str, r: Pfn) -> Pfn {
    // frame_generation=0: only the orderly end (crash guard, slShutdown) is still needed
    if r == 0 || !(cfg().enabled || name == "vkDestroyDevice") || SL_MODULE.load(Relaxed) == 0 {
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
    if !fsr::teardown(dev, "the game destroys its device", fsr::PATIENCE_END) {
        // its thread still uses the device: destroying it now would crash
        log("FSR: its last images never got to the screen: the device is not destroyed");
        return;
    }
    let _ = catch_unwind(|| fsr::flush_retired("the game destroys its device"));
    let _ = catch_unwind(nr::device_gone);
    let _ = catch_unwind(|| shutdown_streamline(dev));
    // handle values of this device are meaningless from now on (and may come back on a new one)
    let _ = catch_unwind(|| {
        if let Ok(mut g) = LIVE_SC.lock() {
            g.clear();
        }
        for l in [&DEAD, &OWED] {
            if let Ok(mut g) = l.lock() {
                g.clear();
            }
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
        let _in = uikeep::game_present(queue, info);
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

// ------------------------------------------------------------------ inputs of a frame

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
    nr::push_inputs(&i);
    if let Ok(mut q) = QUEUE.lock() {
        q.push_back(i);
        while q.len() > 4 {
            q.pop_front();
        }
    }
}
/// The inputs of the frame being presented. The upscaler runs on this thread before the present, so
/// everything queued belongs to this frame: its first (main) view is used and the rest dropped.
/// Consuming only one per present let a single extra entry put every later frame one frame behind
/// for good (previous frame's camera with this frame's depth / motion vectors).
fn take_inputs() -> Option<Inputs> {
    let mut q = QUEUE.lock().ok()?;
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
        nr::forget_texture(handle);
    });
}

pub fn note_input_problem(what: &str) {
    let n = INPUT_PROBLEMS.fetch_add(1, Relaxed);
    if n < 5 || n % 1000 == 0 {
        log(&format!("FG: input problem #{}: {what}", n + 1));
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
    let depth_fmt = image_info(inp.depth.img).map_or(0, |i| i.format);
    let (dl, ml) = (tracked_layout(0, inp.depth.img), tracked_layout(1, inp.mv.img));
    fsr::stash(inp, depth_fmt, dl, ml);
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
