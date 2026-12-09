//! DLSS model (preset) selection: a "DLSS Model" row under the DLSS quality row (and under
//! Anti-Aliasing when DLAA is selected) with Auto / M / L / K / J, applied instantly.
//!
//! How the game does it (static analysis of build 25988036):
//!   * The game creates the DLSS feature in its "DLSS Initialize" render command: five
//!     NVSDK_NGX_Parameter_SetUI calls (helper 0x1412d0870) for DLSS.Hint.Render.Preset.{DLAA,
//!     Quality,Balanced,Performance,UltraPerformance}, all with ctx+0xd4 which is always 0
//!     (Default), then `call 0x1412d1930` (NGX CreateFeature wrapper) at 0x141004435 with
//!     r8 = the NVSDK_NGX_Parameter*. Non-zero hints are respected by NGX; 0 = NVIDIA's default.
//!     -> hook that call: set all six hint keys to the chosen preset, then create.
//!   * The preset is fixed for the lifetime of a DLSS feature (DLSS guide 3.2/3.12), so a change
//!     needs release + create. The per-frame function FUN_140118d40(fb, U, sizes) (call at
//!     0x14012a8e4) sends that command whenever the render size changed or the byte U+0x2c is
//!     set (the game sets it itself after making / destroying a context; it is the same path a
//!     render-size change takes) -> hook that call: set U+0x2c once when the chosen preset
//!     differs from the one the current feature was created with.
//!   * Menu: the DLSS quality list widget is called once, at 0x140c45b2a -> hook it and draw our
//!     row right after it with the game's generic list widget. DLAA has no sub-list; the
//!     Anti-Aliasing hook (game.rs) draws the row after the AA list when AA == DLAA.
//! Every hook calls the original and returns its result; our part runs inside catch_unwind.
use super::*;
use crate::patch::{self, Hook};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// NVSDK_NGX_DLSS_Hint_Render_Preset values offered (DLSS SDK 310.9: J..M are current).
/// 0 = Auto (per GPU generation, see auto_value), J..M = fixed.
const PRESETS: [(u32, &[u8]); 5] = [(0, b"Auto"), (13, b"M"), (12, b"L"), (11, b"K"), (10, b"J")];
const P_J: u32 = 10;
const P_K: u32 = 11;
const P_L: u32 = 12;
const P_M: u32 = 13;
/// index of DLSS.Hint.Render.Preset.UltraPerformance in KEYS
const KEY_ULTRA_PERF: usize = 4;
const KEYS: [&CStr; 6] = [
    c"DLSS.Hint.Render.Preset.DLAA",
    c"DLSS.Hint.Render.Preset.Quality",
    c"DLSS.Hint.Render.Preset.Balanced",
    c"DLSS.Hint.Render.Preset.Performance",
    c"DLSS.Hint.Render.Preset.UltraPerformance",
    c"DLSS.Hint.Render.Preset.UltraQuality",
];

/// preset the user chose (NGX value), and the one the live DLSS feature was created with
static REQUESTED: AtomicU32 = AtomicU32::new(0);
static APPLIED: AtomicU32 = AtomicU32::new(u32::MAX);
static MENU_ENABLED: AtomicBool = AtomicBool::new(true);
/// all three pieces (create hook, frame hook, SetUI helper) are in place
static READY: AtomicBool = AtomicBool::new(false);
static MENU_ROW: AtomicBool = AtomicBool::new(false);
/// installed nvngx_dlss.dll supports presets L/M (>= 310.5.0)
static MODELS_OK: AtomicBool = AtomicBool::new(false);
static SET_UI: AtomicUsize = AtomicUsize::new(0);
static O_CREATE: AtomicUsize = AtomicUsize::new(0);
static O_FRAME: AtomicUsize = AtomicUsize::new(0);
static O_MENU: AtomicUsize = AtomicUsize::new(0);
static LAST_TRIGGER: AtomicU32 = AtomicU32::new(0);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static O_RELEASE: AtomicUsize = AtomicUsize::new(0);
static O_EVAL: AtomicUsize = AtomicUsize::new(0);
/// set when our model switch asked for the re-create; the next release is deferred
static SWITCHING: AtomicBool = AtomicBool::new(false);
/// DLSS evaluates seen (executor thread), used to age deferred handles
static EVALS: AtomicU64 = AtomicU64::new(0);
/// old NGX feature handles waiting until the GPU is surely done with them: (handle, evals, time)
static PENDING: Mutex<Vec<(usize, u64, std::time::Instant)>> = Mutex::new(Vec::new());
/// a deferred handle is released after this many DLSS evaluates AND this much time
const DEFER_EVALS: u64 = 16;
const DEFER_TIME: std::time::Duration = std::time::Duration::from_millis(1000);

const SIG_CREATE: &str = "4C 8D 8F E8 00 00 00 4C 8B C3 41 8B D5 49 8B CC E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA";
const SIG_FRAME: &str = "00 00 48 89 B5 A8 11 00 00 48 8D 8D 50 85 00 00 E8 ?? ?? ?? ?? 48 8D 8D 20 26 00 00 E8 ?? ?? ?? ??";
const SIG_MENU: &str = "00 01 00 00 00 F2 0F 10 44 24 60 F2 0F 11 40 18 E8 ?? ?? ?? ?? 0A D8 F6 07 40 0F 84 ?? ?? ?? ??";
/// one of the game's SetUI(params, "DLSS.Hint.Render.Preset.Quality", ...) calls, at +25
/// `call ReleaseFeature(ctx+0xe8 handle)` in the DLSS Initialize command, at +16
const SIG_RELEASE: &str = "35 7E 2B F3 FF 41 BD 01 00 00 00 48 85 C9 74 77 E8 ?? ?? ?? ?? 8B C8 81 E1 00 00 F0 FF 81 F9 00 00 D0 BA";
/// `call EvaluateFeature(cmd, handle, params, ..)` (every DLSS frame, same thread), at +16
const SIG_EVAL: &str = "00 48 8B 90 E8 ?? ?? ?? ?? 0F 11 85 00 02 00 00 E8 ?? ?? ?? ?? 44 0F 28 84 24 40 12 00 00 8B C8";
/// `call NVSDK_NGX_VULKAN_Init` (0x140fbd4db -> 0x1412d1e20): the game's NGX initialisation.
/// version 0x15 -> [rsp+40], &FeatureCommonInfo -> [rsp+38], application id 0x061a3da3 -> ecx
const SIG_NGX_INIT: &str = "C7 44 24 40 ?? 00 00 00 0F 57 C0 48 89 44 24 38 B9 A3 3D 1A 06 F3 0F 7F 44 24 60";
static O_NGX_INIT: AtomicUsize = AtomicUsize::new(0);
/// NUL-terminated wide path of our folder, handed to NGX as an extra DLSS search path
static NGX_PATH: OnceLock<Vec<u16>> = OnceLock::new();
const SIG_SETUI: &str = "04 C6 2C 00 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00 E8 ?? ?? ?? ?? 44 8B 87 D4 00 00 00 48 8D 15 ?? ?? ?? ?? 48 8B 8F E0 00 00 00";

pub fn read_cfg(txt: &str) {
    let get = |k: &str| txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == k).map(|(_, v)| v.trim().to_string());
    let p = get("dlss_preset").and_then(|v| v.parse::<u32>().ok()).filter(|v| PRESETS.iter().any(|(n, _)| n == v)).unwrap_or(0);
    REQUESTED.store(p, SeqCst);
    MENU_ENABLED.store(get("dlss_model_menu").map(|v| v != "0").unwrap_or(true), SeqCst);
}

fn name_of(p: u32) -> &'static str {
    match p & 0xff {
        P_J => "J",
        P_K => "K",
        P_L => "L",
        P_M => "M",
        _ => "Auto",
    }
}

/// GPU generation for Auto: 2 = RTX 40 series or newer, 1 = RTX 20/30 series, 0 = unknown.
/// "40 or newer" = the GPU supports DLSS Frame Generation (Streamline's own check), so a future
/// generation is recognised without a list of names.
fn gpu_class() -> u32 {
    match crate::fg::CAP_SUPPORTED.load(Relaxed) {
        1 => 2,
        2 => 1,
        _ => 0,
    }
}

/// Preset written for hint key `key` when the user picked `req` (0 = Auto):
///   RTX 40+ : M for every quality mode, L for Ultra Performance
///   RTX 20/30: K everywhere
///   unknown : 0 (NVIDIA's own default)
fn auto_value(req: u32, key: usize, class: u32) -> u32 {
    match (req, class) {
        (0, 2) if key == KEY_ULTRA_PERF => P_L,
        (0, 2) => P_M,
        (0, 1) => P_K,
        (0, _) => 0,
        (p, _) => p,
    }
}

/// What a DLSS feature created now would get (Auto also depends on the GPU class).
fn code_of(req: u32) -> u32 {
    if req == 0 { gpu_class() << 8 } else { req }
}

fn auto_text(class: u32) -> &'static str {
    match class {
        2 => "M (L at Ultra Performance)",
        1 => "K",
        _ => "NVIDIA default",
    }
}

/// File version (a, b, c, d) of `path`, via version.dll.
pub(crate) fn file_version(path: &Path) -> Option<(u32, u32, u32, u32)> {
    // version.dll from System32 (absolute path), loaded at runtime
    type FSize = unsafe extern "system" fn(*const u16, *mut u32) -> u32;
    type FInfo = unsafe extern "system" fn(*const u16, u32, u32, *mut c_void) -> i32;
    type FQuery = unsafe extern "system" fn(*const c_void, *const u16, *mut *mut c_void, *mut u32) -> i32;
    static VER: OnceLock<Option<(usize, usize, usize)>> = OnceLock::new();
    let &(fs, fi, fq) = VER
        .get_or_init(|| {
            let mut buf = [0u16; 260];
            // SAFETY: buffer of 260 u16.
            let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), 260) } as usize;
            if n == 0 || n >= 260 {
                return None;
            }
            let dir = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
            // SAFETY: absolute, NUL-terminated path.
            let m = unsafe { LoadLibraryW(wide(&dir.join("version.dll")).as_ptr()) };
            if m.is_null() {
                return None;
            }
            let (a, b, c) = (proc(m, "GetFileVersionInfoSizeW"), proc(m, "GetFileVersionInfoW"), proc(m, "VerQueryValueW"));
            (a != 0 && b != 0 && c != 0).then_some((a, b, c))
        })
        .as_ref()?;
    // SAFETY: documented version.dll exports with these signatures.
    let (size_fn, info_fn, query_fn) = unsafe { (std::mem::transmute::<usize, FSize>(fs), std::mem::transmute::<usize, FInfo>(fi), std::mem::transmute::<usize, FQuery>(fq)) };
    let w = wide(path);
    let mut h = 0u32;
    // SAFETY: NUL-terminated path; buffer sized by the size query; VerQueryValue returns a
    // pointer into that buffer, read only while it is alive and only if len covers the struct.
    unsafe {
        let n = size_fn(w.as_ptr(), &mut h);
        if n == 0 || n > 1 << 20 {
            return None;
        }
        let mut buf = vec![0u8; n as usize];
        if info_fn(w.as_ptr(), 0, n, buf.as_mut_ptr() as *mut c_void) == 0 {
            return None;
        }
        let root: Vec<u16> = "\\".encode_utf16().chain(Some(0)).collect();
        let mut p: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        if query_fn(buf.as_ptr() as *const c_void, root.as_ptr(), &mut p, &mut len) == 0 || p.is_null() || len < 52 {
            return None;
        }
        // VS_FIXEDFILEINFO: dwSignature @0 (0xFEEF04BD), dwFileVersionMS @8, LS @12
        let start = buf.as_ptr() as usize;
        let at = p as usize;
        if at < start || at + 52 > start + buf.len() {
            return None;
        }
        let rd = |o: usize| u32::from_le_bytes(buf[at - start + o..at - start + o + 4].try_into().unwrap_or_default());
        if rd(0) != 0xFEEF_04BD {
            return None;
        }
        let (ms, ls) = (rd(8), rd(12));
        Some((ms >> 16, ms & 0xffff, ls >> 16, ls & 0xffff))
    }
}

pub fn install(base: usize, size: usize, known: bool) {
    if !MENU_ENABLED.load(SeqCst) {
        log("DLSS MODEL: dlss_model_menu=0 -> DLSS left untouched");
        return;
    }
    let loc = |rva: usize, sig: &str, at: usize| patch::locate(base, size, rva, sig, at);
    let exp = |rva: usize| if known { base + rva } else { 0 };
    // DLSS is loaded from our folder (see ngx_dll_path): the game's own NGX initialisation gets
    // our folder as a DLSS search path. Streamline's NGX initialisation already uses it, so this
    // is a second, explicit route; if the call is not found, nothing changes.
    let (game, ours) = (&dirs().0, &dirs().1);
    let _ = NGX_PATH.set(wide(ours));
    match loc(0x00fb_d4db, SIG_NGX_INIT, 0x56) {
        Some(site) => match patch::install(base, size, &Hook { name: "ngx-init", site, expect: exp(0x012d_1e20), hook: h_ngx_init as *const () as usize, orig: &O_NGX_INIT }) {
            Ok(()) => log("DLSS MODEL: the game's NGX initialisation will search our folder for DLSS"),
            Err(e) => log(&format!("DLSS MODEL: {e} (DLSS still found through Streamline)")),
        },
        None => log("DLSS MODEL: NGX initialisation call not found on this build (DLSS still found through Streamline)"),
    }
    // the DLSS DLL that will load decides which presets exist: ours if present, else the game's
    let dll = if ours.join("nvngx_dlss.dll").exists() { ours.join("nvngx_dlss.dll") } else { game.join("nvngx_dlss.dll") };
    let ver = file_version(&dll);
    let ok = ver.map(|v| (v.0, v.1) >= (310, 5)).unwrap_or(false);
    MODELS_OK.store(ok, SeqCst);
    log(&format!(
        "DLSS MODEL: {} version {} -> {}",
        dll.display(),
        ver.map(|v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)).unwrap_or_else(|| "unknown".into()),
        if ok { "presets J/K/L/M available" } else { "too old for presets L/M (needs 310.5 or newer) -> model row hidden" }
    ));
    if !ok {
        return;
    }
    let set_ui = loc(0x0100_4281, SIG_SETUI, 25).and_then(patch::call_target).filter(|t| (base..base + size).contains(t));
    let Some(set_ui) = set_ui else {
        log("DLSS MODEL: NGX SetUI helper not found on this build -> feature off");
        return;
    };
    if known && set_ui != base + 0x012d_0870 {
        log(&format!("DLSS MODEL: SetUI helper at {set_ui:#x}, expected {:#x} -> feature off", base + 0x012d_0870));
        return;
    }
    SET_UI.store(set_ui, SeqCst);
    let create = loc(0x0100_4435, SIG_CREATE, 16);
    let frame = loc(0x0012_a8e4, SIG_FRAME, 16);
    let menu = loc(0x00c4_5b2a, SIG_MENU, 16);
    let inst = |name: &'static str, site: Option<usize>, expect: usize, hook: usize, orig: &'static AtomicUsize| -> bool {
        let Some(site) = site else {
            log(&format!("DLSS MODEL: {name}: code not found on this build"));
            return false;
        };
        match patch::install(base, size, &Hook { name, site, expect, hook, orig }) {
            Ok(()) => true,
            Err(e) => {
                log(&format!("DLSS MODEL: {e}"));
                false
            }
        }
    };
    // create first: without it nothing else may run
    if !inst("dlss-create", create, exp(0x012d_1930), h_create as *const () as usize, &O_CREATE) {
        return;
    }
    // Instant switching re-creates DLSS mid-session. The game releases the old feature right
    // away, while earlier frames may still use it on the GPU (crash 2026-12-09 18:27: "Vulkan
    // device lost" after a switch). So the release of a switch is deferred (like Streamline's
    // own DLSS plugin does) and done at a later evaluate on the same thread; without both of
    // those hooks there is no instant switch (the model then applies at the next re-create the
    // game does by itself, e.g. a resolution change, or the next start).
    let release_ok = inst("dlss-release", loc(0x0100_42ed, SIG_RELEASE, 16), exp(0x012d_2170), h_release as *const () as usize, &O_RELEASE);
    let eval_ok = release_ok && inst("dlss-evaluate", loc(0x0100_48cf, SIG_EVAL, 16), exp(0x00fa_97c0), h_eval as *const () as usize, &O_EVAL);
    let frame_ok = eval_ok && inst("dlss-frame", frame, exp(0x0011_8d40), h_frame as *const () as usize, &O_FRAME);
    READY.store(true, SeqCst);
    let menu_ok = inst("menu-dlss-quality", menu, exp(0x00ad_ab40), h_menu as *const () as usize, &O_MENU);
    MENU_ROW.store(menu_ok, SeqCst);
    log(&format!(
        "DLSS MODEL: ready (create hook, deferred release={release_ok}, instant switch={frame_ok}, menu row={menu_ok}), chosen model {}",
        name_of(REQUESTED.load(SeqCst))
    ));
}

// ------------------------------------------------------------------ hooks
/// call NVSDK_NGX_VULKAN_Init(appId, dataPath, instance, physDev, device, gipa, gdpa,
/// const NVSDK_NGX_FeatureCommonInfo*, version). FeatureCommonInfo (0x28 bytes): PathListInfo
/// {Path @0, Length @8}, InternalData @0x10, LoggingInfo @0x18. The game passes an empty path
/// list; we pass a copy with our folder first (then any paths the game had).
#[allow(clippy::too_many_arguments)]
unsafe extern "system" fn h_ngx_init(id: u64, data: usize, inst: usize, pd: usize, dev: usize, gipa: usize, gdpa: usize, info: usize, ver: u32) -> u32 {
    let mut ci = [0u8; 0x28];
    let mut paths: Vec<usize> = Vec::new();
    let use_ours = catch_unwind(AssertUnwindSafe(|| {
        let Some(p) = NGX_PATH.get() else { return false };
        if info != 0 && !safe_read(info, &mut ci) {
            return false;
        }
        paths.push(p.as_ptr() as usize);
        let (list, n) = (u64::from_le_bytes(ci[0..8].try_into().unwrap_or_default()) as usize, u32::from_le_bytes(ci[8..12].try_into().unwrap_or_default()));
        for i in 0..n.min(16) as usize {
            match safe_read_u64(list + i * 8) {
                Some(q) if q != 0 => paths.push(q as usize),
                _ => {}
            }
        }
        ci[0..8].copy_from_slice(&(paths.as_ptr() as u64).to_le_bytes());
        ci[8..12].copy_from_slice(&(paths.len() as u32).to_le_bytes());
        true
    }))
    .unwrap_or(false);
    let pass = if use_ours { ci.as_ptr() as usize } else { info };
    type F = unsafe extern "system" fn(u64, usize, usize, usize, usize, usize, usize, usize, u32) -> u32;
    // SAFETY: the function the site called before us with the original arguments, except the
    // feature-info pointer, which points to a copy of the game's struct (alive for the whole call,
    // like the game's own stack copy) whose path list (also alive) starts with our folder.
    let r = unsafe { std::mem::transmute::<usize, F>(O_NGX_INIT.load(Acquire))(id, data, inst, pd, dev, gipa, gdpa, pass, ver) };
    log(&format!("DLSS MODEL: NGX initialised by the game -> {r:#x} (1 = success), our folder as DLSS path: {use_ours}"));
    r
}

/// call 0x1412d1930(cmd, feature, params, &handle): NGX CreateFeature wrapper.
unsafe extern "system" fn h_create(cmd: usize, feature: usize, params: usize, handle: usize) -> usize {
    let _ = catch_unwind(|| {
        // feature 1 = NVSDK_NGX_Feature_SuperSampling
        let set = SET_UI.load(Relaxed);
        if feature as u32 != 1 || params == 0 || set == 0 || safe_read_u64(params).unwrap_or(0) == 0 {
            return;
        }
        let p = REQUESTED.load(Relaxed);
        let class = gpu_class();
        type F = unsafe extern "system" fn(usize, *const c_char, u32);
        // SAFETY: the game's own NVSDK_NGX_Parameter_SetUI helper on the parameter block the game
        // is about to create DLSS with (vtable checked readable above); names are static.
        for (i, k) in KEYS.iter().enumerate() {
            unsafe { std::mem::transmute::<usize, F>(set)(params, k.as_ptr(), auto_value(p, i, class)) };
        }
        // the release of this command (if any) has happened by now
        SWITCHING.store(false, SeqCst);
        let code = code_of(p);
        let prev = APPLIED.swap(code, SeqCst);
        if prev != code {
            let what = if p == 0 { format!("Auto = {}", auto_text(class)) } else { name_of(p).to_string() };
            log(&format!("DLSS MODEL: DLSS created with model {what}"));
        }
    });
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us, original arguments, result returned.
    let r = unsafe { std::mem::transmute::<usize, F>(O_CREATE.load(Acquire))(cmd, feature, params, handle) };
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if feature as u32 == 1 && !LOGGED.swap(true, SeqCst) {
        let _ = catch_unwind(log_loaded_dlss);
    }
    r
}

/// which nvngx_dlss.dll NGX actually loaded (ours from the mod folder, or the game's)
fn log_loaded_dlss() {
    let mut m: HMODULE = std::ptr::null_mut();
    let name: Vec<u16> = "nvngx_dlss.dll".encode_utf16().chain(Some(0)).collect();
    // SAFETY: queries an already loaded module by name without changing its reference count.
    let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, name.as_ptr(), &mut m) };
    let mut buf = vec![0u16; 1024];
    // SAFETY: valid module handle (checked) and buffer valid for its length.
    let n = if ok != 0 && !m.is_null() { (unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) }) as usize } else { 0 };
    if n == 0 || n >= buf.len() {
        log("DLSS MODEL: loaded nvngx_dlss.dll: not found among loaded modules");
        return;
    }
    let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
    let v = file_version(&path).map(|v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)).unwrap_or_else(|| "?".into());
    log(&format!("DLSS MODEL: loaded nvngx_dlss.dll = {} (version {v})", path.display()));
}

/// call ReleaseFeature(handle) inside the game's DLSS Initialize command.
unsafe extern "system" fn h_release(handle: usize) -> usize {
    let defer = catch_unwind(|| {
        if handle == 0 || !SWITCHING.swap(false, SeqCst) {
            return false;
        }
        let Ok(mut p) = PENDING.lock() else { return false };
        if p.len() >= 4 {
            return false; // never pile up feature memory; release normally
        }
        p.push((handle, EVALS.load(SeqCst), std::time::Instant::now()));
        log(&format!("DLSS MODEL: old DLSS feature {handle:#x} kept alive until the GPU is done with it"));
        true
    })
    .unwrap_or(false);
    if defer {
        return 1; // NVSDK_NGX_Result_Success; the real release happens in release_aged()
    }
    type F = unsafe extern "system" fn(usize) -> usize;
    // SAFETY: the function the site called before us, original argument, result returned.
    unsafe { std::mem::transmute::<usize, F>(O_RELEASE.load(Acquire))(handle) }
}

/// Releases deferred handles that are old enough (called on the executor thread).
fn release_aged() {
    let now_e = EVALS.load(SeqCst);
    let due: Vec<usize> = match PENDING.lock() {
        Ok(mut p) => {
            let (due, keep): (Vec<_>, Vec<_>) = p.drain(..).partition(|(_, e, t)| now_e.saturating_sub(*e) >= DEFER_EVALS && t.elapsed() >= DEFER_TIME);
            *p = keep;
            due.into_iter().map(|(h, _, _)| h).collect()
        }
        Err(_) => return,
    };
    type F = unsafe extern "system" fn(usize) -> usize;
    for h in due {
        // SAFETY: the game's ReleaseFeature wrapper with a handle the game created and handed
        // to its own release (which we deferred); released exactly once, same thread.
        let r = unsafe { std::mem::transmute::<usize, F>(O_RELEASE.load(Acquire))(h) };
        log(&format!("DLSS MODEL: old DLSS feature {h:#x} released -> {r:#x}"));
    }
}

/// call EvaluateFeature(cmd, handle, params, cb): the game's per-frame DLSS evaluate.
unsafe extern "system" fn h_eval(a: usize, b: usize, c: usize, d: usize) -> usize {
    EVALS.fetch_add(1, SeqCst);
    let _ = catch_unwind(release_aged);
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us, original arguments, result returned.
    unsafe { std::mem::transmute::<usize, F>(O_EVAL.load(Acquire))(a, b, c, d) }
}

/// call FUN_140118d40(fb, U, sizes): per-frame DLSS (re)create check.
unsafe extern "system" fn h_frame(fb: usize, u: usize, sizes: usize, r9: usize) -> usize {
    let _ = catch_unwind(|| {
        let n = FRAMES.fetch_add(1, Relaxed);
        let (req, applied) = (code_of(REQUESTED.load(Relaxed)), APPLIED.load(Relaxed));
        // APPLIED == MAX: no DLSS feature created since start -> the next create applies it anyway.
        // One switch at a time: wait until the previous old feature is released.
        let busy = SWITCHING.load(Relaxed) || PENDING.lock().map(|p| !p.is_empty()).unwrap_or(true);
        if req == applied || applied == u32::MAX || busy || n.wrapping_sub(LAST_TRIGGER.load(Relaxed)) < 30 {
            return;
        }
        // U: +0 mode (2 = DLSS), +0x10 DLSS context, +0x29 active, +0x2c "recreate" byte
        let mut b = [0u8; 0x30];
        if u == 0 || !safe_read(u, &mut b) {
            return;
        }
        let ctx = u64::from_le_bytes(b[0x10..0x18].try_into().unwrap_or_default());
        if b[0] != 2 || ctx == 0 || b[0x29] == 0 || b[0x2c] != 0 || !writable(u + 0x2c, 1) {
            return;
        }
        LAST_TRIGGER.store(n, Relaxed);
        // SAFETY: byte inside the game's upscaler object, checked writable; written on the
        // render thread right before the game's own function reads it.
        SWITCHING.store(true, SeqCst);
        unsafe { *((u + 0x2c) as *mut u8) = 1 };
        log(&format!("DLSS MODEL: switching {} -> {}: DLSS is re-created next frame", name_of(applied), name_of(req)));
    });
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us, original arguments, result returned.
    unsafe { std::mem::transmute::<usize, F>(O_FRAME.load(Acquire))(fb, u, sizes, r9) }
}

/// call 0x140adab40(list, &dlssQuality): the DLSS quality row; our row goes right below it.
unsafe extern "system" fn h_menu(list: usize, value: usize) -> usize {
    type F = unsafe extern "system" fn(usize, usize) -> usize;
    // SAFETY: original widget, original arguments; its result is returned unchanged.
    let r = unsafe { std::mem::transmute::<usize, F>(O_MENU.load(Acquire))(list, value) };
    let _ = catch_unwind(|| draw_row(list));
    r
}

/// Called by game.rs after the Anti-Aliasing row when DLAA is selected.
pub fn after_aa_row(aa_list: usize, aa_value: u32) {
    if aa_value == 5 && MENU_ROW.load(Relaxed) {
        let _ = catch_unwind(|| draw_row(aa_list));
    }
}

static LIST: OnceLock<usize> = OnceLock::new();
// Short, plain-language help shown for the row (one line per option).
static DESC_NEW: &[u8] = b"Auto: M (L at Ultra Performance).\nM: newest model (2nd-gen transformer), costs a little performance.\nL: newest model, made for Ultra Performance.\nK: 1st-gen transformer, faster.\nJ: like K, a little less ghosting, a little more flicker.";
static DESC_OLD: &[u8] = b"Auto: K (recommended for RTX 20 / 30).\nK: 1st-gen transformer.\nJ: like K, a little less ghosting, a little more flicker.\nM / L: newest models, much slower on RTX 20 / 30 (no FP8).";
static DESC_UNKNOWN: &[u8] = b"Auto: NVIDIA's default (graphics card not recognised).\nM / L: newest models (L for Ultra Performance), for RTX 40 and newer.\nK: 1st-gen transformer, recommended on RTX 20 / 30.\nJ: like K, a little less ghosting, a little more flicker.";

/// Our "DLSS Model" list, drawn with the game's generic list widget; `src` = the row above
/// (its flags/enabled tail is copied so our row looks and behaves the same).
fn draw_row(src: usize) {
    if !READY.load(Relaxed) || !MENU_ROW.load(Relaxed) {
        return;
    }
    let w = crate::game::list_widget();
    if w == 0 {
        return;
    }
    let mut tail = [0u8; 0x10];
    if !safe_read(src + 0xc38, &mut tail) {
        return;
    }
    let l = *LIST.get_or_init(|| Box::leak(vec![0u8; 0x1000].into_boxed_slice()).as_mut_ptr() as usize);
    let cur = REQUESTED.load(Relaxed);
    // SAFETY: l is our own leaked 0x1000-byte buffer (game struct is 0xc48); the game draws its
    // menu on one thread, so nothing else touches it concurrently.
    unsafe {
        let p = l as *mut u8;
        std::ptr::write_bytes(p, 0, 0xc48);
        for (i, (v, name)) in PRESETS.iter().enumerate() {
            let e = p.add(i * 0x30);
            (e as *mut u32).write_unaligned(*v);
            (e.add(8) as *mut crate::game::UiStr).write_unaligned(crate::game::ui_str(name));
        }
        *p.add(0xc00) = PRESETS.len() as u8;
        (p.add(0xc08) as *mut crate::game::UiStr).write_unaligned(crate::game::ui_str(b"DLSS Model"));
        let desc = match gpu_class() {
            2 => DESC_NEW,
            1 => DESC_OLD,
            _ => DESC_UNKNOWN,
        };
        (p.add(0xc20) as *mut crate::game::UiStr).write_unaligned(crate::game::ui_str(desc));
        std::ptr::copy_nonoverlapping(tail.as_ptr(), p.add(0xc38), 0x10);
    }
    let mut v = cur;
    type W = unsafe extern "system" fn(usize, *mut u32) -> usize;
    // SAFETY: the game's generic list widget with a correctly shaped list and a local value.
    let _ = unsafe { std::mem::transmute::<usize, W>(w)(l, &mut v) };
    if v != cur && PRESETS.iter().any(|(n, _)| *n == v) {
        REQUESTED.store(v, SeqCst);
        crate::fg::set_ini("dlss_preset", &v.to_string(), "# DLSS model: 0 = Auto, 10 = J, 11 = K, 12 = L, 13 = M (set by the graphics menu)");
        log(&format!("MENU: DLSS Model -> {}", name_of(v)));
    }
}

pub fn selftest() -> bool {
    let ok_names = KEYS.iter().all(|k| k.to_bytes().starts_with(b"DLSS.Hint.Render.Preset."));
    let ok_tbl = PRESETS.len() == 5 && PRESETS.iter().all(|(v, _)| *v == 0 || (10..=13).contains(v));
    let auto_new = (0..6).all(|k| auto_value(0, k, 2) == if k == KEY_ULTRA_PERF { P_L } else { P_M });
    let auto_old = (0..6).all(|k| auto_value(0, k, 1) == P_K) && (0..6).all(|k| auto_value(0, k, 0) == 0);
    let fixed = (0..6).all(|k| auto_value(P_J, k, 2) == P_J && auto_value(P_M, k, 1) == P_M);
    let codes = code_of(0) != code_of(P_M) && code_of(P_K) == P_K;
    let ok_tbl = ok_tbl && auto_new && auto_old && fixed && codes && KEYS[KEY_ULTRA_PERF].to_bytes().ends_with(b"UltraPerformance");
    // own exe as a version-resource sample is not reliable; just make sure the call is safe
    let _ = file_version(Path::new("C:\\Windows\\System32\\kernel32.dll"));
    let k32 = file_version(Path::new("C:\\Windows\\System32\\kernel32.dll")).map(|v| v.0 >= 6).unwrap_or(false);
    log(&format!("SELFTEST dlss: keys={ok_names} table={ok_tbl} version-read={k32}"));
    ok_names && ok_tbl && k32
}
