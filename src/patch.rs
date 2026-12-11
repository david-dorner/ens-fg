//! Call-site redirection inside enshrouded.exe.
//!
//! Only the rel32 of an existing `E8 rel32` CALL is replaced, with one LOCK'ed XCHG, and only
//! when the 4 bytes lie inside one cache line, so every thread sees either the complete old or
//! the complete new target. Function prologues are never touched. On a build the mod was
//! researched on (TimeDateStamp + SizeOfImage, see layout.rs) the known addresses are used; on
//! any other build every site is found by a byte signature that must match exactly once in
//! .text, and must still be an E8 call, otherwise that one feature stays off.
//!
//! If the call already points outside the exe (another mod hooked it first), we chain: our hook
//! calls whatever the site called before us.
use super::*;
use crate::layout::{Layout, Site, LAYOUTS};
use std::sync::atomic::{AtomicUsize, Ordering::*};

#[link(name = "kernel32")]
extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, prot: u32) -> *mut c_void;
    fn FlushInstructionCache(p: *mut c_void, base: *const c_void, size: usize) -> i32;
    fn GetModuleHandleW(name: *const u16) -> HMODULE;
}
const MEM_COMMIT_RESERVE: u32 = 0x3000;
const PAGE_EXECUTE_READ: u32 = 0x20;

pub fn image() -> Option<(usize, usize)> {
    // SAFETY: null => handle of the process executable.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let rd = |a: usize| {
        let mut b = [0u8; 4];
        safe_read(a, &mut b).then(|| u32::from_le_bytes(b))
    };
    let lfanew = rd(base + 0x3c)? as usize;
    if rd(base + lfanew)? != 0x4550 {
        return None;
    }
    Some((base, rd(base + lfanew + 0x50)? as usize))
}

/// The running game: which layout applies, and whether it is exactly that build.
#[derive(Clone, Copy)]
pub struct Build {
    pub base: usize,
    pub size: usize,
    pub layout: &'static Layout,
    pub exact: bool,
}

/// Exact build by PE header; otherwise the layout whose camera + upscaler-input signatures are
/// found (newest first), and the newest one if neither matches (then those features stay off).
pub fn detect(base: usize, size: usize) -> Build {
    let ts = safe_read_u64(base + 0x3c)
        .map(|v| v as u32 as usize)
        .and_then(|lfanew| safe_read_u64(base + lfanew + 8))
        .map(|v| v as u32)
        .unwrap_or(0);
    if let Some(layout) = LAYOUTS.iter().find(|l| l.timestamp == ts && l.size_of_image == size as u32) {
        return Build { base, size, layout, exact: true };
    }
    let found = |s: &Site| find_unique(base, &sig(s.sig)).is_some();
    let layout = LAYOUTS.iter().find(|l| found(&l.cam) && found(&l.ups)).unwrap_or(&LAYOUTS[0]);
    Build { base, size, layout, exact: false }
}

impl Build {
    /// Address of a site: the known RVA on the exact build, otherwise by signature.
    pub fn locate(&self, s: &Site) -> Option<usize> {
        if self.exact {
            return Some(self.base + s.rva);
        }
        find_unique(self.base, &sig(s.sig)).map(|a| a + s.at)
    }
    /// Expected callee of a call site (0 = accept any, on other builds).
    pub fn callee(&self, s: &Site) -> usize {
        if self.exact && s.callee != 0 { self.base + s.callee } else { 0 }
    }
}

/// The exe's .text section as (start address, length), read from the mapped PE headers.
fn text_section(base: usize) -> Option<(usize, usize)> {
    let mut h = [0u8; 0x400];
    if !safe_read(base, &mut h) {
        return None;
    }
    let lfanew = u32::from_le_bytes(h[0x3c..0x40].try_into().ok()?) as usize;
    if lfanew + 0x18 > h.len() {
        return None;
    }
    let nsec = u16::from_le_bytes(h[lfanew + 6..lfanew + 8].try_into().ok()?) as usize;
    let optsz = u16::from_le_bytes(h[lfanew + 20..lfanew + 22].try_into().ok()?) as usize;
    for i in 0..nsec.min(32) {
        let o = lfanew + 24 + optsz + i * 40;
        let mut sec = [0u8; 40];
        if !safe_read(base + o, &mut sec) {
            return None;
        }
        if &sec[..6] == b".text\0" {
            let vs = u32::from_le_bytes(sec[8..12].try_into().ok()?) as usize;
            let va = u32::from_le_bytes(sec[12..16].try_into().ok()?) as usize;
            return Some((base + va, vs));
        }
    }
    None
}

/// A byte signature: "48 8B 05 ?? ?? ?? ??" (?? = any byte).
pub struct Sig {
    pub bytes: Vec<u8>,
    pub mask: Vec<bool>,
}
pub fn sig(s: &str) -> Sig {
    let mut bytes = Vec::new();
    let mut mask = Vec::new();
    for t in s.split_whitespace() {
        match u8::from_str_radix(t, 16) {
            Ok(b) => {
                bytes.push(b);
                mask.push(true);
            }
            Err(_) => {
                bytes.push(0);
                mask.push(false);
            }
        }
    }
    Sig { bytes, mask }
}

/// Copy of the .text section (scanned once, only on builds we do not know).
static TEXT: OnceLock<Option<(usize, Vec<u8>)>> = OnceLock::new();
fn text_copy(base: usize) -> Option<&'static (usize, Vec<u8>)> {
    TEXT.get_or_init(|| {
        let (start, len) = text_section(base)?;
        if len == 0 || len > 0x1000_0000 {
            return None;
        }
        let mut v = vec![0u8; len];
        // read page by page so one unreadable page does not fail everything
        for off in (0..len).step_by(0x1000) {
            let n = (len - off).min(0x1000);
            if !safe_read(start + off, &mut v[off..off + n]) {
                v[off..off + n].fill(0xCC);
            }
        }
        Some((start, v))
    })
    .as_ref()
}

/// Address of the single match of `s` in .text (None if absent or ambiguous).
pub fn find_unique(base: usize, s: &Sig) -> Option<usize> {
    let (start, t) = text_copy(base)?;
    find_in(t, s).map(|o| start + o)
}

/// Offset of the single match of `s` in `t` (None if absent or ambiguous).
fn find_in(t: &[u8], s: &Sig) -> Option<usize> {
    let n = s.bytes.len();
    if n == 0 || t.len() < n || s.mask.len() != n {
        return None;
    }
    // anchor: longest run of fixed bytes
    let (mut best_len, mut best_at, mut k) = (0usize, 0usize, 0usize);
    while k < n {
        if s.mask[k] {
            let j = (k..n).find(|&j| !s.mask[j]).unwrap_or(n);
            if j - k > best_len {
                best_len = j - k;
                best_at = k;
            }
            k = j;
        } else {
            k += 1;
        }
    }
    if best_len < 4 {
        return None;
    }
    let anchor = &s.bytes[best_at..best_at + best_len];
    let mut found = None;
    for (i, w) in t.windows(best_len).enumerate() {
        if w != anchor || i < best_at || i - best_at + n > t.len() {
            continue;
        }
        let st = i - best_at;
        if (0..n).all(|q| !s.mask[q] || t[st + q] == s.bytes[q]) {
            if found.is_some() {
                return None; // ambiguous
            }
            found = Some(st);
        }
    }
    found
}

pub fn selftest() -> bool {
    let s = sig("48 8B 05 ?? ?? ?? ?? 45 33 FF 4C");
    let mut t = vec![0x90u8; 64];
    t[10..21].copy_from_slice(&[0x48, 0x8B, 0x05, 1, 2, 3, 4, 0x45, 0x33, 0xFF, 0x4C]);
    let one = find_in(&t, &s) == Some(10);
    t[40..51].copy_from_slice(&[0x48, 0x8B, 0x05, 9, 9, 9, 9, 0x45, 0x33, 0xFF, 0x4C]);
    let ambiguous = find_in(&t, &s).is_none();
    let none = find_in(&[0u8; 64], &s).is_none();
    let parsed = s.bytes.len() == 11 && s.mask.iter().filter(|m| !**m).count() == 4;
    let tables = LAYOUTS.iter().all(|l| {
        [&l.cam, &l.ups, &l.aa, &l.vsync, &l.root, &l.ngx_init, &l.set_ui, &l.create, &l.frame, &l.menu, &l.release, &l.eval]
            .into_iter()
            .chain(l.reflex.as_ref())
            .all(|s| {
                let p = sig(s.sig);
                // where the signature covers its instruction, that is a fixed byte (E8 for a call);
                // `at` may also point past the signature
                p.bytes.len() >= 16 && (s.at >= p.bytes.len() || (p.mask[s.at] && (s.callee == 0 || p.bytes[s.at] == 0xE8)))
            })
    }) && LAYOUTS[0].timestamp != LAYOUTS[1].timestamp;
    log(&format!("SELFTEST signatures: unique={one} ambiguous-rejected={ambiguous} absent={none} parse={parsed} layouts={tables}"));
    one && ambiguous && none && parsed && tables
}

/// Target of the RIP-relative operand of the instruction at `insn` (disp32 at insn+disp_off,
/// instruction length `len`).
pub fn rip_target(insn: usize, disp_off: usize, len: usize) -> Option<usize> {
    let mut b = [0u8; 4];
    safe_read(insn + disp_off, &mut b).then(|| (insn as i64 + len as i64 + i32::from_le_bytes(b) as i64) as usize)
}

/// Target of the E8 call at `site`.
pub fn call_target(site: usize) -> Option<usize> {
    read_call(site).map(|r| target_of(site, r))
}

fn read_call(site: usize) -> Option<i32> {
    let mut b = [0u8; 5];
    (safe_read(site, &mut b) && b[0] == 0xE8).then(|| i32::from_le_bytes([b[1], b[2], b[3], b[4]]))
}
fn target_of(site: usize, rel: i32) -> usize {
    (site as i64 + 5 + rel as i64) as usize
}
fn rel_to(site: usize, target: usize) -> Option<i32> {
    let d = target as i64 - (site as i64 + 5);
    (i32::MIN as i64..=i32::MAX as i64).contains(&d).then_some(d as i32)
}

/// Replace the rel32 at site+1 only if it still holds `expect` (lock cmpxchg).
fn cas_rel32(site: usize, expect: i32, new: i32) -> Result<(), String> {
    let p = site + 1;
    if (p & 63) + 4 > 64 {
        return Err(format!("rel32 at {p:#x} crosses a cache line; refusing"));
    }
    let mut old_prot = 0u32;
    // SAFETY: p is inside the exe's mapped .text (verified readable, E8 checked). Only that
    // range's protection is changed, the 4 bytes are swapped with lock cmpxchg, protection
    // is restored.
    unsafe {
        if VirtualProtect(p as *mut c_void, 4, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            return Err(format!("VirtualProtect failed at {p:#x}"));
        }
        let cell = std::sync::atomic::AtomicU32::from_ptr(p as *mut u32);
        let r = cell.compare_exchange(expect as u32, new as u32, SeqCst, SeqCst);
        let mut tmp = 0u32;
        VirtualProtect(p as *mut c_void, 4, old_prot, &mut tmp);
        FlushInstructionCache(GetCurrentProcess(), p as *const c_void, 4);
        r.map(|_| ()).map_err(|cur| format!("rel32 at {p:#x} changed concurrently ({cur:#x})"))
    }
}

/// One redirected call site. `orig` receives the function the site called before us (the
/// game function, or another mod's hook in front of it); hooks must always call it.
pub struct Hook {
    pub name: &'static str,
    /// absolute address of the E8 call (from `locate`)
    pub site: usize,
    /// expected callee (absolute) on the known build; 0 = accept any callee inside the exe
    pub expect: usize,
    pub hook: usize,
    pub orig: &'static AtomicUsize,
}

static STUBS: Mutex<Option<(usize, usize)>> = Mutex::new(None); // (page, used)

fn stub_for(base: usize, size: usize, target: usize) -> Option<usize> {
    let mut g = STUBS.lock().ok()?;
    if g.is_none() {
        *g = Some((alloc_near(base, size)?, 0));
    }
    let (page, used) = g.as_mut()?;
    let start = (*used + 15) & !15;
    if start + 14 > 0x1000 {
        return None;
    }
    let at = *page + start;
    let mut code = [0u8; 14];
    code[..6].copy_from_slice(&[0xFF, 0x25, 0, 0, 0, 0]); // jmp [rip+0]
    code[6..].copy_from_slice(&(target as u64).to_le_bytes());
    let mut old = 0u32;
    // SAFETY: our own page; made writable, 14 bytes written, made RX again.
    unsafe {
        VirtualProtect(*page as *mut c_void, 0x1000, PAGE_READWRITE, &mut old);
        std::ptr::copy_nonoverlapping(code.as_ptr(), at as *mut u8, 14);
        VirtualProtect(*page as *mut c_void, 0x1000, PAGE_EXECUTE_READ, &mut old);
        FlushInstructionCache(GetCurrentProcess(), at as *const c_void, 14);
    }
    *used = start + 14;
    Some(at)
}

fn alloc_near(near: usize, image_size: usize) -> Option<usize> {
    const GRAN: usize = 0x10000;
    let lo = near.saturating_sub(0x7000_0000);
    let hi = near + 0x7000_0000;
    let mut a = (near & !(GRAN - 1)).saturating_sub(GRAN);
    while a > lo && a > 0x10000 {
        // SAFETY: hinted VirtualAlloc either reserves exactly there or fails.
        let p = unsafe { VirtualAlloc(a as *mut c_void, 0x1000, MEM_COMMIT_RESERVE, PAGE_READWRITE) };
        if !p.is_null() {
            return Some(p as usize);
        }
        a -= GRAN;
    }
    let mut a = (near + image_size + GRAN) & !(GRAN - 1);
    while a < hi {
        let p = unsafe { VirtualAlloc(a as *mut c_void, 0x1000, MEM_COMMIT_RESERVE, PAGE_READWRITE) };
        if !p.is_null() {
            return Some(p as usize);
        }
        a += GRAN;
    }
    None
}

/// Installs one hook; Err = nothing changed at that site.
pub fn install(base: usize, size: usize, h: &Hook) -> Result<(), String> {
    let site = h.site;
    let expect = h.expect;
    let rel = read_call(site).ok_or_else(|| format!("{}: site {site:#x} is not a CALL", h.name))?;
    let cur = target_of(site, rel);
    let in_exe = (base..base + size).contains(&cur);
    if in_exe && expect != 0 && cur != expect {
        return Err(format!("{}: site calls {cur:#x}, expected {expect:#x}", h.name));
    }
    if !in_exe && module_of(cur).is_none() {
        return Err(format!("{}: site already redirected to unknown memory {cur:#x}", h.name));
    }
    let stub = stub_for(base, size, h.hook).ok_or_else(|| format!("{}: no stub space near the exe", h.name))?;
    let new_rel = rel_to(site, stub).ok_or_else(|| format!("{}: stub out of range", h.name))?;
    h.orig.store(cur, SeqCst); // before the site can reach our hook
    cas_rel32(site, rel, new_rel)?;
    log(&format!("hook {} at {site:#x}: {} -> ens-fg", h.name, if in_exe { "game".to_string() } else { format!("chained after {cur:#x}") }));
    Ok(())
}
