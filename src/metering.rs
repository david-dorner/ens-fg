//! Keeps Streamline off Vulkan present metering on RTX 20 / 30 (only with the MFG-Unlocker loaded).
//!
//! sl.dlss_g 2.14.16 uses metering when the driver merely lists VK_NV_present_metering and answers
//! 30 presents with "good" (flipMetering.cpp). It then generates every frame of an interval into a
//! pool of two images. MFG-Unlocker's RTX 20 / 30 route refuses an image that comes twice in one
//! interval (it can prove the order of the presents on DirectX 12 only), so 3x and higher fell back
//! to 2x: PR #2, RTX 3060 Ti. Its own `Rtx30FlipMetering=0` hides the NVAPI route, not this one.
//! Without the extension Streamline paces the frames itself, with one image per generated frame.
//!
//! sl.common and sl.interposer look vkEnumerateDeviceExtensionProperties up through this proxy
//! (fg/realsc.rs `wrap_lookup`). Every other card gets the driver's own function and answer.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

const HIDDEN: &[u8] = b"VK_NV_present_metering";
const VK_INCOMPLETE: i32 = 5;

/// VkExtensionProperties
#[repr(C)]
#[derive(Clone, Copy)]
struct Ext {
    name: [u8; 256],
    version: u32,
}
type FnEnum = unsafe extern "system" fn(usize, *const c_char, *mut u32, *mut Ext) -> i32;

static REAL: AtomicUsize = AtomicUsize::new(0);

/// `real` = what the system loader returned for vkEnumerateDeviceExtensionProperties.
pub fn wrap(real: usize) -> usize {
    if real == 0 || !mfg::active() {
        return real;
    }
    match REAL.compare_exchange(0, real, SeqCst, SeqCst) {
        Ok(_) => hook as *const () as usize,
        Err(cur) if cur == real => hook as *const () as usize,
        Err(_) => real,
    }
}

unsafe extern "system" fn hook(pd: usize, layer: *const c_char, count: *mut u32, props: *mut Ext) -> i32 {
    // SAFETY: the loader's function (stored before this wrapper is handed out).
    let real = unsafe { std::mem::transmute::<usize, FnEnum>(REAL.load(SeqCst)) };
    let ours = layer.is_null() && !count.is_null() && catch_unwind(|| matches!(gpu::family_of_device(pd), gpu::Family::Turing | gpu::Family::Ampere)).unwrap_or(false);
    if ours {
        // SAFETY: the caller's arguments, valid by the Vulkan contract (count checked above).
        if let Some(r) = catch_unwind(|| unsafe { filtered(real, pd, count, props) }).ok().flatten() {
            return r;
        }
    }
    // SAFETY: the caller's own arguments, unchanged.
    unsafe { real(pd, layer, count, props) }
}

/// The two-call enumeration of Vulkan without `HIDDEN`; None = let the caller ask the driver itself.
unsafe fn filtered(real: FnEnum, pd: usize, count: *mut u32, props: *mut Ext) -> Option<i32> {
    let mut n = 0u32;
    // SAFETY: a null array asks for the count only.
    if unsafe { real(pd, std::ptr::null(), &mut n, std::ptr::null_mut()) } != 0 || n == 0 || n > 4096 {
        return None;
    }
    let mut all = vec![Ext { name: [0; 256], version: 0 }; n as usize];
    // SAFETY: `all` has room for the n entries passed in.
    if unsafe { real(pd, std::ptr::null(), &mut n, all.as_mut_ptr()) } != 0 {
        return None;
    }
    all.truncate(n as usize);
    let before = all.len();
    all.retain(|e| e.name.split(|b| *b == 0).next() != Some(HIDDEN));
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, SeqCst) {
        log(&format!("MFG: VK_NV_present_metering listed by the driver={}; hidden from Streamline on RTX 20 / 30 so every generated frame gets its own image", all.len() != before));
    }
    // SAFETY: count is the caller's valid pointer; props, if not null, has room for *count entries.
    unsafe {
        if props.is_null() {
            *count = all.len() as u32;
            return Some(0);
        }
        let k = all.len().min(*count as usize);
        std::ptr::copy_nonoverlapping(all.as_ptr(), props, k);
        *count = k as u32;
        Some(if k < all.len() { VK_INCOMPLETE } else { 0 })
    }
}

pub fn selftest() -> bool {
    fn ext(s: &[u8]) -> Ext {
        let mut e = Ext { name: [0; 256], version: 1 };
        e.name[..s.len()].copy_from_slice(s);
        e
    }
    unsafe extern "system" fn fake(_: usize, _: *const c_char, count: *mut u32, props: *mut Ext) -> i32 {
        let list = [ext(b"VK_KHR_swapchain"), ext(HIDDEN), ext(b"VK_NV_present_metering2"), ext(b"VK_NV_low_latency2")];
        // SAFETY: called by the test below with valid pointers.
        unsafe {
            if props.is_null() {
                *count = list.len() as u32;
                return 0;
            }
            let k = list.len().min(*count as usize);
            std::ptr::copy_nonoverlapping(list.as_ptr(), props, k);
            *count = k as u32;
            if k < list.len() { VK_INCOMPLETE } else { 0 }
        }
    }
    let mut n = 0u32;
    let mut out = [ext(b"untouched"); 4];
    // SAFETY: local buffers of the sizes passed.
    let ok = unsafe {
        let counted = filtered(fake, 0, &mut n, std::ptr::null_mut()) == Some(0) && n == 3;
        let full = filtered(fake, 0, &mut n, out.as_mut_ptr()) == Some(0) && n == 3 && out[1].name.starts_with(b"VK_NV_present_metering2\0") && out[2].name.starts_with(b"VK_NV_low_latency2\0") && out[3].name.starts_with(b"untouched");
        n = 1;
        let short = filtered(fake, 0, &mut n, out.as_mut_ptr()) == Some(VK_INCOMPLETE) && n == 1;
        counted && full && short
    };
    let layout = std::mem::size_of::<Ext>() == 260;
    log(&format!("SELFTEST metering: filter={ok} layout={layout}"));
    ok && layout
}
