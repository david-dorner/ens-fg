//! DLSS Frame Generation through Streamline: its structures and functions, the options and states of
//! DLSS-G, the constants and tags of a frame, and the orderly end of Streamline.
use super::*;

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Base {
    next: usize,
    ty: StructType,
    version: usize,
}
pub(super) const fn base(ty: StructType, version: usize) -> Base {
    Base { next: 0, ty, version }
}
const G_RESOURCE: StructType = StructType { d1: 0x3a9d70cf, d2: 0x2418, d3: 0x4b72, d4: [0x83, 0x91, 0x13, 0xf8, 0x72, 0x1c, 0x72, 0x61] };
const G_TAG: StructType = StructType { d1: 0x4c6a5aad, d2: 0xb445, d3: 0x496c, d4: [0x87, 0xff, 0x1a, 0xf3, 0x84, 0x5b, 0xe6, 0x53] };
const G_VIEWPORT: StructType = StructType { d1: 0x171b6435, d2: 0x9b3c, d3: 0x4fc8, d4: [0x99, 0x94, 0xfb, 0xe5, 0x25, 0x69, 0xaa, 0xa4] };
const G_CONSTS: StructType = StructType { d1: 0xdcd35ad7, d2: 0x4e4a, d3: 0x4bad, d4: [0xa9, 0x0c, 0xe0, 0xc4, 0x9e, 0xb2, 0x3a, 0xfe] };
const G_DLSSG_OPT: StructType = StructType { d1: 0xfac5f1cb, d2: 0x2dfd, d3: 0x4f36, d4: [0xa1, 0xe6, 0x3a, 0x9e, 0x86, 0x52, 0x56, 0xc5] };
const G_DLSSG_STATE: StructType = StructType { d1: 0xcc8ac8e1, d2: 0xa179, d3: 0x44f5, d4: [0x97, 0xfa, 0xe7, 0x41, 0x12, 0xf9, 0xbc, 0x61] };
pub(super) const G_REFLEX_OPT: StructType = StructType { d1: 0xf03af81a, d2: 0x6d0b, d3: 0x4902, d4: [0xa6, 0x51, 0xc4, 0x96, 0x5e, 0x21, 0x54, 0x34] };

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Resource {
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
pub(super) struct ViewportHandle {
    b: Base,
    value: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Constants {
    b: Base,
    view_to_clip: [f32; 16],
    clip_to_view: [f32; 16],
    clip_to_lens_clip: [f32; 16],
    pub(super) clip_to_prev_clip: [f32; 16],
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
pub(super) struct DlssgOptions {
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
pub(super) struct ReflexOptions {
    pub(super) b: Base,
    pub(super) mode: u32,
    pub(super) frame_limit_us: u32,
    pub(super) use_markers: u8,
    pub(super) virtual_key: u16,
    pub(super) id_thread: u32,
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
const LIFE_VALID_UNTIL_PRESENT: u32 = 1;
pub(super) const PCL_SIM_START: u32 = 0;
const PCL_SIM_END: u32 = 1;
const PCL_RENDER_START: u32 = 2;
pub(super) const PCL_RENDER_END: u32 = 3;
pub(super) const PCL_PRESENT_START: u32 = 4;
pub(super) const PCL_PRESENT_END: u32 = 5;

type FnToken = unsafe extern "C" fn(*mut usize, *const u32) -> i32;
type FnSetTag = unsafe extern "C" fn(usize, *const ViewportHandle, *const ResourceTag, u32, usize) -> i32;
type FnSetConsts = unsafe extern "C" fn(*const Constants, usize, *const ViewportHandle) -> i32;
type FnGetFeat = unsafe extern "C" fn(u32, *const c_char, *mut usize) -> i32;
type FnSleep = unsafe extern "C" fn(usize) -> i32;
type FnReflexOpt = unsafe extern "C" fn(*const ReflexOptions) -> i32;
type FnMarker = unsafe extern "C" fn(u32, usize) -> i32;
type FnDlssgSet = unsafe extern "C" fn(*const ViewportHandle, *const DlssgOptions) -> i32;
type FnDlssgState = unsafe extern "C" fn(*const ViewportHandle, *mut DlssgState, *const DlssgOptions) -> i32;

pub(super) struct Sl {
    token: FnToken,
    set_tag: FnSetTag,
    set_consts: FnSetConsts,
    pub(super) sleep: Option<FnSleep>,
    pub(super) reflex_opt: Option<FnReflexOpt>,
    marker: Option<FnMarker>,
    pub(super) dlssg_set: Option<FnDlssgSet>,
    dlssg_state: Option<FnDlssgState>,
}
/// Interposer module, set by lib.rs once slInit succeeded.
pub static SL_MODULE: AtomicUsize = AtomicUsize::new(0);
static SL_FUNCS: OnceLock<Option<Sl>> = OnceLock::new();

pub(super) fn sl() -> Option<&'static Sl> {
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

pub(super) fn ensure_token(fr: &mut Frame, s: &Sl) -> bool {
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
pub(super) fn marker(fr: &Frame, s: &Sl, m: u32) {
    if let (Some(f), true) = (s.marker, fr.token != 0 && reflex::mod_drives()) {
        // SAFETY: valid token from slGetNewFrameToken; documented signature.
        in_sl(|| unsafe { f(m, fr.token) });
    }
}

/// DLSSGOptions flags while DLSS-G is on: menu detection only while the UI buffer is tagged, and
/// not while the unlocker's check counts frames (a detected menu would look like a failure).
/// The retain flag is needed here too: Streamline itself switches a frame without constants off.
pub(super) fn wanted_flags(fr: &Frame, frames: u32) -> u32 {
    let tagged = fr.hud_frame + 2 >= fr.n && fr.hud_frame > 0;
    option_flags(tagged && !mfg::unverified(frames), true)
}
pub(super) fn option_flags(menu_detection: bool, keep: bool) -> u32 {
    #[cfg(feature = "testhooks")]
    let keep = keep || std::env::var_os("ENS_ONLY_GENERATED").is_some();
    #[cfg(feature = "testhooks")]
    if std::env::var_os("ENS_ONLY_GENERATED").is_some() {
        return 1 | FLAG_RETAIN;
    }
    (if menu_detection { FLAG_MENU_DETECTION } else { 0 }) | (if keep { FLAG_RETAIN } else { 0 })
}

/// What to send Streamline this frame: Some((generated frames, keep)) or None (nothing new).
/// `want` = what the user asked for, `should` = what can run now. A pause (menu, map) keeps the
/// resources; when DLSS FG is no longer wanted they are released, also if it was paused already
/// (the setting is usually changed inside a menu).
pub(super) fn mode_change(cur: u32, kept: bool, want: u32, should: u32) -> Option<(u32, bool)> {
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
pub(super) fn set_mode_raw(fr: &mut Frame, frames: u32, keep: bool) {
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
        color_fmt: SWAP.format(),
        mvec_fmt: fr.res[1].native_format,
        depth_fmt: fr.res[0].native_format,
        hudless_fmt: SWAP.format(),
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
            give_up_if_hopeless(fr);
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
        fr.on_retry_at = fr.n + 60;
        fr.errors += 10;
        give_up_if_hopeless(fr);
    }
}

/// A present went through Streamline: a release asked for before it has happened now. (Not through
/// with_frame: also counts once frame generation is switched off for the session.)
pub(super) fn note_streamline_present() {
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
pub(super) fn release_dlssg(why: &str) {
    uikeep::set_on(false);
    uikeep::release();
    let Ok(mut g) = FRAME.lock() else { return };
    let Some(fr) = g.as_mut().filter(|fr| fr.loaded) else { return };
    if SL_DOWN.load(SeqCst) || crate::DEVICE.load(SeqCst) == 0 {
        return;
    }
    let f = proc(SL_MODULE.load(SeqCst) as HMODULE, "slFreeResources");
    if f == 0 || gpu::Vk::get().is_none() {
        log("FG: DLSS-G cannot be released early (slFreeResources or Vulkan functions missing)");
        return;
    }
    let t = std::time::Instant::now();
    let idle = gpu::wait_idle().unwrap_or(-1);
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

/// DLSS-G's state as Streamline reports it: (result, state); None without the plugin. Each query
/// starts Streamline's count of presented frames anew.
fn dlssg_state(s: &Sl) -> Option<(i32, DlssgState)> {
    let f = s.dlssg_state?;
    // SAFETY: zeroed POD with header filled; SL writes into it.
    let mut st: DlssgState = unsafe { std::mem::zeroed() };
    st.b = base(G_DLSSG_STATE, 4);
    let r = in_sl(|| unsafe { f(&VP, &mut st, std::ptr::null()) });
    Some((r, st))
}

pub(super) fn log_state(fr: &Frame, s: &Sl) {
    let Some((r, st)) = dlssg_state(s) else { return };
    log(&format!(
        "FG: state rc={r} status={:#x} presented/frame={} max={} minWH={} vram={}MB vsyncOK={} (frame {})",
        st.status, st.frames_presented, st.frames_max, st.min_wh, st.vram >> 20, st.vsync_ok, fr.n
    ));
}

/// DLSS-G reports an error, or the swap-chain is below its minimum size: (status, min size).
/// None = fine (or not known).
pub(super) fn dlssg_problem(s: &Sl) -> Option<(u32, u32)> {
    let (r, st) = dlssg_state(s)?;
    if r != 0 {
        return None;
    }
    let small = swap_size().is_some_and(|(w, h)| st.min_wh > 0 && w.min(h) < st.min_wh);
    (st.status != 0 || small).then_some((st.status, st.min_wh))
}

/// Frames Streamline presented since the last call (once per game frame -> per frame).
pub(super) fn frames_presented(s: &Sl) -> Option<u32> {
    let (r, st) = dlssg_state(s)?;
    (r == 0 && st.frames_presented > 0).then_some(st.frames_presented)
}

#[repr(C)]
struct AdapterInfo {
    b: Base,
    luid: usize,
    luid_size: u32,
    vk_physical_device: usize,
}
const G_ADAPTER: StructType = StructType { d1: 0x0677315f, d2: 0xa746, d3: 0x4492, d4: [0x9f, 0x42, 0xcb, 0x61, 0x42, 0xc9, 0xc3, 0xd4] };

/// query_caps ran before Streamline had a swap-chain.
pub(super) static CAPS_EARLY: AtomicBool = AtomicBool::new(false);

pub(super) fn query_caps(s: &Sl) {
    let m = SL_MODULE.load(SeqCst) as HMODULE;
    let f = proc(m, "slIsFeatureSupported");
    let pd = PHYS_DEV.load(SeqCst);
    if mfg::active() {
        log(&format!("FG: MFG-Unlocker companion: {}", mfg::status()));
    }
    let supported = if s.dlssg_set.is_none() {
        log("FG: the DLSS FG plugin is not loaded (dlssg=0 in ens-fg.ini, or it failed)");
        false
    } else if f != 0 && pd != 0 {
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
    if let Some((r, st)) = supported.then(|| dlssg_state(s)).flatten() {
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
        } else if s.dlssg_set.is_some() {
            log("FG: this GPU/driver does not support DLSS Frame Generation (needs GeForce RTX 40 series or newer, or RTX 20 / 30 with MFG-Unlocker loaded) -> option locked");
        }
    }
}

/// Streamline's maximum again (only ever raised). `frames_max` does not reset on a query, but the
/// presented count does: at most every 300 frames, and only with MFG-Unlocker.
pub(super) fn refresh_max(s: &Sl) {
    let Some((0, st)) = dlssg_state(s) else { return };
    let max = (st.frames_max.min(5) + 1).max(2);
    if max > CAP_MAX_MULT.load(Relaxed) {
        CAP_MAX_MULT.store(max, SeqCst);
        log(&format!("FG: Streamline now reports up to {max}x"));
    }
}

pub(super) fn build_constants(cur: &Cam, prev: &Cam, jitter: [f32; 2], mvs: [f32; 2], reset: bool) -> Option<Constants> {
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

/// Set once Streamline has been shut down: nothing may call into it afterwards.
pub(super) static SL_DOWN: AtomicBool = AtomicBool::new(false);

/// slShutdown, while the game's device still exists (NVIDIA: "call slShutdown() before
/// destroying devices"). Without it the DLSS FG plugin releases its GPU objects when the process
/// unloads it, long after the device is gone, and the driver crashes on every exit.
pub(super) fn shutdown_streamline(dev: usize) {
    // only for the device the game renders with (the one it made swap-chains on)
    if dev != crate::DEVICE.load(SeqCst) || cfg().enabled && SWAP.format() == 0 {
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

/// Called by hud.rs right after the replayed composite: tag hud-less (ours) + the game's UI.
/// hud-less (+ UI image, 0 = none: SDR has no separate UI image) for this frame.
pub(super) fn tag_hud(cmd: usize, hudless: hud::HudImg, ui_img: u64, ui_view: u64, w: u32, h: u32) {
    if fsr::active() || xefg::owns_output() {
        return; // FidelityFX / XeFG take the hud-less image at present, Streamline is idle
    }
    uikeep::note_hud(hudless.view, hudless.layout, ui_view, w, h);
    let ui_info = if ui_img == 0 { None } else { image_info(ui_img) };
    with_frame(|fr, s| {
        if s.dlssg_set.is_none() || !ensure_token(fr, s) {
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
                log(&format!("FG-HUD: hud-less + UI tagged ({w}x{h}, hud-less img {:#x} format {}, UI img {ui_img:#x}{}, UI usage {ui_usage:#x})", hudless.image, hudless.fmt, if ui_img == 0 { " (none)" } else { "" }));
            }
            fr.hud_frame = fr.n.max(1);
        }
    });
}

/// Sets the hud-less and UI tags of this frame to null (DLSS-G guide: tags whose resources are
/// not valid must be null).
pub(super) fn null_hud_tags(fr: &mut Frame, s: &Sl) {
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

fn make_resource(slot: usize, t: &Tex, default_usage: u32) -> Resource {
    let layout = tracked_layout(slot, t.img);
    let (flags, usage, mips, layers, iw, ih, ifmt) = match image_info(t.img) {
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

/// Constants + depth/MV tags for the frame of `fr.token`. No command buffer is passed: all tags are
/// eValidUntilPresent, and the layout is the one at present time.
pub(super) fn submit(fr: &mut Frame, s: &Sl, inp: &Inputs) {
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
    let ext = [0, 0, rw, rh];
    let tags = [
        ResourceTag { b: base(G_TAG, 1), resource: &fr.res[0], ty: BUF_DEPTH, lifecycle: LIFE_VALID_UNTIL_PRESENT, extent: ext },
        ResourceTag { b: base(G_TAG, 1), resource: &fr.res[1], ty: BUF_MVEC, lifecycle: LIFE_VALID_UNTIL_PRESENT, extent: ext },
    ];
    // SAFETY: documented signature; tags/resources live in `fr` (static) past the call.
    let rc_t = in_sl(|| unsafe { (s.set_tag)(fr.token, &VP, tags.as_ptr(), 2, 0) });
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
            "FG: upscaler hook frame {} tid={} render {rw}x{rh} jitter=({:.3},{:.3}) mvScale=({:.3},{:.3}) reset={reset} \
             depth img={:#x} fmt={} {}x{} layout={} usage={:#x} | mv img={:#x} fmt={} {}x{} layout={} usage={:#x} | cam({}) pos=({:.2},{:.2},{:.2}) fov={:.3} aspect={:.3} near={} far={} -> consts={rc_c} tags={rc_t}",
            fr.n, current_tid(), inp.jitter[0], inp.jitter[1], inp.mvs[0], inp.mvs[1],
            d.native, d.native_format, d.width, d.height, d.state, d.usage,
            m.native, m.native_format, m.width, m.height, m.state, m.usage,
            if inp.view_cam { "frame view" } else { "camera hook" },
            c.pos[0], c.pos[1], c.pos[2], c.fov, c.aspect, c.near, c.far
        ));
    }
}

pub(super) fn begin_render_markers(fr: &mut Frame, s: &Sl) {
    if !fr.sim_end_sent {
        marker(fr, s, PCL_SIM_END);
        marker(fr, s, PCL_RENDER_START);
        fr.sim_end_sent = true;
    }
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
