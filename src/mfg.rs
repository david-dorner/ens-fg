//! Optional MFG-Unlocker companion (experimental): DLSS Frame Generation up to 6x on RTX 20 / 30,
//! 3x - 6x on RTX 40.
//!
//! It can only be loaded at start-up, so on these cards it always is (`mfg_unlocker=0` in the ini
//! prevents that). What it unlocks is offered only while the player's menu switch is on
//! (`dlss_fg_unlocker`, off by default): the DLL itself follows the options this mod submits, so the
//! switch works at once. While it is off, RTX 20 / 30 never get DLSS FG and RTX 40 at most 2x.
//!
//! MFG-Unlocker is an in-process set of Streamline and NGX hooks. It must be loaded after
//! `sl.interposer.dll` and before `slInit` so its hooks cover the whole start-up. This mod stays
//! the only Vulkan proxy and keeps calling Streamline normally.
//!
//! It is loaded only when gpu.rs finds an RTX 20 / 30 / 40 and no RTX 50 or newer. On every other
//! PC the DLL is never mapped, and `route()` is false, so nothing in this mod behaves differently.
//!
//! Only the exact overlay-free copy pinned for this build is accepted (version and SHA-256). Its
//! status query proves that the module owns the backend, not that frames are generated: that
//! comes from Streamline's presented-frame count while DLSS FG is on (the runtime check below).
use super::*;
use crate::gpu::Family;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};

/// `MFGUnlocker.integration.dll` produced by `tools/prepare-mfg-unlocker.ps1`. The official
/// v1.8.1 DLL has the same file version and export, but its overlay bypasses this proxy's
/// Vulkan device/present wrappers, so checking the version alone would accept a broken mix.
const COMPANION_SHA256: &str = "043c03da539ecbbf6c85935272fce50b7c1b46d0d9de51c625dd6350d5299cdc";

const STATE_DISABLED: u32 = 0;
const STATE_ABSENT: u32 = 1;
const STATE_REJECTED: u32 = 2;
const STATE_ACTIVE: u32 = 3;
const STATE_FAILED: u32 = 4;
const PROBE_TIMEOUT_MS: u64 = 10_000;
/// Good samples needed (one per game frame).
const PROBE_GOOD: u32 = 10;

static STATE: AtomicU32 = AtomicU32::new(STATE_DISABLED);
static RUNTIME_BLOCKED: AtomicBool = AtomicBool::new(false);
/// Highest multiplier the runtime check has seen working (0 = none yet).
static VERIFIED: AtomicU32 = AtomicU32::new(0);
/// Multiplier cap after a failed check above 2x (0 = none).
static LOWERED_MAX: AtomicU32 = AtomicU32::new(0);
/// Start of the current verification window, or 0 when no window is open.
static PROBE_START_MS: AtomicU64 = AtomicU64::new(0);
static PROBE_EXPECTED: AtomicU32 = AtomicU32::new(0);
static PROBE_LAST_PRESENTED: AtomicU32 = AtomicU32::new(0);
static PROBE_GOOD_SAMPLES: AtomicU32 = AtomicU32::new(0);
/// The first count of a window covers all the time since the last query: not used.
static PROBE_FIRST: AtomicBool = AtomicBool::new(true);
/// Time the game actually owned the foreground while the probe was open. Streamline pauses
/// DLSS-G when its window is not focused, so wall-clock time spent in another application
/// is not evidence of a failed generator.
static PROBE_FOCUSED_MS: AtomicU64 = AtomicU64::new(0);
static PROBE_LAST_FOCUSED_TICK_MS: AtomicU64 = AtomicU64::new(0);

fn supported_version(v: Option<(u32, u32, u32, u32)>) -> bool {
    matches!(v, Some((1, 8, 1, _)))
}

fn now_ms() -> u64 {
    ms_since_start().min(u64::MAX as u128) as u64
}

fn sha256_file(path: &Path) -> Option<[u8; 32]> {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptOpenAlgorithmProvider(
            algorithm: *mut *mut c_void,
            id: *const u16,
            implementation: *const u16,
            flags: u32,
        ) -> i32;
        fn BCryptHash(
            algorithm: *mut c_void,
            secret: *const u8,
            secret_len: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
        ) -> i32;
        fn BCryptCloseAlgorithmProvider(algorithm: *mut c_void, flags: u32) -> i32;
    }
    let data = std::fs::read(path).ok()?;
    let input_len = u32::try_from(data.len()).ok()?;
    let mut provider: *mut c_void = std::ptr::null_mut();
    // BCRYPT_SHA256_ALGORITHM is the UTF-16 literal "SHA256".
    let name: [u16; 7] = [
        b'S' as u16, b'H' as u16, b'A' as u16, b'2' as u16, b'5' as u16, b'6' as u16, 0,
    ];
    // SAFETY: all pointers are valid for these calls; provider is closed on every success path.
    let status = unsafe { BCryptOpenAlgorithmProvider(&mut provider, name.as_ptr(), std::ptr::null(), 0) };
    if status < 0 || provider.is_null() {
        return None;
    }
    let mut digest = [0u8; 32];
    // SAFETY: input and output buffers remain valid for the call; SHA256 has a 32-byte digest.
    let status = unsafe {
        BCryptHash(
            provider,
            std::ptr::null(),
            0,
            data.as_ptr(),
            input_len,
            digest.as_mut_ptr(),
            digest.len() as u32,
        )
    };
    // SAFETY: provider came from BCryptOpenAlgorithmProvider and has not been closed yet.
    unsafe {
        BCryptCloseAlgorithmProvider(provider, 0);
    }
    (status >= 0).then_some(digest)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        text.push(DIGITS[(byte >> 4) as usize] as char);
        text.push(DIGITS[(byte & 15) as usize] as char);
    }
    text
}

fn fail(message: &str) {
    STATE.store(STATE_FAILED, SeqCst);
    log(&format!("MFG: {message}"));
}

pub fn status() -> &'static str {
    match STATE.load(Acquire) {
        STATE_DISABLED => "not used",
        STATE_ABSENT => "MFGUnlocker.dll not present",
        STATE_REJECTED => "companion rejected",
        STATE_ACTIVE if RUNTIME_BLOCKED.load(Acquire) => "DLSS FG off for this session: no generated frames seen",
        STATE_ACTIVE if VERIFIED.load(Acquire) > 0 => "loaded; generated frames seen",
        STATE_ACTIVE => "loaded",
        _ => "failed to initialise",
    }
}

/// The companion is loaded and owns its backend.
pub fn active() -> bool {
    STATE.load(Acquire) == STATE_ACTIVE
}

/// The companion serves the card the game runs on (this card's generation), otherwise None.
fn route() -> Option<Family> {
    if !active() {
        return None;
    }
    Some(crate::gpu::game_family()).filter(|f| matches!(f, Family::Turing | Family::Ampere | Family::Ada))
}

/// Loaded, but the game's card could not be told apart: DLSS FG stays off instead of being unlocked.
fn unidentified() -> bool {
    active() && crate::gpu::game_family() == Family::Other
}

/// Highest multiplier to offer now, from the one Streamline reports.
pub fn limit(reported: u32) -> u32 {
    if unidentified() {
        return reported.min(2);
    }
    limit_for(route(), SWITCH.load(Relaxed), reported, LOWERED_MAX.load(Relaxed))
}
fn limit_for(route: Option<Family>, on: bool, reported: u32, lowered: u32) -> u32 {
    match route {
        None => reported,
        Some(_) if !on => reported.min(2),
        Some(_) if lowered != 0 => reported.min(lowered),
        Some(_) => reported,
    }
}
/// The companion raises the maximum while NGX starts, which may be after the first query.
pub fn may_raise_limit() -> bool {
    route().is_some()
}

/// RTX 20 / 30: DLSS FG exists only through the companion, so not while the switch is off or after a
/// check that saw no generated frames.
pub fn locked() -> bool {
    unidentified() || locked_for(route(), SWITCH.load(Relaxed), RUNTIME_BLOCKED.load(Acquire))
}
fn locked_for(route: Option<Family>, on: bool, blocked: bool) -> bool {
    matches!(route, Some(Family::Turing | Family::Ampere)) && (!on || blocked)
}

/// Will `prepare` load the DLL? (asked first, so the crash guard covers the load itself)
pub fn will_load(fg: &Path, enabled: bool) -> bool {
    enabled && fg.join("MFGUnlocker.dll").is_file() && crate::gpu::unlocker_wanted()
}

/// What the menu shows for the unlocker's switch.
pub struct Toggle {
    pub on: bool,
    /// false: greyed out
    pub usable: bool,
    pub desc: &'static [u8],
}
/// The player's menu switch (`dlss_fg_unlocker`).
static SWITCH: AtomicBool = AtomicBool::new(false);
/// `mfg_unlocker` in the ini: the companion may be loaded at all.
static MAY_LOAD: AtomicBool = AtomicBool::new(false);
/// Not loaded in this session because the game crashed with it before.
static HELD_BACK: AtomicBool = AtomicBool::new(false);

macro_rules! desc {
    ($what:literal, $state:literal) => {
        concat!("EXPERIMENTAL, may cause crashes or visual glitches. ", $what, $state).as_bytes()
    };
}
macro_rules! descs {
    ($what:literal) => {
        [
            desc!($what, ""),
            desc!($what, "\nIt was not loaded, because the game crashed with it. To try again, switch it on and restart the game."),
            desc!($what, "\nRestart the game to load it again."),
            desc!($what, "\nIt could not be loaded (see ens-fg.log)."),
            desc!($what, "\nNo generated frames appeared, so DLSS FG was switched off. To try again, switch this off and on."),
        ]
    };
}
const DESC_2030: [&[u8]; 5] = descs!("Unlocks NVIDIA DLSS Frame Generation, 2x to 6x, on GeForce RTX 20 and 30 cards.");
const DESC_40: [&[u8]; 5] = descs!("Unlocks 3x to 6x NVIDIA DLSS Frame Generation on GeForce RTX 40 cards.");

/// The menu row, or None where it must not appear: only when the game runs on an RTX 20 / 30 / 40, no
/// RTX 50 is in the PC, the companion is in the mod folder and the ini allows it.
pub fn toggle() -> Option<Toggle> {
    static PRESENT: OnceLock<bool> = OnceLock::new();
    if !MAY_LOAD.load(Relaxed) || !crate::gpu::unlocker_wanted() || !*PRESENT.get_or_init(|| dirs().1.join("MFGUnlocker.dll").is_file()) {
        return None;
    }
    toggle_for(crate::gpu::game_family(), SWITCH.load(Relaxed), HELD_BACK.load(Relaxed), active(), RUNTIME_BLOCKED.load(Acquire))
}
fn toggle_for(family: Family, on: bool, held_back: bool, active: bool, blocked: bool) -> Option<Toggle> {
    let texts = match family {
        Family::Turing | Family::Ampere => &DESC_2030,
        Family::Ada => &DESC_40,
        Family::Other | Family::Native => return None,
    };
    let state = match (held_back, on) {
        (true, false) => 1,
        (true, true) => 2,
        _ if !active => 3,
        (false, true) if blocked => 4,
        _ => 0,
    };
    Some(Toggle { on: on && state != 3, usable: state != 3, desc: texts[state] })
}
/// The player changed the switch: used at once (after a crash with the companion: from the next start).
pub fn set_toggle(on: bool) {
    // a new try after a failed check
    RUNTIME_BLOCKED.store(false, SeqCst);
    LOWERED_MAX.store(0, SeqCst);
    VERIFIED.store(0, SeqCst);
    SWITCH.store(on, SeqCst);
    save_switch(on);
    if HELD_BACK.load(Relaxed) {
        hold_back(!on);
    }
    log(&format!("MENU: DLSS FG Unlocker -> {}", if on { "On" } else { "Off" }));
}
fn save_switch(on: bool) {
    fg::set_ini("dlss_fg_unlocker", if on { "1" } else { "0" }, crate::ini_comment("dlss_fg_unlocker"));
}
/// While this file exists the companion is not loaded.
fn crashed_note() -> PathBuf {
    dirs().1.join("ens-fg.unlocker-crashed")
}
fn hold_back(on: bool) {
    let _ = if on {
        std::fs::write(crashed_note(), "The game ended early with MFG-Unlocker loaded. It is not loaded until \"DLSS FG Unlocker\" is switched on in the graphics menu (or this file is deleted).\r\n")
    } else {
        std::fs::remove_file(crashed_note())
    };
}

/// Exists while DLSS FG is being switched on with the companion loaded. Still there at the next
/// start: the game died in that moment, which can be long after the general crash guard's 15 s.
fn marker() -> PathBuf {
    dirs().1.join("ens-fg.unlocker-check")
}
static MARKED: AtomicBool = AtomicBool::new(false);
fn mark(on: bool) {
    if MARKED.swap(on, AcqRel) != on {
        let _ = if on { std::fs::write(marker(), "DLSS FG is being switched on with MFG-Unlocker\r\n") } else { std::fs::remove_file(marker()) };
    }
}
/// This many generated frames still have to be seen working (with the companion only).
pub fn unverified(generated_frames: u32) -> bool {
    generated_frames > 0 && route().is_some() && generated_frames + 1 > VERIFIED.load(Acquire)
}
/// Right before Streamline gets options with generated frames.
pub fn before_options(generated_frames: u32) {
    if unverified(generated_frames) {
        mark(true);
    }
}
/// The game shut down in order (or the options were refused).
pub fn unmark() {
    mark(false);
}

/// Start-up, with both ini settings: may the companion be loaded now? After a session that crashed with
/// it, the menu switch goes off and it is not loaded until the player switches it on again.
pub fn start(may_load: bool, switch: bool, crashed_with_it: bool) -> bool {
    let died_switching_on = marker().is_file();
    if died_switching_on {
        let _ = std::fs::remove_file(marker());
    }
    MAY_LOAD.store(may_load, SeqCst);
    let crashed = may_load && (crashed_with_it || died_switching_on);
    if crashed {
        hold_back(true);
        if switch {
            save_switch(false);
        }
    }
    let held_back = may_load && (crashed || crashed_note().is_file());
    if held_back {
        log("CRASH GUARD: the game ended early with MFG-Unlocker loaded -> not loaded until \"DLSS FG Unlocker\" is switched on in the graphics menu");
    }
    SWITCH.store(switch && !crashed, SeqCst);
    HELD_BACK.store(held_back, SeqCst);
    may_load && !held_back
}

/// MFG-Unlocker installed on its own (as winmm.dll, version.dll, ...) already runs in this process:
/// it holds this per-process mutex. A second copy would only be suppressed.
fn other_copy_running() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> usize;
        fn CloseHandle(h: usize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    let name = format!("Local\\RTX40MFG-SingleModule-{}", std::process::id());
    // SAFETY: NUL-terminated name; the handle is closed right away.
    unsafe {
        let h = OpenMutexW(SYNCHRONIZE, 0, wide(Path::new(&name)).as_ptr());
        h != 0 && CloseHandle(h) != 0
    }
}

/// Load MFGUnlocker.dll from the mod folder. Called between loading `sl.interposer.dll`
/// and `slInit`; a missing or rejected companion leaves the stock host path intact.
pub fn prepare(fg: &Path, enabled: bool) -> bool {
    if !enabled {
        STATE.store(STATE_DISABLED, Release);
        log("MFG: companion not used (mfg_unlocker=0, dlssg=0 or the crash guard)");
        return false;
    }
    if !crate::gpu::unlocker_wanted() {
        STATE.store(STATE_DISABLED, Release);
        log("MFG: companion not loaded: only for GeForce RTX 20 / 30 / 40 without an RTX 50 or newer in the PC");
        return false;
    }
    let path = fg.join("MFGUnlocker.dll");
    if !path.is_file() {
        STATE.store(STATE_ABSENT, Release);
        log(&format!(
            "MFG: {} not present -> stock Streamline / DLSS support only",
            path.display()
        ));
        return false;
    }
    if other_copy_running() {
        STATE.store(STATE_REJECTED, Release);
        log("MFG: MFG-Unlocker is already installed on its own (winmm.dll, version.dll, ...) and runs in this game -> our copy is not loaded; remove that file, its overlay can keep frame generation from starting");
        return false;
    }
    let version = dlss::file_version(&path);
    log(&format!(
        "MFG: companion {} version {}",
        path.display(),
        version
            .map(|v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3))
            .unwrap_or_else(|| "unknown".into())
    ));
    if !supported_version(version) {
        STATE.store(STATE_REJECTED, Release);
        log("MFG: companion version is not the pinned 1.8.1 series -> not loaded");
        return false;
    }
    let digest = sha256_file(&path);
    let got = digest.as_ref().map(|hash| hex(hash));
    if got.as_deref() != Some(COMPANION_SHA256) {
        STATE.store(STATE_REJECTED, Release);
        log(&format!(
            "MFG: companion SHA-256 {} is not the pinned overlay-free integration copy ({COMPANION_SHA256}) -> not loaded; use the MFGUnlocker.dll packaged by this mod",
            got.as_deref().unwrap_or("unavailable")
        ));
        return false;
    }
    log(&format!("MFG: companion SHA-256 verified ({COMPANION_SHA256})"));
    // SAFETY: absolute NUL-terminated path; loading runs the companion's DllMain and its
    // own lifetime pin. The handle is kept for the session and never freed by this module.
    let module = unsafe { LoadLibraryW(wide(&path).as_ptr()) };
    if module.is_null() {
        let error = std::io::Error::last_os_error();
        fail(&format!(
            "LoadLibrary failed for {}: {error}",
            path.display()
        ));
        return false;
    }
    let query = proc(module, "MfgUnlockSingleModuleQuery");
    if query == 0 {
        fail("loaded DLL does not export MfgUnlockSingleModuleQuery; backend ownership is not proven");
        return false;
    }
    // Version 1 of the public status structure is 64 bytes. Only backendOwner and
    // duplicateSuppressed are used here; overlay counters are diagnostics, not readiness.
    let mut raw = [0u32; 16];
    raw[0] = (raw.len() * std::mem::size_of::<u32>()) as u32;
    type QueryFn = unsafe extern "system" fn(*mut u32) -> i32;
    // SAFETY: the function is exported by the loaded companion; `raw` is a writable
    // 64-byte buffer whose requested size matches the v1 contract.
    let queried = unsafe { std::mem::transmute::<usize, QueryFn>(query)(raw.as_mut_ptr()) };
    if queried == 0 {
        fail("MfgUnlockSingleModuleQuery rejected its v1 status request");
        return false;
    }
    let backend_owner = raw[2];
    let duplicate = raw[3];
    log(&format!(
        "MFG: status query ok: version={} backendOwner={} duplicateSuppressed={} dxgiHooked={} vulkanHooked={} module={:#x}",
        raw[1], backend_owner, duplicate, raw[4], raw[5], module as usize
    ));
    if backend_owner != 1 || duplicate != 0 {
        fail("backend is not owned by this copy (duplicate or suppressed initialisation) -> companion unavailable");
        return false;
    }
    STATE.store(STATE_ACTIVE, Release);
    log("MFG: companion accepted before slInit");
    true
}

/// slInit failed after the companion loaded. Keep the stock fallback and make the log clear.
pub fn streamline_failed() {
    if active() {
        fail("slInit failed after loading the companion -> stock Streamline fallback");
    }
}

/// Is the runtime check open? (DLSS FG was switched on at a multiplier not seen working yet)
pub fn checking() -> bool {
    active() && PROBE_START_MS.load(Acquire) != 0
}

/// Streamline accepted DLSS FG options with this many generated frames: watch the presented-frame
/// count, unless this multiplier (or a higher one) was already seen working.
pub fn options_accepted(generated_frames: u32) {
    let expected = generated_frames.saturating_add(1).max(2);
    if route().is_none() {
        return;
    }
    if expected <= VERIFIED.load(Acquire) {
        // back to a mode that is known to work: a check of a higher one must not go on counting
        options_off();
        return;
    }
    if checking() && PROBE_EXPECTED.load(Relaxed) == expected {
        return;
    }
    PROBE_EXPECTED.store(expected, Relaxed);
    PROBE_LAST_PRESENTED.store(0, Relaxed);
    PROBE_GOOD_SAMPLES.store(0, Relaxed);
    PROBE_FIRST.store(true, Relaxed);
    PROBE_FOCUSED_MS.store(0, Relaxed);
    PROBE_LAST_FOCUSED_TICK_MS.store(0, Relaxed);
    PROBE_START_MS.store(now_ms().max(1), Release);
    log(&format!("MFG: DLSS FG {expected}x switched on; checking that {expected} frames are shown per game frame (up to {} s with the game in front)", PROBE_TIMEOUT_MS / 1000));
}

/// DLSS FG went off before the check finished: the next switch-on starts a new one.
pub fn options_off() {
    mark(false);
    PROBE_START_MS.store(0, Release);
}

/// One game frame while checking. `presented` = Streamline's count since the last query (the
/// caller queries it once per frame; the count resets on every query). Time without focus does
/// not count: Streamline pauses DLSS-G then. Returns what the caller has to do.
pub fn check(focused: bool, presented: Option<u32>) -> Check {
    if !checking() {
        return Check::Wait;
    }
    if !focused {
        PROBE_LAST_FOCUSED_TICK_MS.store(0, Relaxed);
        PROBE_FIRST.store(true, Relaxed);
        return Check::Wait;
    }
    let now = now_ms().max(1);
    let last = PROBE_LAST_FOCUSED_TICK_MS.swap(now, AcqRel);
    if last != 0 {
        // a loading hitch is one long frame, not seconds of failed frame generation
        PROBE_FOCUSED_MS.fetch_add(now.saturating_sub(last).min(250), Relaxed);
    }
    let expected = PROBE_EXPECTED.load(Relaxed);
    let shown = presented.unwrap_or(0);
    if !PROBE_FIRST.swap(false, Relaxed) {
        PROBE_LAST_PRESENTED.store(shown, Relaxed);
        if shown >= expected && PROBE_GOOD_SAMPLES.fetch_add(1, AcqRel) + 1 >= PROBE_GOOD {
            VERIFIED.fetch_max(expected, AcqRel);
            PROBE_START_MS.store(0, Release);
            mark(false);
            log(&format!("MFG: {expected}x works: Streamline shows {shown} frames per game frame"));
            return Check::Wait;
        }
    }
    if PROBE_FOCUSED_MS.load(Acquire) < PROBE_TIMEOUT_MS {
        return Check::Wait;
    }
    PROBE_START_MS.store(0, Release);
    mark(false);
    let what = on_timeout(route(), expected);
    log(&format!(
        "MFG: {expected}x did not work: {} good frames in {} s, last count {} -> {}",
        PROBE_GOOD_SAMPLES.load(Relaxed),
        PROBE_TIMEOUT_MS / 1000,
        PROBE_LAST_PRESENTED.load(Relaxed),
        match what {
            Check::Lower(m) => format!("limited to {m}x for this session"),
            Check::Off => "DLSS FG off for this session".into(),
            Check::Wait => "left on (2x on RTX 40 is NVIDIA's own)".into(),
        }
    ));
    match what {
        Check::Lower(m) => LOWERED_MAX.store(m, SeqCst),
        Check::Off => RUNTIME_BLOCKED.store(true, SeqCst),
        Check::Wait => {
            VERIFIED.fetch_max(expected, AcqRel);
        }
    }
    what
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Check {
    /// nothing to do
    Wait,
    /// this multiplier generates nothing: offer at most this one
    Lower(u32),
    /// nothing is generated at all: DLSS FG off
    Off,
}

fn on_timeout(route: Option<Family>, expected: u32) -> Check {
    match route {
        Some(_) if expected > 2 => Check::Lower(2),
        // RTX 40 does 2x without the companion as well: never take it away
        Some(Family::Ada) | None => Check::Wait,
        Some(_) => Check::Off,
    }
}

pub fn selftest() -> bool {
    use Family::*;
    // the only cards the companion may change anything for, and only with the switch on
    let limits = limit_for(None, false, 6, 0) == 6
        && limit_for(None, true, 6, 2) == 6
        && limit_for(Some(Turing), true, 6, 0) == 6
        && limit_for(Some(Ampere), true, 6, 2) == 2
        && limit_for(Some(Ada), true, 6, 0) == 6
        && limit_for(Some(Ada), true, 2, 0) == 2
        && limit_for(Some(Ada), false, 6, 0) == 2
        && !locked_for(None, false, true)
        && !locked_for(Some(Ada), false, false)
        && locked_for(Some(Ampere), false, false)
        && locked_for(Some(Turing), true, true)
        && !locked_for(Some(Ampere), true, false);
    let timeouts = on_timeout(Some(Ada), 4) == Check::Lower(2) && on_timeout(Some(Ada), 2) == Check::Wait && on_timeout(Some(Ampere), 6) == Check::Lower(2) && on_timeout(Some(Ampere), 2) == Check::Off && on_timeout(Some(Turing), 2) == Check::Off && on_timeout(None, 6) == Check::Wait;
    let version = supported_version(Some((1, 8, 1, 72))) && !supported_version(Some((1, 7, 3, 5))) && !supported_version(None);
    // the menu row: only on RTX 20 / 30 / 40, with the matching text
    let row = |f, on, held, act, bl| toggle_for(f, on, held, act, bl).map(|t| (t.on, t.usable, t.desc));
    let menu = row(Native, true, false, true, false).is_none()
        && row(Other, false, false, false, false).is_none()
        && row(Ampere, false, false, true, false) == Some((false, true, DESC_2030[0]))
        && row(Ada, true, false, true, false) == Some((true, true, DESC_40[0]))
        && row(Ada, false, true, false, false) == Some((false, true, DESC_40[1]))
        && row(Turing, true, true, false, false) == Some((true, true, DESC_2030[2]))
        && row(Ampere, true, false, false, false) == Some((false, false, DESC_2030[3]))
        && row(Ampere, true, false, true, true) == Some((true, true, DESC_2030[4]));
    // never mapped where gpu.rs says no
    let gate = crate::gpu::unlocker_wanted() || !active();
    log(&format!("SELFTEST mfg: limits={limits} timeouts={timeouts} version={version} menu={menu} gate={gate}; companion: {}", status()));
    limits && timeouts && version && menu && gate
}

#[cfg(test)]
mod tests {
    use super::supported_version;

    #[test]
    fn accepts_only_the_pinned_series() {
        assert!(supported_version(Some((1, 8, 1, 72))));
        assert!(!supported_version(Some((1, 8, 0, 5))));
        assert!(!supported_version(Some((1, 8, 2, 0))));
        assert!(!supported_version(None));
    }

    #[test]
    fn hex_encodes_the_pinned_hash() {
        assert_eq!(super::hex(&[0x00, 0x2f, 0x87, 0xff]), "002f87ff");
        assert_eq!(super::COMPANION_SHA256.len(), 64);
    }
}
