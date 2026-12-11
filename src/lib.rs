//! EnshroudedFrameGen: a proxy `vulkan-1.dll` that adds frame generation to Enshrouded (NVIDIA
//! DLSS Frame Generation 2x-6x through NVIDIA Streamline, or AMD FSR Frame Generation 2x through
//! the FidelityFX SDK), a DLSS model selector and an FPS overlay.
//!
//! The game does `LoadLibraryW("vulkan-1.dll")`, takes ONLY `vkGetInstanceProcAddr` from it
//! and resolves everything else through that. So this DLL, placed next to enshrouded.exe:
//!   1. on the first call (never in DllMain): loads the real loader from System32 by absolute
//!      path, then `Mods\EnshroudedFrameGen\sl.interposer.dll`, and runs `slInit`;
//!   2. hands the game Streamline's `vkGetInstanceProcAddr` (calls from Streamline itself are
//!      routed to the real loader by return address), wrapping the few device functions frame
//!      generation needs (fg.rs);
//!   3. hooks a handful of call sites in the exe (game.rs, dlss.rs): frame inputs, the camera,
//!      and the graphics menu rows.
//! Any failure (mod folder deleted, missing files, slInit error, previous session crashed,
//! panic) => plain pass-through to System32's vulkan-1.dll: the game runs exactly as without the
//! mod. Without the mod folder nothing is written anywhere (uninstall = delete the folder).
//!
//! Everything except this DLL lives in `Mods\EnshroudedFrameGen\` (MOD_DIR): the NVIDIA
//! Streamline / DLSS DLLs, the AMD FidelityFX DLLs, settings and logs. DLSS (`nvngx_dlss.dll`) is loaded from there too:
//! NGX searches that folder (Streamline initialises it with it, and dlss.rs adds it to the
//! game's own NGX initialisation), so the game's files are never changed.
//!
//! Crash guard: while Streamline is active a sentinel file `ens-fg.running` exists; it is
//! deleted 15 s after the game created its Vulkan device. If it is still there on the next
//! start, the previous session died early, and this session runs without Streamline.
//!
//! Modules: exports (forwarded loader exports), fg (frame generation: DLSS FG through Streamline;
//! fg/fsr = FSR FG through FidelityFX, fg/hud = HUD-less inputs, fg/overlay = FPS overlay,
//! fg/gpu = small Vulkan helpers), game (exe hooks + menu rows), dlss (DLSS model selection),
//! patch (call-site redirection + signatures).
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

mod dlss;
mod exports;
mod fg;
mod game;
mod layout;
mod patch;

type HMODULE = *mut c_void;
type Pfn = usize;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> HMODULE;
    fn GetProcAddress(m: HMODULE, name: *const u8) -> *mut c_void;
    fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut HMODULE) -> i32;
    fn GetModuleFileNameW(m: HMODULE, buf: *mut u16, size: u32) -> u32;
    fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn ReadProcessMemory(p: *mut c_void, base: *const c_void, buf: *mut c_void, n: usize, read: *mut usize) -> i32;
    fn VirtualQuery(addr: *const c_void, info: *mut MemInfo, len: usize) -> usize;
}
#[repr(C)]
struct MemInfo {
    base: usize,
    alloc_base: usize,
    alloc_protect: u32,
    partition: u16,
    region_size: usize,
    state: u32,
    protect: u32,
    ty: u32,
}
const MEM_COMMIT: u32 = 0x1000;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;

/// Read memory without faulting (ReadProcessMemory on ourselves fails cleanly on bad pages).
fn safe_read(addr: usize, buf: &mut [u8]) -> bool {
    if addr < 0x10000 {
        return false;
    }
    let mut n = 0usize;
    // SAFETY: RPM validates the source range; destination is our own buffer.
    let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), addr as *const c_void, buf.as_mut_ptr() as *mut c_void, buf.len(), &mut n) };
    ok != 0 && n == buf.len()
}
fn safe_read_u64(addr: usize) -> Option<u64> {
    let mut b = [0u8; 8];
    safe_read(addr, &mut b).then(|| u64::from_le_bytes(b))
}
/// NUL-terminated string at `addr`, at most 255 chars, read byte-safely.
fn safe_cstr(addr: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for i in 0..256 {
        let mut b = [0u8; 1];
        if !safe_read(addr + i, &mut b) {
            return None;
        }
        if b[0] == 0 {
            return Some(out);
        }
        out.push(b[0]);
    }
    None
}
fn writable(addr: usize, len: usize) -> bool {
    let mut mi = std::mem::MaybeUninit::<MemInfo>::zeroed();
    // SAFETY: query only.
    let n = unsafe { VirtualQuery(addr as *const c_void, mi.as_mut_ptr(), std::mem::size_of::<MemInfo>()) };
    if n == 0 {
        return false;
    }
    let mi = unsafe { mi.assume_init() };
    mi.state == MEM_COMMIT
        && (mi.protect == PAGE_READWRITE || mi.protect == PAGE_EXECUTE_READWRITE)
        && addr + len <= mi.base + mi.region_size
}
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;
const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;

const VERSION: &str = concat!("EnshroudedFrameGen ", env!("CARGO_PKG_VERSION"), " (DLSS FG 2x-6x, FSR FG 2x, DLSS model selection, FPS overlay)");

// ------------------------------------------------------------------ logging
static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

fn log(s: &str) {
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "[{:>10}] {s}", ms_since_start());
            let _ = f.flush();
        }
    }
}
fn ms_since_start() -> u128 {
    static T0: OnceLock<std::time::Instant> = OnceLock::new();
    T0.get_or_init(std::time::Instant::now).elapsed().as_millis()
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn module_of(addr: usize) -> Option<(HMODULE, PathBuf)> {
    let mut m: HMODULE = std::ptr::null_mut();
    // SAFETY: only queries which module contains `addr`; out-param is valid.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr as *const u16,
            &mut m,
        )
    };
    if ok == 0 || m.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    // SAFETY: buffer is valid for its length.
    let n = unsafe { GetModuleFileNameW(m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    Some((m, PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))))
}

fn proc(m: HMODULE, name: &str) -> Pfn {
    if m.is_null() {
        return 0;
    }
    let c: Vec<u8> = name.bytes().chain(std::iter::once(0)).collect();
    // SAFETY: valid module handle and NUL-terminated name.
    unsafe { GetProcAddress(m, c.as_ptr()) as usize }
}

// ------------------------------------------------------------------ state
type FnGipa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
type FnGdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;

struct Sys {
    module: HMODULE,
    gipa: Pfn,
    gdpa: Pfn,
}
struct State {
    /// Streamline's vkGetInstanceProcAddr, 0 = pass-through
    sl_gipa: Pfn,
    sl_gdpa: Pfn,
}

// SAFETY: the module handle is an immutable process-wide value.
unsafe impl Send for Sys {}
unsafe impl Sync for Sys {}
static SYS: OnceLock<Option<Sys>> = OnceLock::new();
static STATE: OnceLock<State> = OnceLock::new();
static DIRS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new(); // (game dir, mod dir)
/// the mod's folder, relative to the game folder
const MOD_DIR: &str = "Mods\\EnshroudedFrameGen";

thread_local! {
    /// >0 while we are inside Streamline (slInit or SL's own proc-address lookups); any call
    /// that comes back into this DLL from there must go straight to the real loader.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

fn dirs() -> &'static (PathBuf, PathBuf) {
    DIRS.get_or_init(|| {
        let me = module_of(dirs as *const () as usize).map(|(_, p)| p).unwrap_or_default();
        let game = me.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let fg = game.join(MOD_DIR);
        // never create the folder: if the user deleted it, the mod is uninstalled
        if let Ok(mut g) = LOG.lock() {
            if g.is_none() && fg.is_dir() {
                *g = std::fs::OpenOptions::new().create(true).append(true).open(fg.join("ens-fg.log")).ok();
            }
        }
        (game, fg)
    })
}

fn sys() -> Option<&'static Sys> {
    SYS.get_or_init(|| {
        let mut buf = vec![0u16; 512];
        // SAFETY: buffer valid for its length.
        let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            log("FATAL: GetSystemDirectoryW failed");
            return None;
        }
        let p = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])).join("vulkan-1.dll");
        // SAFETY: absolute, NUL-terminated path.
        let m = unsafe { LoadLibraryW(wide(&p).as_ptr()) };
        let gipa = proc(m, "vkGetInstanceProcAddr");
        let gdpa = proc(m, "vkGetDeviceProcAddr");
        log(&format!("system loader {} -> gipa={gipa:#x} gdpa={gdpa:#x}", p.display()));
        if gipa == 0 {
            log("FATAL: system vulkan-1.dll unusable");
            return None;
        }
        Some(Sys { module: m, gipa, gdpa })
    })
    .as_ref()
}

struct Cfg {
    enabled: bool,
    dlssg: bool,
    verbose: bool,
    ignore_crash_guard: bool,
}

/// Every setting with its comment; missing ones are appended to the ini (new installs get all).
const INI_KEYS: [(&str, &str, &str); 15] = [
    ("enabled", "1", "# enabled=0 makes the mod a plain pass-through to the system Vulkan loader"),
    ("frame_generation", "1", "# frame_generation=0 keeps Streamline loaded but never switches frame generation on"),
    ("fg_backend", "0", "# frame generation: 0 = off, 1 = DLSS FG (GeForce RTX 40 and newer), 2 = FSR FG (most graphics cards) (set by the graphics menu / hotkey)"),
    ("fg_mode", "2", "# DLSS frame generation multiplier: 2..6 = 2x..6x (set by the graphics menu)"),
    ("fsr", "1", "# fsr=0 never offers FSR frame generation (no extra GPU queues, AMD FidelityFX DLLs not loaded)"),
    ("fg_hotkey", "79", "# frame generation on/off key, hex virtual-key code (79 = F10)"),
    ("overlay", "0", "# FPS overlay top-left: game fps / shown fps (1 = shown)"),
    ("overlay_hotkey", "78", "# FPS overlay key, hex virtual-key code (78 = F9)"),
    ("dlss_preset", "0", "# DLSS model: 0 = Auto (RTX 40+: M, L at Ultra Performance; RTX 20/30: K), 10 = J, 11 = K, 12 = L, 13 = M (set by the graphics menu)"),
    ("dlss_model_menu", "1", "# dlss_model_menu=0 hides the DLSS Model row and leaves DLSS completely untouched"),
    ("dlssg", "1", "# dlssg=0 does not load DLSS Frame Generation at all"),
    ("verbose", "0", "# verbose=1 writes detailed logs (ens-fg.log, sl.log in this folder) for troubleshooting"),
    ("ignore_crash_guard", "0", "# ignore_crash_guard=1 loads Streamline even if the last session ended early"),
    ("fg_tag_copy", "0", "# advanced: fg_tag_copy=1 lets Streamline copy depth/motion vectors right away"),
    ("fg_reflex", "1", "# advanced: let the mod run NVIDIA Reflex (needed by DLSS FG)"),
];

fn read_cfg(fg: &Path) -> Cfg {
    let p = fg.join("ens-fg.ini");
    let mut txt = std::fs::read_to_string(&p).unwrap_or_default();
    let has = |t: &str, k: &str| t.lines().filter_map(|l| l.split_once('=')).any(|(a, _)| a.trim() == k);
    let mut add = String::new();
    if txt.is_empty() {
        add.push_str("# EnshroudedFrameGen settings (1 = on, 0 = off)\r\n");
    }
    // ini files from before FSR: fg_mode 2..6 meant DLSS FG on
    let old_mode_on = txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == "fg_mode").map(|(_, v)| v.trim().trim_end_matches(['x', 'X']).parse::<u32>().map(|m| m >= 2).unwrap_or(false)).unwrap_or(false);
    for (k, v, c) in INI_KEYS {
        if !has(&txt, k) {
            let v = if k == "fg_backend" && old_mode_on { "1" } else { v };
            add.push_str(&format!("{c}\r\n{k}={v}\r\n"));
        }
    }
    if !add.is_empty() {
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(&p).and_then(|mut f| f.write_all(add.as_bytes()));
        txt.push_str(&add);
    }
    let _ = fg::CFG.set(fg::read_fg_cfg(&txt));
    fg::overlay::init(fg::CFG.get().map(|c| c.overlay).unwrap_or(false));
    dlss::read_cfg(&txt);
    let get = |k: &str, d: bool| {
        txt.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(a, _)| a.trim() == k)
            .map(|(_, v)| v.trim() == "1")
            .unwrap_or(d)
    };
    Cfg { enabled: get("enabled", true), dlssg: get("dlssg", true), verbose: get("verbose", false), ignore_crash_guard: get("ignore_crash_guard", false) }
}

// ------------------------------------------------------------------ Streamline FFI (sl 2.14.16)
#[repr(C)]
#[derive(Clone, Copy)]
struct StructType {
    d1: u32,
    d2: u16,
    d3: u16,
    d4: [u8; 8],
}
#[repr(C)]
struct Preferences {
    // sl::BaseStructure
    next: *mut c_void,
    struct_type: StructType,
    struct_version: usize,
    // sl::Preferences (sl_core_types.h:560)
    show_console: bool,
    log_level: u32,
    paths_to_plugins: *const *const u16,
    num_paths_to_plugins: u32,
    path_to_logs_and_data: *const u16,
    allocate_callback: usize,
    release_callback: usize,
    log_message_callback: Option<extern "C" fn(u32, *const c_char)>,
    flags: u64,
    features_to_load: *const u32,
    num_features_to_load: u32,
    application_id: u32,
    engine: u32,
    engine_version: *const c_char,
    project_id: *const c_char,
    render_api: u32,
}
const PREFERENCES_GUID: StructType = StructType { d1: 0x1ca10965, d2: 0xbf8e, d3: 0x432b, d4: [0x8d, 0xa1, 0x67, 0x16, 0xd8, 0x79, 0xfb, 0x14] };
const SL_SDK_VERSION: u64 = (2u64 << 48) | (14u64 << 32) | (16u64 << 16) | 0xfedc;
const K_FEATURE_REFLEX: u32 = 3;
const K_FEATURE_PCL: u32 = 4;
const K_FEATURE_DLSS_G: u32 = 1000;
const PF_DISABLE_CL_STATE_TRACKING: u64 = 1 << 0;
const PF_USE_FRAME_BASED_TAGGING: u64 = 1 << 7;
const RENDER_API_VULKAN: u32 = 2;
type FnSlInit = unsafe extern "C" fn(*const Preferences, u64) -> i32;

extern "C" fn sl_log(ty: u32, msg: *const c_char) {
    let _ = catch_unwind(|| {
        if msg.is_null() {
            return;
        }
        // SAFETY: SL passes a NUL-terminated string valid for the duration of the call.
        let s = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
        let t = ["info", "WARN", "ERROR"].get(ty as usize).copied().unwrap_or("?");
        // the same message (ignoring SL's timestamp prefix) is logged 5 times, then every 1000th
        static SEEN: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);
        let key = s.find(".cpp:").map(|i| &s[i..]).unwrap_or(&s).trim_end().to_string();
        let n = match SEEN.lock() {
            Ok(mut g) => {
                let m = g.get_or_insert_with(Default::default);
                if m.len() > 20_000 {
                    m.clear();
                }
                let c = m.entry(key).or_insert(0);
                *c += 1;
                *c
            }
            Err(_) => 1,
        };
        if n <= 5 {
            log(&format!("SL[{t}] {}", s.trim_end()));
        } else if n % 1000 == 0 {
            log(&format!("SL[{t}] (repeated {n}x) {}", s.trim_end()));
        }
    });
}

const REQUIRED_FILES: [&str; 7] =
    ["sl.interposer.dll", "sl.common.dll", "sl.dlss_g.dll", "sl.reflex.dll", "sl.pcl.dll", "nvngx_dlssg.dll", "NvLowLatencyVk.dll"];

/// NGX is one per process. Once Streamline has initialised it with our folder as the app
/// folder, the game's own DLSS lookup searches our folder (+ driver store / model cache), not
/// the exe folder (run 2026-12-09 04:33, sl.log NGXSecureLoadFeature). So DLSS is always loaded
/// from our folder: we ship nvngx_dlss.dll there; if the game ever ships a NEWER one (or we have
/// none, e.g. nvngx_dlssd.dll), the game's copy is copied in. The game's files are not touched.
fn sync_game_ngx_dlls(game: &Path, fg: &Path) {
    for name in ["nvngx_dlss.dll", "nvngx_dlssd.dll"] {
        let src = game.join(name);
        if !src.exists() {
            continue;
        }
        let dst = fg.join(name);
        let (gv, ov) = (dlss::file_version(&src), dlss::file_version(&dst));
        let fmt = |v: Option<(u32, u32, u32, u32)>| v.map(|v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)).unwrap_or_else(|| "none".into());
        if dst.exists() && (gv.is_none() || gv <= ov) {
            log(&format!("{name}: using ours ({}), game has {}", fmt(ov), fmt(gv)));
            continue;
        }
        let tmp = fg.join(format!("{name}.tmp"));
        match std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)) {
            Ok(_) => log(&format!("{name}: the game's copy ({}) is newer than ours ({}) -> copied into the mod folder", fmt(gv), fmt(ov))),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                log(&format!("{name}: copy into the mod folder failed ({e})"));
            }
        }
    }
}

fn init_streamline(fg: &Path, cfg: &Cfg) -> Result<State, String> {
    for f in REQUIRED_FILES {
        if !fg.join(f).exists() {
            return Err(format!("missing {}", fg.join(f).display()));
        }
    }
    let ip = fg.join("sl.interposer.dll");
    // SAFETY: absolute, NUL-terminated path.
    let m = unsafe { LoadLibraryW(wide(&ip).as_ptr()) };
    if m.is_null() {
        return Err(format!("LoadLibrary {} failed", ip.display()));
    }
    let sl_init = proc(m, "slInit");
    let sl_gipa = proc(m, "vkGetInstanceProcAddr");
    let sl_gdpa = proc(m, "vkGetDeviceProcAddr");
    log(&format!("sl.interposer at {:?}: slInit={sl_init:#x} gipa={sl_gipa:#x} gdpa={sl_gdpa:#x}", m));
    if sl_init == 0 || sl_gipa == 0 {
        return Err("sl.interposer exports missing".into());
    }
    let fgw = wide(fg);
    let paths = [fgw.as_ptr()];
    let feats: Vec<u32> = if cfg.dlssg { vec![K_FEATURE_DLSS_G, K_FEATURE_REFLEX, K_FEATURE_PCL] } else { vec![K_FEATURE_REFLEX, K_FEATURE_PCL] };
    let prefs = Preferences {
        next: std::ptr::null_mut(),
        struct_type: PREFERENCES_GUID,
        struct_version: 1,
        show_console: false,
        log_level: if cfg.verbose { 2 } else { 1 },
        paths_to_plugins: paths.as_ptr(),
        num_paths_to_plugins: 1,
        path_to_logs_and_data: fgw.as_ptr(),
        allocate_callback: 0,
        release_callback: 0,
        log_message_callback: Some(sl_log),
        // no OTA: keep the exact plugin versions we ship
        flags: PF_DISABLE_CL_STATE_TRACKING | PF_USE_FRAME_BASED_TAGGING,
        features_to_load: feats.as_ptr(),
        num_features_to_load: feats.len() as u32,
        application_id: 0,
        engine: 0, // eCustom
        engine_version: c"1.0".as_ptr(),
        project_id: c"5b0e6f8c-3c1d-4a8e-9a57-e45b1a2f0c11".as_ptr(),
        render_api: RENDER_API_VULKAN,
    };
    // SAFETY: slInit has the documented signature; prefs and everything it points to
    // (paths, features, strings) outlive the call. SL copies what it keeps.
    let f: FnSlInit = unsafe { std::mem::transmute(sl_init) };
    let r = DEPTH.with(|d| {
        d.set(d.get() + 1);
        let r = unsafe { f(&prefs, SL_SDK_VERSION) };
        d.set(d.get() - 1);
        r
    });
    log(&format!("slInit -> {r} (0 = eOk), features={feats:?}"));
    if r != 0 {
        return Err(format!("slInit failed with sl::Result {r}"));
    }
    if cfg.dlssg {
        fg::SL_MODULE.store(m as usize, std::sync::atomic::Ordering::SeqCst);
    }
    Ok(State { sl_gipa, sl_gdpa })
}

fn state() -> &'static State {
    STATE.get_or_init(|| {
        let r = catch_unwind(AssertUnwindSafe(|| {
            let (game, fg) = dirs();
            if !fg.is_dir() {
                // mod folder deleted: behave exactly like the system loader, write nothing
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            log(&format!("==== {VERSION} start, game dir {} ====", game.display()));
            if sys().is_none() {
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            let cfg = read_cfg(fg);
            if !cfg.enabled {
                log("enabled=0 -> pass-through");
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            let sentinel = fg.join("ens-fg.running");
            if sentinel.exists() && !cfg.ignore_crash_guard {
                let _ = std::fs::rename(&sentinel, fg.join("ens-fg.crashed"));
                log("CRASH GUARD: the previous session with Streamline crashed (it never got 15 s past device creation) -> this session runs WITHOUT Streamline (see ens-fg.crashed; delete it or set ignore_crash_guard=1 to retry)");
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            sync_game_ngx_dlls(game, fg);
            match init_streamline(fg, &cfg) {
                Ok(st) => {
                    let _ = std::fs::write(&sentinel, b"Streamline active; removed 15 s after the game created its Vulkan device\r\n");
                    let _ = SENTINEL.set(sentinel.clone());
                    log("Streamline active: the game now resolves Vulkan through sl.interposer");
                    // menu rows, frame inputs and DLSS model hooks (each feature checks its own switch)
                    game::install();
                    st
                }
                Err(e) => {
                    log(&format!("Streamline NOT active ({e}) -> pass-through to system Vulkan"));
                    State { sl_gipa: 0, sl_gdpa: 0 }
                }
            }
        }));
        r.unwrap_or_else(|_| {
            log("PANIC during init -> pass-through");
            State { sl_gipa: 0, sl_gdpa: 0 }
        })
    })
}

fn name_str(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: Vulkan passes a NUL-terminated function name.
    unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
}

/// The first time each name is resolved through Streamline, log which module serves it.
fn note_resolution(kind: &str, name: *const c_char, r: Pfn) {
    static SEEN: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
    let n = name_str(name);
    let Ok(mut g) = SEEN.lock() else { return };
    let set = g.get_or_insert_with(Default::default);
    if set.len() > 4096 || !set.insert(n.clone()) {
        return;
    }
    let module = if r == 0 { "NULL".into() } else { module_of(r).map(|(_, p)| p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_else(|| "?".into()) };
    log(&format!("{kind} {n} -> {r:#x} [{module}]"));
}

fn sys_gipa(instance: usize, name: *const c_char) -> Pfn {
    match sys() {
        // SAFETY: real loader entry point, Vulkan calling convention.
        Some(s) => unsafe { std::mem::transmute::<Pfn, FnGipa>(s.gipa)(instance, name) },
        None => 0,
    }
}
fn sys_gdpa(device: usize, name: *const c_char) -> Pfn {
    match sys() {
        Some(s) if s.gdpa != 0 => unsafe { std::mem::transmute::<Pfn, FnGdpa>(s.gdpa)(device, name) },
        _ => 0,
    }
}

// ------------------------------------------------------------------ exports
//
// IMPORTANT (verified in sl.interposer.dll, wrapper.cpp processVulkanInterface @0x180030a70):
// Streamline does LoadLibraryA("vulkan-1.dll") + GetProcAddress(vkGetInstanceProcAddr /
// vkGetDeviceProcAddr) to find the "real" loader. Since this proxy is already loaded under
// that name, SL gets OUR exports and calls them from inside its own hooks, at any time and on
// any thread. Returning SL's functions to SL would recurse forever. So the exports route by
// CALLER: only calls whose return address lies in enshrouded.exe get Streamline; everything
// else (Streamline, NGX, overlays, tools) gets the real System32 loader. The tiny asm stubs
// pass the return address ([rsp] at entry) as a third argument and tail-jump (no frame).
std::arch::global_asm!(
    ".globl vkGetInstanceProcAddr",
    "vkGetInstanceProcAddr:",
    "mov r8, [rsp]",
    "jmp {gi}",
    ".globl vkGetDeviceProcAddr",
    "vkGetDeviceProcAddr:",
    "mov r8, [rsp]",
    "jmp {gd}",
    ".section .drectve,\"yn\"",
    ".ascii \" -export:vkGetInstanceProcAddr -export:vkGetDeviceProcAddr\"",
    ".text",
    gi = sym gipa_impl,
    gd = sym gdpa_impl,
);

fn caller_is_game(ret: usize) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> HMODULE;
    }
    // SAFETY: NULL = handle of the process exe, no refcount change.
    let exe = unsafe { GetModuleHandleW(std::ptr::null()) };
    matches!(module_of(ret), Some((m, _)) if m == exe)
}

unsafe extern "system" fn gipa_impl(instance: usize, name: *const c_char, ret: usize) -> Pfn {
    let to_sl = catch_unwind(|| DEPTH.with(|d| d.get()) == 0 && caller_is_game(ret) && state().sl_gipa != 0).unwrap_or(false);
    if !to_sl {
        let r = sys_gipa(instance, name);
        // Streamline / FidelityFX resolving through us: real swap-chain book-keeping (fg/realsc.rs).
        // Only a flag read here: this path runs while state() is still being initialised (slInit).
        return if fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 { fg::realsc::wrap_lookup(name, r, true) } else { r };
    }
    let sl = state().sl_gipa;
    let r = DEPTH.with(|d| {
        d.set(d.get() + 1);
        // SAFETY: Streamline's exported vkGetInstanceProcAddr, Vulkan calling convention.
        let r = unsafe { std::mem::transmute::<Pfn, FnGipa>(sl)(instance, name) };
        d.set(d.get() - 1);
        r
    });
    let _ = catch_unwind(|| note_resolution("gipa", name, r));
    let n = name_str(name);
    if r != 0 && n == "vkCreateDevice" {
        SL_CREATE_DEVICE.store(r, std::sync::atomic::Ordering::SeqCst);
        return create_device_wrapper as *const () as usize;
    }
    // The game takes vkGetDeviceProcAddr from here and then resolves every device function
    // (present, barriers, ...) through it: hand it our export, which routes back to Streamline
    // (caller = game) and lets fg.rs wrap the few functions it needs.
    if r != 0 && n == "vkGetDeviceProcAddr" && fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        log("gipa vkGetDeviceProcAddr -> ens-fg export (routes to Streamline)");
        return own_gdpa();
    }
    catch_unwind(|| fg::wrap(&n, r)).unwrap_or(r)
}

fn own_gdpa() -> Pfn {
    extern "system" {
        fn vkGetDeviceProcAddr(device: usize, name: *const c_char) -> Pfn;
    }
    vkGetDeviceProcAddr as *const () as usize
}

// ------------------------------------------------------------------ vkCreateDevice fix
//
// Verified in enshrouded.exe (FUN_140fb9980 / FUN_140fddfa0): the game appends the device
// extensions NGX (DLSS) requires to its own `const char*` array at device+0xc30 as POINTERS
// INTO NGX's returned VkExtensionProperties buffer (0x140fbc1d4), passes that same array as
// VkDeviceCreateInfo::ppEnabledExtensionNames (0x140fbc820), and after vkCreateDevice
// strcmp()s every entry (0x140fe0c9c). Streamline uses NGX inside its vkCreateDevice, which
// invalidates that buffer -> the game read a dangling pointer -> ACCESS_VIOLATION (crash
// 2026-12-09 03:14:47). Fix: before calling Streamline, copy every extension name into
// memory we own forever and point the game's array entries at those identical copies.
/// Crash-guard sentinel; cleared 15 s after the game's vkCreateDevice succeeded.
static SENTINEL: OnceLock<PathBuf> = OnceLock::new();
fn arm_guard_clear() {
    if let Some(p) = SENTINEL.get() {
        let p = p.clone();
        let _ = std::thread::Builder::new().name("ens-fg-guard".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(15));
            if std::fs::remove_file(&p).is_ok() {
                log("15 s healthy after device creation: crash guard cleared");
            }
        });
    }
}
/// orderly shutdown (the game destroyed its Vulkan device): not a crash
pub(crate) fn guard_clean_exit() {
    if let Some(p) = SENTINEL.get() {
        if std::fs::remove_file(p).is_ok() {
            log("game shut down cleanly before 15 s: crash guard cleared");
        }
    }
}
static SL_CREATE_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
type FnCreateDevice = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut usize) -> i32;

fn stabilize_extension_names(ci: usize) {
    // VkDeviceCreateInfo: sType u32 @0, enabledExtensionCount u32 @0x30, ppEnabledExtensionNames @0x38
    let Some(head) = safe_read_u64(ci) else { return };
    if head as u32 != 3 {
        log(&format!("vkCreateDevice: sType {} != 3, names left as is", head as u32));
        return;
    }
    let count = safe_read_u64(ci + 0x30).map(|v| v as u32 as usize).unwrap_or(0);
    let arr = safe_read_u64(ci + 0x38).unwrap_or(0) as usize;
    if count == 0 || count > 512 || arr == 0 || arr & 7 != 0 {
        log(&format!("vkCreateDevice: {count} extensions at {arr:#x}, nothing to do"));
        return;
    }
    if !writable(arr, count * 8) {
        log(&format!("vkCreateDevice: extension array {arr:#x} not writable, names left as is"));
        return;
    }
    let mut names = Vec::new();
    for i in 0..count {
        let p = safe_read_u64(arr + i * 8).unwrap_or(0) as usize;
        match safe_cstr(p) {
            Some(n) => names.push((i, n)),
            None => {
                log(&format!("vkCreateDevice: extension #{i} pointer {p:#x} unreadable, names left as is"));
                return;
            }
        }
    }
    let mut list = String::new();
    for (i, n) in names {
        // leaked on purpose: the game keeps these pointers for the whole session
        let owned: &'static [u8] = Box::leak(n.iter().copied().chain(std::iter::once(0)).collect::<Vec<u8>>().into_boxed_slice());
        // SAFETY: arr..arr+count*8 is committed RW (checked above), 8-aligned, owned by the
        // game, which passed it to us; the new pointer names the identical string.
        unsafe { std::sync::atomic::AtomicUsize::from_ptr((arr + i * 8) as *mut usize).store(owned.as_ptr() as usize, std::sync::atomic::Ordering::SeqCst) };
        list.push_str(&String::from_utf8_lossy(&n));
        list.push(' ');
    }
    log(&format!("vkCreateDevice: {count} extension names copied to stable memory: {list}"));
}

unsafe extern "system" fn create_device_wrapper(pd: usize, ci: *const c_void, alloc: *const c_void, out: *mut usize) -> i32 {
    fg::PHYS_DEV.store(pd, std::sync::atomic::Ordering::SeqCst);
    let r = unsafe { create_device_inner(pd, ci, alloc, out) };
    if r == 0 {
        DEVICE.store(safe_read_u64(out as usize).unwrap_or(0) as usize, std::sync::atomic::Ordering::SeqCst);
    }
    r
}

/// The game's VkDevice (0 until created).
pub static DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Resolve a device function through Streamline (what the game itself gets), for our own use.
pub fn sl_device_proc(device: usize, name: &CStr) -> Pfn {
    let sl = state().sl_gdpa;
    if sl == 0 || device == 0 {
        return 0;
    }
    DEPTH.with(|d| {
        d.set(d.get() + 1);
        // SAFETY: Streamline's vkGetDeviceProcAddr with a valid device and NUL-terminated name.
        let r = unsafe { std::mem::transmute::<Pfn, FnGdpa>(sl)(device, name.as_ptr()) };
        d.set(d.get() - 1);
        r
    })
}

unsafe fn create_device_inner(pd: usize, ci: *const c_void, alloc: *const c_void, out: *mut usize) -> i32 {
    let _ = catch_unwind(|| stabilize_extension_names(ci as usize));
    let f = SL_CREATE_DEVICE.load(std::sync::atomic::Ordering::SeqCst);
    let create = |c: *const c_void| {
        // SAFETY: Streamline's vkCreateDevice (non-zero: we only hand out the wrapper after
        // storing it); c is the game's create info or our copy of it with two more queues.
        unsafe { std::mem::transmute::<usize, FnCreateDevice>(f)(pd, c, alloc, out) }
    };
    // FSR frame generation needs two extra queues (fg/fsr.rs); if the driver refuses the device
    // with them, the game's own create info is used unchanged (FSR then stays unavailable)
    let plan = catch_unwind(|| fg::fsr::plan_queues(pd, ci as usize)).ok().flatten();
    let mut r = match &plan {
        Some(p) => create(p.ci.as_ptr() as *const c_void),
        None => create(ci),
    };
    if r != 0 && plan.is_some() {
        log(&format!("vkCreateDevice with the FSR queues -> {r}; retrying with the game's create info"));
        r = create(ci);
    } else if r == 0 {
        if let Some(p) = &plan {
            let dev = safe_read_u64(out as usize).unwrap_or(0) as usize;
            let _ = catch_unwind(|| fg::fsr::device_created(dev, p));
        }
    }
    log(&format!("vkCreateDevice -> {r}"));
    if r == 0 {
        let _ = catch_unwind(arm_guard_clear);
    }
    r
}

unsafe extern "system" fn gdpa_impl(device: usize, name: *const c_char, ret: usize) -> Pfn {
    let to_sl = catch_unwind(|| DEPTH.with(|d| d.get()) == 0 && caller_is_game(ret) && state().sl_gdpa != 0).unwrap_or(false);
    if !to_sl {
        let r = sys_gdpa(device, name);
        return if fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 { fg::realsc::wrap_lookup(name, r, false) } else { r };
    }
    let sl = state().sl_gdpa;
    let r = DEPTH.with(|d| {
        d.set(d.get() + 1);
        // SAFETY: Streamline's exported vkGetDeviceProcAddr.
        let r = unsafe { std::mem::transmute::<Pfn, FnGdpa>(sl)(device, name) };
        d.set(d.get() - 1);
        r
    });
    let _ = catch_unwind(|| note_resolution("gdpa", name, r));
    let n = name_str(name);
    if r != 0 && n == "vkGetDeviceProcAddr" && fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        return own_gdpa();
    }
    catch_unwind(|| fg::wrap(&n, r)).unwrap_or(r)
}

/// Every other export of the real loader (generated, see exports.rs) forwards here on its first
/// call: Streamline's sl.common takes vkCreateInstance, vkEnumeratePhysicalDevices, ... straight
/// from "vulkan-1.dll" with GetProcAddress (vulkan.cpp getStaticVKMethods @0x18005e0d0).
#[no_mangle]
extern "C" fn resolve_forward(i: u32) -> Pfn {
    catch_unwind(|| {
        let i = i as usize;
        let (Some(name), Some(s)) = (exports::NAMES.get(i), sys()) else { return 0 };
        // SAFETY: valid module handle, NUL-terminated name.
        let f = unsafe { GetProcAddress(s.module, name.as_ptr() as *const u8) } as usize;
        if f != 0 {
            exports::SLOTS[i].store(f, std::sync::atomic::Ordering::Release);
        } else {
            log(&format!("forward {} -> not in system loader", name.to_string_lossy()));
        }
        f
    })
    .unwrap_or(0)
}

/// The real System32 function behind one of our forwarded loader exports (0 = none).
pub fn export_real(name: &std::ffi::CStr) -> usize {
    catch_unwind(|| {
        if !exports::NAMES.contains(&name) {
            return 0;
        }
        let Some(s) = sys() else { return 0 };
        // SAFETY: valid module handle, NUL-terminated name.
        unsafe { GetProcAddress(s.module, name.as_ptr() as *const u8) as usize }
    })
    .unwrap_or(0)
}

/// Puts `wrapper` in front of one of our forwarded loader exports (used to watch the Vulkan calls
/// of the FidelityFX DLLs, which import vulkan-1.dll = us). The wrapper must call the
/// `export_real` function with the same arguments for every caller; store that first.
pub fn set_export(name: &std::ffi::CStr, wrapper: usize) -> bool {
    catch_unwind(|| match exports::NAMES.iter().position(|n| *n == name) {
        Some(i) if wrapper != 0 => {
            exports::SLOTS[i].store(wrapper, std::sync::atomic::Ordering::Release);
            true
        }
        _ => false,
    })
    .unwrap_or(false)
}

/// Self-test entry for a host process (no game): resolves through the full path.
#[no_mangle]
pub extern "C" fn ens_fg_selftest() -> i32 {
    let r = catch_unwind(|| {
        let _ = dirs();
        let st = state();
        log(&format!("SELFTEST state: streamline gipa={:#x}", st.sl_gipa));
        // not called from enshrouded.exe -> must take the system path
        let p = unsafe { gipa_impl(0, c"vkEnumerateInstanceVersion".as_ptr(), ens_fg_selftest as *const () as usize) };
        let mut v = 0u32;
        extern "system" {
            fn vkEnumerateInstanceVersion(v: *mut u32) -> i32;
        }
        // goes through the generated forwarding stub (first call resolves, second is cached)
        let rc = unsafe { vkEnumerateInstanceVersion(&mut v) };
        let rc2 = unsafe { vkEnumerateInstanceVersion(&mut v) };
        log(&format!("SELFTEST forwarded export rc={rc}/{rc2}"));
        log(&format!("SELFTEST gipa(vkEnumerateInstanceVersion)={p:#x} rc={rc} version={}.{}.{}", v >> 22, (v >> 12) & 0x3ff, v & 0xfff));
        // vkCreateDevice name fix on a fake create-info: one valid name, one heap string
        let a = std::ffi::CString::new("VK_KHR_swapchain").unwrap();
        let b = std::ffi::CString::new("VK_NVX_binary_import").unwrap();
        let mut arr: Vec<usize> = vec![a.as_ptr() as usize, b.as_ptr() as usize];
        let mut ci = [0u64; 9];
        ci[0] = 3;
        ci[6] = 2;
        ci[7] = arr.as_mut_ptr() as u64;
        stabilize_extension_names(ci.as_ptr() as usize);
        let moved = arr[0] != a.as_ptr() as usize && arr[1] != b.as_ptr() as usize;
        drop((a, b)); // old strings freed: the array must still name the right things
        let ok_names = unsafe { CStr::from_ptr(arr[0] as *const c_char) } == c"VK_KHR_swapchain" && unsafe { CStr::from_ptr(arr[1] as *const c_char) } == c"VK_NVX_binary_import";
        // a dangling pointer must leave everything untouched
        let mut arr2: Vec<usize> = vec![arr[0], 0x10];
        let mut ci2 = ci;
        ci2[7] = arr2.as_mut_ptr() as u64;
        stabilize_extension_names(ci2.as_ptr() as usize);
        let untouched = arr2[1] == 0x10;
        log(&format!("SELFTEST createDevice names: moved={moved} names_ok={ok_names} bad_ptr_untouched={untouched}"));
        let fg_ok = fg::selftest() && fg::overlay::selftest() && fg::fsr::selftest() && dlss::selftest() && patch::selftest();
        if p != 0 && rc == 0 && moved && ok_names && untouched && fg_ok { 0 } else { 1 }
    });
    r.unwrap_or(2)
}
