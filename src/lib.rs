//! EnshroudedFrameGen: a proxy `vulkan-1.dll` that adds frame generation to Enshrouded (NVIDIA
//! DLSS Frame Generation 2x-6x through NVIDIA Streamline, or AMD FSR Frame Generation 2x through
//! the FidelityFX SDK), a DLSS preset selector and an FPS overlay.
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
//! fg/gpu = small Vulkan helpers), game (exe hooks + menu rows), dlss (DLSS preset selection),
//! patch (call-site redirection + signatures).
#![allow(non_snake_case, clippy::missing_safety_doc)]

use std::cell::Cell;
use std::ffi::{c_char, c_void, CStr};
use std::io::Write;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

mod coexist;
mod dlss;
mod exports;
mod fg;
mod game;
mod gpu;
mod layout;
mod metering;
mod mfg;
mod patch;
mod xess_unlock;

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
/// The little-endian numbers at offset `o` of a Vulkan struct read as bytes.
pub(crate) fn u32_at(b: impl AsRef<[u8]>, o: usize) -> u32 {
    u32::from_le_bytes(b.as_ref()[o..o + 4].try_into().unwrap_or_default())
}
pub(crate) fn u64_at(b: impl AsRef<[u8]>, o: usize) -> u64 {
    u64::from_le_bytes(b.as_ref()[o..o + 8].try_into().unwrap_or_default())
}
/// Runs `f` with DEPTH raised so anything Streamline resolves through our exports meanwhile
/// goes to the real loader.
pub(crate) fn in_sl<R>(f: impl FnOnce() -> R) -> R {
    DEPTH.with(|d| d.set(d.get() + 1));
    let r = f();
    DEPTH.with(|d| d.set(d.get() - 1));
    r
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

const VERSION: &str = concat!("EnshroudedFrameGen ", env!("CARGO_PKG_VERSION"), " (DLSS FG 2x-6x, FSR FG 2x, DLSS preset selection, FPS overlay)");

// ------------------------------------------------------------------ logging
static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);
/// xefg_debug=0..5 from ens-fg.ini: how much goes into ens-fg.log (5 = everything, the default)
static LOG_LEVEL: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(5);

/// The lowest xefg_debug level at which this line is written. 0 = errors, 1 = setup, menu changes
/// and warnings, 2 = statistics, 3 = changes while playing, 4 = frame data, 5 = everything.
fn line_level(s: &str) -> u8 {
    let has = |list: &[&str]| list.iter().any(|p| s.contains(p));
    if s.starts_with("SL[") {
        return if s.starts_with("SL[ERROR]") { 0 } else if s.starts_with("SL[WARN]") { 4 } else { 5 };
    }
    if let Some(rest) = s.strip_prefix("XeFG: XeFG result now ") {
        // 0 = good, 3 = too few frames yet, -12 = inputs do not match yet
        return if ["0 ", "3 ", "-12 "].iter().any(|c| rest.starts_with(c)) { 3 } else { 0 };
    }
    if has(&[
        "====", "disabled", "cannot", "failed", "could not", "PANIC", "panic", "FATAL", "does not load", "is lost", "device lost",
        "XeSS FG is off", "not possible", "broke down", "does not come back", "does not answer", "missing function",
        "XeLL context -> ", "XeFG context -> ", "connecting XeFG", "creating the XeFG", "getting the XeFG",
        "tracking limit", "not from the same build",
    ]) {
        0
    } else if has(&["XeFG: status:", "XeFG: per rendered frame", "XeFG: per XeLL frame"]) {
        2
    } else if has(&["XeFG: frame data", "XeFG:   View["]) {
        4
    } else if has(&["INPUTS: ", "generated images on (", "generated images off (", "no depth / motion data", "without the HUD", "TagFrameResource"]) {
        3
    } else if has(&["wrapping ", "gipa "]) {
        5
    } else {
        1
    }
}

fn log(s: &str) {
    if line_level(s) > LOG_LEVEL.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "[{:>10}] {}", ms_since_start(), hide_user(s));
            let _ = f.flush();
        }
    }
}
/// `s` without the Windows user name: players post their logs in public.
fn hide_user(s: &str) -> std::borrow::Cow<'_, str> {
    static HOME: OnceLock<String> = OnceLock::new();
    hide_dir(s, HOME.get_or_init(|| std::env::var("USERPROFILE").unwrap_or_default().to_ascii_lowercase()))
}
/// `s` with the folder `home` (ASCII lower case, also written with double backslashes) as
/// %USERPROFILE%.
fn hide_dir<'a>(s: &'a str, home: &str) -> std::borrow::Cow<'a, str> {
    if home.len() < 4 || !s.contains('\\') {
        return s.into();
    }
    let mut out = std::borrow::Cow::Borrowed(s);
    for h in [home.replace('\\', "\\\\"), home.to_string()] {
        let mut from = 0;
        // ASCII lower case keeps every byte offset
        while let Some(i) = out.to_ascii_lowercase().get(from..).and_then(|t| t.find(&h)).map(|i| i + from) {
            let end = i + h.len();
            // C:\Users\Ann is not a part of C:\Users\Anna
            if out[end..].chars().next().is_some_and(|c| c.is_alphanumeric()) {
                from = end;
                continue;
            }
            out.to_mut().replace_range(i..end, "%USERPROFILE%");
            from = i;
        }
    }
    out
}
/// `verbose=1`
static VERBOSE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn verbose() -> bool {
    VERBOSE.load(std::sync::atomic::Ordering::Relaxed)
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
        // the mod folder sits next to this DLL: Mods\EnshroudedFrameGen in the game folder (manual
        // install), or this DLL's own folder when Kiln loads us from its library (native.json;
        // the Kiln zip and a folder Kiln added from the game folder are flat). The game folder is
        // the exe's.
        let me = module_of(dirs as *const () as usize).map(|(_, p)| p).unwrap_or_default();
        let here = me.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
        let nested = here.join(MOD_DIR);
        let fg = if !nested.is_dir() && here.join("sl.interposer.dll").is_file() && here.join("native.json").is_file() {
            here.clone()
        } else {
            nested
        };
        let game = {
            let mut buf = vec![0u16; 1024];
            // SAFETY: NULL = the exe; buffer valid for its length.
            let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
            let exe = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n.min(buf.len())]));
            exe.parent().filter(|_| n > 0 && n < buf.len()).map(Path::to_path_buf).unwrap_or_else(|| here.clone())
        };
        // never create the folder: if the user deleted it, the mod is uninstalled
        if let Ok(mut g) = LOG.lock() {
            if g.is_none() && fg.is_dir() {
                let p = fg.join("ens-fg.log");
                // over 2 MB: a new file, the old one is kept once
                if std::fs::metadata(&p).is_ok_and(|m| m.len() > 2 << 20) {
                    let _ = std::fs::rename(&p, fg.join("ens-fg.old.log"));
                }
                *g = std::fs::OpenOptions::new().create(true).append(true).open(p).ok();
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
    mfg_unlocker: bool,
    dlss_fg_unlocker: bool,
    xess_fg_unlocker: bool,
    verbose: bool,
    ignore_crash_guard: bool,
}

/// Every setting with its comment; missing ones are appended to the ini (new installs get all).
const INI_KEYS: [(&str, &str, &str); 21] = [
    ("enabled", "1", "# enabled=0 makes the mod a plain pass-through to the system Vulkan loader"),
    ("frame_generation", "1", "# frame_generation=0 keeps Streamline loaded but never switches frame generation on"),
    ("fg_backend", "0", "# frame generation: 0 = off, 1 = DLSS FG (GeForce RTX), 2 = FSR FG (most graphics cards), 3 = XeSS FG (set by the graphics menu / hotkey)"),
    ("fg_mode", "2", "# frame generation multiplier for DLSS FG and XeSS FG: 2..6 = 2x..6x, as far as the graphics card can do it (set by the graphics menu)"),
    ("fsr", "1", "# fsr=0 never offers FSR frame generation (AMD FidelityFX DLLs not loaded)"),
    ("xess", "1", "# xess=0 never offers XeSS frame generation (ensxefg_bridge.dll and Intel's DLLs not loaded)"),
    ("xefg_ui", "1", "# XeSS FG: 1 = HUD and menus come from the rendered frame (they move at the game's frame rate), 0 = XeSS FG interpolates them (smoother markers, menus may smear); needs a restart"),
    ("xefg_debug", "5", "# how much ens-fg.log records: 0 = errors only, 1 = setup, menu and warnings, 2 = + statistics, 3 = + changes while playing, 4 = + frame data, 5 = everything"),
    ("fg_hotkey", "79", "# frame generation on/off key, hex virtual-key code (79 = F10)"),
    ("overlay", "0", "# FPS overlay top-left: game fps / shown fps (1 = shown)"),
    ("overlay_hotkey", "78", "# FPS overlay key, hex virtual-key code (78 = F9)"),
    ("dlss_preset", "0", "# DLSS preset: 0 = Auto (RTX 40+: M, L at Ultra Performance; RTX 20/30: K), 10 = J, 11 = K, 12 = L, 13 = M (set by the graphics menu)"),
    ("dlss_preset_menu", "1", "# dlss_preset_menu=0 hides the DLSS Preset row and leaves DLSS completely untouched"),
    ("dlssg", "1", "# dlssg=0 never offers DLSS frame generation (its Streamline plugin is not loaded)"),
    ("mfg_unlocker", "1", "# mfg_unlocker=0 never loads MFG-Unlocker (only ever loaded on RTX 20 / 30 / 40, or with xess_fg_unlocker=1) and hides its menu switches"),
    ("dlss_fg_unlocker", "0", "# EXPERIMENTAL DLSS FG Unlocker: 1 = offer DLSS FG on RTX 20 / 30 and 3x - 6x on RTX 40; needs mfg_unlocker=1 (set by the graphics menu)"),
    ("xess_fg_unlocker", "0", "# EXPERIMENTAL XeSS FG Unlocker: 1 = offer XeSS FG up to 6x; not tested on AMD and Intel cards; needs mfg_unlocker=1 (set by the graphics menu)"),
    ("verbose", "0", "# verbose=1 writes detailed logs (ens-fg.log, sl.log in this folder) for troubleshooting"),
    ("ignore_crash_guard", "0", "# ignore_crash_guard=1 loads Streamline even if the last session ended early"),
    ("fg_reflex", "1", "# advanced: let the mod run NVIDIA Reflex (needed by DLSS FG)"),
    ("fg_hud_tags", "1", "# advanced: fg_hud_tags=0 gives frame generation no separate HUD image (try it if another mod's on-screen UI flickers with FG on)"),
];

pub(crate) fn ini_comment(key: &str) -> &'static str {
    INI_KEYS.iter().find(|(k, _, _)| *k == key).map_or("", |(_, _, c)| c)
}
/// The ini as text ("" if there is none yet), whatever encoding an editor saved it in; true = the
/// file is UTF-16, so nothing may be appended to it as it is. Err = it exists but cannot be read.
pub(crate) fn read_ini(p: &Path) -> std::io::Result<(String, bool)> {
    match std::fs::read(p) {
        Ok(b) => Ok(decode_ini(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), false)),
        Err(e) => Err(e),
    }
}
fn decode_ini(b: Vec<u8>) -> (String, bool) {
    let utf16 = |f: fn([u8; 2]) -> u16| String::from_utf16_lossy(&b[2..].chunks_exact(2).map(|c| f([c[0], c[1]])).collect::<Vec<_>>());
    if b.starts_with(&[0xff, 0xfe]) {
        return (utf16(u16::from_le_bytes), true);
    }
    if b.starts_with(&[0xfe, 0xff]) {
        return (utf16(u16::from_be_bytes), true);
    }
    // not UTF-8: an ANSI file, one character per byte
    let t = String::from_utf8(b).unwrap_or_else(|e| e.into_bytes().iter().map(|&c| c as char).collect());
    (t.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(t), false)
}

fn read_cfg(fg: &Path) -> Cfg {
    let p = fg.join("ens-fg.ini");
    let (mut txt, utf16, readable) = match read_ini(&p) {
        Ok((t, u)) => (t, u, true),
        Err(e) => {
            log(&format!("ens-fg.ini cannot be read ({e}): default settings for this session, file left as it is"));
            (String::new(), false, false)
        }
    };
    let has = |t: &str, k: &str| t.lines().filter_map(|l| l.split_once('=')).any(|(a, _)| a.trim() == k);
    let mut add = String::new();
    if txt.is_empty() {
        add.push_str("# EnshroudedFrameGen settings (1 = on, 0 = off)\r\n");
    }
    // ini files from before FSR: fg_mode 2..6 meant DLSS FG on
    let old_mode_on = txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == "fg_mode").map(|(_, v)| v.trim().trim_end_matches(['x', 'X']).parse::<u32>().map(|m| m >= 2).unwrap_or(false)).unwrap_or(false);
    // ini files from before 1.2.0: the row was called "DLSS Model" (dlss_model_menu)
    let old_preset_menu_off = txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == "dlss_model_menu").is_some_and(|(_, v)| v.trim() == "0");
    for (k, v, c) in INI_KEYS {
        if !has(&txt, k) {
            let v = if k == "fg_backend" && old_mode_on {
                "1"
            } else if k == "dlss_preset_menu" && old_preset_menu_off {
                "0"
            } else {
                v
            };
            add.push_str(&format!("{c}\r\n{k}={v}\r\n"));
        }
    }
    if !add.is_empty() {
        if !txt.is_empty() && !txt.ends_with('\n') {
            add.insert_str(0, "\r\n");
        }
        txt.push_str(&add);
        if utf16 {
            let _ = std::fs::write(&p, &txt); // whole file, now UTF-8
        } else if readable {
            let _ = std::fs::OpenOptions::new().create(true).append(true).open(&p).and_then(|mut f| f.write_all(add.as_bytes()));
        }
    }
    let level = txt.lines().filter_map(|l| l.split_once('=')).find(|(a, _)| a.trim() == "xefg_debug").and_then(|(_, v)| v.trim().parse::<u8>().ok()).unwrap_or(5);
    LOG_LEVEL.store(level.min(5), std::sync::atomic::Ordering::Relaxed);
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
    Cfg {
        enabled: get("enabled", true),
        dlssg: get("dlssg", true),
        mfg_unlocker: get("mfg_unlocker", true),
        dlss_fg_unlocker: get("dlss_fg_unlocker", false),
        xess_fg_unlocker: get("xess_fg_unlocker", false),
        verbose: get("verbose", false),
        ignore_crash_guard: get("ignore_crash_guard", false),
    }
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
        // DLSS-G going on and off is what shows a pause: more of it
        let max = if s.contains("DLSS-G interpolation state changed") { 200 } else { 5 };
        if n <= max {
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
///
/// A tool such as DLSS Swapper swaps the game's copy (also to an OLDER version, or back to the
/// original): when the game's file changed since the last start (size or time, kept in
/// ngx-sync.txt), the game's copy is used whatever its version, so the player's choice applies.
/// An older one stays chosen (KEPT in ngx-sync.txt) when an update of this mod brings ours back.
fn sync_game_ngx_dlls(game: &Path, fg: &Path) {
    let record = fg.join("ngx-sync.txt");
    let before = std::fs::read_to_string(&record).unwrap_or_default();
    let mut after = String::new();
    for name in ["nvngx_dlss.dll", "nvngx_dlssd.dll"] {
        let src = game.join(name);
        let Ok(meta) = std::fs::metadata(&src) else {
            continue;
        };
        let stamp = format!("{name} {} {}", meta.len(), meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0));
        const KEPT: &str = " chosen";
        let known = before.lines().map(str::trim).find(|l| l.starts_with(&format!("{name} ")));
        let changed = known.is_some_and(|l| l.trim_end_matches(KEPT) != stamp);
        let kept = !changed && known.is_some_and(|l| l.ends_with(KEPT));
        let dst = fg.join(name);
        let (gv, ov) = (dlss::file_version(&src), dlss::file_version(&dst));
        // a change that could not be taken over (file in use, disk full) is seen again next time
        let chosen = format!("{stamp}{KEPT}");
        let mut record_as = match known {
            Some(k) if changed && gv.is_none() => k,
            _ if kept || changed && (gv < ov || known.is_some_and(|l| l.ends_with(KEPT))) => &chosen,
            _ => &stamp,
        };
        let fmt = |v: Option<(u32, u32, u32, u32)>| v.map(|v| format!("{}.{}.{}.{}", v.0, v.1, v.2, v.3)).unwrap_or_else(|| "none".into());
        if kept && gv.is_some() && gv != ov {
            log(&format!("{name}: the game's copy ({}) was chosen earlier (DLSS Swapper) -> using it instead of ours ({})", fmt(gv), fmt(ov)));
        } else if changed && gv.is_some() && gv != ov {
            log(&format!("{name}: the game's copy changed since the last start (DLSS Swapper or a game update?) -> using it ({}) instead of ours ({})", fmt(gv), fmt(ov)));
        } else if dst.exists() && (gv.is_none() || gv <= ov) {
            log(&format!("{name}: using ours ({}), game has {}", fmt(ov), fmt(gv)));
            after.push_str(&format!("{record_as}\r\n"));
            continue;
        }
        let tmp = fg.join(format!("{name}.tmp"));
        match std::fs::copy(&src, &tmp).and_then(|_| std::fs::rename(&tmp, &dst)) {
            Ok(_) => log(&format!("{name}: the game's copy ({}) copied into the mod folder (ours was {})", fmt(gv), fmt(ov))),
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                log(&format!("{name}: copy into the mod folder failed ({e})"));
                if changed {
                    record_as = known.unwrap_or(&stamp);
                }
            }
        }
        after.push_str(&format!("{record_as}\r\n"));
    }
    if after != before {
        let _ = std::fs::write(&record, after);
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
    // MFG-Unlocker (RTX 20 / 30 / 40 only) hooks slInit and what follows: it has to be loaded
    // while the interposer is present and before slInit.
    mfg::prepare(fg, cfg.dlssg && cfg.mfg_unlocker);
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
    let r = in_sl(|| unsafe { f(&prefs, SL_SDK_VERSION) });
    log(&format!("slInit -> {r} (0 = eOk), features={feats:?}"));
    if r != 0 {
        mfg::streamline_failed();
        return Err(format!("slInit failed with sl::Result {r}"));
    }
    // also with dlssg=0: FSR FG, XeSS FG and the menu need the wrappers, only DLSS FG is missing
    fg::SL_MODULE.store(m as usize, std::sync::atomic::Ordering::SeqCst);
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
            if let Some(other) = other_copy_active() {
                log(&format!("another copy of this mod is the process's vulkan-1.dll ({}): this copy stays a pass-through", other.display()));
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            if sys().is_none() {
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            let mut cfg = read_cfg(fg);
            VERBOSE.store(cfg.verbose, std::sync::atomic::Ordering::Relaxed);
            let _ = catch_unwind(|| fg::diag::list_mods(fg));
            if !cfg.enabled {
                log("enabled=0 -> pass-through");
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            // Crash guard: a session that ends within 15 s of device creation without a clean exit
            // leaves the sentinel behind. That is a crash (this mod's, Streamline's, or another
            // mod's) or the game being closed by force, so one alone does not turn Streamline off:
            // two such sessions in a row do (for one session).
            let sentinel = fg.join("ens-fg.running");
            let unclean = if sentinel.exists() && !cfg.ignore_crash_guard { guard_count(&sentinel) + 1 } else { 0 };
            if unclean >= 2 {
                if std::fs::rename(&sentinel, fg.join("ens-fg.crashed")).is_err() {
                    // never trip again and again because the file cannot be renamed
                    let _ = std::fs::remove_file(&sentinel);
                }
                log("CRASH GUARD: the last 2 sessions with Streamline ended within 15 s of device creation without a clean exit (crashed, or closed by force) -> this session runs WITHOUT Streamline (see ens-fg.crashed; set ignore_crash_guard=1 to never do this)");
                return State { sl_gipa: 0, sl_gdpa: 0 };
            }
            if unclean == 1 {
                log("CRASH GUARD: the previous session ended within 15 s of device creation without a clean exit (a crash of this mod or another one, or closed by force); Streamline stays on, and if this session ends the same way the next one runs without it");
            }
            sync_game_ngx_dlls(game, fg);
            // another tool (Kiln's overlay) hooked our exports: set up coexist mode BEFORE
            // Streamline resolves anything through us (coexist.rs); if that fails, stay out
            match catch_unwind(coexist::prepare) {
                Ok(Ok(_)) => {}
                Ok(Err(e)) => {
                    log(&format!("COEXIST: {e} -> pass-through to system Vulkan this session (frame generation off; with Kiln, setting \"ui\": {{\"overlay\": \"off\"}} in kiln\\kiln.json avoids the hook)"));
                    return State { sl_gipa: 0, sl_gdpa: 0 };
                }
                Err(_) => {
                    log("COEXIST: PANIC while switching -> pass-through");
                    return State { sl_gipa: 0, sl_gdpa: 0 };
                }
            }
            // after a session that ended early with MFG-Unlocker it is not loaded, so Streamline
            // (FSR FG, RTX 40's own 2x) is not given up because of it
            let allowed = cfg.mfg_unlocker;
            cfg.mfg_unlocker = mfg::start(cfg.mfg_unlocker, cfg.dlss_fg_unlocker, unclean == 1 && guard_had_mfg(&sentinel));
            // (that note is about the DLSS FG Unlocker: without its row nothing could lift it)
            xess_unlock::start(if gpu::unlocker_wanted() { cfg.mfg_unlocker } else { allowed }, cfg.xess_fg_unlocker);
            let with_mfg = mfg::will_load(fg, cfg.dlssg && cfg.mfg_unlocker);
            let guard = format!("Streamline active; removed 15 s after the game created its Vulkan device\r\nunclean={unclean}\r\nmfg={}\r\n", with_mfg as u32);
            if with_mfg {
                // before its code runs: a crash while it loads must count as well
                let _ = std::fs::write(&sentinel, &guard);
            }
            match init_streamline(fg, &cfg) {
                Ok(st) => {
                    let _ = std::fs::write(&sentinel, &guard);
                    let _ = SENTINEL.set(sentinel.clone());
                    log("Streamline active: the game now resolves Vulkan through sl.interposer");
                    // menu rows, frame inputs and DLSS preset hooks (each feature checks its own switch)
                    game::install();
                    st
                }
                Err(e) => {
                    if with_mfg {
                        let _ = std::fs::remove_file(&sentinel);
                    }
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
    // the usual ones only with verbose=1; anything else served by another DLL is worth knowing
    let usual = ["NULL", "sl.interposer.dll", "vulkan-1.dll", "nvoglv64.dll", "amdvlk64.dll", "igvk64.dll"].iter().any(|u| module.eq_ignore_ascii_case(u));
    if verbose() || !usual {
        log(&format!("{kind} {n} -> {r:#x} [{module}]"));
    }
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

/// Two copies of this DLL in one process (Kiln's library copy and the one in the game folder, or
/// a package Kiln split): the one a by-name lookup of "vulkan-1.dll" finds is the one the game
/// and Kiln use. Any other copy must never start Streamline. Some(path of the active copy).
/// Base of our own vulkan-1.dll (0 if unknown).
fn own_module() -> usize {
    module_of(own_module as *const () as usize).map(|m| m.0 as usize).unwrap_or(0)
}

/// Is `a` inside our own vulkan-1.dll? (a function another layer hands back that is one of ours
/// must never be wrapped again: our wrapper would end up calling itself)
pub(crate) fn in_own_module(a: usize) -> bool {
    static RANGE: OnceLock<(usize, usize)> = OnceLock::new();
    let (b, n) = *RANGE.get_or_init(|| patch::image_of(own_module()).unwrap_or((0, 0)));
    b != 0 && a >= b && a < b + n
}

fn other_copy_active() -> Option<PathBuf> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> HMODULE;
    }
    let me = module_of(other_copy_active as *const () as usize)?.0;
    // SAFETY: NUL-terminated name, no refcount change.
    let h = unsafe { GetModuleHandleW(wide(Path::new("vulkan-1.dll")).as_ptr()) };
    if h.is_null() || h == me || proc(h, "ens_fg_selftest") == 0 {
        return None;
    }
    module_of(h as usize).map(|(_, p)| p)
}

fn caller_is_game(ret: usize) -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> HMODULE;
    }
    // SAFETY: NULL = handle of the process exe, no refcount change.
    let exe = unsafe { GetModuleHandleW(std::ptr::null()) };
    matches!(module_of(ret), Some((m, _)) if m == exe)
}

/// Another module (not the game, not Streamline / NGX / FidelityFX / Windows / the driver)
/// resolving Vulkan through us: it gets the system loader. Logged once per module (at most 16),
/// so a loader that wraps the game's own calls (then frame generation cannot start) shows.
fn note_other_caller(ret: usize) {
    static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    if DEPTH.with(|d| d.get()) != 0 || caller_is_game(ret) || coexist::is_helper(ret) {
        return;
    }
    let Some((m, path)) = module_of(ret) else { return };
    {
        let Ok(mut g) = SEEN.lock() else { return };
        if g.contains(&(m as usize)) || g.len() >= 16 {
            return;
        }
        g.push(m as usize);
    }
    let _ = dirs();
    log(&format!(
        "VULKAN: {} resolves Vulkan through this mod's vulkan-1.dll and gets Windows' Vulkan loader (its own Vulkan work is left alone). If the game itself reaches Vulkan through it (a loader that wraps the game's calls), frame generation cannot start",
        path.display()
    ));
}

/// Is this call one the game makes (directly, or through a tool that hooked our exports, see
/// coexist.rs)? Checked before anything else touches state(): DEPTH first.
fn game_side(ret: usize) -> bool {
    DEPTH.with(|d| d.get()) == 0 && (caller_is_game(ret) || coexist::game_side_caller(ret))
}

unsafe extern "system" fn gipa_impl(instance: usize, name: *const c_char, ret: usize) -> Pfn {
    let to_sl = catch_unwind(|| game_side(ret) && state().sl_gipa != 0).unwrap_or(false);
    if !to_sl {
        let _ = catch_unwind(|| note_other_caller(ret));
        return unsafe { b_gipa(instance, name) };
    }
    unsafe { game_gipa(instance, name) }
}

/// The real loader's vkGetInstanceProcAddr for everyone but the game (Streamline, NGX,
/// FidelityFX, tools). Our internal entry once coexist mode points the export table here.
pub(crate) unsafe extern "system" fn b_gipa(instance: usize, name: *const c_char) -> Pfn {
    catch_unwind(|| {
        let r = sys_gipa(instance, name);
        // Streamline / FidelityFX resolving through us: real swap-chain book-keeping (fg/realsc.rs).
        // Only a flag read here: this path runs while state() is still being initialised (slInit).
        if fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 { fg::realsc::wrap_lookup(name, r, true) } else { r }
    })
    .unwrap_or(0)
}
pub(crate) unsafe extern "system" fn b_gdpa(device: usize, name: *const c_char) -> Pfn {
    catch_unwind(|| {
        let r = sys_gdpa(device, name);
        if fg::SL_MODULE.load(std::sync::atomic::Ordering::SeqCst) != 0 { fg::realsc::wrap_lookup(name, r, false) } else { r }
    })
    .unwrap_or(0)
}

/// What the game gets for `name` from vkGetInstanceProcAddr: Streamline's function (or our
/// wrapper of it). Only after state() reported Streamline active.
pub(crate) unsafe fn game_gipa(instance: usize, name: *const c_char) -> Pfn {
    if instance != 0 {
        coexist::note_instance(instance);
    }
    let sl = state().sl_gipa;
    if sl == 0 {
        return unsafe { b_gipa(instance, name) };
    }
    let r = in_sl(|| {
        // SAFETY: Streamline's exported vkGetInstanceProcAddr, Vulkan calling convention.
        unsafe { std::mem::transmute::<Pfn, FnGipa>(sl)(instance, name) }
    });
    let _ = catch_unwind(|| note_resolution("gipa", name, r));
    let n = name_str(name);
    if r != 0 && n == "vkCreateDevice" {
        SL_CREATE_DEVICE.store(r, std::sync::atomic::Ordering::SeqCst);
        return create_device_wrapper as *const () as usize;
    }
    if r != 0 && n == "vkDestroyInstance" {
        return coexist::wrap_destroy_instance(r);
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
/// Sessions in a row that left the sentinel behind before this one (its `unclean=` line; 0 for a
/// sentinel without one).
fn guard_count(sentinel: &Path) -> u32 {
    std::fs::read_to_string(sentinel)
        .ok()
        .and_then(|t| t.lines().find_map(|l| l.trim().strip_prefix("unclean=").and_then(|v| v.trim().parse().ok())))
        .unwrap_or(0)
}

fn guard_had_mfg(sentinel: &Path) -> bool {
    std::fs::read_to_string(sentinel).is_ok_and(|t| t.lines().any(|l| l.trim() == "mfg=1"))
}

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
    mfg::unmark();
    xess_unlock::unmark();
    if let Some(p) = SENTINEL.get() {
        if std::fs::remove_file(p).is_ok() {
            log("game shut down cleanly before 15 s: crash guard cleared");
        }
    }
}
static SL_CREATE_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn sl_create_device_known() -> bool {
    SL_CREATE_DEVICE.load(std::sync::atomic::Ordering::SeqCst) != 0
}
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
    patch::DEVICE_STARTED.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = catch_unwind(coexist::check_late_hook);
    if DEVICE.load(std::sync::atomic::Ordering::SeqCst) != 0 {
        // a second device while the game's lives (a tool's): created as asked, nothing of ours
        // (no FSR queues, not taken for the game's device)
        let f = SL_CREATE_DEVICE.load(std::sync::atomic::Ordering::SeqCst);
        // SAFETY: Streamline's vkCreateDevice (non-zero: stored before this wrapper is handed out).
        let r = unsafe { std::mem::transmute::<usize, FnCreateDevice>(f)(pd, ci, alloc, out) };
        log(&format!("vkCreateDevice: a second device while the game's is alive -> {r} (left alone)"));
        return r;
    }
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
    in_sl(|| {
        // SAFETY: Streamline's vkGetDeviceProcAddr with a valid device and NUL-terminated name.
        unsafe { std::mem::transmute::<Pfn, FnGdpa>(sl)(device, name.as_ptr()) }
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
        let dev = safe_read_u64(out as usize).unwrap_or(0) as usize;
        let _ = catch_unwind(|| fg::xefg::device_created(pd, dev));
    }
    r
}

unsafe extern "system" fn gdpa_impl(device: usize, name: *const c_char, ret: usize) -> Pfn {
    let to_sl = catch_unwind(|| game_side(ret) && state().sl_gdpa != 0).unwrap_or(false);
    if !to_sl {
        let _ = catch_unwind(|| note_other_caller(ret));
        return unsafe { b_gdpa(device, name) };
    }
    unsafe { game_gdpa(device, name) }
}

/// What the game gets for `name` from vkGetDeviceProcAddr (see game_gipa).
pub(crate) unsafe fn game_gdpa(device: usize, name: *const c_char) -> Pfn {
    let sl = state().sl_gdpa;
    if sl == 0 || device == 0 {
        return unsafe { b_gdpa(device, name) };
    }
    let r = in_sl(|| {
        // SAFETY: Streamline's exported vkGetDeviceProcAddr.
        unsafe { std::mem::transmute::<Pfn, FnGdpa>(sl)(device, name) }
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

/// The internal stubs' resolver (exports.rs ens_b_*): same target as resolve_forward, own slot.
#[no_mangle]
extern "C" fn resolve_forward_b(i: u32) -> Pfn {
    catch_unwind(|| {
        let i = i as usize;
        let (Some(name), Some(s)) = (exports::NAMES.get(i), sys()) else { return 0 };
        // SAFETY: valid module handle, NUL-terminated name.
        let f = unsafe { GetProcAddress(s.module, name.as_ptr() as *const u8) } as usize;
        if f != 0 {
            // a wrapper set_export stored meanwhile wins
            let _ = exports::SLOTS_B[i].compare_exchange(0, f, std::sync::atomic::Ordering::AcqRel, std::sync::atomic::Ordering::Acquire);
            return exports::SLOTS_B[i].load(std::sync::atomic::Ordering::Acquire);
        }
        log(&format!("forward {} -> not in system loader", name.to_string_lossy()));
        0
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
            // both copies: the exported stubs and the internal ones; in coexist mode the exported
            // forwarders the game side owns keep their routing (FidelityFX uses the internal ones)
            if !(coexist::flipped() && coexist::routed(i)) {
                exports::SLOTS[i].store(wrapper, std::sync::atomic::Ordering::Release);
            }
            exports::SLOTS_B[i].store(wrapper, std::sync::atomic::Ordering::Release);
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
        let fg_ok = fg::selftest() && fg::overlay::selftest() && fg::fsr::selftest() && dlss::selftest() && patch::selftest() && gpu::selftest() && metering::selftest() && mfg::selftest() && xess_unlock::selftest();
        // last: switches this process's export table for good
        let co_ok = coexist::selftest();
        if p != 0 && rc == 0 && moved && ok_names && untouched && fg_ok && co_ok { 0 } else { 1 }
    });
    r.unwrap_or(2)
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_levels() {
        let l = super::line_level;
        assert_eq!(l("==== x start"), 0);
        assert_eq!(l("XeFG: XeLL context -> -1"), 0);
        assert_eq!(l("XeFG: XeFG result now -3 (0 = good), frame 1"), 0);
        assert_eq!(l("MENU: XeLL Frame Limit -> 60"), 1);
        assert_eq!(l("XeFG: status: 600 frames from the game"), 2);
        assert_eq!(l("XeFG: generated images on (rc 0)"), 3);
        assert_eq!(l("XeFG: frame data 1: jitter"), 4);
        assert_eq!(l("SL[info] x"), 5);
    }
    use super::*;

    #[test]
    fn user_name_hidden() {
        let h = r"c:\users\ann";
        assert_eq!(hide_dir(r"at C:\Users\Ann\x and c:\users\ann", h), r"at %USERPROFILE%\x and %USERPROFILE%");
        assert_eq!(hide_dir(r#""C:\\Users\\Ann\\x""#, h), r#""%USERPROFILE%\\x""#);
        assert_eq!(hide_dir(r"C:\Users\Anna\x", h), r"C:\Users\Anna\x");
        assert_eq!(hide_dir(r"C:\x", ""), r"C:\x");
    }

    #[test]
    fn ini_encodings() {
        let text = "# f\u{fc}r mich\r\nenabled=0\r\n";
        let ansi: Vec<u8> = text.chars().map(|c| c as u8).collect();
        let le: Vec<u8> = [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect();
        let be: Vec<u8> = [0xfe, 0xff].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect();
        assert_eq!(decode_ini(text.into()), (text.into(), false));
        assert_eq!(decode_ini(format!("\u{feff}{text}").into()), (text.into(), false));
        assert_eq!(decode_ini(ansi), (text.into(), false));
        assert_eq!(decode_ini(le), (text.into(), true));
        assert_eq!(decode_ini(be), (text.into(), true));
        assert_eq!(decode_ini(vec![]), (String::new(), false));
    }
}
