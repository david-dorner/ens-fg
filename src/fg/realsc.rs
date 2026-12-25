//! Book-keeping of the REAL swap-chains (the driver's, below Streamline and FidelityFX).
//!
//! A window can have only one swap-chain. When switching between DLSS FG and FSR FG, the
//! new backend's swap-chain was sometimes refused with VK_ERROR_NATIVE_WINDOW_IN_USE_KHR even
//! though the previous backend's swap-chain had been destroyed: some real swap-chain stayed
//! alive and kept the window, and the game then retried forever (frozen picture).
//!
//! Streamline and the FidelityFX DLLs get their Vulkan functions from this proxy (they load
//! "vulkan-1.dll" = us; lib.rs routes them to the System32 loader). For every such lookup of
//! vkCreateSwapchainKHR / vkDestroySwapchainKHR we hand out a wrapper that records which real
//! swap-chains exist. The game's own swap-chain handle is the real one (Streamline returns the
//! driver's handle), so at a backend switch, after the old swap-chain is gone, every real
//! swap-chain still recorded is an orphan nobody will ever destroy: `destroy_orphans` destroys
//! it (GPU idle) and logs who created it.
//!
//! The wrappers only add a Mutex-protected list update around the real call; if a lookup
//! returns nothing (or a second device's function), the real result is passed on unchanged.
use super::*;
use std::panic::AssertUnwindSafe;

#[derive(Clone, Copy)]
struct Real {
    handle: u64,
    dev: usize,
    surface: u64,
    old: u64,
    /// which lookup path handed out the create function that made it
    via: &'static str,
    /// ms since start
    at: u64,
    /// its VkSwapchainPresentScalingCreateInfoEXT (behaviour, gravity x, gravity y), if any
    scaling: Option<[u32; 3]>,
}

const ST_SWAPCHAIN_CI: u32 = 1_000_001_000;
const ST_PRESENT_SCALING: u32 = 1_000_275_004;

/// The present scaling struct in a pNext chain (bounded walk, every read checked).
fn scaling_in_chain(first: u64) -> Option<[u32; 3]> {
    let mut next = first as usize;
    for _ in 0..8 {
        if next == 0 {
            break;
        }
        let mut h = [0u8; 0x1c];
        if !safe_read(next, &mut h) {
            break;
        }
        let u = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap_or_default());
        if u(0) == ST_PRESENT_SCALING {
            return Some([u(0x10), u(0x14), u(0x18)]);
        }
        next = u64::from_le_bytes(h[8..16].try_into().unwrap_or_default()) as usize;
    }
    None
}

/// The NVIDIA driver refuses (VK_ERROR_INITIALIZATION_FAILED) a swap-chain without present
/// scaling that replaces (oldSwapchain) one created with it: seen twice when the fullscreen
/// resolution went from 1920x1200 (scaled to the 2560x1440 screen) back to 2560x1440. After that
/// refusal the window stays busy for good (every later create: NATIVE_WINDOW_IN_USE, frozen game;
/// once Streamline even reported the failed create as success and the game crashed).
/// So a create that names an oldSwapchain with present scaling and has none itself gets the old
/// one's scaling: at the screen's own size it changes nothing on screen. `buf` / `st` hold the
/// changed create info and the added struct; returns the create info to pass down.
pub fn keep_old_scaling(ci: *const c_void, buf: &mut [u64; 13], st: &mut [u64; 4]) -> *const c_void {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: buf is 0x68 bytes; safe_read validates the source range.
        let b = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, 0x68) };
        if ci.is_null() || !safe_read(ci as usize, b) || u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()) != ST_SWAPCHAIN_CI {
            return ci;
        }
        let old = buf[12]; // oldSwapchain @0x60
        if old == 0 || scaling_in_chain(buf[1]).is_some() {
            return ci;
        }
        let Some(s) = LIVE.lock().ok().and_then(|g| g.iter().find(|r| r.handle == old).and_then(|r| r.scaling)) else {
            return ci;
        };
        // VkSwapchainPresentScalingCreateInfoEXT: sType, pNext, scalingBehavior, presentGravityX, presentGravityY
        st[0] = ST_PRESENT_SCALING as u64;
        st[1] = buf[1];
        st[2] = s[0] as u64 | ((s[1] as u64) << 32);
        st[3] = s[2] as u64;
        buf[1] = st.as_ptr() as u64;
        log(&format!(
            "FG: new swap-chain replaces {old:#x}, which had present scaling (behaviour {:#x}, gravity {:#x}/{:#x}): kept for the new one (the driver refuses the change)",
            s[0], s[1], s[2]
        ));
        buf.as_ptr() as *const c_void
    }))
    .unwrap_or(ci)
}

static LIVE: Mutex<Vec<Real>> = Mutex::new(Vec::new());

/// The surfaces the game made swap-chains for (fg.rs, the game's own create; the last 8). Only
/// real swap-chains on them are tracked, counted and ever destroyed by us: another mod's or
/// tool's window is never touched.
static GAME_SURFACES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
pub fn note_game_surface(surface: u64) {
    if surface == 0 {
        return;
    }
    if let Ok(mut g) = GAME_SURFACES.lock() {
        if !g.contains(&surface) {
            if g.len() >= 8 {
                g.remove(0);
            }
            g.push(surface);
        }
    }
}
pub fn is_game_surface(surface: u64) -> bool {
    surface != 0 && GAME_SURFACES.lock().map(|g| g.contains(&surface)).unwrap_or(false)
}
/// A create info for one of the game's surfaces.
fn on_game_surface(ci: *const c_void) -> bool {
    let s = if ci.is_null() { 0 } else { safe_read_u64(ci as usize + 0x18).unwrap_or(0) };
    is_game_surface(s)
}

type FnCreate = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
type FnDestroy = unsafe extern "system" fn(usize, u64, *const c_void);

fn note_created(dev: usize, ci: *const c_void, out: *mut u64, via: &'static str) {
    CREATED_N.fetch_add(1, SeqCst);
    if let (false, Ok(mut d)) = (out.is_null(), DESTROYED.lock()) {
        let mut h = [0u8; 8];
        if safe_read(out as usize, &mut h) {
            let v = u64::from_le_bytes(h);
            d.retain(|&x| x != v);
        }
    }
    let streak = FAIL_STREAK.swap(0, Relaxed);
    if streak > 0 {
        log(&format!("FG: a real swap-chain was created again after {streak} failed attempt(s)"));
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut h = [0u8; 8];
        if out.is_null() || !safe_read(out as usize, &mut h) {
            return;
        }
        let handle = u64::from_le_bytes(h);
        if handle == 0 {
            return;
        }
        // VkSwapchainCreateInfoKHR: surface @0x18, oldSwapchain @0x60
        let mut b = [0u8; 0x68];
        let (surface, old, scaling) = if safe_read(ci as usize, &mut b) {
            (
                u64::from_le_bytes(b[0x18..0x20].try_into().unwrap_or_default()),
                u64::from_le_bytes(b[0x60..0x68].try_into().unwrap_or_default()),
                scaling_in_chain(u64::from_le_bytes(b[8..16].try_into().unwrap_or_default())),
            )
        } else {
            (0, 0, None)
        };
        let live = match LIVE.lock() {
            Ok(mut g) => {
                g.retain(|r| r.handle != handle);
                if g.len() < 64 {
                    g.push(Real { handle, dev, surface, old, via, at: crate::ms_since_start() as u64, scaling });
                }
                g.iter().map(|r| r.handle).collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        log(&format!("FG: real swap-chain {handle:#x} created through {via} (surface {surface:#x}, oldSwapchain {old:#x}); real swap-chains alive: {live:x?}"));
    }));
}

/// sTypes of a pNext chain (bounded walk, every read checked).
pub fn pnext_types(first: u64) -> Vec<u32> {
    let mut chain = Vec::new();
    let mut next = first as usize;
    while next != 0 && chain.len() < 8 {
        let mut h = [0u8; 16];
        if !safe_read(next, &mut h) {
            break;
        }
        chain.push(u32::from_le_bytes(h[0..4].try_into().unwrap_or_default()));
        next = u64::from_le_bytes(h[8..16].try_into().unwrap_or_default()) as usize;
    }
    chain
}

/// Real creates that failed in a row (0 after any success). A game that keeps retrying a
/// refused swap-chain would otherwise flood the log: see `log_failure`.
static FAIL_STREAK: AtomicU32 = AtomicU32::new(0);

pub fn fail_streak() -> u32 {
    FAIL_STREAK.load(Relaxed)
}

/// Real creates that succeeded / failed so far (all paths). Around a call to Streamline's
/// vkCreateSwapchainKHR they tell whether Streamline really got a driver swap-chain.
static CREATED_N: AtomicU64 = AtomicU64::new(0);
static FAILED_N: AtomicU64 = AtomicU64::new(0);

pub fn create_counts() -> (u64, u64) {
    (CREATED_N.load(SeqCst), FAILED_N.load(SeqCst))
}

/// Streamline reported success, but between `before` (create_counts) and now a real create
/// failed and none succeeded: its swap-chain has no driver swap-chain under it. Handing it to
/// the game crashes (Steam overlay's vkGetSwapchainImagesKHR dereferenced null on such a handle).
pub fn masked_failure(before: (u64, u64)) -> bool {
    let (c, f) = create_counts();
    f > before.1 && c == before.0
}

/// Whether failure number `n` of a streak is logged in full: the first 8, then every 50th.
pub fn log_failure(n: u32) -> bool {
    n <= 8 || n % 50 == 0
}

/// A real create failed: log what was asked for, so the reason shows in the log. The first
/// failure of a streak (and every 200th) also logs the full swap-chain state.
fn note_failed(ci: *const c_void, r: i32, via: &'static str) {
    FAILED_N.fetch_add(1, SeqCst);
    let n = FAIL_STREAK.fetch_add(1, Relaxed) + 1;
    if n == 1 || n % 200 == 0 {
        log_swapchain_state(&format!("real vkCreateSwapchainKHR failed ({r}), failure {n} in a row"));
    }
    if !log_failure(n) {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut b = [0u8; 0x68];
        if ci.is_null() || !safe_read(ci as usize, &mut b) {
            log(&format!("FG: real vkCreateSwapchainKHR through {via} FAILED ({r}), failure {n} in a row"));
            return;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
        let chain = pnext_types(u64_at(8));
        log(&format!(
            "FG: real vkCreateSwapchainKHR through {via} FAILED ({r} = {}), failure {n} in a row: flags {:#x}, surface {:#x}, images {}, format {}, colour space {}, {}x{}, usage {:#x}, present mode {}, oldSwapchain {:#x}, pNext sTypes {chain:?}",
            vk_result_name(r), u32_at(0x10), u64_at(0x18), u32_at(0x20), u32_at(0x24), u32_at(0x28), u32_at(0x2c), u32_at(0x30), u32_at(0x38), u32_at(0x58), u64_at(0x60)
        ));
    }));
}

/// Names of the VkResults a swap-chain create can return (log only).
pub fn vk_result_name(r: i32) -> &'static str {
    match r {
        0 => "VK_SUCCESS",
        1000001003 => "VK_SUBOPTIMAL_KHR",
        -1 => "VK_ERROR_OUT_OF_HOST_MEMORY",
        -2 => "VK_ERROR_OUT_OF_DEVICE_MEMORY",
        -3 => "VK_ERROR_INITIALIZATION_FAILED",
        -4 => "VK_ERROR_DEVICE_LOST",
        -1000000000 => "VK_ERROR_SURFACE_LOST_KHR",
        -1000000001 => "VK_ERROR_NATIVE_WINDOW_IN_USE_KHR (another swap-chain still holds the window)",
        -1000001004 => "VK_ERROR_OUT_OF_DATE_KHR",
        -1000255000 => "VK_ERROR_FULL_SCREEN_EXCLUSIVE_MODE_LOST_EXT",
        _ => "other",
    }
}

/// Every recorded real swap-chain with its origin (log only).
pub fn describe() -> String {
    let now = crate::ms_since_start() as u64;
    let g = match LIVE.lock() {
        Ok(g) => g.clone(),
        Err(_) => return "(locked)".into(),
    };
    if g.is_empty() {
        return "none".into();
    }
    g.iter()
        .map(|r| format!("{:#x} (through {}, surface {:#x}, oldSwapchain {:#x}, {} ms old)", r.handle, r.via, r.surface, r.old, now.saturating_sub(r.at)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Real swap-chains destroyed lately (handle values: the driver reuses them, so a new create of
/// the same value takes it out again). Lets a destroy through Streamline be skipped when the real
/// swap-chain under the game's handle is already gone (a second destroy would reach the driver).
static DESTROYED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// A real swap-chain was destroyed (by anyone, through a tracked path or by us).
pub fn note_destroyed(handle: u64) {
    if handle == 0 {
        return;
    }
    let known = match LIVE.lock() {
        Ok(mut g) => {
            let n = g.len();
            g.retain(|r| r.handle != handle);
            n != g.len()
        }
        Err(_) => false,
    };
    if known {
        if let Ok(mut d) = DESTROYED.lock() {
            d.retain(|&x| x != handle);
            if d.len() >= 64 {
                d.remove(0);
            }
            d.push(handle);
        }
        log(&format!("FG: real swap-chain {handle:#x} destroyed"));
    }
}

/// The real swap-chain with this handle value was destroyed and not created again since.
pub fn real_destroyed(handle: u64) -> bool {
    handle != 0 && DESTROYED.lock().map(|d| d.contains(&handle)).unwrap_or(false)
}

/// A recorded real swap-chain with this handle value is alive.
pub fn is_live_any(handle: u64) -> bool {
    handle != 0 && LIVE.lock().map(|g| g.iter().any(|r| r.handle == handle)).unwrap_or(false)
}

/// The handle is a recorded real swap-chain of a different surface than `surface`.
pub fn on_other_surface(handle: u64, surface: u64) -> bool {
    LIVE.lock().map(|g| g.iter().any(|r| r.handle == handle && r.surface != 0 && surface != 0 && r.surface != surface)).unwrap_or(false)
}

/// The device is gone: its records are stale (handle values may come back on a new device).
pub fn forget_device(dev: usize) {
    if let Ok(mut g) = LIVE.lock() {
        g.retain(|r| r.dev != dev);
    }
    if let Ok(mut d) = DESTROYED.lock() {
        d.clear();
    }
}

// One wrapper pair per lookup path: each stores the real function that path returned.
macro_rules! pair {
    ($c:ident, $d:ident, $rc:ident, $rd:ident, $via:literal) => {
        static $rc: AtomicUsize = AtomicUsize::new(0);
        static $rd: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn $c(dev: usize, ci: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
            let mut buf = [0u64; 13];
            let mut st = [0u64; 4];
            let ci = if on_game_surface(ci) { keep_old_scaling(ci, &mut buf, &mut st) } else { ci };
            // SAFETY: the real function this lookup path returned (non-zero: the wrapper is only
            // handed out after storing it), the caller's arguments (create info: the caller's, or
            // our copy of it with one struct added in front of its pNext, both alive for the call).
            let r = unsafe { std::mem::transmute::<usize, FnCreate>($rc.load(SeqCst))(dev, ci, al, out) };
            if !on_game_surface(ci) {
                // another window's swap-chain: not ours to track
            } else if r == 0 {
                note_created(dev, ci, out, $via);
            } else {
                note_failed(ci, r, $via);
            }
            r
        }
        unsafe extern "system" fn $d(dev: usize, sc: u64, al: *const c_void) {
            note_destroyed(sc);
            // SAFETY: as above.
            unsafe { std::mem::transmute::<usize, FnDestroy>($rd.load(SeqCst))(dev, sc, al) }
        }
    };
}
pair!(c_dev, d_dev, RC_DEV, RD_DEV, "vkGetDeviceProcAddr");
pair!(c_inst, d_inst, RC_INST, RD_INST, "vkGetInstanceProcAddr");

/// Wraps the result of a non-game lookup (Streamline / FidelityFX asking the real loader).
/// `instance_path` = it came from vkGetInstanceProcAddr. Anything else is returned unchanged.
pub fn wrap_lookup(name: *const c_char, real: usize, instance_path: bool) -> usize {
    if real == 0 || name.is_null() {
        return real;
    }
    catch_unwind(|| {
        // SAFETY: NUL-terminated name from the caller of vkGet*ProcAddr.
        let n = unsafe { CStr::from_ptr(name) }.to_bytes();
        let (slot, wrapper): (&AtomicUsize, usize) = match (n, instance_path) {
            (b"vkCreateSwapchainKHR", false) => (&RC_DEV, c_dev as *const () as usize),
            (b"vkDestroySwapchainKHR", false) => (&RD_DEV, d_dev as *const () as usize),
            (b"vkCreateSwapchainKHR", true) => (&RC_INST, c_inst as *const () as usize),
            (b"vkDestroySwapchainKHR", true) => (&RD_INST, d_inst as *const () as usize),
            (b"vkEnumerateDeviceExtensionProperties", true) => return crate::metering::wrap(real),
            _ => return real,
        };
        // first lookup stores the real function; a later lookup that returns a different one
        // (a second device) gets the real function, untracked
        match slot.compare_exchange(0, real, SeqCst, SeqCst) {
            Ok(_) => wrapper,
            Err(cur) if cur == real => wrapper,
            Err(_) => real,
        }
    })
    .unwrap_or(real)
}

/// For the export wrappers in fsr.rs (FidelityFX's imports).
pub fn note_export_create(dev: usize, ci: *const c_void, out: *mut u64, r: i32) {
    if !on_game_surface(ci) {
        return;
    }
    if r == 0 {
        note_created(dev, ci, out, "vulkan-1 export");
    } else {
        note_failed(ci, r, "vulkan-1 export");
    }
}

/// Destroys every recorded real swap-chain except `keep` (GPU idle first). Called at a backend
/// switch once the old swap-chain is gone, and when a new swap-chain finds the window busy.
/// Returns how many were destroyed.
pub fn destroy_orphans(keep: &[u64], why: &str) -> usize {
    let orphans: Vec<Real> = match LIVE.lock() {
        // only the game's device (records exist only for the game's surfaces, see GAME_SURFACES)
        Ok(g) => {
            let dev = crate::DEVICE.load(SeqCst);
            g.iter().filter(|r| !keep.contains(&r.handle) && (dev == 0 || r.dev == dev)).copied().collect()
        }
        Err(_) => return 0,
    };
    if orphans.is_empty() {
        return 0;
    }
    // a real vkDestroySwapchainKHR: the System32 loader's export (valid for any device), else
    // what the real loader returned to Streamline for this device
    let destroy = [fsr::real_destroy_swapchain(), RD_DEV.load(SeqCst), RD_INST.load(SeqCst)].into_iter().find(|&f| f != 0).unwrap_or(0);
    if destroy == 0 {
        log("FG: real swap-chains still alive but no real vkDestroySwapchainKHR known -> left alone");
        return 0;
    }
    if let Some(v) = gpu::Vk::get() {
        gpu::vk!(v.wait_idle, fn(usize) -> i32, v.dev);
    }
    let now = crate::ms_since_start() as u64;
    for r in &orphans {
        log(&format!(
            "FG: real swap-chain {:#x} is still alive and holds the window ({why}): created {} ms ago through {} (surface {:#x}, oldSwapchain {:#x}) -> destroyed",
            r.handle,
            now.saturating_sub(r.at),
            r.via,
            r.surface,
            r.old
        ));
        note_destroyed(r.handle);
        // SAFETY: real vkDestroySwapchainKHR on a swap-chain the driver created on this device
        // and that no swap-chain user still holds: its game-side handle is gone (destroyed or
        // replaced) and neither Streamline nor FidelityFX destroyed it; the GPU is idle.
        unsafe { std::mem::transmute::<usize, FnDestroy>(destroy)(r.dev, r.handle, std::ptr::null()) };
    }
    orphans.len()
}

/// Whether `handle` is a recorded real swap-chain on `surface`.
pub fn is_live(handle: u64, surface: u64) -> bool {
    LIVE.lock().map(|g| g.iter().any(|r| r.handle == handle && r.surface == surface)).unwrap_or(false)
}

/// Handles of the recorded real swap-chains (log only).
pub fn live_list() -> Vec<u64> {
    LIVE.lock().map(|g| g.iter().map(|r| r.handle).collect()).unwrap_or_default()
}
