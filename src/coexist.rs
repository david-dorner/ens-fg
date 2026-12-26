//! Living with a tool that hooks this DLL's exported loader functions: Kiln's overlay
//! (github.com/frostdev-ops/kiln, native/services/ui/vk.cpp vk_install). It patches the first
//! bytes of whatever module is loaded as "vulkan-1.dll" (this one): vkGetInstanceProcAddr,
//! vkGetDeviceProcAddr and ten forwarded exports (create/destroy instance, device and
//! swap-chain, the device queues, the surface, vkQueuePresentKHR). From then on every call the
//! game makes arrives from Kiln's module, and so would every call Streamline, NGX and FidelityFX
//! make through our exports. Routing by return address alone would then either cut Streamline
//! out (the game's calls look like a tool's) or loop Streamline into itself.
//!
//! So, when state() finds our exports hooked, before Streamline is loaded:
//!   1. the game's GetProcAddress (and the hooking module's) are pointed at our hook, which
//!      keeps answering with the exported, hooked entry points ("A");
//!   2. our export table is pointed at internal copies ("B": b_gipa / b_gdpa / exports.rs
//!      ens_b_*), which always lead to the System32 loader. Everything that resolves our exports
//!      from now on (Streamline, its plugins, NGX, FidelityFX) gets B and never passes the tool;
//!   3. the A side belongs to the game: vkGet*ProcAddr route every caller that is not one of our
//!      helpers (Streamline, NGX, FidelityFX, Windows, us) to Streamline, and the ten forwarded
//!      exports the tool calls on the game's behalf forward to what the game would have got
//!      (Streamline's function or ours).
//! The tool then sits in front of Streamline: its overlay draws into the game's frames, frame
//! generation works as without it. If any step fails nothing is switched and the mod stays a
//! pass-through for this session (state() is told).
use std::ffi::{c_char, c_void, CStr};
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::OnceLock;

use crate::{exports, log, module_of, Pfn, HMODULE};

#[link(name = "kernel32")]
extern "system" {
    fn VirtualProtect(addr: *mut c_void, size: usize, prot: u32, old: *mut u32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> HMODULE;
    fn GetProcAddress(m: HMODULE, name: *const u8) -> *mut c_void;
}
extern "system" {
    // our own exported entry points (lib.rs global_asm)
    fn vkGetInstanceProcAddr(instance: usize, name: *const c_char) -> Pfn;
    fn vkGetDeviceProcAddr(device: usize, name: *const c_char) -> Pfn;
}

/// Export table and lookups switched (coexist mode on).
static FLIPPED: AtomicBool = AtomicBool::new(false);
/// The game's VkInstance, for resolving vkCreateDevice when the game never asked for it itself.
static INSTANCE: AtomicUsize = AtomicUsize::new(0);
/// name -> original (exported, A) address, sorted by name
static A_TABLE: OnceLock<Vec<(Vec<u8>, usize)>> = OnceLock::new();
static OUR_BASE: AtomicUsize = AtomicUsize::new(0);
static K32_GPA: AtomicUsize = AtomicUsize::new(0);
static KB_GPA: AtomicUsize = AtomicUsize::new(0);
static PRESENT: AtomicUsize = AtomicUsize::new(0);

pub fn flipped() -> bool {
    FLIPPED.load(SeqCst)
}
pub fn note_instance(i: usize) {
    INSTANCE.store(i, SeqCst);
}
pub fn instance() -> usize {
    INSTANCE.load(SeqCst)
}

/// The game's vkDestroyInstance (0 = not asked for yet)
static DESTROY_INSTANCE: AtomicUsize = AtomicUsize::new(0);
/// Wraps the game's vkDestroyInstance so that `instance()` never returns a destroyed instance. The
/// game creates and destroys one before XeSS and its own device start, and the Vulkan loader ends
/// the process when it is asked about a destroyed instance (gpu.rs passes it to the loader).
pub fn wrap_destroy_instance(real: Pfn) -> Pfn {
    match DESTROY_INSTANCE.compare_exchange(0, real, SeqCst, SeqCst) {
        Err(cur) if cur != real => real,
        _ => destroy_instance as *const () as usize,
    }
}
unsafe extern "system" fn destroy_instance(instance: usize, allocator: *const c_void) {
    let _ = INSTANCE.compare_exchange(instance, 0, SeqCst, SeqCst);
    type F = unsafe extern "system" fn(usize, *const c_void);
    // SAFETY: the function stored before this wrapper was handed out, the caller's arguments.
    unsafe { std::mem::transmute::<Pfn, F>(DESTROY_INSTANCE.load(SeqCst))(instance, allocator) }
}

/// First bytes of our two asm entry points (lib.rs): `mov r8, [rsp]`.
const ENTRY: [u8; 4] = [0x4c, 0x8b, 0x04, 0x24];
fn entry_intact(f: usize) -> bool {
    let mut b = [0u8; 4];
    crate::safe_read(f, &mut b) && b == ENTRY
}
/// Has someone patched our exported vkGet*ProcAddr?
pub fn exports_hooked() -> bool {
    !entry_intact(vkGetInstanceProcAddr as *const () as usize) || !entry_intact(vkGetDeviceProcAddr as *const () as usize)
}

/// A caller that is not the exe (lib.rs checks that first): game side while coexist mode is on,
/// and before state() has decided, as long as our exports are hooked, if it is the tool that
/// hooked them (its detour calls our original entry on the game's behalf) or anonymous memory
/// (a hook's trampoline). Never one of our helpers, and never another DLL: another mod or tool
/// that resolved Vulkan through us gets the system loader, as without the hook, so its own
/// devices, swap-chains and presents never go through our frame generation.
pub fn game_side_caller(ret: usize) -> bool {
    let decided = crate::STATE.get().is_some();
    let hooked = if decided { flipped() } else { exports_hooked() };
    if !hooked || is_helper(ret) {
        return false;
    }
    match module_of(ret) {
        None => true,
        Some((m, _)) => {
            let tools = hook_tools();
            // the tool could not be identified: as before, everyone but the helpers
            tools.is_empty() || tools.contains(&(m as usize))
        }
    }
}

/// The modules whose code our two exported entries jump to (the hooking tool; 0, 1 or 2).
/// Fixed once coexist mode is on; looked up each time before that (a short window).
static TOOLS: OnceLock<Vec<usize>> = OnceLock::new();
fn hook_tools() -> Vec<usize> {
    if let Some(t) = TOOLS.get() {
        return t.clone();
    }
    find_tools()
}
fn find_tools() -> Vec<usize> {
    let mut v = Vec::new();
    for f in [vkGetInstanceProcAddr as *const () as usize, vkGetDeviceProcAddr as *const () as usize] {
        if entry_intact(f) {
            continue;
        }
        if let Some((m, _)) = jump_owner(f) {
            if !v.contains(&(m as usize)) {
                v.push(m as usize);
            }
        }
    }
    v
}

/// Our exports hooked AFTER the mod started (an overlay injected later: Overwolf, RTSS, OBS, ...):
/// the game's calls then come through that tool and get the system loader, so frame generation
/// stops. That cannot be undone safely while running (Streamline's own lookups would pass the
/// tool too); it is logged once, loudly, naming the tool.
pub fn check_late_hook() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if flipped() || !exports_hooked() || DONE.swap(true, SeqCst) {
        return;
    }
    let who = jump_owner(vkGetInstanceProcAddr as *const () as usize)
        .or_else(|| jump_owner(vkGetDeviceProcAddr as *const () as usize))
        .map(|(_, p)| p.display().to_string())
        .unwrap_or_else(|| "an unknown module".into());
    log(&format!(
        "COEXIST: our exported vkGetInstanceProcAddr / vkGetDeviceProcAddr were hooked by {who} AFTER this mod started: the game's Vulkan calls now pass that tool and frame generation may stop working. Start that tool before the game (or turn its in-game overlay off) so this mod can make room for it at start-up"
    ));
}

/// Streamline, NGX, FidelityFX, Windows / the driver, or this DLL: they must reach the real loader.
pub(crate) fn is_helper(ret: usize) -> bool {
    let Some((m, path)) = module_of(ret) else { return false };
    if m as usize == OUR_BASE.load(SeqCst) || Some(m) == module_of(is_helper as *const () as usize).map(|x| x.0) {
        return true;
    }
    let full = path.to_string_lossy().to_ascii_lowercase();
    let file = path.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    file.starts_with("sl.")
        || file.starts_with("nvngx")
        || file.starts_with("amd_fidelityfx")
        || file == "nvlowlatencyvk.dll"
        || file == "mfgunlocker.dll"
        || full.contains("\\windows\\")
        || full.contains("driverstore")
}

// ------------------------------------------------------------------ PE helpers (our own image)
fn rd<T: Copy>(addr: usize) -> Option<T> {
    let mut b = vec![0u8; std::mem::size_of::<T>()];
    if !crate::safe_read(addr, &mut b) {
        return None;
    }
    // SAFETY: b holds size_of::<T>() bytes of a plain integer type.
    Some(unsafe { std::ptr::read_unaligned(b.as_ptr() as *const T) })
}
/// (size of image, data directory `i` rva, size)
fn pe_dir(base: usize, i: usize) -> Option<(usize, usize, usize)> {
    let nt = base + rd::<u32>(base + 0x3c)? as usize;
    if rd::<u32>(nt)? != 0x4550 || rd::<u16>(nt + 24)? != 0x20b {
        return None;
    }
    let size = rd::<u32>(nt + 24 + 56)? as usize;
    let dd = nt + 24 + 112 + i * 8;
    Some((size, rd::<u32>(dd)? as usize, rd::<u32>(dd + 4)? as usize))
}

struct Exports {
    size: usize,
    funcs: usize,
    /// (name, index into funcs)
    names: Vec<(Vec<u8>, usize)>,
    nfuncs: usize,
}
fn read_exports(base: usize) -> Option<Exports> {
    let (size, rva, len) = pe_dir(base, 0)?;
    if rva == 0 || len < 40 || rva + len > size {
        return None;
    }
    let ed = base + rva;
    let nfuncs = rd::<u32>(ed + 0x14)? as usize;
    let nnames = rd::<u32>(ed + 0x18)? as usize;
    let (funcs, names, ords) = (rd::<u32>(ed + 0x1c)? as usize, rd::<u32>(ed + 0x20)? as usize, rd::<u32>(ed + 0x24)? as usize);
    if nfuncs > 4096 || nnames > 4096 || funcs + nfuncs * 4 > size {
        return None;
    }
    let mut out = Vec::with_capacity(nnames);
    for j in 0..nnames {
        let nrva = rd::<u32>(base + names + j * 4)? as usize;
        let ord = rd::<u16>(base + ords + j * 2)? as usize;
        if ord >= nfuncs || nrva >= size {
            return None;
        }
        out.push((crate::safe_cstr(base + nrva)?, ord));
    }
    Some(Exports { size, funcs: base + funcs, names: out, nfuncs })
}

// ------------------------------------------------------------------ the hooking tool
/// The module a patched entry leads into (E9 rel32 / FF25 / mov rax,imm64; jmp rax), following
/// up to four jumps through anonymous memory (hook libraries' jump islands).
fn jump_owner(mut at: usize) -> Option<(HMODULE, std::path::PathBuf)> {
    for _ in 0..4 {
        let mut b = [0u8; 14];
        if !crate::safe_read(at, &mut b) {
            return None;
        }
        let to = match b {
            [0xe9, ..] => (at as i64 + 5 + i32::from_le_bytes([b[1], b[2], b[3], b[4]]) as i64) as usize,
            [0xff, 0x25, ..] => {
                let d = i32::from_le_bytes([b[2], b[3], b[4], b[5]]) as i64;
                rd::<usize>((at as i64 + 6 + d) as usize)?
            }
            [0x48, 0xb8, ..] if b[10] == 0xff && b[11] == 0xe0 => usize::from_le_bytes(b[2..10].try_into().ok()?),
            _ => return None,
        };
        if let Some(m) = module_of(to) {
            return Some(m);
        }
        at = to;
    }
    None
}

// ------------------------------------------------------------------ GetProcAddress for the A side
/// What each patched module's GetProcAddress slot held before us (index: 0 the exe, 1 the tool).
/// Another tool may already have hooked the slot (Kiln's assets service does, for the game's
/// I/O ring lookups, and chains on itself): every lookup that is not one of our exports goes on
/// to that previous function, so its hook keeps working.
static NEXT: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

unsafe extern "system" fn gpa_hook<const K: usize>(m: HMODULE, name: *const u8) -> *mut c_void {
    if m as usize == OUR_BASE.load(SeqCst) && name as usize > 0xffff {
        let hit = catch_unwind(|| {
            // SAFETY: GetProcAddress's contract: a NUL-terminated name.
            let n = unsafe { CStr::from_ptr(name as *const c_char) }.to_bytes();
            A_TABLE.get().and_then(|t| t.binary_search_by(|(k, _)| k.as_slice().cmp(n)).ok().map(|i| t[i].1))
        });
        if let Ok(Some(a)) = hit {
            return a as *mut c_void;
        }
    }
    let next = NEXT[K].load(SeqCst);
    if next != 0 {
        // SAFETY: the slot's previous function (the real GetProcAddress or another tool's hook
        // that has the same signature), same arguments.
        return unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(HMODULE, *const u8) -> *mut c_void>(next)(m, name) };
    }
    // SAFETY: the real function, same arguments.
    unsafe { GetProcAddress(m, name) }
}
fn hook_fn(k: usize) -> usize {
    if k == 0 {
        gpa_hook::<0> as *const () as usize
    } else {
        gpa_hook::<1> as *const () as usize
    }
}

/// Writes `hook` into the 8-byte import slot `at`; the previous value, or None.
fn swap_slot(at: usize, hook: usize) -> Option<usize> {
    rd::<usize>(at)?;
    let mut old = 0u32;
    // SAFETY: one 8-byte, 8-aligned slot inside a module's import address table.
    unsafe {
        if VirtualProtect(at as *mut c_void, 8, 0x04, &mut old) == 0 {
            return None;
        }
        let p = AtomicUsize::from_ptr(at as *mut usize).swap(hook, SeqCst);
        VirtualProtect(at as *mut c_void, 8, old, &mut old);
        Some(p)
    }
}

/// The import slots of `base` that import GetProcAddress by name from kernel32 / kernelbase /
/// an api-ms-win-core-libraryloader set, whatever they hold now.
fn gpa_slots(base: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let Some((size, rva, len)) = pe_dir(base, 1) else { return out };
    if rva == 0 || len < 20 || rva + len > size {
        return out;
    }
    for d in 0..(len / 20).min(512) {
        let desc = base + rva + d * 20;
        let (Some(oft), Some(name), Some(ft)) = (rd::<u32>(desc), rd::<u32>(desc + 12), rd::<u32>(desc + 16)) else { break };
        if name == 0 {
            break;
        }
        let (oft, name, ft) = (oft as usize, name as usize, ft as usize);
        if name >= size || ft == 0 || ft >= size {
            continue;
        }
        let dll = crate::safe_cstr(base + name).map(|v| v.to_ascii_lowercase()).unwrap_or_default();
        if !(dll == b"kernel32.dll" || dll == b"kernelbase.dll" || dll.starts_with(b"api-ms-win-core-libraryloader-")) {
            continue;
        }
        let names = if oft != 0 && oft < size { oft } else { ft };
        for j in 0..8192 {
            let Some(thunk) = rd::<u64>(base + names + j * 8) else { break };
            if thunk == 0 {
                break;
            }
            if thunk & (1 << 63) != 0 || thunk as usize + 2 >= size {
                continue;
            }
            if crate::safe_cstr(base + thunk as usize + 2).as_deref() == Some(b"GetProcAddress".as_slice()) {
                out.push(base + ft + j * 8);
            }
        }
    }
    out
}

/// Points `base`'s GetProcAddress import slot(s) at gpa_hook::<k>, chaining on what was there.
fn patch_iat(base: usize, k: usize) -> usize {
    let hook = hook_fn(k);
    let mut n = 0;
    for at in gpa_slots(base) {
        let Some(prev) = rd::<usize>(at) else { continue };
        if prev == 0 || prev == hook_fn(0) || prev == hook_fn(1) {
            continue;
        }
        // NEXT before the slot: a call that sees the hook always finds its successor
        if NEXT[k].load(SeqCst) == 0 {
            NEXT[k].store(prev, SeqCst);
        } else if NEXT[k].load(SeqCst) != prev {
            continue; // two slots with different hooks: leave the second alone
        }
        if swap_slot(at, hook).is_some() {
            n += 1;
        }
    }
    if n == 0 {
        // no named import found: the slots that hold the real function (older behaviour)
        let Some((size, rva, len)) = pe_dir(base, 12) else { return 0 };
        if rva == 0 || len == 0 || rva + len > size {
            return 0;
        }
        let (k32, kb) = (K32_GPA.load(SeqCst), KB_GPA.load(SeqCst));
        for at in (base + rva..base + rva + len).step_by(8) {
            let Some(v) = rd::<usize>(at) else { continue };
            if v == 0 || (v != k32 && v != kb) {
                continue;
            }
            if NEXT[k].load(SeqCst) == 0 {
                NEXT[k].store(v, SeqCst);
            }
            if swap_slot(at, hook).is_some() {
                n += 1;
            }
        }
    }
    n
}

// ------------------------------------------------------------------ switching
/// Called by state() before Streamline is loaded. Ok(false): nothing hooked, nothing changed.
/// Err: hooked, but coexist mode could not be set up (then: pass-through for this session).
pub fn prepare() -> Result<bool, String> {
    if !exports_hooked() {
        return Ok(false);
    }
    switch(false)
}

/// `test`: self-test in a host process (exports not hooked, host exe may not import
/// GetProcAddress).
fn switch(test: bool) -> Result<bool, String> {
    let gi = vkGetInstanceProcAddr as *const () as usize;
    let tool = jump_owner(gi);
    let tools = find_tools();
    if !test {
        let _ = TOOLS.set(tools.clone());
    }
    log(&format!(
        "COEXIST: our exported vkGetInstanceProcAddr / vkGetDeviceProcAddr are hooked by another tool ({}) - Kiln's overlay does this; switching to coexist mode",
        tool.as_ref().map(|(_, p)| p.display().to_string()).unwrap_or_else(|| "unknown module".into())
    ));
    let me = module_of(gi).ok_or("own module not found")?.0 as usize;
    OUR_BASE.store(me, SeqCst);
    let ex = read_exports(me).ok_or("own export table unreadable")?;
    // the original (A) addresses, for gpa_hook
    let mut a: Vec<(Vec<u8>, usize)> = Vec::with_capacity(ex.names.len());
    for (n, i) in &ex.names {
        let rva = rd::<u32>(ex.funcs + i * 4).ok_or("export entry unreadable")? as usize;
        a.push((n.clone(), me + rva));
    }
    a.sort();
    let _ = A_TABLE.set(a);
    // the B address of every export
    let mut plan: Vec<(usize, u32)> = Vec::new();
    for (n, i) in &ex.names {
        let b = match n.as_slice() {
            b"vkGetInstanceProcAddr" => crate::b_gipa as *const () as usize,
            b"vkGetDeviceProcAddr" => crate::b_gdpa as *const () as usize,
            _ => match exports::NAMES.iter().position(|x| x.to_bytes() == n.as_slice()) {
                Some(k) => exports::b_stub(k),
                None => continue,
            },
        };
        if b <= me || b - me >= ex.size || *i >= ex.nfuncs {
            return Err(format!("internal entry for {} outside the image", String::from_utf8_lossy(n)));
        }
        plan.push((ex.funcs + i * 4, (b - me) as u32));
    }
    // GetProcAddress first: the game (and the tool) must keep getting A before anyone sees B
    // SAFETY: plain module lookups.
    let (k32, kb) = unsafe { (GetModuleHandleW(crate::wide(std::path::Path::new("kernel32.dll")).as_ptr()), GetModuleHandleW(crate::wide(std::path::Path::new("kernelbase.dll")).as_ptr())) };
    K32_GPA.store(crate::proc(k32, "GetProcAddress"), SeqCst);
    KB_GPA.store(crate::proc(kb, "GetProcAddress"), SeqCst);
    // SAFETY: NULL = the exe.
    let exe = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
    let n_exe = patch_iat(exe, 0);
    if n_exe == 0 && !test {
        return Err("the game's GetProcAddress import was not found".into());
    }
    let n_tool = match &tool {
        Some((m, _)) if *m as usize != exe && *m as usize != me => patch_iat(*m as usize, 1),
        _ => 0,
    };
    let owner = |k: usize| {
        let v = NEXT[k].load(SeqCst);
        if v == 0 {
            "-".to_string()
        } else if v == K32_GPA.load(SeqCst) || v == KB_GPA.load(SeqCst) {
            "the real one".to_string()
        } else {
            module_of(v).map(|(_, p)| p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()).unwrap_or_else(|| format!("{v:#x}"))
        }
    };
    log(&format!(
        "COEXIST: GetProcAddress hooked in the game ({n_exe} slot(s), chained on {}) and the tool ({n_tool} slot(s), chained on {}): both keep the hooked exports",
        owner(0),
        owner(1)
    ));
    // the routed forwarders: the tool calls these on the game's behalf
    for (name, f) in routed_list() {
        if let Some(k) = exports::NAMES.iter().position(|x| *x == name) {
            exports::SLOTS[k].store(f, SeqCst);
        }
    }
    // the export table: from now on everyone resolving us gets B
    let lo = plan.iter().map(|p| p.0).min().ok_or("no exports")?;
    let hi = plan.iter().map(|p| p.0).max().ok_or("no exports")? + 4;
    let mut old = 0u32;
    // SAFETY: our own export address table (inside our image, bounds checked by read_exports).
    unsafe {
        if VirtualProtect(lo as *mut c_void, hi - lo, 0x04, &mut old) == 0 {
            return Err("export table not writable".into());
        }
        for (at, rva) in &plan {
            std::sync::atomic::AtomicU32::from_ptr(*at as *mut u32).store(*rva, SeqCst);
        }
        VirtualProtect(lo as *mut c_void, hi - lo, old, &mut old);
    }
    FLIPPED.store(true, SeqCst);
    log(&format!("COEXIST: {} exports now lead Streamline / NGX / FidelityFX straight to the system loader; the hooked ones serve the game", plan.len()));
    Ok(true)
}

// ------------------------------------------------------------------ the routed forwarders
fn idx(name: &CStr) -> usize {
    exports::NAMES.iter().position(|x| *x == name).unwrap_or(0)
}
/// Where a forwarded export called on the game side goes: what the game would get, else the
/// system loader (B).
fn pick(name: &'static CStr, game: impl FnOnce() -> Pfn) -> Pfn {
    let on = flipped() && crate::DEPTH.with(|d| d.get()) == 0 && crate::STATE.get().map(|s| s.sl_gipa != 0).unwrap_or(false);
    if on {
        if let Ok(f) = catch_unwind(std::panic::AssertUnwindSafe(game)) {
            if f != 0 {
                return f;
            }
        }
    }
    exports::b_stub(idx(name))
}
fn gi(inst: usize, name: &'static CStr) -> Pfn {
    // SAFETY: NUL-terminated name; the game path only after Streamline is active (pick).
    pick(name, || unsafe { crate::game_gipa(inst, name.as_ptr()) })
}
fn gd(dev: usize, name: &'static CStr) -> Pfn {
    pick(name, || unsafe { crate::game_gdpa(dev, name.as_ptr()) })
}

macro_rules! call {
    ($f:expr, fn($($t:ty),*) -> $r:ty, $($a:expr),*) => {{
        let f = $f;
        // SAFETY: f is the Vulkan function of this name (Streamline's, ours, or the loader's).
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn($($t),*) -> $r>(f)($($a),*) }
    }};
}

unsafe extern "system" fn r_create_instance(ci: usize, a: usize, out: *mut usize) -> i32 {
    let r = call!(gi(0, c"vkCreateInstance"), fn(usize, usize, *mut usize) -> i32, ci, a, out);
    if r == 0 && !out.is_null() {
        note_instance(crate::safe_read_u64(out as usize).unwrap_or(0) as usize);
    }
    r
}
unsafe extern "system" fn r_destroy_instance(inst: usize, a: usize) {
    call!(gi(inst, c"vkDestroyInstance"), fn(usize, usize) -> (), inst, a)
}
unsafe extern "system" fn r_create_surface(inst: usize, ci: usize, a: usize, out: usize) -> i32 {
    call!(gi(inst, c"vkCreateWin32SurfaceKHR"), fn(usize, usize, usize, usize) -> i32, inst, ci, a, out)
}
unsafe extern "system" fn r_create_device(pd: usize, ci: usize, a: usize, out: usize) -> i32 {
    crate::patch::DEVICE_STARTED.store(true, SeqCst);
    let f = pick(c"vkCreateDevice", || {
        if crate::sl_create_device_known() {
            crate::create_device_wrapper as *const () as usize
        } else {
            // SAFETY: as gi.
            unsafe { crate::game_gipa(INSTANCE.load(SeqCst), c"vkCreateDevice".as_ptr()) }
        }
    });
    call!(f, fn(usize, usize, usize, usize) -> i32, pd, ci, a, out)
}
unsafe extern "system" fn r_destroy_device(dev: usize, a: usize) {
    call!(gd(dev, c"vkDestroyDevice"), fn(usize, usize) -> (), dev, a)
}
unsafe extern "system" fn r_get_queue(dev: usize, fam: u32, i: u32, out: usize) {
    call!(gd(dev, c"vkGetDeviceQueue"), fn(usize, u32, u32, usize) -> (), dev, fam, i, out)
}
unsafe extern "system" fn r_get_queue2(dev: usize, info: usize, out: usize) {
    call!(gd(dev, c"vkGetDeviceQueue2"), fn(usize, usize, usize) -> (), dev, info, out)
}
unsafe extern "system" fn r_create_sc(dev: usize, ci: usize, a: usize, out: usize) -> i32 {
    call!(gd(dev, c"vkCreateSwapchainKHR"), fn(usize, usize, usize, usize) -> i32, dev, ci, a, out)
}
unsafe extern "system" fn r_destroy_sc(dev: usize, sc: u64, a: usize) {
    call!(gd(dev, c"vkDestroySwapchainKHR"), fn(usize, u64, usize) -> (), dev, sc, a)
}
unsafe extern "system" fn r_present(q: usize, info: usize) -> i32 {
    // every frame: resolved once (Streamline's present / our wrapper are device independent)
    let mut f = PRESENT.load(SeqCst);
    if f == 0 {
        let dev = crate::DEVICE.load(SeqCst);
        f = gd(dev, c"vkQueuePresentKHR");
        if dev != 0 && f != exports::b_stub(idx(c"vkQueuePresentKHR")) {
            PRESENT.store(f, SeqCst);
        }
    }
    call!(f, fn(usize, usize) -> i32, q, info)
}

fn routed_list() -> [(&'static CStr, usize); 10] {
    [
        (c"vkCreateInstance", r_create_instance as *const () as usize),
        (c"vkDestroyInstance", r_destroy_instance as *const () as usize),
        (c"vkCreateWin32SurfaceKHR", r_create_surface as *const () as usize),
        (c"vkCreateDevice", r_create_device as *const () as usize),
        (c"vkDestroyDevice", r_destroy_device as *const () as usize),
        (c"vkGetDeviceQueue", r_get_queue as *const () as usize),
        (c"vkGetDeviceQueue2", r_get_queue2 as *const () as usize),
        (c"vkCreateSwapchainKHR", r_create_sc as *const () as usize),
        (c"vkDestroySwapchainKHR", r_destroy_sc as *const () as usize),
        (c"vkQueuePresentKHR", r_present as *const () as usize),
    ]
}
/// Is NAMES[i] one of the forwarders the game side owns in coexist mode?
pub fn routed(i: usize) -> bool {
    exports::NAMES.get(i).map(|n| routed_list().iter().any(|(r, _)| r == n)).unwrap_or(false)
}

/// Self-test (host process): switch the export table and check both sides.
pub fn selftest() -> bool {
    let r = catch_unwind(|| {
        if let Err(e) = switch(true) {
            log(&format!("SELFTEST coexist: switch failed: {e}"));
            return false;
        }
        let me = OUR_BASE.load(SeqCst) as HMODULE;
        let ev = idx(c"vkEnumerateInstanceVersion");
        // SAFETY: own module, NUL-terminated names.
        let (b_ev, b_gi) = unsafe { (GetProcAddress(me, c"vkEnumerateInstanceVersion".as_ptr() as *const u8) as usize, GetProcAddress(me, c"vkGetInstanceProcAddr".as_ptr() as *const u8) as usize) };
        let a_gi = unsafe { gpa_hook::<0>(me, c"vkGetInstanceProcAddr".as_ptr() as *const u8) } as usize;
        let b_ok = b_ev == exports::b_stub(ev) && b_gi == crate::b_gipa as *const () as usize;
        let a_ok = a_gi == vkGetInstanceProcAddr as *const () as usize;
        let chain_ok = selftest_chain(me as usize);
        let mut v = 0u32;
        let rc = call!(b_ev, fn(*mut u32) -> i32, &mut v);
        // SAFETY: b_gipa with a global command name.
        let via_b = unsafe { crate::b_gipa(0, c"vkEnumerateInstanceVersion".as_ptr()) };
        let routed_ok = routed(idx(c"vkQueuePresentKHR")) && !routed(ev);
        log(&format!("SELFTEST coexist: export table switched b_ok={b_ok} a_ok={a_ok} internal stub rc={rc} version={}.{}.{} b_gipa={via_b:#x} routed_ok={routed_ok}", v >> 22, (v >> 12) & 0x3ff, v & 0xfff));
        b_ok && a_ok && chain_ok && rc == 0 && v != 0 && via_b != 0 && routed_ok
    });
    r.unwrap_or(false)
}

static FAKE_NEXT: AtomicUsize = AtomicUsize::new(0);
static FAKE_CALLS: AtomicUsize = AtomicUsize::new(0);
/// Stands in for another tool's GetProcAddress import hook (Kiln's assets service).
unsafe extern "system" fn fake_gpa(m: HMODULE, name: *const u8) -> *mut c_void {
    FAKE_CALLS.fetch_add(1, SeqCst);
    // SAFETY: the slot's previous function, same arguments.
    unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(HMODULE, *const u8) -> *mut c_void>(FAKE_NEXT.load(SeqCst))(m, name) }
}
/// Our own DLL imports GetProcAddress too: hook its slot like Kiln hooks the game's, patch over
/// it, check both lookups, put everything back.
fn selftest_chain(me: usize) -> bool {
    let slots = gpa_slots(me);
    let Some(&slot) = slots.first() else {
        log("SELFTEST coexist: chain: no GetProcAddress import slot found in our own DLL");
        return false;
    };
    let Some(real) = swap_slot(slot, fake_gpa as *const () as usize) else { return false };
    FAKE_NEXT.store(real, SeqCst);
    NEXT[1].store(0, SeqCst);
    let n = patch_iat(me, 1);
    let now = rd::<usize>(slot).unwrap_or(0);
    let f = |m: HMODULE, s: &CStr| -> usize {
        // SAFETY: the slot holds gpa_hook::<1> (checked below before use).
        unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(HMODULE, *const u8) -> *mut c_void>(now)(m, s.as_ptr() as *const u8) as usize }
    };
    let ok = if now == hook_fn(1) && NEXT[1].load(SeqCst) == fake_gpa as *const () as usize {
        // SAFETY: plain module lookup.
        let k32 = unsafe { GetModuleHandleW(crate::wide(std::path::Path::new("kernel32.dll")).as_ptr()) };
        let before = FAKE_CALLS.load(SeqCst);
        let ours = f(me as HMODULE, c"vkGetInstanceProcAddr");
        let mid = FAKE_CALLS.load(SeqCst);
        let other = f(k32, c"Sleep");
        let after = FAKE_CALLS.load(SeqCst);
        ours == vkGetInstanceProcAddr as *const () as usize && mid == before && other == crate::proc(k32, "Sleep") && other != 0 && after == mid + 1
    } else {
        false
    };
    // put the slot back
    swap_slot(slot, real);
    NEXT[1].store(0, SeqCst);
    log(&format!("SELFTEST coexist: GetProcAddress chain over a foreign hook: slots={} patched={n} ok={ok}", slots.len()));
    ok
}
