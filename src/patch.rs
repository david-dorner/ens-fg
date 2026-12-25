//! Call-site redirection inside enshrouded.exe.
//!
//! Only the rel32 of an existing `E8 rel32` CALL is replaced, with one LOCK'ed CMPXCHG, and only
//! when the 4 bytes lie inside one cache line, so every thread sees either the complete old or
//! the complete new target (one exception, see below). Function prologues are never touched. On a build the mod was
//! researched on (TimeDateStamp + SizeOfImage, see layout.rs) the known addresses are used; on
//! any other build every site is found by a byte signature that must match exactly once in
//! .text, and must still be an E8 call, otherwise that one feature stays off.
//!
//! If the call already points outside the exe (another mod hooked the same call first, e.g. The
//! Worst Map Mod at the upscaler call), we chain: our hook calls whatever the site called before
//! us, so both mods keep working. Before that, the other mod's jump stubs are followed (only
//! committed executable memory, common x64 jump forms) to the code they lead to, which must be
//! the exe or a loaded DLL other than ours; that DLL is then pinned (never unloaded), so the code
//! we call cannot disappear under us. Anything we cannot follow is left alone (feature off).
//!
//! A rel32 that crosses a cache line cannot be swapped atomically for a running thread. Such a
//! site is patched only when the hook says its code cannot run before the game has a Vulkan
//! device, and the game has not started creating one yet (we install from the first call into
//! our vulkan-1.dll, before the game can create its instance or device).
use super::*;
use crate::layout::{Layout, Site, LAYOUTS};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};

#[link(name = "kernel32")]
extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn VirtualAlloc(addr: *mut c_void, size: usize, ty: u32, prot: u32) -> *mut c_void;
    fn FlushInstructionCache(p: *mut c_void, base: *const c_void, size: usize) -> i32;
    fn GetModuleHandleW(name: *const u16) -> HMODULE;
}
const MEM_COMMIT_RESERVE: u32 = 0x3000;
const PAGE_EXECUTE_READ: u32 = 0x20;
const GET_MODULE_HANDLE_EX_FLAG_PIN: u32 = 0x1;

/// Set when the game starts creating its Vulkan device (lib.rs / coexist.rs vkCreateDevice).
pub static DEVICE_STARTED: AtomicBool = AtomicBool::new(false);

/// `a` lies in committed, executable, non-guard memory, with at least `n` such bytes from `a`.
fn executable(a: usize, n: usize) -> bool {
    let mut mi = std::mem::MaybeUninit::<MemInfo>::zeroed();
    // SAFETY: VirtualQuery only reads the address space map; mi is a valid out buffer.
    let r = unsafe { VirtualQuery(a as *const c_void, mi.as_mut_ptr(), std::mem::size_of::<MemInfo>()) };
    // SAFETY: zeroed is a valid MemInfo (plain integers).
    let mi = unsafe { mi.assume_init() };
    r != 0 && mi.state == 0x1000 && mi.protect & 0xF0 != 0 && mi.protect & 0x100 == 0 && a + n <= mi.base + mi.region_size
}

/// One x64 jump at `a`, as hook libraries write them in front of a hook: its destination.
fn decode_jump(b: &[u8; 16], a: usize) -> Option<usize> {
    let rel32 = |o: usize| i32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as i64;
    let imm64 = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8])) as usize;
    match b {
        [0xE9, ..] => Some((a as i64 + 5 + rel32(1)) as usize),
        [0xEB, ..] => Some((a as i64 + 2 + b[1] as i8 as i64) as usize),
        // jmp [rip+disp32]: the destination is the pointer stored there
        [0xFF, 0x25, ..] => {
            let slot = (a as i64 + 6 + rel32(2)) as usize;
            safe_read_u64(slot).map(|v| v as usize)
        }
        // mov rax, imm64; jmp rax  /  mov r11, imm64; jmp r11
        [0x48, 0xB8, _, _, _, _, _, _, _, _, 0xFF, 0xE0, ..] => Some(imm64(2)),
        [0x49, 0xBB, _, _, _, _, _, _, _, _, 0x41, 0xFF, 0xE3, ..] => Some(imm64(2)),
        // push imm32; mov dword [rsp+4], imm32; ret
        [0x68, _, _, _, _, 0xC7, 0x44, 0x24, 0x04, _, _, _, _, 0xC3, ..] => {
            Some(u32::from_le_bytes([b[1], b[2], b[3], b[4]]) as usize | (u32::from_le_bytes([b[9], b[10], b[11], b[12]]) as usize) << 32)
        }
        _ => None,
    }
}

/// Follows jumps from `start` (at most 8 hops; the forms of `decode_jump`) to the first
/// instruction that is not a jump, or to `stop` (the expected game function; 0 = none): returns
/// that address and every address passed, all in committed executable memory (None otherwise,
/// or on a loop). Jumps inside the exe are followed too (another mod's code cave there).
fn follow(start: usize, stop: usize) -> Option<(usize, Vec<usize>)> {
    let mut a = start;
    let mut hops = Vec::new();
    for _ in 0..8 {
        if !executable(a, 1) {
            return None;
        }
        hops.push(a);
        if a == stop {
            return Some((a, hops));
        }
        match jump_at(a) {
            Some(next) if !hops.contains(&next) => a = next,
            Some(_) => return None, // a loop
            None => return Some((a, hops)),
        }
    }
    None
}

/// The destination of a jump at `a`, None if `a` holds no jump (or cannot be read).
fn jump_at(a: usize) -> Option<usize> {
    let mut b = [0u8; 16];
    // the readable part of a stub is all we need; a short read leaves zeros (no jump form)
    if !safe_read(a, &mut b) {
        b = [0u8; 16];
        if !safe_read(a, &mut b[..8]) {
            return None;
        }
    }
    decode_jump(&b, a)
}

pub fn image() -> Option<(usize, usize)> {
    // SAFETY: null => handle of the process executable.
    let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    image_of(base)
}

/// (base, SizeOfImage) of the PE image loaded at `base`.
pub fn image_of(base: usize) -> Option<(usize, usize)> {
    if base == 0 {
        return None;
    }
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

/// PE TimeDateStamp of the image at `base` (0 = unreadable).
pub fn timestamp(base: usize) -> u32 {
    safe_read_u64(base + 0x3c)
        .map(|v| v as u32 as usize)
        .and_then(|lfanew| safe_read_u64(base + lfanew + 8))
        .map(|v| v as u32)
        .unwrap_or(0)
}

/// Exact build by PE header; otherwise the layout whose camera + upscaler-input signatures are
/// found (newest first), and the newest one if neither matches (then those features stay off).
pub fn detect(base: usize, size: usize) -> Build {
    let ts = timestamp(base);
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

/// Address of the single match of `s` in .text (None if absent or ambiguous): in memory first;
/// then in the exe file on disk, for code another mod patched in memory (an inline hook or jump
/// inside a signature). The caller still checks the live instruction at the address.
pub fn find_unique(base: usize, s: &Sig) -> Option<usize> {
    let live = text_copy(base).and_then(|(start, t)| find_in(t, s).map(|o| start + o));
    live.or_else(|| disk_text(base).and_then(|(start, t)| find_in(t, s).map(|o| start + o)))
}

/// .text of the exe FILE (unpatched by anyone), mapped to its address in memory; read once.
static DISK_TEXT: OnceLock<Option<(usize, Vec<u8>)>> = OnceLock::new();
fn disk_text(base: usize) -> Option<&'static (usize, Vec<u8>)> {
    DISK_TEXT
        .get_or_init(|| {
            let mut buf = vec![0u16; 1024];
            // SAFETY: null = the exe; buffer valid for its length.
            let n = unsafe { GetModuleFileNameW(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
            if n == 0 || n >= buf.len() {
                return None;
            }
            let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
            let f = std::fs::read(&path).ok()?;
            let u16_at = |o: usize| f.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
            let u32_at = |o: usize| f.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
            let lfanew = u32_at(0x3c)? as usize;
            if u32_at(lfanew)? != 0x4550 {
                return None;
            }
            let nsec = u16_at(lfanew + 6)? as usize;
            let optsz = u16_at(lfanew + 20)? as usize;
            for i in 0..nsec.min(32) {
                let o = lfanew + 24 + optsz + i * 40;
                if f.get(o..o + 6)? == b".text\0" {
                    let (vs, va, rs, ra) = (u32_at(o + 8)? as usize, u32_at(o + 12)? as usize, u32_at(o + 16)? as usize, u32_at(o + 20)? as usize);
                    let len = vs.min(rs);
                    let data = f.get(ra..ra + len)?.to_vec();
                    log(&format!("GAME HOOKS: searching the exe file too ({} MB of .text)", len >> 20));
                    return Some((base + va, data));
                }
            }
            None
        })
        .as_ref()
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

// ------------------------------------------------------------------ selftest: hooks on a fake exe
static T_ORIG: [AtomicUsize; 6] = [const { AtomicUsize::new(0) }; 6];
static T_PF: PerFrame = PerFrame::new();
static T_PF2: PerFrame = PerFrame::new();
static T_ORIG2: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static T_IN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static T_IN2: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// second per-frame test hook (site G): its calls tell `watch` the "game" renders
unsafe extern "system" fn t_hook_pf2(x: usize) -> usize {
    type F = unsafe extern "system" fn(usize) -> usize;
    let (f, outer) = T_PF2.enter(&T_ORIG2, &T_IN2);
    // SAFETY: as t_hook.
    let r = unsafe { std::mem::transmute::<usize, F>(f)(x) };
    if outer {
        PerFrame::leave(&T_IN2);
    }
    r + 100
}
/// test hook K: the original + 100
unsafe extern "system" fn t_hook<const K: usize>(x: usize) -> usize {
    type F = unsafe extern "system" fn(usize) -> usize;
    // SAFETY: orig of a test site: the fake game function or a stub leading to it.
    unsafe { std::mem::transmute::<usize, F>(T_ORIG[K].load(SeqCst))(x) + 100 }
}
/// per-frame test hook (site A): goes through PerFrame like the camera / upscaler hooks
unsafe extern "system" fn t_hook_pf(x: usize) -> usize {
    type F = unsafe extern "system" fn(usize) -> usize;
    let (f, outer) = T_PF.enter(&T_ORIG[0], &T_IN);
    // SAFETY: as t_hook.
    let r = unsafe { std::mem::transmute::<usize, F>(f)(x) };
    if outer {
        PerFrame::leave(&T_IN);
    }
    r + 100
}

/// Builds a fake exe page (a game function `x + 1`, callers with E8 calls to it, other mods' jump
/// stubs) and runs install / chaining / the cache-line rule / watch on it, executing the code.
fn selftest_hooks() -> bool {
    // SAFETY: our own fresh RWX allocations; code written before it runs; only test sites patched.
    unsafe {
        let x = VirtualAlloc(std::ptr::null_mut(), 0x2000, MEM_COMMIT_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
        let other = VirtualAlloc(std::ptr::null_mut(), 0x1000, MEM_COMMIT_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
        if x == 0 || other == 0 {
            log("SELFTEST hooks: no memory");
            return false;
        }
        let put = |a: usize, b: &[u8]| std::ptr::copy_nonoverlapping(b.as_ptr(), a as *mut u8, b.len());
        let game = x + 0x100;
        put(game, &[0x48, 0x8D, 0x41, 0x01, 0xC3]); // lea rax, [rcx+1]; ret
        // caller at `at`: sub rsp,28h; call game; add rsp,28h; ret  -> site = at + 4
        let caller = |at: usize| {
            put(at, &[0x48, 0x83, 0xEC, 0x28, 0xE8]);
            put(at + 5, &rel_to(at + 4, game).unwrap_or(0).to_le_bytes());
            put(at + 9, &[0x48, 0x83, 0xC4, 0x28, 0xC3]);
            at + 4
        };
        let run = |site: usize, v: usize| std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(site - 4)(v);
        let set_call = |site: usize, to: usize| put(site + 1, &rel_to(site, to).unwrap_or(0).to_le_bytes());
        // other mods' stubs: E9 -> FF25 -> game; FF25 -> kernel32; FF25 -> loose code
        let (s1, s2, s3, s4, loose) = (other, other + 0x40, other + 0x80, other + 0xc0, other + 0x100);
        put(s1, &[0xE9]);
        put(s1 + 1, &((s2 as i64 - (s1 as i64 + 5)) as i32).to_le_bytes());
        let ff25 = |at: usize, to: usize| {
            put(at, &[0xFF, 0x25, 0, 0, 0, 0]);
            put(at + 6, &(to as u64).to_le_bytes());
        };
        ff25(s2, game);
        ff25(s3, GetCurrentProcess as *const () as usize);
        ff25(s4, loose);
        put(loose, &[0x48, 0x8D, 0x41, 0x01, 0xC3]);

        let (a, c, d, e, b1, b2) = (caller(x + 0x200), caller(x + 0x280), caller(x + 0x2c0), caller(x + 0x300), caller(x + 0x33a), caller(x + 0x3fa));
        set_call(c, s1);
        set_call(d, s3);
        set_call(e, s4);
        let hk = |name, site, hook: usize, k: usize, after_device, per_frame| {
            install(x, 0x2000, &Hook { name, site, expect: 0, hook, orig: &T_ORIG[k], after_device, per_frame })
        };
        let plain = hk("test-plain", a, t_hook_pf as *const () as usize, 0, false, Some(&T_PF)).is_ok() && run(a, 5) == 106;
        let via_stubs = hk("test-chain-stubs", c, t_hook::<1> as *const () as usize, 1, false, None).is_ok() && T_ORIG[1].load(SeqCst) == game && run(c, 5) == 106;
        let into_dll = hk("test-chain-dll", d, t_hook::<2> as *const () as usize, 2, false, None).is_ok(); // not run
        let loose_refused = hk("test-loose", e, t_hook::<3> as *const () as usize, 3, false, None).is_err() && run(e, 5) == 6;
        // rel32 across a cache line: only for after-device sites, before the device exists
        let dev = DEVICE_STARTED.swap(false, SeqCst);
        let split_ok = !one_line(b1) && hk("test-split", b1, t_hook::<4> as *const () as usize, 4, true, None).is_ok() && run(b1, 5) == 106;
        let split_refused = !one_line(b2) && hk("test-split-running", b2, t_hook::<5> as *const () as usize, 5, false, None).is_err();
        DEVICE_STARTED.store(dev, SeqCst);
        // a code cave inside the "exe": E9 -> game, followed to the game function
        let cave = x + 0x500;
        put(cave, &[0xE9]);
        put(cave + 1, &((game as i64 - (cave as i64 + 5)) as i32).to_le_bytes());
        let f = caller(x + 0x440);
        set_call(f, cave);
        let cave_ok = install(x, 0x2000, &Hook { name: "test-cave", site: f, expect: game, hook: t_hook::<3> as *const () as usize, orig: &T_ORIG[3], after_device: false, per_frame: None }).is_ok()
            && T_ORIG[3].load(SeqCst) == game
            && run(f, 5) == 106;
        // a second per-frame site that stays ours: its calls mean "the game renders"
        let g = caller(x + 0x480);
        let render_ok = install(x, 0x2000, &Hook { name: "test-render", site: g, expect: 0, hook: t_hook_pf2 as *const () as usize, orig: &T_ORIG2, after_device: false, per_frame: Some(&T_PF2) }).is_ok();
        // another mod unhooks by restoring the game call -> taken back
        set_call(a, game);
        watch_in(x, 0x2000);
        let restored = call_target(a) != Some(game) && run(a, 5) == 106;
        // another mod hooks site A after us and never calls us (here: stubs to the game) ->
        // judged over one interval, and only taken back while the game renders
        set_call(a, s1);
        watch_in(x, 0x2000); // first look
        watch_in(x, 0x2000); // nothing rendered: not judged
        let waited = call_target(a) == Some(s1);
        run(g, 1);
        watch_in(x, 0x2000); // rendered, our hook at A not called: taken back
        let bypass = waited && render_ok && call_target(a) != Some(s1) && T_ORIG[0].load(SeqCst) == game && T_PF.inner.load(SeqCst) == game && run(a, 5) == 106;
        // re-entry through a loop goes to what our hook called before the take-back
        let (f1, o1) = T_PF.enter(&T_ORIG[0], &T_IN);
        let (f2, o2) = T_PF.enter(&T_ORIG[0], &T_IN);
        PerFrame::leave(&T_IN);
        let guard = o1 && !o2 && f1 == game && f2 == game;
        if let Ok(mut live) = LIVE.lock() {
            live.retain(|l| !(x..x + 0x2000).contains(&l.site));
        }
        let ok = plain && via_stubs && into_dll && loose_refused && split_ok && split_refused && cave_ok && restored && bypass && guard;
        log(&format!(
            "SELFTEST hooks: plain={plain} chain-stubs={via_stubs} chain-dll={into_dll} loose-refused={loose_refused} split={split_ok} split-refused={split_refused} cave={cave_ok} restored={restored} bypass={bypass} loop-guard={guard}"
        ));
        ok
    }
}

pub fn selftest() -> bool {
    let hooks = catch_unwind(selftest_hooks).unwrap_or(false);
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
    hooks && one && ambiguous && none && parsed && tables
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

/// The game function the E8 call at `site` leads to: its target, or the exe code another mod's
/// jump stubs there lead to (None if they lead into a DLL).
pub fn game_callee(base: usize, size: usize, site: usize) -> Option<usize> {
    let t = call_target(site)?;
    follow(t, 0).map(|(end, _)| end).filter(|e| (base..base + size).contains(e))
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

/// The rel32 at site+1 lies inside one cache line (can be swapped atomically).
fn one_line(site: usize) -> bool {
    ((site + 1) & 63) + 4 <= 64
}

/// Replace the rel32 at site+1 only if it still holds `expect`: lock cmpxchg; or, for a rel32
/// across a cache line, a compare + plain write, only when `idle` (no thread can be running the
/// site's code yet, see the module comment).
fn cas_rel32(site: usize, expect: i32, new: i32, idle: bool) -> Result<(), String> {
    let p = site + 1;
    let split = !one_line(site);
    if split && !idle {
        return Err(format!("rel32 at {p:#x} crosses a cache line and the game may be running that code; refusing"));
    }
    let mut old_prot = 0u32;
    // SAFETY: p is inside the exe's mapped .text (verified readable, E8 checked). Only that
    // range's protection is changed, the 4 bytes are swapped (lock cmpxchg, or compared and
    // written while no thread can execute them), protection is restored.
    unsafe {
        if VirtualProtect(p as *mut c_void, 4, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            return Err(format!("VirtualProtect failed at {p:#x}"));
        }
        let r = if split {
            let cur = std::ptr::read_unaligned(p as *const u32);
            if cur == expect as u32 {
                std::ptr::write_unaligned(p as *mut u32, new as u32);
                Ok(())
            } else {
                Err(cur)
            }
        } else {
            let cell = std::sync::atomic::AtomicU32::from_ptr(p as *mut u32);
            cell.compare_exchange(expect as u32, new as u32, SeqCst, SeqCst).map(|_| ())
        };
        let mut tmp = 0u32;
        VirtualProtect(p as *mut c_void, 4, old_prot, &mut tmp);
        FlushInstructionCache(GetCurrentProcess(), p as *const c_void, 4);
        r.map_err(|cur| format!("rel32 at {p:#x} changed concurrently ({cur:#x})"))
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
    /// the site's code runs only once the game has a Vulkan device (DLSS / NGX calls): allows
    /// patching a rel32 across a cache line before the device exists
    pub after_device: bool,
    /// for a site the game runs every frame (see PerFrame)
    pub per_frame: Option<&'static PerFrame>,
}

/// State of a hook at a call the game makes every frame. Its hook goes through `enter` /
/// `leave`: `calls` lets `watch` tell whether a mod that hooked the site after us still calls
/// through us, and a call that re-enters the hook on the same thread (a loop: we call a mod that
/// calls us again) goes to `inner` (what we called before the site was taken back) or else
/// `game`, so every hook and the game function still run exactly once.
pub struct PerFrame {
    pub calls: AtomicU64,
    /// the game function the site called (0 = unknown: then the site is never taken back from
    /// another mod, so no loop can form)
    pub game: AtomicUsize,
    /// after a take-back over another mod: what our hook called before (0 = `game`)
    pub inner: AtomicUsize,
}
impl PerFrame {
    pub const fn new() -> Self {
        PerFrame { calls: AtomicU64::new(0), game: AtomicUsize::new(0), inner: AtomicUsize::new(0) }
    }
    /// Start of the hook: (function to call, true = outer call: do our work).
    pub fn enter(&self, orig: &AtomicUsize, inside: &'static std::thread::LocalKey<std::cell::Cell<bool>>) -> (usize, bool) {
        let nested = inside.try_with(|c| c.replace(true)).unwrap_or(false); // never panics (thread exit)
        if nested {
            let to = match self.inner.load(Acquire) {
                0 => self.game.load(Acquire),
                f => f,
            };
            if to != 0 {
                return (to, false);
            }
            return (orig.load(Acquire), false);
        }
        self.calls.fetch_add(1, Relaxed);
        (orig.load(Acquire), true)
    }
    /// End of the hook (only after an outer `enter`).
    pub fn leave(inside: &'static std::thread::LocalKey<std::cell::Cell<bool>>) {
        let _ = inside.try_with(|c| c.set(false));
    }
}

/// An installed hook, re-checked by `watch`.
struct Live {
    name: &'static str,
    site: usize,
    stub: usize,
    orig: &'static AtomicUsize,
    per_frame: Option<&'static PerFrame>,
    /// the game function the site called (0 = unknown)
    game: usize,
    /// per-frame call count at the previous check
    seen: u64,
    /// the other target the site was found leading to (0 = ours), judged at the next check
    foreign: usize,
    /// the current state was logged
    noted: bool,
    /// when this site was taken back (the last minute)
    rehooks: Vec<std::time::Instant>,
}
static LIVE: Mutex<Vec<Live>> = Mutex::new(Vec::new());
/// how often one site is taken back per minute at most (two mods fighting over a call)
const MAX_REHOOKS: usize = 3;

/// Every 2 s from the present path: are our call sites still ours? A mod that hooks a call
/// after us either calls through to our hook (fine: our counter keeps rising) or replaces it
/// (our hook would never run again). The latter, and a mod that restored the game's original
/// call (unhooking), make us hook the site again, now in front of that mod (chained like at
/// install). Only per-frame sites can be judged by their counter, and only while the game
/// renders (another per-frame hook of ours is still being called: not a loading screen); the
/// others are taken back only when the call leads straight to the game function again.
pub fn watch() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    {
        let Ok(mut last) = LAST.lock() else { return };
        let now = std::time::Instant::now();
        if last.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_secs(2)) {
            return;
        }
        *last = Some(now);
    }
    if let Some((base, size)) = image() {
        watch_in(base, size);
    }
    let _ = catch_unwind(crate::coexist::check_late_hook);
}

fn watch_in(base: usize, size: usize) {
    let Ok(mut live) = LIVE.lock() else { return };
    // calls since the previous check, per entry; the game renders if a per-frame site that is
    // still ours was called
    let delta: Vec<u64> = live.iter().map(|e| e.per_frame.map(|p| p.calls.load(Relaxed).wrapping_sub(e.seen)).unwrap_or(0)).collect();
    let rendering = live.iter().zip(&delta).any(|(e, d)| *d > 0 && call_target(e.site) == Some(e.stub));
    let now = std::time::Instant::now();
    for (e, d) in live.iter_mut().zip(delta) {
        e.seen = e.seen.wrapping_add(d);
        let still_called = d > 0;
        let Some(rel) = read_call(e.site) else {
            if !e.noted {
                e.noted = true;
                log(&format!("HOOK WATCH: {} at {:#x} is no longer a CALL (another mod rewrote that code); left alone", e.name, e.site));
            }
            continue;
        };
        let cur = target_of(e.site, rel);
        if cur == e.stub {
            e.foreign = 0;
            e.noted = false;
            continue;
        }
        // The site leads elsewhere now. Taken back only when that cannot form a loop:
        //  * it calls the game function again (another mod unhooked by restoring the call), or
        //  * a per-frame site whose hook was not called once during a whole check interval in
        //    which the site already led to the other mod and the game rendered, and whose game
        //    function we know (if the other mod does call us after all, `enter` sends that
        //    inner call on to what we called before, so nothing runs twice or is skipped).
        let restored = e.game != 0 && cur == e.game;
        if !restored && e.foreign != cur {
            // first look at this target: judge it over the next interval
            e.foreign = cur;
            e.noted = false;
            log(&format!("HOOK WATCH: {} at {:#x} now calls {cur:#x} ({}): another mod hooked it after us; checking that our hook still runs", e.name, e.site, owner(cur)));
            continue;
        }
        let in_exe = (base..base + size).contains(&cur);
        let bypassed = !restored && !in_exe && !still_called && rendering && e.per_frame.is_some_and(|p| p.game.load(SeqCst) != 0);
        e.rehooks.retain(|t| now.duration_since(*t) < std::time::Duration::from_secs(60));
        let refuse = if !(restored || bypassed) {
            if still_called {
                Some("it calls through to our hook: fine")
            } else if !rendering {
                Some("waiting until the game renders to judge it")
            } else {
                Some("our hook may no longer run there; left alone (taking it back could loop)")
            }
        } else if e.rehooks.len() >= MAX_REHOOKS {
            Some("taken back 3 times in the last minute; left alone for now")
        } else if !one_line(e.site) {
            Some("its rel32 crosses a cache line: cannot be taken back while the game runs")
        } else {
            None
        };
        if let Some(why) = refuse {
            if !e.noted && rendering {
                e.noted = true;
                log(&format!("HOOK WATCH: {} at {:#x} -> {cur:#x} ({}): {why}", e.name, e.site, owner(cur)));
            }
            continue;
        }
        let Some(new_rel) = rel_to(e.site, e.stub) else { continue };
        let res = if restored { Ok((cur, None)) } else { resolve(base, size, e.name, e.game, cur).map(|(call, _, text)| (call, text)) };
        let res = res.and_then(|(call, text)| {
            // our hook is not reached through this site now: what it calls can change before
            // the site leads to it again; a call that comes back into it goes to what it
            // called before
            let prev = e.orig.load(SeqCst);
            if let Some(p) = e.per_frame {
                p.inner.store(if restored { 0 } else { prev }, SeqCst);
            }
            e.orig.store(call, SeqCst);
            cas_rel32(e.site, rel, new_rel, false).map(|_| text.unwrap_or_else(|| "the game's own call was restored".to_string()))
        });
        e.rehooks.push(now);
        match res {
            Ok(how) => {
                e.foreign = 0;
                e.noted = false;
                log(&format!("HOOK WATCH: {} at {:#x} no longer reached our hook ({how}); hooked again in front of it", e.name, e.site));
            }
            Err(err) => {
                e.noted = true;
                log(&format!("HOOK WATCH: {} at {:#x} no longer reaches our hook; not taken back: {err}", e.name, e.site));
            }
        }
    }
}

/// Whose code the jump target `a` leads to, for the log.
fn owner(a: usize) -> String {
    let end = follow(a, 0).map_or(a, |(end, _)| end);
    module_of(end).map(|(_, p)| crate::fg::diag::dll_text(&p)).unwrap_or_else(|| "code outside any DLL".into())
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
    // SAFETY: our own page; made writable (and still executable: earlier stubs on it may be
    // running), 14 bytes written to a part no stub uses yet, made RX again.
    unsafe {
        VirtualProtect(*page as *mut c_void, 0x1000, PAGE_EXECUTE_READWRITE, &mut old);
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
    let rel = read_call(site).ok_or_else(|| format!("{}: site {site:#x} is not a CALL", h.name))?;
    let cur = target_of(site, rel);
    let idle = h.after_device && !DEVICE_STARTED.load(SeqCst);
    if !one_line(site) && !idle {
        return Err(format!("{}: rel32 at {:#x} crosses a cache line and the game may be running that code; refusing", h.name, site + 1));
    }
    let (call, game, chained) = resolve(base, size, h.name, h.expect, cur)?;
    let stub = stub_for(base, size, h.hook).ok_or_else(|| format!("{}: no stub space near the exe", h.name))?;
    let new_rel = rel_to(site, stub).ok_or_else(|| format!("{}: stub out of range", h.name))?;
    if let Some(p) = h.per_frame {
        p.game.store(game, SeqCst);
        p.inner.store(0, SeqCst);
    }
    h.orig.store(call, SeqCst); // before the site can reach our hook
    cas_rel32(site, rel, new_rel, idle)?;
    if let Ok(mut live) = LIVE.lock() {
        live.push(Live { name: h.name, site, stub, orig: h.orig, per_frame: h.per_frame, game, seen: 0, foreign: 0, noted: false, rehooks: Vec::new() });
    }
    log(&format!(
        "hook {} at {site:#x}: {} -> ens-fg{}",
        h.name,
        chained.unwrap_or_else(|| "game".to_string()),
        if one_line(site) { "" } else { " (rel32 across a cache line, written before the game's Vulkan device exists)" }
    ));
    Ok(())
}

/// Where the call target `cur` of a site leads: (what our hook calls, the game function or 0 if
/// unknown, log text when another mod's hook is in front of it).
///  * game code (not a jump): the game function itself; on a known build it must be `expect`.
///  * jumps (another mod's stubs, also a code cave inside the exe): followed through committed
///    executable memory. Ending in the game function: our hook calls it. Ending in a loaded DLL
///    that is not ours: our hook calls that code, the address the stubs lead to (equivalent:
///    they are pure jumps), not the first stub, which is the other mod's loose memory that it
///    may free on unload; the DLL is pinned (never unloaded, so its code and data stay valid).
///  * anything else (unreadable, a loop, code outside any DLL, our own code): refused.
fn resolve(base: usize, size: usize, name: &str, expect: usize, cur: usize) -> Result<(usize, usize, Option<String>), String> {
    let exe = base..base + size;
    let Some((end, hops)) = follow(cur, expect) else {
        return Err(format!("{name}: site already redirected to {cur:#x}, which does not lead to executable code we can follow; left alone"));
    };
    if exe.contains(&end) {
        if expect != 0 && end != expect {
            return Err(if hops.len() == 1 {
                format!("{name}: site calls {cur:#x}, expected {expect:#x}")
            } else {
                format!("{name}: site redirected ({}) to game code other than the expected {expect:#x}; left alone", path_of(&hops))
            });
        }
        let text = (hops.len() > 1).then(|| format!("chained after another hook ({}, game)", path_of(&hops)));
        return Ok((end, end, text));
    }
    let path = path_of(&hops);
    let Some((m, file)) = module_of(end) else {
        return Err(format!("{name}: site already redirected ({path}) to code outside any DLL; left alone"));
    };
    if m as usize == crate::own_module() {
        return Err(format!("{name}: site already leads to ens-fg ({path}); left alone"));
    }
    // keep that DLL loaded for the rest of the process: our hook calls into it
    let mut pinned: HMODULE = std::ptr::null_mut();
    // SAFETY: FROM_ADDRESS with an address inside a loaded module; out-param valid.
    let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN, end as *const u16, &mut pinned) };
    if ok == 0 || pinned != m {
        return Err(format!("{name}: site already redirected into {} ({path}), which could not be kept loaded; left alone", file.display()));
    }
    let file_name = crate::fg::diag::dll_text(&file);
    Ok((end, expect, Some(format!("chained after another mod's hook ({path}, {file_name})"))))
}

fn path_of(hops: &[usize]) -> String {
    hops.iter().map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(" -> ")
}
