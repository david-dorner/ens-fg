//! Hooks inside enshrouded.exe, installed by the proxy itself, so frame generation works with
//! every anti-aliasing mode. Addresses and signatures per game build are in layout.rs; a
//! feature whose code is not found stays off.
//!
//!  * camera build: call f(xf, ctrl): camera control object (+0x20b8 aspect, +0x20bc near,
//!    +0x20c0 far, +0x20c4 fovY) and transform
//!  * upscaler input: call f(frameBuilder, U, params): runs every frame in every anti-aliasing
//!    mode (the game's renderer prepares the same inputs for DLSS, DLAA, FSR, XeSS, TAA and
//!    FXAA) with the frame's depth + motion vector textures, jitter and render size
//!  * settings menu: the Anti-Aliasing list widget call -> our "Frame Generation"
//!    (Off / DLSS FG / FSR FG) + "Frame Generation Mode" (DLSS FG multiplier) + "DLSS FG
//!    Unlocker" (RTX 20 / 30 / 40) + "Neural Rendering" (RTX 50) rows right above it; the VSync list widget call -> forced Off + greyed while DLSS frame generation is on
//!
//! Every hook calls the original first or last and returns its result; our part runs inside
//! catch_unwind and reads game memory only through safe_read.
use super::*;
use crate::fg::{camera, diag::Miss, Backend};
use crate::layout::Layout;
use crate::patch::{self, Hook};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

/// offsets of the running game build (set before any hook is installed)
static LAYOUT: OnceLock<&'static Layout> = OnceLock::new();
pub static LAST_XF: AtomicUsize = AtomicUsize::new(0);
pub static LAST_CTRL: AtomicUsize = AtomicUsize::new(0);
/// frame in which the camera hook last ran
static CAM_FRAME: AtomicU64 = AtomicU64::new(0);
/// true once the camera + upscaler-input hooks are live (frame generation has inputs)
pub static STANDALONE: AtomicBool = AtomicBool::new(false);
pub static MENU_OK: AtomicBool = AtomicBool::new(false);

static O_CAM: AtomicUsize = AtomicUsize::new(0);
static O_UPS: AtomicUsize = AtomicUsize::new(0);
static O_AA: AtomicUsize = AtomicUsize::new(0);
static O_VSYNC: AtomicUsize = AtomicUsize::new(0);
static O_REFLEX: AtomicUsize = AtomicUsize::new(0);

/// Resolved at install: generic u32 list widget bool(UiList*, u32*) (= the VSync call's callee)
static LIST_WIDGET: AtomicUsize = AtomicUsize::new(0);
/// Resolved at install: global whose *(u64*) + 0xd0 is the options manager
static SETTINGS_ROOT: AtomicUsize = AtomicUsize::new(0);
/// Resolved at install: the game's empty UiStr text (0 = use our own empty string)
static EMPTY_STR: AtomicUsize = AtomicUsize::new(0);

pub fn install() {
    let r = catch_unwind(|| {
        let Some((base, size)) = patch::image() else {
            log("GAME HOOKS: exe PE header unreadable -> not installed");
            return;
        };
        let build = patch::detect(base, size);
        let l = build.layout;
        let _ = LAYOUT.set(l);
        let exe = module_of(base).map(|(_, p)| fg::diag::dll_text(&p)).unwrap_or_default();
        log(&format!("GAME: {exe}, timestamp {:#x}, image size {size:#x}", patch::timestamp(base)));
        log(&if build.exact {
            format!("GAME HOOKS: known game build ({}): using researched addresses", l.name)
        } else {
            format!("GAME HOOKS: other game build: locating code by signature (layout of build {})", l.name)
        });
        // `mov rax, [rip+x]` / `lea rax, [rip+x]`: 7 bytes, disp at +3
        if let Some(i) = build.locate(&l.root) {
            SETTINGS_ROOT.store(patch::rip_target(i, 3, 7).unwrap_or(0), SeqCst);
        }
        if let Some(i) = build.locate(&l.empty) {
            EMPTY_STR.store(patch::rip_target(i, 3, 7).unwrap_or(0), SeqCst);
        }
        let site = |s: &crate::layout::Site| (build.locate(s), build.callee(s));
        let mut sites = vec![
            ("camera-build", site(&l.cam), h_cam as *const () as usize, &O_CAM, Some(&PF_CAM)),
            ("upscaler-inputs", site(&l.ups), h_upscale as *const () as usize, &O_UPS, Some(&PF_UPS)),
            ("menu-antialiasing", site(&l.aa), h_aa as *const () as usize, &O_AA, None),
            ("menu-vsync", site(&l.vsync), h_vsync as *const () as usize, &O_VSYNC, None),
        ];
        if let Some(s) = &l.reflex {
            sites.push(("menu-reflex", site(s), h_reflex as *const () as usize, &O_REFLEX, None));
        }
        // the generic list widget is the game function the VSync row calls (before we hook it;
        // through another mod's hook there if needed)
        if let (Some(site), expect) = sites[3].1 {
            if let Some(t) = patch::game_callee(base, size, site).or((expect != 0).then_some(expect)) {
                LIST_WIDGET.store(t, SeqCst);
            }
        }
        let mut ok = [false; 5];
        for (i, (name, (site, expect), hook, orig, per_frame)) in sites.into_iter().enumerate() {
            let Some(site) = site else {
                log(&format!("GAME HOOKS: {name}: code not found on this build -> feature off"));
                continue;
            };
            match patch::install(base, size, &Hook { name, site, expect, hook, orig, after_device: false, per_frame }) {
                Ok(()) => ok[i] = true,
                Err(e) => log(&format!("GAME HOOKS: {e}")),
            }
        }
        let menu_ok = ok[2] && LIST_WIDGET.load(SeqCst) != 0;
        STANDALONE.store(ok[0] && ok[1], SeqCst);
        MENU_OK.store(menu_ok, SeqCst);
        log(&format!(
            "GAME HOOKS: camera={} inputs={} menu={} vsync-lock={} reflex-row={} (settings root {:#x}, list widget {:#x}, empty text {:#x})",
            ok[0], ok[1], menu_ok, ok[3], ok[4], SETTINGS_ROOT.load(SeqCst), LIST_WIDGET.load(SeqCst), EMPTY_STR.load(SeqCst)
        ));
        crate::dlss::install(build);
    });
    if r.is_err() {
        log("GAME HOOKS: panic during install (caught)");
    }
}

// ------------------------------------------------------------------ camera
static PF_CAM: patch::PerFrame = patch::PerFrame::new();
static PF_UPS: patch::PerFrame = patch::PerFrame::new();
thread_local! {
    static IN_CAM: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static IN_UPS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "system" fn h_cam(xf: usize, ctrl: usize, r8: usize, r9: usize) -> usize {
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    let (f, outer) = PF_CAM.enter(&O_CAM, &IN_CAM);
    // SAFETY: the function the site called before us (or, re-entered through another mod's
    // hook, the game's own function), original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(f)(xf, ctrl, r8, r9) };
    if outer {
        patch::PerFrame::leave(&IN_CAM);
        LAST_XF.store(xf, Relaxed);
        LAST_CTRL.store(ctrl, Relaxed);
        CAM_FRAME.store(fg::diag::frame(), Relaxed);
    }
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
    let u32_at = |o: usize| u32_at(&b, o);
    let u16_at = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap_or_default()) as u32;
    let img = u64_at(&b, 0x30);
    let view = u64_at(&b, 0x38);
    let tex = fg::Tex { img, view, fmt: b[0x21] as u32, w: u32_at(0x10), h: u32_at(0x14), mips: (b[0x24] as u32).max(1), layers: u16_at(0x1e).max(1) };
    (img != 0 && tex.w > 0 && tex.h > 0 && tex.w <= 16384 && tex.h <= 16384).then_some(tex)
}

fn capture(u: usize, params: usize) {
    let mut p = [0u8; 0xa0];
    if !safe_read(params, &mut p) {
        fg::diag::miss(Miss::Params);
        return;
    }
    let f = |o: usize| f32::from_le_bytes(p[o..o + 4].try_into().unwrap_or_default());
    let u32_at = |o: usize| u32_at(&p, o);
    // Only the main view. Its upscaler output is the swap-chain size times the game's Render
    // Scale (below 100 % the game stretches it to the window in a later pass), so it is
    // recognised by the swap-chain's aspect ratio and a plausible size, not by an exact match.
    let out = tex_of(params + 0x40);
    let sw = fg::swap_size();
    if let (Some(o), Some((w, h))) = (out, sw) {
        if !is_main_view_output(o.w, o.h, w, h) {
            note_view_skip(o.w, o.h, w, h);
            fg::diag::miss(Miss::OtherView(o.w, o.h, w, h));
            return;
        }
        note_render_scale(o.w, o.h, w, h);
    }
    let (Some(depth), Some(mv)) = (tex_of(params + 0x20), tex_of(params + 0x30)) else {
        fg::note_input_problem("depth / motion-vector textures unreadable at the upscaler hook");
        fg::diag::miss(Miss::Textures);
        return;
    };
    let jitter = if p[8] != 0 { [f(0), f(4)] } else { [0.0, 0.0] };
    let (rw, rh) = (u32_at(0x70), u32_at(0x74));
    let (rw, rh) = if rw == 0 || rh == 0 { (depth.w, depth.h) } else { (rw, rh) };
    // renderer = U - 0xf38; renderer+0x1110 = previous camera valid (0 = first frame / reset)
    let renderer = u.wrapping_sub(0xf38);
    let mut pv = [0u8; 1];
    let reset = safe_read(renderer + 0x1110, &mut pv) && pv[0] == 0;
    // Camera of exactly this frame: the frame function keeps `view` in a home slot of its own
    // stack frame (right before the call it copies view+0x78 -> params+0x98). Accept a candidate
    // only if its +0x78 equals params+0x98 (the value just copied from it).
    let Some(l) = LAYOUT.get() else { return };
    let rbp = params.wrapping_sub(l.ups_params_off);
    let fov_copy = u32_at(0x98);
    let view = l
        .view_slots
        .iter()
        .filter_map(|o| safe_read_u64(rbp.wrapping_add(*o)).map(|v| v as usize))
        .find(|&v| {
            let mut b = [0u8; 4];
            v != 0 && safe_read(v + 0x78, &mut b) && u32::from_le_bytes(b) == fov_copy
        })
        .unwrap_or(0);
    let (xf, ctrl) = (LAST_XF.load(Relaxed), LAST_CTRL.load(Relaxed));
    let (view_proj, ctrl_proj) = (camera::read_view(view), camera::read_ctrl(ctrl));
    let mut rep = camera::Report {
        fault: camera::Fault { what: "", value: 0.0 },
        view,
        xf,
        ctrl,
        view_xf: if view != 0 { camera::read_xf(view.wrapping_add(0x38)) } else { None },
        hook_xf: camera::read_xf(xf),
        frame: camera::frame_proj(&p, view_proj, ctrl_proj, out.map(|o| (o.w, o.h))),
        view_proj,
        ctrl_proj,
        hook_age: fg::diag::frame().saturating_sub(CAM_FRAME.load(Relaxed)),
    };
    let mut cam = camera::choose(&mut rep);
    if fg::test_pause() {
        cam = camera::test_disturb(cam);
    }
    if let Err(e) = cam {
        rep.fault = e;
        fg::diag::miss(Miss::Camera(rep));
    }
    static CMP: AtomicU32 = AtomicU32::new(0);
    let k = CMP.fetch_add(1, Relaxed);
    if k < 5 || k % 3000 == 0 {
        let fmt = |c: &Option<camera::Xf>| c.map(|c| format!("pos={} q=({:.4},{:.4},{:.4},{:.4})", camera::pos_text(&c.pos), c.q[0], c.q[1], c.q[2], c.q[3])).unwrap_or_else(|| "none".into());
        let proj = |p: &Option<camera::Proj>| p.map(|p| format!("fov {} near {} far {} aspect {}", p.fov, p.near, p.far, p.aspect)).unwrap_or_else(|| "none".into());
        log(&format!(
            "INPUTS #{k}: view={view:#x} frame-view cam {} | camera-hook cam {} | projection of the frame [{}], of the control object [{}] | depth {:#x} fmt {} {}x{} | mv {:#x} fmt {} {}x{} | jitter valid={} ({:.3},{:.3}) render {rw}x{rh} output {} reset={reset} tid={}",
            fmt(&rep.view_xf), fmt(&rep.hook_xf), proj(&rep.frame), proj(&rep.ctrl_proj), depth.img, depth.fmt, depth.w, depth.h, mv.img, mv.fmt, mv.w, mv.h, p[8], jitter[0], jitter[1],
            out.map(|o| format!("{}x{}", o.w, o.h)).unwrap_or_else(|| "?".into()), fg::tid()
        ));
    }
    let view_cam = cam.is_ok_and(|c| c.1);
    fg::push_inputs(fg::Inputs { depth, mv, jitter, rw, rh, mvs: [1.0, 1.0], reset, cam: cam.ok().map(|c| c.0), view_cam });
}

/// The main view's upscaler output: same aspect ratio as the swap-chain (within 1.5 %, for
/// rounding of the scaled size) and between a quarter and twice its size per axis (the game's
/// Render Scale range lies well inside). Secondary views (UI previews) differ in aspect or size.
pub(crate) fn is_main_view_output(ow: u32, oh: u32, sw: u32, sh: u32) -> bool {
    if ow == 0 || oh == 0 || sw == 0 || sh == 0 {
        return false;
    }
    let (ow, oh, sw, sh) = (ow as u64, oh as u64, sw as u64, sh as u64);
    // |ow/oh - sw/sh| <= 1.5 % of sw/sh  <=>  |ow*sh - oh*sw| * 1000 <= 15 * oh*sw
    let aspect_ok = (ow * sh).abs_diff(oh * sw) * 1000 <= 15 * oh * sw;
    let size_ok = ow * 4 >= sw && oh * 4 >= sh && ow <= sw * 2 && oh <= sh * 2;
    aspect_ok && size_ok
}

/// A skipped upscaler call is logged whenever its sizes change (at most 20 times), so a view
/// filter that drops the main view shows up in the log instead of failing silently.
fn note_view_skip(ow: u32, oh: u32, sw: u32, sh: u32) {
    static LAST: AtomicUsize = AtomicUsize::new(0);
    static N: AtomicU32 = AtomicU32::new(0);
    let key = ((ow as usize) << 48) ^ ((oh as usize) << 32) ^ ((sw as usize) << 16) ^ sh as usize;
    if LAST.swap(key, Relaxed) != key && N.fetch_add(1, Relaxed) < 20 {
        log(&format!("INPUTS: upscaler output {ow}x{oh} is not the main view (swap-chain {sw}x{sh}) -> ignored"));
    }
}

/// Logs when the main view's output size changes relative to the swap-chain (Render Scale).
fn note_render_scale(ow: u32, oh: u32, sw: u32, sh: u32) {
    static LAST: AtomicUsize = AtomicUsize::new(0);
    let key = ((ow as usize) << 48) ^ ((oh as usize) << 32) ^ ((sw as usize) << 16) ^ sh as usize;
    if LAST.swap(key, Relaxed) != key {
        log(&format!("INPUTS: main view output {ow}x{oh}, swap-chain {sw}x{sh} (render scale {:.0} %)", ow as f64 * 100.0 / sw as f64));
    }
}

unsafe extern "system" fn h_upscale(fb: usize, u: usize, params: usize, r9: usize) -> usize {
    let (f, outer) = PF_UPS.enter(&O_UPS, &IN_UPS);
    if outer && fg::wants_inputs() && catch_unwind(|| capture(u, params)).is_err() {
        fg::note_input_problem("panic while reading upscaler inputs (caught)");
    }
    type F = unsafe extern "system" fn(usize, usize, usize, usize) -> usize;
    // SAFETY: the function the site called before us (or, re-entered through another mod's
    // hook, the game's own function), original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(f)(fb, u, params, r9) };
    if outer {
        patch::PerFrame::leave(&IN_UPS);
    }
    r
}

// ------------------------------------------------------------------ settings menu
#[repr(C)]
#[derive(Clone, Copy)]
struct UiStr {
    ptr: usize,
    len: u64,
    hash: u64,
}
fn ui_str(s: &'static [u8]) -> UiStr {
    // FNV-1a 64 over sign-extended bytes (verified at 0x140aef808); ASCII = plain FNV-1a
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &c in s {
        h ^= c as i8 as i64 as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    UiStr { ptr: s.as_ptr() as usize, len: s.len() as u64, hash: h }
}
static OWN_EMPTY: [u8; 1] = [0];
fn empty_str() -> UiStr {
    let p = EMPTY_STR.load(Relaxed);
    UiStr { ptr: if p != 0 { p } else { OWN_EMPTY.as_ptr() as usize }, len: 0, hash: 0xcbf2_9ce4_8422_2325 }
}
const LIST_SIZE: usize = 0x1000; // game struct is 0xc48 bytes; extra room is harmless
static FG_LIST: OnceLock<usize> = OnceLock::new();
static MODE_LIST: OnceLock<usize> = OnceLock::new();
static UNLOCK_LIST: OnceLock<usize> = OnceLock::new();
static XESS_UNLOCK_LIST: OnceLock<usize> = OnceLock::new();
static LIMIT_LIST: OnceLock<usize> = OnceLock::new();
static NR_LISTS: [OnceLock<usize>; 7] = [const { OnceLock::new() }; 7];
static MENU_LOGGED: AtomicU32 = AtomicU32::new(0);

pub(crate) fn leaked_list(cell: &OnceLock<usize>) -> usize {
    *cell.get_or_init(|| Box::leak(vec![0u8; LIST_SIZE].into_boxed_slice()).as_mut_ptr() as usize)
}

/// Description of the "Frame Generation" row: a line for each one offered. Each text is made once
/// and kept (the game reads it after the call).
fn fg_desc(dlss: bool, fsr: bool, xess: bool, unlocker: bool) -> &'static [u8] {
    static MADE: Mutex<Vec<(u32, &'static [u8])>> = Mutex::new(Vec::new());
    let (dlss_max, xess_max) = (if fg::max_mult() <= 2 { 2 } else { 6 }, fg::xess_max_mult());
    let off = fg::dlss_switched_off();
    let key = dlss as u32 | (fsr as u32) << 1 | (xess as u32) << 2 | (unlocker as u32) << 3 | dlss_max << 4 | xess_max << 8 | (off as u32) << 12;
    let Ok(mut made) = MADE.lock() else { return b"" };
    if let Some((_, t)) = made.iter().find(|(k, _)| *k == key) {
        return t;
    }
    let up_to = |max: u32| if max > 2 { format!("2x to {max}x") } else { "2x".into() };
    let mut t = String::from("Generates extra frames between rendered ones for smoother motion.");
    if dlss {
        t += &format!("\nDLSS FG: NVIDIA DLSS Frame Generation, {}.{}", up_to(dlss_max), if fsr || xess { " Best quality." } else { "" });
    }
    if fsr {
        t += "\nFSR FG: AMD FidelityFX Frame Generation, 2x.";
    }
    if xess {
        t += &format!("\nXeSS FG: Intel XeSS Frame Generation, {}.", up_to(xess_max));
    }
    if !dlss && !fsr && !xess {
        t = "Frame generation is not available on this graphics card / driver.".into();
    } else if !dlss && !off {
        t += if unlocker { "\nDLSS FG on this card needs the DLSS FG Unlocker below." } else { "\nDLSS FG needs a GeForce RTX 40 or newer." };
    }
    let t: &'static [u8] = Box::leak(t.into_bytes().into_boxed_slice());
    made.push((key, t));
    t
}
const MODE_DESC: &[u8] = b"Frames shown per rendered frame. Higher is smoother but adds a little latency and needs a high refresh rate display.";

const LIMIT_DESC: &[u8] = b"Most frames shown per second, generated ones included (Intel XeLL). The rate reached can be somewhat lower. Low limits add input delay.";

/// Draws one list row with the game's own widget: `entries` (value, name) into the leaked list
/// buffer `l`, styled like the row above it (`above`, one of the game's). Returns the value after the user's input.
pub(crate) fn draw_list(l: usize, above: usize, entries: &[(u32, &'static [u8])], label: &'static [u8], desc: &'static [u8], active: bool, cur: u32) -> Option<u32> {
    let w = LIST_WIDGET.load(Relaxed);
    let mut tail = [0u8; 0x10];
    if w == 0 || entries.is_empty() || entries.len() > 64 || !safe_read(above + 0xc38, &mut tail) {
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
        std::ptr::copy_nonoverlapping(tail.as_ptr(), p.add(0xc38), 0x10);
        *p.add(0xc3c) = (tail[4] != 0 && active) as u8;
    }
    let mut v = cur;
    type W = unsafe extern "system" fn(usize, *mut u32) -> usize;
    // SAFETY: the game's own generic list widget with a correctly shaped list (above) and a
    // pointer to our local value.
    let _ = unsafe { std::mem::transmute::<usize, W>(w)(l, &mut v) };
    entries.iter().any(|(e, _)| *e == v).then_some(v)
}

/// "Frame Generation" (Off / DLSS FG / FSR FG / XeSS FG, only what this GPU can do) and, for DLSS FG and XeSS FG,
/// "Frame Generation Mode" (2x .. the GPU's maximum) right below it. On RTX 20 / 30 / 40 also the
/// "DLSS FG Unlocker (Experimental)" switch.
fn draw_fg_rows(aa: usize) {
    let (dlss, fsr) = (fg::dlss_available(), fg::fsr_available());
    let mut entries: Vec<(u32, &'static [u8])> = vec![(Backend::Off as u32, b"Off")];
    if dlss {
        entries.push((Backend::Dlss as u32, b"DLSS FG"));
    }
    if fsr {
        entries.push((Backend::Fsr as u32, b"FSR FG"));
    }
    fg::xefg::want_probe();
    let xess = fg::xess_available();
    if xess {
        entries.push((Backend::Xess as u32, b"XeSS FG"));
    }
    let unlocker = crate::mfg::toggle();
    let desc = fg_desc(dlss, fsr, xess, unlocker.is_some());
    let cur = fg::effective_backend();
    if let Some(v) = draw_list(leaked_list(&FG_LIST), aa, &entries, b"Frame Generation", desc, dlss || fsr || xess, cur as u32) {
        if let Some(v) = Backend::from_number(v).filter(|v| *v != cur) {
            log(&format!("MENU: Frame Generation -> {}", v.name()));
            fg::request_backend(v);
        }
    }
    if MENU_LOGGED.fetch_add(1, Relaxed) == 0 {
        log(&format!("MENU: Frame Generation row drawn (DLSS FG={dlss} up to {}x, FSR FG={fsr}, XeSS FG={xess}, current {})", fg::max_mult(), cur as u32));
    }
    let max = match fg::effective_backend() {
        Backend::Dlss => fg::max_mult(),
        Backend::Xess => fg::xess_max_mult(),
        _ => 0,
    };
    if max > 0 {
        const NAMES: [&[u8]; 5] = [b"2x", b"3x", b"4x", b"5x", b"6x"];
        let modes: Vec<(u32, &'static [u8])> = (2..=max.clamp(2, 6)).map(|m| (m, NAMES[m as usize - 2])).collect();
        let cur = fg::dlss_mult().min(max).max(2);
        if let Some(v) = draw_list(leaked_list(&MODE_LIST), aa, &modes, b"Frame Generation Mode", MODE_DESC, true, cur) {
            if v != cur {
                log(&format!("MENU: Frame Generation Mode -> {v}x"));
                fg::request_mult(v);
            }
        }
    }
    if fg::effective_backend() == Backend::Xess {
        let mut limits: Vec<(u32, &'static [u8])> = vec![(0, b"Off"), (40, b"40 FPS"), (48, b"48 FPS"), (60, b"60 FPS"), (72, b"72 FPS"), (90, b"90 FPS"), (110, b"110 FPS"), (120, b"120 FPS"), (144, b"144 FPS"), (165, b"165 FPS"), (180, b"180 FPS"), (240, b"240 FPS"), (360, b"360 FPS")];
        let cur = fg::xess_limit();
        if !limits.iter().any(|(v, _)| *v == cur) {
            limits.push((cur, b"Custom (ini)"));
        }
        if let Some(v) = draw_list(leaked_list(&LIMIT_LIST), aa, &limits, b"XeLL Frame Limit", LIMIT_DESC, true, cur) {
            if v != cur {
                log(&format!("MENU: XeLL Frame Limit -> {v}"));
                fg::request_limit(v);
            }
        }
    }
    // what MFG-Unlocker makes possible: 3x - 6x XeSS FG, DLSS FG on RTX 20 / 30 / 40
    draw_switch(&XESS_UNLOCK_LIST, aa, b"XeSS FG Unlocker (Experimental)", crate::xess_unlock::toggle(), crate::xess_unlock::set_toggle);
    draw_switch(&UNLOCK_LIST, aa, b"DLSS FG Unlocker (Experimental)", unlocker, crate::mfg::set_toggle);
}

const NR_DESC: &[u8] = b"DLSS 5 Neural Rendering: an NVIDIA AI model reworks light, shading and surfaces of the finished picture. Works with every Anti-Aliasing setting and with or without frame generation. Needs a lot of GPU time, so the frame rate drops.";
const NR_MISSING: &[u8] = b"Not available: nvngx_dlssnr.dll is missing in the folder of this mod (Mods\\EnshroudedFrameGen). Install the complete mod and restart the game.";
const NR_UNSUPPORTED: &[u8] = b"Not available: DLSS 5 does not work with this graphics driver. Install the newest NVIDIA driver and restart the game.";
const NR_FAILED: &[u8] = b"DLSS 5 Neural Rendering failed and is off until the game is restarted. ens-fg.log in the folder of this mod says why.";

/// DLSS 5 Neural Rendering: the switch, and its settings while it is on.
fn draw_nr_rows(aa: usize) {
    use fg::nr::{self, Row};
    let row = nr::row();
    let desc = match row {
        Row::None => return,
        Row::Ready => NR_DESC,
        Row::FileMissing => NR_MISSING,
        Row::Unsupported => NR_UNSUPPORTED,
        Row::Failed => NR_FAILED,
    };
    const OFF_ON: [(u32, &[u8]); 2] = [(0, b"Off"), (1, b"On")];
    const PERCENT: [(u32, &[u8]); 11] = [(0, b"0 %"), (10, b"10 %"), (20, b"20 %"), (30, b"30 %"), (40, b"40 %"), (50, b"50 %"), (60, b"60 %"), (70, b"70 %"), (80, b"80 %"), (90, b"90 %"), (100, b"100 %")];
    const MODELS: [(u32, &[u8]); 3] = [(0, b"Model A"), (1, b"Model B"), (2, b"Model C")];
    let draw = |i: usize, entries: &[(u32, &'static [u8])], label: &'static [u8], desc: &'static [u8], usable: bool, s: &nr::Setting| {
        let cur = s.get();
        let mut entries = entries.to_vec();
        if !entries.iter().any(|(v, _)| *v == cur) {
            entries.push((cur, b"Custom (ini)"));
        }
        if let Some(v) = draw_list(leaked_list(&NR_LISTS[i]), aa, &entries, label, desc, usable, cur) {
            if usable && v != cur {
                s.set(v);
            }
        }
    };
    draw(0, &OFF_ON, b"Neural Rendering (DLSS 5)", desc, row == Row::Ready, &nr::SWITCH);
    if row != Row::Ready || nr::SWITCH.get() == 0 {
        return;
    }
    draw(1, &PERCENT, b"NR Intensity", b"How much of the reworked picture is shown. 0 % is the game's own picture. Default: 100 %.", true, &nr::INTENSITY);
    draw(2, &PERCENT, b"NR Structure", b"How strongly shapes and surface detail are reworked. Default: 70 %.", true, &nr::STRUCTURE);
    draw(3, &PERCENT, b"NR Tone", b"How strongly light and contrast are reworked. Default: 30 %.", true, &nr::TONE);
    draw(4, &OFF_ON, b"NR Auto Mask", b"DLSS 5 recognises characters by itself and treats them with their own strength (NR Character). Default: On.", true, &nr::AUTO_MASK);
    if nr::AUTO_MASK.get() == 1 {
        draw(5, &PERCENT, b"NR Character", b"How strongly characters are reworked. Default: 50 %.", true, &nr::CHARACTER);
    }
    draw(6, &MODELS, b"NR Model", b"Three looks made by NVIDIA. Default: Model A.", true, &nr::MODEL);
}

/// An Off / On row (None: no row).
fn draw_switch(list: &OnceLock<usize>, aa: usize, label: &'static [u8], row: Option<crate::mfg::Toggle>, set: fn(bool)) {
    let Some(t) = row else { return };
    let cur = t.on as u32;
    if let Some(v) = draw_list(leaked_list(list), aa, &[(0, b"Off"), (1, b"On")], label, t.desc, t.usable, cur) {
        if v != cur && t.usable {
            set(v == 1);
        }
    }
}

unsafe extern "system" fn h_aa(aa: usize, value: usize) -> usize {
    let _ = catch_unwind(|| {
        if fg::enabled() {
            draw_fg_rows(aa);
            draw_nr_rows(aa);
        }
    });
    type F = unsafe extern "system" fn(usize, usize) -> usize;
    // SAFETY: original Anti-Aliasing widget, original arguments; its result is returned as is.
    let r = unsafe { std::mem::transmute::<usize, F>(O_AA.load(Acquire))(aa, value) };
    // DLAA has no sub-row of its own: the DLSS Preset row goes right below Anti-Aliasing then
    let _ = catch_unwind(|| crate::dlss::after_aa_row(aa, read_u32(value)));
    r
}

unsafe extern "system" fn h_vsync(list: usize, value: *mut u32) -> usize {
    type F = unsafe extern "system" fn(usize, *mut u32) -> usize;
    let orig = O_VSYNC.load(Acquire);
    // another menu mod may call this widget with its own list: only the game's shape is changed
    let shaped = writable(value as usize, 4) && writable(list + 0xc3c, 1);
    let action = if shaped { catch_unwind(|| fg::vsync_action(read_u32(value as usize))).unwrap_or(fg::VsyncAction::PassThrough) } else { fg::VsyncAction::PassThrough };
    match action {
        fg::VsyncAction::PassThrough => {}
        fg::VsyncAction::Restore(before) => {
            // frame generation went back to Off: give the user their VSync setting back once
            // SAFETY: value points at the caller's local u32.
            unsafe { value.write(before) };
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

/// The NVIDIA Reflex row; `value` points into the game's settings. While frame generation is on
/// the mod runs Reflex whatever the setting says, so only On and On + Boost are offered.
unsafe extern "system" fn h_reflex(list: usize, value: *mut u32) -> usize {
    type F = unsafe extern "system" fn(usize, *mut u32) -> usize;
    let cur = read_u32(value as usize);
    let row = catch_unwind(|| fg::reflex_row(cur)).unwrap_or(fg::ReflexRow::PassThrough);
    // a value we change must be reported, so the game applies it
    let changed = match row {
        fg::ReflexRow::PassThrough => false,
        fg::ReflexRow::RestoreOff => {
            // SAFETY: value points at the game's u32 Reflex setting.
            unsafe { value.write(0) };
            true
        }
        fg::ReflexRow::NoOff => {
            let _ = catch_unwind(|| drop_off_entry(list));
            if cur == 0 {
                // SAFETY: as above.
                unsafe { value.write(1) };
            }
            cur == 0
        }
    };
    // SAFETY: original widget, original arguments.
    let r = unsafe { std::mem::transmute::<usize, F>(O_REFLEX.load(Acquire))(list, value) };
    if changed { 1 } else { r }
}

/// Removes a list's first entry if it is value 0 ("Off"). Entries are 0x30 bytes from offset 0,
/// their count is the byte at +0xc00.
fn drop_off_entry(list: usize) {
    let mut count = [0u8; 1];
    if !safe_read(list + 0xc00, &mut count) || !(2..=64).contains(&count[0]) || read_u32(list) != 0 {
        return;
    }
    let n = count[0] as usize;
    // SAFETY: the caller's UiList (rebuilt every UI frame, readable as checked above); n <= 64
    // keeps the moved entries inside its first 0xc00 bytes.
    unsafe {
        std::ptr::copy((list + 0x30) as *const u8, list as *mut u8, (n - 1) * 0x30);
        *((list + 0xc00) as *mut u8) = (n - 1) as u8;
    }
}

fn read_u32(a: usize) -> u32 {
    let mut b = [0u8; 4];
    if safe_read(a, &mut b) { u32::from_le_bytes(b) } else { 0 }
}

/// The game's live VSync setting (options manager + layout offset), None if unreadable.
pub fn game_vsync() -> Option<bool> {
    let l = LAYOUT.get()?;
    let root = SETTINGS_ROOT.load(Relaxed);
    if root == 0 {
        return None;
    }
    let root = safe_read_u64(root)? as usize;
    let opt = safe_read_u64(root.checked_add(0xd0)?)? as usize;
    let mut b = [0u8; 1];
    (opt != 0 && safe_read(opt + l.vsync_off, &mut b)).then(|| b[0] != 0)
}

#[cfg(test)]
mod tests {
    use super::is_main_view_output as main;

    #[test]
    fn main_view_filter() {
        // native and Render Scale below / above 100 % on 16:9 and 16:10
        assert!(main(2560, 1440, 2560, 1440));
        assert!(main(1715, 965, 2560, 1440)); // 67 %
        assert!(main(1280, 720, 2560, 1440)); // 50 %
        assert!(main(1344, 840, 1920, 1200)); // 70 % on 16:10
        assert!(main(683, 384, 1366, 768)); // rounding
        assert!(main(3840, 2160, 2560, 1440)); // 150 %
        // secondary views: other aspect, tiny, or far larger
        assert!(!main(512, 512, 2560, 1440));
        assert!(!main(2560, 1600, 2560, 1440));
        assert!(!main(320, 180, 2560, 1440));
        assert!(!main(7680, 4320, 2560, 1440));
        assert!(!main(0, 0, 2560, 1440));
    }
}
