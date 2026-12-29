//! XeSS FG through ensxefg_bridge.dll (mod folder). Without that DLL nothing happens.
//! XeSS FG only exists for Direct3D 12: while it is selected, the bridge gives the game swap-chain
//! images of its own and shows them in the game's window through D3D12 (swapchain.cpp). Any other
//! choice in the graphics menu gives the window back to Vulkan; both ways without a restart.
//! `xess=0` in ens-fg.ini leaves the bridge out.

use super::*;
use std::ffi::CString;

/// EnsxInit (ensxefg_bridge.h)
#[repr(C)]
struct BridgeInit {
    size: u32,
    frame_size: u32,
    instance: usize,
    physical: usize,
    device: usize,
    gipa: unsafe extern "system" fn(usize, *const c_char) -> crate::Pfn,
    log: unsafe extern "C" fn(*const c_char),
    acquire_queue: usize,
    frame: unsafe extern "C" fn(usize, u32, u32, *mut FrameData) -> i32,
    swapchain: unsafe extern "C" fn(u32, u32, u32, u32, *const u64, u32),
    wanted: unsafe extern "C" fn() -> i32,
    release: unsafe extern "C" fn(usize, u64, *const c_void),
    leave: unsafe extern "C" fn() -> i32,
    ui_interpolate: u32,
}

/// EnsxFrame (ensxefg_bridge.h)
#[repr(C)]
struct FrameData {
    depth: u64,
    motion: u64,
    depth_format: u32,
    motion_format: u32,
    depth_layout: u32,
    motion_layout: u32,
    depth_size: [u32; 2],
    motion_size: [u32; 2],
    render_size: [u32; 2],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset: u32,
    view: [f32; 16],
    proj: [f32; 16],
    hudless: u64,
    hudless_format: u32,
    hudless_layout: u32,
    interpolated: u32,
}

/// The functions of ensxefg_bridge.h (ensx_probe: probe.cpp) in the loaded DLL.
struct Bridge {
    hook: unsafe extern "C" fn(*const c_char, usize) -> usize,
    init: unsafe extern "C" fn(*const BridgeInit),
    state: unsafe extern "C" fn() -> i32,
    max_interpolated: unsafe extern "C" fn() -> i32,
    last_shown: unsafe extern "C" fn() -> i32,
    last_present_us: unsafe extern "C" fn(*mut u32) -> u32,
    set_limit: unsafe extern "C" fn(u32),
    probe: unsafe extern "C" fn(*const u16, *mut u8, i32) -> i32,
    offer_unlocker: unsafe extern "C" fn(usize),
    unlocker_state: unsafe extern "C" fn() -> i32,
}
/// Loaded with the game's first look-up of a Vulkan function (`load`); None = not installed or unusable.
static BRIDGE: OnceLock<Option<Bridge>> = OnceLock::new();

/// The bridge, if it is loaded already.
fn bridge() -> Option<&'static Bridge> {
    BRIDGE.get()?.as_ref()
}

fn load() -> Option<&'static Bridge> {
    BRIDGE
        .get_or_init(|| {
            if !installed() {
                log("XeFG: not offered (xess=0 in ens-fg.ini, or ensxefg_bridge.dll is missing)");
                return None;
            }
            let dll = dirs().1.join("ensxefg_bridge.dll");
            // SAFETY: NUL-terminated path.
            let m = unsafe { crate::LoadLibraryW(crate::wide(&dll).as_ptr()) };
            if m.is_null() {
                log("XeFG: ensxefg_bridge.dll does not load");
                return None;
            }
            let get = |name: &CStr| {
                // SAFETY: valid module, NUL-terminated name.
                let f = unsafe { crate::GetProcAddress(m, name.as_ptr() as *const u8) } as usize;
                if f == 0 {
                    log(&format!("XeFG: {name:?} is missing in ensxefg_bridge.dll (take it and vulkan-1.dll from the same build)"));
                }
                (f != 0).then_some(f)
            };
            // SAFETY: signatures of ensxefg_bridge.h and probe.cpp; none of them is null.
            unsafe {
                Some(Bridge {
                    hook: std::mem::transmute(get(c"ensx_hook")?),
                    init: std::mem::transmute(get(c"ensx_present_init")?),
                    state: std::mem::transmute(get(c"ensx_state")?),
                    max_interpolated: std::mem::transmute(get(c"ensx_max_interpolated")?),
                    last_shown: std::mem::transmute(get(c"ensx_last_shown")?),
                    last_present_us: std::mem::transmute(get(c"ensx_last_present_us")?),
                    set_limit: std::mem::transmute(get(c"ensx_set_limit")?),
                    probe: std::mem::transmute(get(c"ensx_probe")?),
                    offer_unlocker: std::mem::transmute(get(c"ensx_offer_unlocker")?),
                    unlocker_state: std::mem::transmute(get(c"ensx_unlocker_state")?),
                })
            }
        })
        .as_ref()
}

// Apart from ensx_offer_unlocker, these only read or store atomics in the bridge: they may be called
// from its callbacks, and before the game has a device.

/// ensx_state (0 until the bridge is loaded): 0 = Vulkan shows the picture, 2 = the bridge does,
/// -1 = Vulkan does and XeSS FG is not possible.
fn state() -> i32 {
    // SAFETY: see above.
    bridge().map_or(0, |b| unsafe { (b.state)() })
}
/// Frame limit in frames shown per second (0 = off); the bridge applies it when it changes.
fn set_limit(fps: u32) {
    if let Some(b) = bridge() {
        // SAFETY: see above.
        unsafe { (b.set_limit)(fps) }
    }
}
/// Most generated frames per rendered frame the GPU can do (at least 1).
pub fn max_interpolated() -> u32 {
    // SAFETY: see above.
    bridge().map_or(1, |b| unsafe { (b.max_interpolated)() }.clamp(1, 5) as u32)
}
/// Images the last present put on the screen (1 = no generated one).
fn last_shown() -> u32 {
    // SAFETY: see above.
    bridge().map_or(1, |b| unsafe { (b.last_shown)() }.clamp(0, 6) as u32)
}

/// The game's last vkQueuePresentKHR as a whole, and how much of it XeLL waited, in ms.
fn last_present() -> (f32, f32) {
    let mut waited = 0;
    // SAFETY: see above; `waited` is writable.
    let all = bridge().map_or(0, |b| unsafe { (b.last_present_us)(&mut waited) });
    (all as f32 / 1000.0, waited as f32 / 1000.0)
}

pub const UNLOCKER_REFUSED: i32 = -1;
pub const UNLOCKER_NONE: i32 = 0;
/// waits for the next XeSS FG swap-chain
pub const UNLOCKER_OFFERED: i32 = 1;
pub const UNLOCKER_IN_USE: i32 = 2;

/// Hand MFG-Unlocker (loaded and ready) to the bridge, which starts it with its next swap-chain.
/// 0 takes it back, if it has not been started yet.
pub fn offer_unlocker(module: usize) {
    if let Some(b) = bridge() {
        // SAFETY: the module stays loaded for good.
        unsafe { (b.offer_unlocker)(module) }
    }
}
pub fn unlocker_state() -> i32 {
    // SAFETY: see above.
    bridge().map_or(UNLOCKER_NONE, |b| unsafe { (b.unlocker_state)() })
}
/// XeSS FG does not work (any more) in this session.
pub fn failed() -> bool {
    state() < 0
}

/// The bridge shows the picture.
pub fn owns_output() -> bool {
    state() > 0
}

/// The bridge numbers its swap-chains itself from here (nextHandle in swapchain.cpp). A driver's
/// handles are small numbers or user-space addresses (below 2^47), so they never look like this.
const HANDLE_TAG: u64 = 0xE5F0;

/// A swap-chain of the bridge, alive or not: the driver does not know it. Passing it on (the
/// game's own Reflex, VK_NV_low_latency2) would make the driver follow a made-up handle.
pub fn owns(sc: u64) -> bool {
    sc >> 48 == HANDLE_TAG
}

/// The bridge knows the game's device.
static READY: AtomicBool = AtomicBool::new(false);
/// Does XeSS FG start on this graphics card? See `want_probe`.
static PROBE: AtomicU32 = AtomicU32::new(NOT_ASKED);
const NOT_ASKED: u32 = 0;
const RUNNING: u32 = 1;
const YES: u32 = 2;
const NO: u32 = 3;

/// XeSS FG can be selected.
pub fn available() -> bool {
    READY.load(Relaxed)
        && state() >= 0
        && match PROBE.load(Relaxed) {
            YES => true,
            // still selected from the last session: tried right away, without asking first
            NOT_ASKED => requested_backend() == Backend::Xess,
            _ => false,
        }
}

/// It could be selected, but nobody has asked yet whether it works here.
pub fn untried() -> bool {
    READY.load(Relaxed) && state() >= 0 && PROBE.load(Relaxed) == NOT_ASKED
}

/// The graphics menu is open: find out once whether to offer XeSS FG. It starts D3D12 and Intel's
/// DLLs for a moment, on a thread of its own; whoever never opens that menu never gets that far.
pub fn want_probe() {
    if READY.load(Relaxed) && state() == 0 && !available() && PROBE.compare_exchange(NOT_ASKED, RUNNING, Relaxed, Relaxed).is_ok() {
        let ok = std::thread::Builder::new().name("ens-xefg-probe".into()).spawn(|| {
            let ok = catch_unwind(probe).unwrap_or(false);
            PROBE.store(if ok { YES } else { NO }, Relaxed);
        });
        if ok.is_err() {
            PROBE.store(NO, Relaxed);
        }
    }
}

// ---------------------------------------------- layouts of the depth / motion-vector images
/// The game alternates between several depth images, so each one seen is followed by itself.
static TRACKED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static LAYOUTS: [AtomicU32; 8] = [const { AtomicU32::new(u32::MAX) }; 8];
static TRACK_NEXT: AtomicUsize = AtomicUsize::new(0);
static TRACKING: AtomicBool = AtomicBool::new(false);

pub fn tracking() -> bool {
    TRACKING.load(Relaxed)
}

pub fn note_layout(img: u64, layout: u32) {
    if img == 0 || !tracking() {
        return;
    }
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if t.load(Relaxed) == img {
            l.store(layout, Relaxed);
        }
    }
}

/// The game destroyed `img`: its handle may come back as another image, whose layout is unknown.
pub fn forget_image(img: u64) {
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if img != 0 && t.compare_exchange(img, 0, Relaxed, Relaxed).is_ok() {
            l.store(u32::MAX, Relaxed);
        }
    }
}

/// Layout the game's last barrier left `img` in (SHADER_READ_ONLY if none was seen); None the
/// first time an image shows up, so its barriers can be watched for a frame.
fn layout_of(img: u64) -> Option<u32> {
    for (t, l) in TRACKED.iter().zip(&LAYOUTS) {
        if t.load(Relaxed) == img {
            return Some(match l.load(Relaxed) {
                u32::MAX => 5,
                v => v,
            });
        }
    }
    let i = TRACK_NEXT.fetch_add(1, Relaxed) % TRACKED.len();
    LAYOUTS[i].store(u32::MAX, Relaxed);
    TRACKED[i].store(img, Relaxed);
    TRACKING.store(true, Relaxed);
    None
}

// ---------------------------------------------- per frame
struct History {
    anchor: [i64; 3],
    cam: Cam,
    render: [u32; 2],
}
static HISTORY: Mutex<Option<History>> = Mutex::new(None);

/// Why a frame has no depth / motion data, counted and logged (main menu, loading screens).
const WHY: [&str; 5] = ["no upscaler inputs", "no camera", "depth image not tracked", "motion-vector image not tracked", "waiting for the image layouts"];
static MISSED: [AtomicU32; 5] = [const { AtomicU32::new(0) }; 5];

fn missed<T>(why: usize) -> Option<T> {
    let n = MISSED[why].fetch_add(1, Relaxed) + 1;
    if n == 1 || n % 1800 == 0 {
        log(&format!("XeFG: no depth / motion data: {} (#{n})", WHY[why]));
    }
    if why >= 2 {
        diag::miss(diag::Miss::Untracked);
    }
    None
}

/// (format, width, height, usage) of a render target the game created.
fn input_image(img: u64) -> Option<(u32, u32, u32, u32)> {
    image_info(img).map(|i| (i.format, i.w, i.h, i.usage))
}

fn frame_data(out: &mut FrameData) -> Option<()> {
    let Some(inp) = take_inputs() else {
        // no input with a camera
        return missed(0);
    };
    let Some(cam) = inp.cam else {
        return missed(1);
    };
    let Some((depth_format, dw, dh, du)) = input_image(inp.depth.img) else {
        return missed(2);
    };
    let Some((motion_format, mw, mh, mu)) = input_image(inp.mv.img) else {
        return missed(3);
    };
    static USAGE: AtomicBool = AtomicBool::new(false);
    if (du & mu & 1) == 0 && !USAGE.swap(true, Relaxed) {
        log(&format!("XeFG: depth / motion vectors without TRANSFER_SRC (usage {du:#x} / {mu:#x})"));
    }
    let (depth_layout, motion_layout) = (layout_of(inp.depth.img), layout_of(inp.mv.img));
    let (Some(depth_layout), Some(motion_layout)) = (depth_layout, motion_layout) else {
        return missed(4);
    };
    let render = [inp.rw.min(dw).min(mw), inp.rh.min(dh).min(mh)];

    let mut history = HISTORY.lock().ok()?;
    let mut reset = inp.reset;
    let mut anchor = cam.pos;
    if let Some(h) = history.as_ref() {
        // the anchor keeps the view matrix small; a new one 2 km away counts as a cut
        let far = (0..3).any(|i| (cam.pos[i].wrapping_sub(h.anchor[i]) >> 32).unsigned_abs() > 2000);
        reset |= far || h.render != render || camera::is_cut(&h.cam, &cam);
        if !far {
            anchor = h.anchor;
        }
    } else {
        reset = true;
    }
    *history = Some(History { anchor, cam, render });

    let (view, proj) = view_and_proj(&cam, &anchor);
    *out = FrameData {
        depth: inp.depth.img,
        motion: inp.mv.img,
        depth_format,
        motion_format,
        depth_layout,
        motion_layout,
        depth_size: [dw, dh],
        motion_size: [mw, mh],
        render_size: render,
        jitter: inp.jitter,
        // the game stores UV offsets, current -> previous
        motion_scale: [inp.rw as f32, inp.rh as f32],
        reset: reset as u32,
        view,
        proj,
        hudless: 0,
        hudless_format: 0,
        hudless_layout: 0,
        interpolated: xess_mult() - 1,
    };
    if let Some(h) = hud::current().filter(|_| !hud::disabled()) {
        (out.hudless, out.hudless_format, out.hudless_layout) = (h.image, h.fmt, h.layout);
    }
    Some(())
}

/// The limit for XeLL in frames shown per second (0 = none): the menu row's, else the game's, which
/// means rendered frames. XeLL takes 20 to 1000.
fn shown_limit(row: u32, game: u32, images: u32) -> u32 {
    match (row, game * images) {
        (0, g) if (20..=1000).contains(&g) => g,
        (0, _) => 0,
        (r, _) => r,
    }
}
#[test]
fn limits() {
    assert_eq!((shown_limit(120, 60, 4), shown_limit(0, 60, 4), shown_limit(0, 0, 4), shown_limit(0, 400, 4), shown_limit(0, 30, 1)), (120, 240, 0, 0, 30));
}

/// Called by the bridge at present, on the game's present thread.
unsafe extern "C" fn frame(queue: usize, swap_w: u32, swap_h: u32, out: *mut FrameData) -> i32 {
    /// the frame before had depth / motion data
    static FILLED: AtomicBool = AtomicBool::new(false);
    /// this function's own time during the present before, in us
    static OURS: AtomicU32 = AtomicU32::new(0);
    let begin = std::time::Instant::now();
    let filled = catch_unwind(|| {
        let (all, sleep) = last_present();
        let ours = OURS.load(Relaxed) as f32 / 1000.0;
        diag::frame_times(begin, diag::Times { present: (all - sleep - ours).max(0.0), ours, sleep });
        fsr::note_present_queue(queue); // for a switch to FSR FG
        SWAP.set_size(swap_w, swap_h); // the main-view filter needs it
        with_frame(|fr, s| {
            if !fr.caps_done {
                fr.caps_done = true;
                query_caps(s);
                CAPS_EARLY.store(true, SeqCst);
            }
        });
        hotkeys();
        let on = effective_backend() == Backend::Xess;
        // the menu row belongs to XeSS FG; without it the game's own limit counts, as elsewhere
        let images = if on && FILLED.load(Relaxed) { xess_mult() } else { 1 };
        set_limit(shown_limit(if on { xess_limit() } else { 0 }, reflex::game_limit(), images));
        let filled = if on {
            // SAFETY: the bridge passes a writable EnsxFrame.
            let filled = unsafe { out.as_mut() }.is_some_and(|out| frame_data(out).is_some());
            if filled {
                crate::xess_unlock::check(xess_mult(), last_shown());
            }
            filled
        } else {
            // off in the menu: drop the queued inputs, start fresh when it is switched on
            let _ = take_inputs();
            if let Ok(mut h) = HISTORY.lock() {
                *h = None;
            }
            false
        };
        let miss = diag::take_miss();
        diag::state(filled, on, (!filled).then_some(&miss), 0, "XeSS FG");
        if overlay::visible() {
            overlay::on_frame(Some(last_shown()));
        }
        end_present(); // after the HUD-less image was read above
        FILLED.store(filled, Relaxed);
        filled as i32
    })
    .unwrap_or(0);
    OURS.store(begin.elapsed().as_micros() as u32, Relaxed);
    filled
}

/// The bridge had the window since the last call of this.
pub(super) fn take_had_window() -> bool {
    HAD_WINDOW.swap(false, SeqCst)
}
static HAD_WINDOW: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn swapchain(w: u32, h: u32, format: u32, colour_space: u32, images: *const u64, count: u32) {
    let _ = catch_unwind(|| {
        if images.is_null() {
            return;
        }
        HAD_WINDOW.store(true, SeqCst);
        // SAFETY: the bridge passes `count` image handles, valid during the call.
        let images = unsafe { std::slice::from_raw_parts(images, count as usize) };
        SWAP.set_format(format, colour_space);
        SWAP.set_size(w, h);
        SWAP.has_dst.store(true, SeqCst); // the bridge adds TRANSFER_DST
        hud::note_backbuffers(images);
        diag::new_swapchain();
        PROBE.store(YES, Relaxed);
        if let Ok(mut history) = HISTORY.lock() {
            *history = None;
        }
    });
}

/// The bridge asks for each new swap-chain: through XeSS FG?
/// 0 = no, else with this many generated images per frame (at most what the GPU can do).
unsafe extern "C" fn wanted() -> i32 {
    catch_unwind(|| if wanted_output() == Output::XeFG && !gpu::lost() && (!fsr::stopping() || fsr::teardown(0, "", fsr::PATIENCE)) { crate::xess_unlock::limit(dlss_mult()).max(2) as i32 - 1 } else { 0 }).unwrap_or(0)
}

/// XeSS FG takes over: DLSS-G and FidelityFX end. The last Vulkan swap-chain stays alive below the
/// bridge's own child window, held back like one the game destroyed: the next Vulkan swap-chain
/// takes the window over from it (oldSwapchain). Destroying it here once left the window unusable
/// after HDR was switched off in between: every later create failed, frozen picture. The game is
/// re-creating its swap-chain (`old` = the one it names); its own later destroy of that one does
/// nothing (DEAD).
fn release_window(dev: usize, old: u64, alloc: *const c_void) {
    log_swapchain_state(&format!("backend switch towards XeSS FG: before; game's create names oldSwapchain {old:#x}"));
    with_frame(|fr, _| off_for_new_swapchain(fr));
    // FidelityFX's threads submit and present until it is torn down: before the wait below
    let old_ffx = fsr::owns(old);
    if !fsr::teardown(dev, "switch to XeSS FG", fsr::PATIENCE) {
        // `wanted` answers no as long as it lasts: w_create_swapchain then sends the game away
        if old_ffx {
            dead_add(old);
            live_remove(old);
        }
        return;
    }
    gpu::wait_idle();
    release_dlssg("switch to XeSS FG");
    if old != 0 && !is_dead(old) {
        dead_add(old);
        live_remove(old);
        if !old_ffx {
            hold_back(Deferred { sc: old, dev, alloc: alloc as usize });
        }
    }
    log_swapchain_state("backend switch towards XeSS FG: after");
}
unsafe extern "C" fn release(dev: usize, old: u64, alloc: *const c_void) {
    let _ = catch_unwind(|| release_window(dev, old, alloc));
}

/// ... and at each acquire while it has the window: does the game have to make a new one?
unsafe extern "C" fn leave() -> i32 {
    catch_unwind(|| switch_wanted() || crate::xess_unlock::rebuild_wanted()).unwrap_or(false) as i32
}

/// ensxefg_bridge.dll is there and allowed.
pub fn installed() -> bool {
    xess_allowed() && dirs().1.join("ensxefg_bridge.dll").is_file()
}

/// What the game gets for the Vulkan function `name`: the bridge's replacement for the window
/// and swap-chain functions (it calls `next` for anything that is not its own), else `next`.
pub fn hook(name: &str, next: crate::Pfn) -> crate::Pfn {
    if next == 0 {
        return next;
    }
    let Some(b) = load() else { return next };
    let Ok(name) = CString::new(name) else { return next };
    // SAFETY: NUL-terminated name; `next` is the function the game would have got.
    unsafe { (b.hook)(name.as_ptr(), next) }
}

unsafe extern "C" fn bridge_log(line: *const c_char) {
    if !line.is_null() {
        // SAFETY: NUL-terminated string from the bridge, valid during the call.
        let s = unsafe { CStr::from_ptr(line) }.to_string_lossy();
        log(&format!("XeFG: {s}"));
    }
}

/// After the game's vkCreateDevice succeeded.
pub fn device_created(physical: usize, device: usize) {
    let Some(b) = load() else { return };
    let info = BridgeInit {
        size: std::mem::size_of::<BridgeInit>() as u32,
        frame_size: std::mem::size_of::<FrameData>() as u32,
        instance: crate::coexist::instance(),
        physical,
        device,
        gipa: crate::b_gipa,
        log: bridge_log,
        acquire_queue: fsr::acquire_queue(),
        frame,
        swapchain,
        wanted,
        release,
        leave,
        ui_interpolate: !crate::fg::xess_ui_composition() as u32,
    };
    // SAFETY: the struct matches EnsxInit and is copied by the bridge.
    unsafe { (b.init)(&info) };
    if state() < 0 {
        log("XeFG: ensxefg_bridge.dll and vulkan-1.dll are not from the same build -> no XeSS FG");
    } else {
        READY.store(true, Relaxed);
        crate::xess_unlock::tick(); // XeSS FG selected since the last session: load it behind the loading screen
    }
}

fn probe() -> bool {
    let Some(b) = bridge() else { return false };
    let t = std::time::Instant::now();
    let mut out = vec![0u8; 4096];
    // SAFETY: signature of ensx_probe (probe.cpp); both buffers outlive the call.
    let rc = unsafe { (b.probe)(crate::wide(&dirs().1).as_ptr(), out.as_mut_ptr(), out.len() as i32) };
    let n = out.iter().position(|&b| b == 0).unwrap_or(out.len());
    for line in String::from_utf8_lossy(&out[..n]).lines() {
        log(&format!("XeFG: {line}"));
    }
    log(&format!("XeFG: {} on this graphics card ({} ms)", if rc == 0 { "available" } else { "not available" }, t.elapsed().as_millis()));
    rc == 0
}
