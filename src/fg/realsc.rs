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
}

static LIVE: Mutex<Vec<Real>> = Mutex::new(Vec::new());

type FnCreate = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
type FnDestroy = unsafe extern "system" fn(usize, u64, *const c_void);

fn note_created(dev: usize, ci: *const c_void, out: *mut u64, via: &'static str) {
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
        let (surface, old) = if safe_read(ci as usize, &mut b) {
            (u64::from_le_bytes(b[0x18..0x20].try_into().unwrap_or_default()), u64::from_le_bytes(b[0x60..0x68].try_into().unwrap_or_default()))
        } else {
            (0, 0)
        };
        let live = match LIVE.lock() {
            Ok(mut g) => {
                g.retain(|r| r.handle != handle);
                if g.len() < 64 {
                    g.push(Real { handle, dev, surface, old, via, at: crate::ms_since_start() as u64 });
                }
                g.iter().map(|r| r.handle).collect::<Vec<_>>()
            }
            Err(_) => return,
        };
        log(&format!("FG: real swap-chain {handle:#x} created through {via} (surface {surface:#x}, oldSwapchain {old:#x}); real swap-chains alive: {live:x?}"));
    }));
}

/// A real create failed: log what was asked for, so the reason shows in the log.
fn note_failed(ci: *const c_void, r: i32, via: &'static str) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let mut b = [0u8; 0x68];
        if ci.is_null() || !safe_read(ci as usize, &mut b) {
            log(&format!("FG: real vkCreateSwapchainKHR through {via} FAILED ({r})"));
            return;
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap_or_default());
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
        // pNext chain: sType of each struct (bounded walk, every read checked)
        let mut chain = Vec::new();
        let mut next = u64_at(8) as usize;
        while next != 0 && chain.len() < 8 {
            let mut h = [0u8; 16];
            if !safe_read(next, &mut h) {
                break;
            }
            chain.push(u32::from_le_bytes(h[0..4].try_into().unwrap_or_default()));
            next = u64::from_le_bytes(h[8..16].try_into().unwrap_or_default()) as usize;
        }
        log(&format!(
            "FG: real vkCreateSwapchainKHR through {via} FAILED ({r}): flags {:#x}, surface {:#x}, images {}, format {}, colour space {}, {}x{}, usage {:#x}, present mode {}, oldSwapchain {:#x}, pNext sTypes {chain:?}",
            u32_at(0x10), u64_at(0x18), u32_at(0x20), u32_at(0x24), u32_at(0x28), u32_at(0x2c), u32_at(0x30), u32_at(0x38), u32_at(0x58), u64_at(0x60)
        ));
    }));
}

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
        log(&format!("FG: real swap-chain {handle:#x} destroyed"));
    }
}

// One wrapper pair per lookup path: each stores the real function that path returned.
macro_rules! pair {
    ($c:ident, $d:ident, $rc:ident, $rd:ident, $via:literal) => {
        static $rc: AtomicUsize = AtomicUsize::new(0);
        static $rd: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "system" fn $c(dev: usize, ci: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
            // SAFETY: the real function this lookup path returned (non-zero: the wrapper is only
            // handed out after storing it), the caller's own arguments.
            let r = unsafe { std::mem::transmute::<usize, FnCreate>($rc.load(SeqCst))(dev, ci, al, out) };
            if r == 0 {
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
        Ok(g) => g.iter().filter(|r| !keep.contains(&r.handle)).copied().collect(),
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
