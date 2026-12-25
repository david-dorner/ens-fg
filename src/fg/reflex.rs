//! The game's own NVIDIA Reflex (VK_NV_low_latency2; Enshrouded has it since build 27234833).
//!
//! Reflex must have exactly one driver. While frame generation is on that is Streamline (DLSS
//! FG needs it): the game's calls are answered here instead of reaching the driver, and its
//! Boost choice and FPS limit are carried over into Streamline's Reflex. With frame generation
//! off they pass through untouched and the mod neither sleeps nor sends markers, so the game's
//! Reflex setting works exactly as it does without the mod.
//! Game builds without their own Reflex: the mod drives it all the time.
//!
//! All four calls take the swap-chain. A FidelityFX swap-chain handle is not one the driver
//! knows, so with FSR FG they must never reach it, whoever drives Reflex.
//!
//! The game's sleep is `vkLatencySleepNV(semaphore, value)` followed by `vkWaitSemaphores` on
//! it (1 s timeout), so answering it means signalling that semaphore ourselves.
use super::*;
use std::sync::atomic::AtomicUsize;

const ST_SLEEP_MODE_INFO: u32 = 1_000_505_000;
const ST_SLEEP_INFO: u32 = 1_000_505_001;
const ST_SEMAPHORE_SIGNAL_INFO: u32 = 1_000_207_005;

type FnMode = unsafe extern "system" fn(usize, u64, *const c_void) -> i32;
type FnSleepNv = unsafe extern "system" fn(usize, u64, *const c_void) -> i32;
type FnMarkerNv = unsafe extern "system" fn(usize, u64, *const c_void);

static O_MODE: AtomicUsize = AtomicUsize::new(0);
static O_SLEEP: AtomicUsize = AtomicUsize::new(0);
static O_MARKER: AtomicUsize = AtomicUsize::new(0);
static O_TIMINGS: AtomicUsize = AtomicUsize::new(0);

/// What the game last asked for with vkSetLatencySleepModeNV.
#[derive(Clone, Copy)]
struct GameMode {
    dev: usize,
    sc: u64,
    on: u32,
    boost: u32,
    min_interval_us: u32,
}
static GAME_MODE: Mutex<Option<GameMode>> = Mutex::new(None);
/// what Streamline's Reflex is set to: (mode 0 off / 1 on / 2 boost, frame limit in us)
static APPLIED: Mutex<Option<(u32, u32)>> = Mutex::new(None);

/// The game drives Reflex itself.
fn native() -> bool {
    O_SLEEP.load(Relaxed) != 0
}

/// Streamline drives Reflex now (the mod sleeps and sends markers).
pub fn mod_drives() -> bool {
    !native() || (cfg().reflex && (effective_backend() != 0 || fsr::active()))
}

/// The sleep mode belongs to one swap-chain, and Streamline does not carry it over to a new one.
static REAPPLY: AtomicBool = AtomicBool::new(false);
pub(super) fn new_swapchain() {
    REAPPLY.store(true, SeqCst);
}

/// The driver must not see this swap-chain handle (FidelityFX's, or one already destroyed).
fn foreign(sc: u64) -> bool {
    catch_unwind(|| fsr::owns(sc) || is_dead(sc)).unwrap_or(false)
}

pub fn wrap(name: &str, r: usize) -> Option<usize> {
    let (slot, w): (&AtomicUsize, usize) = match name {
        "vkSetLatencySleepModeNV" => (&O_MODE, w_mode as *const () as usize),
        "vkLatencySleepNV" => (&O_SLEEP, w_sleep as *const () as usize),
        "vkSetLatencyMarkerNV" => (&O_MARKER, w_marker as *const () as usize),
        "vkGetLatencyTimingsNV" => (&O_TIMINGS, w_timings as *const () as usize),
        _ => return None,
    };
    if r != w {
        slot.store(r, SeqCst);
        log(&format!("FG: wrapping {name} (the game's own Reflex)"));
    }
    Some(w)
}

unsafe extern "system" fn w_mode(dev: usize, sc: u64, info: *const c_void) -> i32 {
    let _ = catch_unwind(|| {
        // VkLatencySleepModeInfoNV: lowLatencyMode @0x10, lowLatencyBoost @0x14,
        // minimumIntervalUs @0x18 (null info = off)
        let mut b = [0u8; 0x1c];
        let ok = !info.is_null() && safe_read(info as usize, &mut b);
        let u = |o: usize| if ok { u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default()) } else { 0 };
        if let Ok(mut g) = GAME_MODE.lock() {
            *g = Some(GameMode { dev, sc, on: u(0x10), boost: u(0x14), min_interval_us: u(0x18) });
        }
    });
    if foreign(sc) || catch_unwind(mod_drives).unwrap_or(false) {
        return 0; // VK_SUCCESS; applied through Streamline by sync()
    }
    // SAFETY: the function the game resolved, original arguments.
    unsafe { std::mem::transmute::<usize, FnMode>(O_MODE.load(Acquire))(dev, sc, info) }
}

/// Signals the semaphore of a VkLatencySleepInfoNV from the host. false = not done.
fn signal_now(dev: usize, info: *const c_void) -> bool {
    // sType @0, pNext @8, signalSemaphore @0x10, value @0x18
    let mut b = [0u8; 0x20];
    if info.is_null() || !safe_read(info as usize, &mut b) || u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()) != ST_SLEEP_INFO {
        return false;
    }
    static SIGNAL: OnceLock<usize> = OnceLock::new();
    let f = *SIGNAL.get_or_init(|| match crate::sys_gdpa(dev, c"vkSignalSemaphore".as_ptr()) {
        0 => crate::sys_gdpa(dev, c"vkSignalSemaphoreKHR".as_ptr()),
        f => f,
    });
    if f == 0 {
        return false;
    }
    #[repr(C)]
    struct SignalInfo {
        s_type: u32,
        next: usize,
        semaphore: u64,
        value: u64,
    }
    let si = SignalInfo {
        s_type: ST_SEMAPHORE_SIGNAL_INFO,
        next: 0,
        semaphore: u64::from_le_bytes(b[0x10..0x18].try_into().unwrap_or_default()),
        value: u64::from_le_bytes(b[0x18..0x20].try_into().unwrap_or_default()),
    };
    // SAFETY: the real vkSignalSemaphore of this device; the struct outlives the call; semaphore
    // and value are the ones the game just asked the driver to signal.
    let r = unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, *const SignalInfo) -> i32>(f)(dev, &si) };
    r == 0
}

unsafe extern "system" fn w_sleep(dev: usize, sc: u64, info: *const c_void) -> i32 {
    let fake = foreign(sc);
    if catch_unwind(|| (fake || mod_drives()) && signal_now(dev, info)).unwrap_or(false) {
        return 0;
    }
    if fake {
        return -1; // VK_ERROR_OUT_OF_HOST_MEMORY: the game logs it and does not wait
    }
    // SAFETY: the function the game resolved, original arguments (it signals the semaphore).
    unsafe { std::mem::transmute::<usize, FnSleepNv>(O_SLEEP.load(Acquire))(dev, sc, info) }
}

unsafe extern "system" fn w_marker(dev: usize, sc: u64, info: *const c_void) {
    if foreign(sc) || catch_unwind(mod_drives).unwrap_or(false) {
        return; // Streamline sends its own
    }
    // SAFETY: the function the game resolved, original arguments.
    unsafe { std::mem::transmute::<usize, FnMarkerNv>(O_MARKER.load(Acquire))(dev, sc, info) }
}

unsafe extern "system" fn w_timings(dev: usize, sc: u64, info: *mut u8) {
    if foreign(sc) {
        // VkGetLatencyMarkerInfoNV: timingCount @0x10 -> no timings
        let count = info as usize + 0x10;
        if !info.is_null() && crate::writable(count, 4) {
            // SAFETY: the game's output struct, checked writable.
            unsafe { (count as *mut u32).write_unaligned(0) };
        }
        return;
    }
    // SAFETY: the function the game resolved, original arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize, u64, *mut u8)>(O_TIMINGS.load(Acquire))(dev, sc, info) }
}

/// Brings Streamline's Reflex in line with who drives it. Called every frame (present thread).
pub(super) fn sync(s: &Sl) {
    if !cfg().reflex {
        return;
    }
    let Some(set) = s.reflex_opt else { return };
    let want = if !native() {
        (1, 0)
    } else if mod_drives() {
        // frame generation runs with Reflex on, whatever the game's setting says
        let g = GAME_MODE.lock().ok().and_then(|g| *g);
        g.map(|g| (if g.on != 0 && g.boost != 0 { 2 } else { 1 }, g.min_interval_us)).unwrap_or((1, 0))
    } else {
        (0, 0)
    };
    let Ok(mut applied) = APPLIED.lock() else { return };
    let before = *applied;
    let again = want.0 != 0 && REAPPLY.swap(false, SeqCst);
    if before == Some(want) && !again {
        return;
    }
    *applied = Some(want);
    // never switched on by us: nothing to switch off (and the game's own mode stays as it is)
    if want.0 == 0 && before.is_none() {
        return;
    }
    let o = ReflexOptions { b: base(G_REFLEX_OPT, 1), mode: want.0, frame_limit_us: want.1, use_markers: 0, virtual_key: 0, id_thread: 0 };
    // SAFETY: documented signature; the options outlive the call.
    let r = in_sl(|| unsafe { set(&o) });
    log(&format!("FG: slReflexSetOptions(mode {}, frame limit {} us) -> {r}", want.0, want.1));
    if native() && want.0 == 0 {
        restore_game_mode();
    }
}

/// Hands Reflex back to the game: its last sleep mode goes to the driver again.
fn restore_game_mode() {
    let Some(g) = GAME_MODE.lock().ok().and_then(|g| *g) else { return };
    let f = O_MODE.load(Acquire);
    if f == 0 || !swapchain_alive(g.sc) {
        return; // a new swap-chain gets its mode from the game itself
    }
    #[repr(C)]
    struct ModeInfo {
        s_type: u32,
        next: usize,
        on: u32,
        boost: u32,
        min_interval_us: u32,
    }
    let mi = ModeInfo { s_type: ST_SLEEP_MODE_INFO, next: 0, on: g.on, boost: g.boost, min_interval_us: g.min_interval_us };
    // SAFETY: the game's vkSetLatencySleepModeNV with the device and (still alive) swap-chain it
    // used itself; the struct outlives the call.
    let r = unsafe { std::mem::transmute::<usize, FnMode>(f)(g.dev, g.sc, &mi as *const ModeInfo as *const c_void) };
    log(&format!("FG: Reflex handed back to the game (on {}, boost {}, limit {} us) -> {r}", g.on, g.boost, g.min_interval_us));
}
