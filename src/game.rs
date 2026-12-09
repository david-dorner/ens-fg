//! Hooks inside enshrouded.exe, installed by the proxy itself, so frame generation works with
//! every anti-aliasing mode. Researched on build 25988036; on other builds every address is
//! found by signature (see patch.rs) and a feature whose code is not found stays off.
//!
//!  * camera build  call 0x1402b2af2 -> FUN_140e7f290(xf, ctrl): camera control object
//!    (+0x20b8 aspect, +0x20bc near, +0x20c0 far, +0x20c4 fovY) and transform
//!  * upscaler input call 0x14013afdd -> FUN_140118530(frameBuilder, U, params): runs every
//!    frame in every anti-aliasing mode (the game's renderer prepares the same inputs for DLSS,
//!    DLAA, FSR, XeSS, TAA and FXAA) with the frame's depth + motion vector textures, jitter and
//!    render size
//!  * settings menu: call 0x140c456cb (Anti-Aliasing list widget) -> our "Frame Generation"
//!    (Off / DLSS FG / FSR FG) + "Frame Generation Mode" (DLSS FG multiplier) rows right above
//!    it; call 0x140c44fad (VSync list widget) -> forced Off + greyed while DLSS frame
//!    generation is on
//!
//! Every hook calls the original first or last and returns its result; our part runs inside
//! catch_unwind and reads game memory only through safe_read.
use super::*;
use crate::patch::{self, Hook};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::*};

static BASE: AtomicUsize = AtomicUsize::new(0);
pub static LAST_XF: AtomicUsize = AtomicUsize::new(0);
pub static LAST_CTRL: AtomicUsize = AtomicUsize::new(0);
/// true once the camera + upscaler-input hooks are live (frame generation has inputs)
pub static STANDALONE: AtomicBool = AtomicBool::new(false);
pub static MENU_OK: AtomicBool = AtomicBool::new(false);

static O_CAM: AtomicUsize = AtomicUsize::new(0);
static O_UPS: AtomicUsize = AtomicUsize::new(0);
static O_AA: AtomicUsize = AtomicUsize::new(0);
static O_VSYNC: AtomicUsize = AtomicUsize::new(0);

/// Resolved at install: generic u32 list widget bool(UiList*, u32*) (= the VSync call's callee)
static LIST_WIDGET: AtomicUsize = AtomicUsize::new(0);
/// Resolved at install: global whose *(u64*) + 0xd0 is the options manager
static SETTINGS_ROOT: AtomicUsize = AtomicUsize::new(0);
/// Resolved at install: the game's empty UiStr text (0 = use our own empty string)
static EMPTY_STR: AtomicUsize = AtomicUsize::new(0);

// Known addresses (build 25988036) and signatures for other builds. Signatures were generated
// from that build (call rel32 / RIP displacements wildcarded) and verified unique in .text.
const SIG_CAM: &str = "0F 2A 00 F2 0F 59 05 ?? ?? ?? ?? 66 44 0F 5A C0 E8 ?? ?? ?? ?? 48 8B 44 24 78 48 8B 88 00 26 00 00";
const SIG_UPS: &str = "00 00 83 BF 80 02 00 00 20 0F 94 85 64 4C 00 00 E8 ?? ?? ?? ?? 4C 8B B5 D0 B6 02 00 49 8B 56 10";
const SIG_AA: &str = "00 00 F2 0F 11 5C CD 98 49 8D 57 3C 48 8D 4D 80 E8 ?? ?? ?? ?? F6 07 08 0F B6 D8 0F 84 ?? ?? ?? ??";
const SIG_VSYNC: &str = "CD A0 01 00 00 00 F2 0F 11 5C CD B8 48 8D 4D A0 E8 ?? ?? ?? ?? 0F B6 D8 40 0F B6 D6 40 0A DF 44 39 B5 B0 0C 00 00";
/// `mov rax, [rip+settings_root]` at +16 (7 bytes, disp at +3)
const SIG_ROOT: &str = "57 48 8D AC 24 90 FE FF FF 48 81 EC 70 02 00 00 48 8B 05 ?? ?? ?? ?? 45 33 FF 4C 8B E1 48 8B B8 D0 00 00 00";
/// `lea rax, [rip+empty_str]` at +48 (7 bytes, disp at +3)
const SIG_EMPTY: &str = "D8 E8 8D 3A 6D 00 48 8B CB E8 ?? ?? ?? ?? 84 C0 74 02 89 33 8B 03 4C 8D 7D 20 48 8B CB 89 45 00 41 0F B6 8E 00 0C 00 00 8B D0 89 85 D8 05 00 00 48 8D 05 ?? ?? ?? ?? 48 89 75 20 49 BC 25 23 22 84 E4 9C F2 CB 48 89 45 28 48 89 75 30 4C 89 65 38 48 89 75 40 48 89 75 48 48 85 C9 74 15 49 8B C6";

pub fn install() {
    let r = catch_unwind(|| {
        let Some((base, size)) = patch::image() else {
            log("GAME HOOKS: exe PE header unreadable -> not installed");
            return;
        };
        BASE.store(base, SeqCst);
        let known = patch::is_known_build(base, size);
        log(&format!("GAME HOOKS: {}", if known { "known game build (25988036): using researched addresses" } else { "other game build: locating code by signature" }));
        let loc = |rva: usize, sig: &str, at: usize| patch::locate(base, size, rva, sig, at);
        let exp = |rva: usize| if known { base + rva } else { 0 };
        if let Some(i) = loc(0x00b8_545b, SIG_ROOT, 16) {
            SETTINGS_ROOT.store(patch::rip_target(i, 3, 7).unwrap_or(0), SeqCst);
        }
        if let Some(i) = loc(0x00ac_995d, SIG_EMPTY, 48) {
            EMPTY_STR.store(patch::rip_target(i, 3, 7).unwrap_or(0), SeqCst);
        }
        let sites = [
            ("camera-build", loc(0x002b_2af2, SIG_CAM, 16), exp(0x00e7_f290), h_cam as *const () as usize, &O_CAM),
            ("upscaler-inputs", loc(0x0013_afdd, SIG_UPS, 16), exp(0x0011_8530), h_upscale as *const () as usize, &O_UPS),
            ("menu-antialiasing", loc(0x00c4_56cb, SIG_AA, 16), exp(0x00ad_7d00), h_aa as *const () as usize, &O_AA),
            ("menu-vsync", loc(0x00c4_4fad, SIG_VSYNC, 16), exp(0x00ac_fb60), h_vsync as *const () as usize, &O_VSYNC),
        ];
        // the generic list widget is whatever the VSync row calls (before we hook it)
        if let Some(site) = sites[3].1 {
            if let Some(t) = patch::call_target(site).filter(|t| (base..base + size).contains(t)) {
                LIST_WIDGET.store(t, SeqCst);
            }
        }
        let mut ok = [false; 4];
        for (i, (name, site, expect, hook, orig)) in sites.into_iter().enumerate() {
            let Some(site) = site else {
                log(&format!("GAME HOOKS: {name}: code not found on this build -> feature off"));
                continue;
            };
            match patch::install(base, size, &Hook { name, site, expect, hook, orig }) {
                Ok(()) => ok[i] = true,
                Err(e) => log(&format!("GAME HOOKS: {e}")),
            }
        }
        let menu_ok = ok[2] && LIST_WIDGET.load(SeqCst) != 0;
        STANDALONE.store(ok[0] && ok[1], SeqCst);
        MENU_OK.store(menu_ok, SeqCst);
        log(&format!(
            "GAME HOOKS: camera={} inputs={} menu={} vsync-lock={} (settings root {:#x}, list widget {:#x}, empty text {:#x})",
            ok[0], ok[1], menu_ok, ok[3], SETTINGS_ROOT.load(SeqCst), LIST_WIDGET.load(SeqCst), EMPTY_STR.load(SeqCst)
        ));
        crate::dlss::install(base, size, known);
    });
    if r.is_err() {
        log("GAME HOOKS: panic during install (caught)");
    }
}

// ------------------------------------------------------------------ camera
unsafe extern "system" fn h_cam(xf: usize, ctrl: usize, r8: usize, r9: usize) -> usize {
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(O_CAM.load(Acquire))(xf, ctrl, r8, r9) };
    LAST_XF.store(xf, Relaxed);
    LAST_CTRL.store(ctrl, Relaxed);
    r
}

// ------------------------------------------------------------------ upscaler inputs
fn tex_of(handle_at: usize) -> Option<fg::Tex> {
    // texref {u64 pool, u16 index}; texture = *(*(pool+0x178) + index*8)
    let pool = safe_read_u64(handle_at)? as usize;
    let mut ib = [0u8; 2];
    if pool == 0 || !safe_read(handle_at + 8, &mut ib) {
        return None;
    }
    let idx = u16::from_le_bytes(ib) as usize;
    let arr = safe_read_u64(pool + 0x178)? as usize;
    let t = safe_read_u64(arr.checked_add(idx * 8)?)? as usize;
    let mut b = [0u8; 0x40];
    if t == 0 || !safe_read(t, &mut b) {
        return None;
    }
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
    let u16_at = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap_or_default()) as u32;
    let img = u64::from_le_bytes(b[0x30..0x38].try_into().unwrap_or_default());
    let view = u64::from_le_bytes(b[0x38..0x40].try_into().unwrap_or_default());
    let tex = fg::Tex { img, view, fmt: b[0x21] as u32, w: u32_at(0x10), h: u32_at(0x14), mips: (b[0x24] as u32).max(1), layers: u16_at(0x1e).max(1) };
    (img != 0 && tex.w > 0 && tex.h > 0 && tex.w <= 16384 && tex.h <= 16384).then_some(tex)
}

fn capture(u: usize, params: usize) {
    let mut p = [0u8; 0xa0];
    if !safe_read(params, &mut p) {
        return;
    }
    let f = |o: usize| f32::from_le_bytes(p[o..o + 4].try_into().unwrap_or_default());
    let u32_at = |o: usize| u32::from_le_bytes(p[o..o + 4].try_into().unwrap_or_default());
    // only the main view: its output target is backbuffer sized
    let out = tex_of(params + 0x40);
    let sw = fg::swap_size();
    if let (Some(o), Some((w, h))) = (out, sw) {
        if (o.w, o.h) != (w, h) {
            return;
        }
    }
    let (Some(depth), Some(mv)) = (tex_of(params + 0x20), tex_of(params + 0x30)) else {
        fg::note_input_problem("depth / motion-vector textures unreadable at the upscaler hook");
        return;
    };
    let jitter = if p[8] != 0 { [f(0), f(4)] } else { [0.0, 0.0] };
    let (rw, rh) = (u32_at(0x70), u32_at(0x74));
    let (rw, rh) = if rw == 0 || rh == 0 { (depth.w, depth.h) } else { (rw, rh) };
    // renderer = U - 0xf38; renderer+0x1110 = previous camera valid (0 = first frame / reset)
    let renderer = u.wrapping_sub(0xf38);
    let mut pv = [0u8; 1];
    let reset = safe_read(renderer + 0x1110, &mut pv) && pv[0] == 0;
    // Camera of exactly this frame: the frame function FUN_140129ec0 keeps `view` in rdi (= its
    // r8 argument, home slot [rbp+0x2b6c0]; verified: prologue `mov rdi, r8`, and right before
    // the call `movss xmm0,[rdi+0x78]` -> params+0x98). callerRbp = params - 0x4bc0. Accept a
    // candidate only if its +0x78 equals params+0x98 (the value just copied from it).
    let rbp = params.wrapping_sub(0x4bc0);
    let fov_copy = u32_at(0x98);
    let view = [0x2b6c0usize, 0x2b6c8]
        .iter()
        .filter_map(|o| safe_read_u64(rbp.wrapping_add(*o)).map(|v| v as usize))
        .find(|&v| {
            let mut b = [0u8; 4];
            v != 0 && safe_read(v + 0x78, &mut b) && u32::from_le_bytes(b) == fov_copy
        })
        .unwrap_or(0);
    let view_cam = fg::read_cam_parts(view.wrapping_add(0x38), LAST_CTRL.load(Relaxed));
    let hook_cam = fg::read_cam_parts(LAST_XF.load(Relaxed), LAST_CTRL.load(Relaxed));
    static CMP: AtomicU32 = AtomicU32::new(0);
    let k = CMP.fetch_add(1, Relaxed);
    if k < 5 || k % 3000 == 0 {
        let fmt = |c: &Option<fg::Cam>| c.map(|c| format!("pos=({},{},{}) q=({:.4},{:.4},{:.4},{:.4})", c.pos[0] >> 32, c.pos[1] >> 32, c.pos[2] >> 32, c.q[0], c.q[1], c.q[2], c.q[3])).unwrap_or_else(|| "none".into());
        log(&format!(
            "INPUTS #{k}: view={view:#x} frame-view cam {} | camera-hook cam {} | depth {:#x} fmt {} {}x{} | mv {:#x} fmt {} {}x{} | jitter valid={} ({:.3},{:.3}) render {rw}x{rh} reset={reset} tid={}",
            fmt(&view_cam), fmt(&hook_cam), depth.img, depth.fmt, depth.w, depth.h, mv.img, mv.fmt, mv.w, mv.h, p[8], jitter[0], jitter[1], fg::tid()
        ));
    }
    let view_ok = view_cam.is_some();
    let cam = view_cam.or(hook_cam);
    fg::push_inputs(fg::Inputs { depth, mv, jitter, rw, rh, mvs: [1.0, 1.0], reset, cam, view_cam: view_ok });
}

unsafe extern "system" fn h_upscale(fb: usize, u: usize, params: usize, r9: usize) -> usize {
    if fg::wants_inputs() && catch_unwind(|| capture(u, params)).is_err() {
        fg::note_input_problem("panic while reading upscaler inputs (caught)");
    }
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us, original arguments.
    unsafe { std::mem::transmute::<usize, F>(O_UPS.load(Acquire))(fb, u, params, r9) }
}

// ------------------------------------------------------------------ settings menu
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct UiStr {
    ptr: usize,
    len: u64,
    hash: u64,
}
pub(crate) fn ui_str(s: &'static [u8]) -> UiStr {
    // FNV-1a 64 over sign-extended bytes (verified at 0x140aef808); ASCII = plain FNV-1a
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &c in s {
        h ^= c as i8 as i64 as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    UiStr { ptr: s.as_ptr() as usize, len: s.len() as u64, hash: h }
}
/// The game's generic u32 list widget (0 = not found).
pub fn list_widget() -> usize {
    LIST_WIDGET.load(Relaxed)
}
static OWN_EMPTY: [u8; 1] = [0];
pub(crate) fn empty_str() -> UiStr {
    let p = EMPTY_STR.load(Relaxed);
    UiStr { ptr: if p != 0 { p } else { OWN_EMPTY.as_ptr() as usize }, len: 0, hash: 0xcbf2_9ce4_8422_2325 }
}
const LIST_SIZE: usize = 0x1000; // game struct is 0xc48 bytes; extra room is harmless
static FG_LIST: OnceLock<usize> = OnceLock::new();
static MODE_LIST: OnceLock<usize> = OnceLock::new();
static MENU_LOGGED: AtomicU32 = AtomicU32::new(0);

fn leaked_list(cell: &OnceLock<usize>) -> usize {
    *cell.get_or_init(|| Box::leak(vec![0u8; LIST_SIZE].into_boxed_slice()).as_mut_ptr() as usize)
}

const FG_DESC_BOTH: &[u8] = b"Generates extra frames between rendered ones for smoother motion.\nDLSS FG: NVIDIA DLSS Frame Generation, 2x to 6x. Best quality.\nFSR FG: AMD FidelityFX Frame Generation, 2x.";
const FG_DESC_DLSS: &[u8] = b"Generates extra frames between rendered ones for smoother motion.\nDLSS FG: NVIDIA DLSS Frame Generation, 2x to 6x.";
const FG_DESC_FSR: &[u8] = b"Generates extra frames between rendered ones for smoother motion.\nFSR FG: AMD FidelityFX Frame Generation, 2x (DLSS Frame Generation needs a GeForce RTX 40 or newer).";
const FG_DESC_NONE: &[u8] = b"Frame generation is not available on this graphics card / driver.";
const MODE_DESC: &[u8] = b"Frames shown per rendered frame. Higher is smoother but adds a little latency and needs a high refresh rate display.";

/// Draws one list row with the game's own widget: `entries` (value, name) into the leaked list
/// buffer `l`, styled like the Anti-Aliasing row (`aa`). Returns the value after the user's input.
fn draw_list(l: usize, aa: usize, entries: &[(u32, &'static [u8])], label: &'static [u8], desc: &'static [u8], active: bool, cur: u32) -> Option<u32> {
    let w = LIST_WIDGET.load(Relaxed);
    let mut aa_tail = [0u8; 0x10];
    if w == 0 || entries.is_empty() || entries.len() > 64 || !safe_read(aa + 0xc38, &mut aa_tail) {
        return None;
    }
    // SAFETY: l is our own leaked, writable LIST_SIZE buffer; only the UI thread touches it
    // (the game draws its menu on one thread); all offsets < 0xc48.
    unsafe {
        let p = l as *mut u8;
        std::ptr::write_bytes(p, 0, 0xc48);
        for (n, (v, name)) in entries.iter().enumerate() {
            let e = p.add(n * 0x30);
            (e as *mut u32).write_unaligned(*v);
            (e.add(8) as *mut UiStr).write_unaligned(ui_str(name));
        }
        *p.add(0xc00) = entries.len() as u8;
        (p.add(0xc08) as *mut UiStr).write_unaligned(ui_str(label));
        (p.add(0xc20) as *mut UiStr).write_unaligned(if desc.is_empty() { empty_str() } else { ui_str(desc) });
        std::ptr::copy_nonoverlapping(aa_tail.as_ptr(), p.add(0xc38), 0x10);
        *p.add(0xc3c) = (aa_tail[4] != 0 && active) as u8;
    }
    let mut v = cur;
    type W = unsafe extern "system" fn(usize, *mut u32) -> usize;
    // SAFETY: the game's own generic list widget with a correctly shaped list (above) and a
    // pointer to our local value.
    let _ = unsafe { std::mem::transmute::<usize, W>(w)(l, &mut v) };
    entries.iter().any(|(e, _)| *e == v).then_some(v)
}

/// "Frame Generation" (Off / DLSS FG / FSR FG, only what this GPU can do) and, for DLSS FG,
/// "Frame Generation Mode" (2x .. the GPU's maximum) right below it.
fn draw_fg_rows(aa: usize) {
    let (dlss, fsr) = (fg::dlss_available(), fg::fsr_available());
    let mut entries: Vec<(u32, &'static [u8])> = vec![(0, b"Off")];
    if dlss {
        entries.push((1, b"DLSS FG"));
    }
    if fsr {
        entries.push((2, b"FSR FG"));
    }
    let desc = match (dlss, fsr) {
        (true, true) => FG_DESC_BOTH,
        (true, false) => FG_DESC_DLSS,
        (false, true) => FG_DESC_FSR,
        _ => FG_DESC_NONE,
    };
    let cur = fg::effective_backend();
    if let Some(v) = draw_list(leaked_list(&FG_LIST), aa, &entries, b"Frame Generation", desc, dlss || fsr, cur) {
        if v != cur {
            log(&format!("MENU: Frame Generation -> {}", ["Off", "DLSS FG", "FSR FG"][v.min(2) as usize]));
            fg::request_backend(v);
        }
    }
    if MENU_LOGGED.fetch_add(1, Relaxed) == 0 {
        log(&format!("MENU: Frame Generation row drawn (DLSS FG={dlss} up to {}x, FSR FG={fsr}, current {cur})", fg::CAP_MAX_MULT.load(Relaxed)));
    }
    if fg::effective_backend() == 1 {
        const NAMES: [&[u8]; 5] = [b"2x", b"3x", b"4x", b"5x", b"6x"];
        let max = fg::CAP_MAX_MULT.load(Relaxed).clamp(2, 6);
        let modes: Vec<(u32, &'static [u8])> = (2..=max).map(|m| (m, NAMES[m as usize - 2])).collect();
        let cur = fg::dlss_mult().min(max);
        if let Some(v) = draw_list(leaked_list(&MODE_LIST), aa, &modes, b"Frame Generation Mode", MODE_DESC, true, cur) {
            if v != cur {
                log(&format!("MENU: Frame Generation Mode -> {v}x"));
                fg::request_mult(v);
            }
        }
    }
}

unsafe extern "system" fn h_aa(aa: usize, value: usize) -> usize {
    let _ = catch_unwind(|| {
        if fg::enabled() {
            draw_fg_rows(aa);
        }
    });
    type F = unsafe extern "system" fn(usize, usize) -> usize;
    // SAFETY: original Anti-Aliasing widget, original arguments; its result is returned as is.
    let r = unsafe { std::mem::transmute::<usize, F>(O_AA.load(Acquire))(aa, value) };
    // DLAA has no sub-row of its own: the DLSS Model row goes right below Anti-Aliasing then
    let _ = catch_unwind(|| crate::dlss::after_aa_row(aa, read_u32(value)));
    r
}

unsafe extern "system" fn h_vsync(list: usize, value: *mut u32) -> usize {
    type F = unsafe extern "system" fn(usize, *mut u32) -> usize;
    let orig = O_VSYNC.load(Acquire);
    let action = catch_unwind(|| fg::vsync_action(read_u32(value as usize))).unwrap_or(fg::VsyncAction::PassThrough);
    match action {
        fg::VsyncAction::PassThrough => {}
        fg::VsyncAction::Restore => {
            // frame generation went back to Off: give the user their VSync back once
            // SAFETY: value points at the caller's local u32 (rbp+0xcb0).
            unsafe { value.write(1) };
            let _ = unsafe { std::mem::transmute::<usize, F>(orig)(list, value) };
            return 1;
        }
        fg::VsyncAction::Lock => {
            let before = read_u32(value as usize);
            // SAFETY: list = the caller's VSync UiList (enabled byte at +0xc3c is inside its
            // 0xc48 bytes); value = the caller's local u32.
            unsafe {
                *((list + 0xc3c) as *mut u8) = 0;
                value.write(0);
                let _ = std::mem::transmute::<usize, F>(orig)(list, value);
                value.write(0);
            }
            return (before != 0) as usize;
        }
    }
    // SAFETY: original widget, original arguments.
    unsafe { std::mem::transmute::<usize, F>(orig)(list, value) }
}

fn read_u32(a: usize) -> u32 {
    let mut b = [0u8; 4];
    if safe_read(a, &mut b) { u32::from_le_bytes(b) } else { 0 }
}

/// The game's live VSync setting (options manager + 0x33705), None if unreadable.
pub fn game_vsync() -> Option<bool> {
    let root = SETTINGS_ROOT.load(Relaxed);
    if root == 0 {
        return None;
    }
    let root = safe_read_u64(root)? as usize;
    let opt = safe_read_u64(root.checked_add(0xd0)?)? as usize;
    let mut b = [0u8; 1];
    (opt != 0 && safe_read(opt + 0x33705, &mut b)).then(|| b[0] != 0)
}
