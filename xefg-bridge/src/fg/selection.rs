//! Which frame generation runs, with which multiplier: what this graphics card can do, what the
//! user chose (graphics menu, hotkeys, ens-fg.ini), and the game's settings that depend on it
//! (VSync, Reflex).
use super::*;

/// VkPhysicalDevice the game created its device on (set by lib.rs vkCreateDevice wrapper).
pub static PHYS_DEV: AtomicUsize = AtomicUsize::new(0);
/// 0 = not yet known, 1 = DLSS-G supported on this GPU/driver, 2 = not supported
pub static CAP_SUPPORTED: AtomicU32 = AtomicU32::new(0);
/// highest multiplier this GPU allows (numFramesToGenerateMax + 1), capped at 6; 0 = unknown
pub static CAP_MAX_MULT: AtomicU32 = AtomicU32::new(0);
/// DLSS FG multiplier the user asked for (menu / ini): 2..6 (0 = not set yet: ini value)
pub static REQUESTED_MULT: AtomicU32 = AtomicU32::new(0);
/// `Backend` the user asked for (u32::MAX = ini value)
static REQUESTED_BACKEND: AtomicU32 = AtomicU32::new(u32::MAX);

/// Highest multiplier to offer now: Streamline's, limited by the unlocker's menu switch on RTX 20 - 40.
pub fn max_mult() -> u32 {
    mfg::limit(CAP_MAX_MULT.load(Relaxed))
}

/// DLSS FG generated frames for this frame (0 = DLSS FG off).
pub(super) fn effective_frames() -> u32 {
    if effective_backend() != Backend::Dlss {
        return 0;
    }
    let max = max_mult().max(2);
    dlss_mult().clamp(2, max) - 1
}

/// The frame generations. The numbers are those of fg_backend in ens-fg.ini and of the menu row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Backend {
    Off = 0,
    Dlss = 1,
    Fsr = 2,
    /// ensxefg_bridge.dll
    Xess = 3,
}
impl Backend {
    pub fn from_number(n: u32) -> Option<Backend> {
        [Backend::Off, Backend::Dlss, Backend::Fsr, Backend::Xess].into_iter().find(|b| *b as u32 == n)
    }
    pub fn name(self) -> &'static str {
        match self {
            Backend::Off => "Off",
            Backend::Dlss => "DLSS FG",
            Backend::Fsr => "FSR FG",
            Backend::Xess => "XeSS FG",
        }
    }
    /// Can it be selected now?
    pub fn available(self) -> bool {
        match self {
            Backend::Off => false,
            Backend::Dlss => dlss_available(),
            Backend::Fsr => fsr_available(),
            Backend::Xess => xess_available(),
        }
    }
}
pub fn xess_available() -> bool {
    enabled() && xefg::available()
}
/// Highest XeSS FG multiplier to offer now (4 on Intel Arc, else 2 or what the unlocker allows).
pub fn xess_max_mult() -> u32 {
    crate::xess_unlock::limit(xefg::max_interpolated() + 1)
}
/// The multiplier wanted, at most what the GPU can do; shares fg_mode with DLSS FG.
pub fn xess_mult() -> u32 {
    dlss_mult().min(xess_max_mult()).max(2)
}
/// XeLL frame limit in frames shown per second (0 = off), from the menu or ens-fg.ini.
static REQUESTED_LIMIT: AtomicU32 = AtomicU32::new(u32::MAX);
pub fn xess_ui_composition() -> bool {
    cfg().xess_ui
}
pub fn xess_limit() -> u32 {
    match REQUESTED_LIMIT.load(Relaxed) {
        u32::MAX => cfg().xess_limit,
        v => v,
    }
}
pub fn request_limit(v: u32) {
    if REQUESTED_LIMIT.swap(v, SeqCst) != v {
        set_ini("xefg_limit", &v.to_string(), "# XeSS FG: most frames shown per second, generated ones included (0 = no limit) (set by the graphics menu)");
    }
}
/// Frame generation the user asked for.
pub fn requested_backend() -> Backend {
    Backend::from_number(REQUESTED_BACKEND.load(Relaxed)).unwrap_or(cfg().start_backend)
}
/// DLSS FG is not offered for a reason that has nothing to do with the graphics card: dlssg=0, or
/// Streamline failed too often.
pub fn dlss_switched_off() -> bool {
    !cfg().dlssg || GAVE_UP.load(Relaxed)
}
/// DLSS FG is possible on this GPU.
pub fn dlss_available() -> bool {
    enabled() && !GAVE_UP.load(Relaxed) && CAP_SUPPORTED.load(Relaxed) == 1 && !mfg::locked()
}
/// FSR FG is possible in this session.
pub fn fsr_available() -> bool {
    enabled() && !GAVE_UP.load(Relaxed) && cfg().fsr && fsr::available()
}
/// The requested backend if this GPU / session can do it, otherwise Off.
pub fn effective_backend() -> Backend {
    Some(requested_backend()).filter(|b| b.available()).unwrap_or(Backend::Off)
}
/// Set the requested backend and remember it in the ini.
pub fn request_backend(b: Backend) {
    let n = b as u32;
    if b != Backend::Off {
        LAST_BACKEND.store(n, Relaxed);
    }
    if REQUESTED_BACKEND.swap(n, SeqCst) != n {
        set_ini("fg_backend", &n.to_string(), "# frame generation: 0 = off, 1 = DLSS FG (GeForce RTX), 2 = FSR FG (most graphics cards), 3 = XeSS FG (set by the graphics menu / hotkey)");
    }
}
/// The frame generation used last (0 = none in this session): what fg_hotkey switches back on.
static LAST_BACKEND: AtomicU32 = AtomicU32::new(0);
/// fg_hotkey (F10): frame generation off / on; overlay_hotkey (F9). Once per frame, whoever
/// shows the picture. Edge-triggered, only while the game window has focus.
pub(super) fn hotkeys() {
    static WAS_DOWN: AtomicBool = AtomicBool::new(false);
    overlay_hotkey();
    crate::xess_unlock::tick();
    test_cycle();
    let down = hotkey_down(cfg().hotkey);
    if !down || WAS_DOWN.swap(down, Relaxed) || !foreground_is_ours() {
        WAS_DOWN.store(down, Relaxed);
        return;
    }
    let cur = effective_backend();
    if cur != Backend::Off {
        LAST_BACKEND.store(cur as u32, Relaxed);
        request_backend(Backend::Off);
        log("FG: hotkey -> off");
        return;
    }
    // back to the last one used, else whatever this GPU can do (DLSS first)
    let last = Backend::from_number(LAST_BACKEND.load(Relaxed)).filter(|b| *b != Backend::Off).unwrap_or(cfg().start_backend);
    // XeSS FG chosen, but switched off before its first swap-chain: nobody has asked yet if it works
    let untried = |b: Backend| b == Backend::Xess && last == Backend::Xess && enabled() && xefg::untried();
    match [last, Backend::Dlss, Backend::Fsr, Backend::Xess].into_iter().find(|b| b.available() || untried(*b)) {
        None => log("FG: hotkey ignored: no frame generation available on this graphics card / session"),
        Some(Backend::Dlss) if crate::game::game_vsync() == Some(true) => {
            log("FG: hotkey ignored: VSync is on in the game settings (turn it off, or pick DLSS FG in the menu, which does that)")
        }
        Some(b) => {
            request_backend(b);
            log(&format!("FG: hotkey -> {}", b.name()));
        }
    }
}
/// `fg_test_cycle=N` (hidden, not in the ini): every N frames the next frame generation, in an
/// order that goes through each change from one to another once. The ini keeps the user's choice.
/// `fg_test_toggle=N`: every N frames "XeSS FG Unlocker" is switched over.
pub(super) fn test_cycle() {
    use Backend::*;
    const ORDER: [Backend; 12] = [Dlss, Off, Fsr, Off, Xess, Dlss, Fsr, Dlss, Xess, Fsr, Xess, Off];
    static N: AtomicU32 = AtomicU32::new(0);
    static T: AtomicU32 = AtomicU32::new(0);
    if cfg().test_toggle > 0 && (T.fetch_add(1, Relaxed) + 1) % cfg().test_toggle == 0 {
        if let Some(t) = crate::xess_unlock::toggle() {
            crate::xess_unlock::set_toggle(!t.on);
        }
    }
    let every = cfg().test_cycle;
    if every == 0 {
        return;
    }
    let n = N.fetch_add(1, Relaxed) + 1;
    if n % every == 0 {
        xefg::want_probe();
        let b = ORDER[(n / every - 1) as usize % ORDER.len()];
        log(&format!("TEST: {} -> {} (frame {n}, offered: {})", effective_backend().name(), b.name(), b == Off || b.available()));
        REQUESTED_BACKEND.store(b as u32, SeqCst);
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
        set_ini("fg_mode", &m.to_string(), crate::ini_comment("fg_mode"));
    }
}
pub fn enabled() -> bool {
    cfg().enabled && SL_MODULE.load(Relaxed) != 0
}
/// DLSS FG selected (Vulkan DLSS FG has no VSync: the menu locks VSync Off while it is on).
pub(super) fn fg_selected() -> bool {
    effective_backend() == Backend::Dlss
}

pub enum VsyncAction {
    PassThrough,
    Lock,
    /// write this value back once
    Restore(u32),
}
static VSYNC_BEFORE: OnceLock<AtomicU32> = OnceLock::new();
pub(super) fn vsync_before() -> &'static AtomicU32 {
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
    if enabled() && cfg().reflex && effective_backend() != Backend::Off {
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

/// overlay_hotkey (F9): FPS overlay off / on. Once per frame.
pub(super) fn overlay_hotkey() {
    static WAS_DOWN: AtomicBool = AtomicBool::new(false);
    let down = hotkey_down(cfg().overlay_hotkey);
    if !WAS_DOWN.swap(down, Relaxed) && down && foreground_is_ours() {
        let on = !overlay::visible();
        overlay::init(on);
        overlay::reset();
        set_ini("overlay", if on { "1" } else { "0" }, "# FPS overlay (game fps / shown fps), toggled with overlay_hotkey");
        log(&format!("OVERLAY: {}", if on { "on" } else { "off" }));
    }
}
