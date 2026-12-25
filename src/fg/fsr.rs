//! AMD FidelityFX Frame Generation (FidelityFX SDK 2.4.0, Vulkan, signed AMD DLLs shipped in the
//! mod folder) as the second frame-generation backend, for graphics cards without DLSS Frame
//! Generation (GeForce RTX 20/30, AMD Radeon, Intel Arc).
//!
//! FidelityFX frame generation on Vulkan replaces the swap-chain, so:
//!  * vkCreateDevice: two extra queues (present + image acquire) are requested, because the
//!    FidelityFX swap-chain needs queues of its own (`plan_queues`, called by lib.rs).
//!  * while FSR is selected the game's swap-chain is created by FidelityFX instead of Streamline.
//!    Switching DLSS <-> FSR: vkAcquireNextImageKHR returns VK_SUBOPTIMAL_KHR once, the game then
//!    re-creates its swap-chain by itself (verified at 0x140fae035: SUBOPTIMAL sets the recreate
//!    flag [rdi+0xcc]) and the new one is made by the other backend. The old swap-chain is
//!    destroyed by us first (a window can only have one), the game's later destroy is ignored.
//!  * per frame, at present: the game's motion vectors are converted to a format FidelityFX
//!    reads (R16G16_SNORM -> R16G16_SFLOAT, shaders/mv_convert.comp), the "prepare" pass runs
//!    with depth / motion vectors / camera in a command buffer of our own on the game's queue,
//!    frame generation is configured (hud-less colour from hud.rs in HDR, so the HUD is not
//!    interpolated), then FidelityFX presents.
//!
//! Every failure switches FSR off for the session: the next swap-chain re-creation gives the game
//! a normal Streamline swap-chain again. Nothing here may take the game down.
use super::gpu::{self, vk, Desc, Ring, Vk};
use super::*;

const DLL_LOADER: &str = "amd_fidelityfx_loader_vk.dll";
const DLL_FG: &str = "amd_fidelityfx_framegeneration_vk.dll";
pub const FILES: [&str; 2] = [DLL_LOADER, DLL_FG];

// ------------------------------------------------------------------ FidelityFX API (ffx_api.h)
const T_SC_CREATE: u64 = 0x0004_0001;
const T_SC_FUNCS: u64 = 0x0004_0005;
const T_SC_VERSION: u64 = 0x0004_000a;
const SC_VERSION: u32 = 4 << 22; // FFX_FRAMEGENERATION_SWAPCHAIN_VK_VERSION 4.0.0
const T_FG_CREATE: u64 = 0x0002_0001;
const T_FG_CONFIGURE: u64 = 0x0002_0002;
const T_FG_HUDLESS: u64 = 0x0002_0009;
const T_FG_PREPARE_V2: u64 = 0x0002_000c;
const T_FG_VERSION: u64 = 0x0002_000e;
const FG_VERSION: u32 = (4 << 22) | 2; // FFX_FRAMEGENERATION_VERSION 4.0.2
const T_BACKEND_VK: u64 = 0x0100_0003;
const FG_DEPTH_INVERTED: u32 = 1 << 3;
const FG_DEPTH_INFINITE: u32 = 1 << 4;
const FG_HDR: u32 = 1 << 5;
const RES_TEXTURE2D: u32 = 2;
const USAGE_UAV: u32 = 1 << 1;
const USAGE_DEPTH: u32 = 1 << 2;
const STATE_UAV: u32 = 1 << 1;
const STATE_READ: u32 = (1 << 2) | (1 << 3); // compute + pixel read
const SF_R16G16_FLOAT: u32 = 18;
const SF_R32_FLOAT: u32 = 28;

#[repr(C)]
struct Header {
    ty: u64,
    next: *const Header,
}
const fn hdr(ty: u64, next: *const Header) -> Header {
    Header { ty, next }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ResDesc {
    ty: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    mips: u32,
    flags: u32,
    usage: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FfxRes {
    resource: u64,
    desc: ResDesc,
    state: u32,
}
fn tex(image: u64, format: u32, w: u32, h: u32, usage: u32, state: u32) -> FfxRes {
    FfxRes { resource: image, desc: ResDesc { ty: RES_TEXTURE2D, format, width: w, height: h, depth: 1, mips: 1, flags: 0, usage }, state }
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct QueueInfo {
    queue: usize,
    family: u32,
    submit: usize,
}
#[repr(C)]
struct ScCreate {
    h: Header,
    pd: usize,
    dev: usize,
    swapchain: *mut u64,
    alloc: usize,
    ci: [u64; 13], // VkSwapchainCreateInfoKHR (0x68 bytes)
    game: QueueInfo,
    async_compute: QueueInfo,
    present: QueueInfo,
    acquire: QueueInfo,
}
#[repr(C)]
struct Version {
    h: Header,
    version: u32,
}
#[repr(C)]
#[derive(Default)]
struct Funcs {
    create: usize,
    destroy: usize,
    get_images: usize,
    acquire: usize,
    present: usize,
    set_hdr: usize,
    last_count: usize,
}
#[repr(C)]
struct FuncsQuery {
    h: Header,
    f: Funcs,
}
#[repr(C)]
struct Backend {
    h: Header,
    dev: usize,
    pd: usize,
    gdpa: usize,
}
#[repr(C)]
struct Hudless {
    h: Header,
    format: u32,
}
#[repr(C)]
struct FgCreate {
    h: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    bb_format: u32,
}
type FgCallback = unsafe extern "C" fn(*mut Header, *mut c_void) -> u32;
#[repr(C)]
struct FgConfigure {
    h: Header,
    swapchain: usize,
    present_cb: usize,
    present_ctx: usize,
    fg_cb: Option<FgCallback>,
    fg_ctx: usize,
    enabled: bool,
    allow_async: bool,
    hudless: FfxRes,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame_id: u64,
}
#[repr(C)]
struct PrepareV2 {
    h: Header,
    frame_id: u64,
    flags: u32,
    cmd: usize,
    render: [u32; 2],
    jitter: [f32; 2],
    mv_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: FfxRes,
    mv: FfxRes,
    pos: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    fwd: [f32; 3],
}
// layouts checked against the C headers (MSVC x64)
const _: () = {
    assert!(std::mem::size_of::<FfxRes>() == 48);
    assert!(std::mem::offset_of!(ScCreate, ci) == 0x30);
    assert!(std::mem::offset_of!(ScCreate, game) == 0x98);
    assert!(std::mem::size_of::<ScCreate>() == 0x98 + 4 * 24);
    assert!(std::mem::offset_of!(FgConfigure, enabled) == 56);
    assert!(std::mem::offset_of!(FgConfigure, hudless) == 64);
    assert!(std::mem::offset_of!(FgConfigure, flags) == 112);
    assert!(std::mem::offset_of!(FgConfigure, rect) == 120);
    assert!(std::mem::offset_of!(FgConfigure, frame_id) == 136);
    assert!(std::mem::offset_of!(PrepareV2, cmd) == 32);
    assert!(std::mem::offset_of!(PrepareV2, frame_ms) == 64);
    assert!(std::mem::offset_of!(PrepareV2, reset) == 68);
    assert!(std::mem::offset_of!(PrepareV2, depth) == 88);
    assert!(std::mem::offset_of!(PrepareV2, pos) == 184);
    assert!(std::mem::offset_of!(FgCreate, bb_format) == 36);
};

type FnCreate = unsafe extern "C" fn(*mut usize, *mut Header, usize) -> u32;
type FnDestroy = unsafe extern "C" fn(*mut usize, usize) -> u32;
type FnConfigure = unsafe extern "C" fn(*mut usize, *const Header) -> u32;
type FnQuery = unsafe extern "C" fn(*mut usize, *mut Header) -> u32;
type FnDispatch = unsafe extern "C" fn(*mut usize, *const Header) -> u32;
struct Ffx {
    create: FnCreate,
    destroy: FnDestroy,
    configure: FnConfigure,
    query: FnQuery,
    dispatch: FnDispatch,
}
static FFX: OnceLock<Option<Ffx>> = OnceLock::new();

// ------------------------------------------------------------------ FidelityFX Vulkan call recorder
// The FidelityFX DLLs import vulkan-1.dll, i.e. our forwarded exports. While we create the
// FidelityFX swap-chain (REC on this thread) the calls that can fail are recorded, so the log
// says exactly which step failed; swap-chains it created and did not destroy are cleaned up by us.
// The wrappers are transparent for every other caller and every other time.
thread_local! { static REC: Cell<bool> = const { Cell::new(false) }; }
static REC_LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// real swap-chains created by FidelityFX during the recorded call and not destroyed since
static REC_LIVE: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static R_CREATE_SC: AtomicUsize = AtomicUsize::new(0);
static R_DESTROY_SC: AtomicUsize = AtomicUsize::new(0);
static R_GET_IMAGES: AtomicUsize = AtomicUsize::new(0);
static R_CREATE_SEM: AtomicUsize = AtomicUsize::new(0);
static R_CREATE_IMG: AtomicUsize = AtomicUsize::new(0);
static R_ALLOC_MEM: AtomicUsize = AtomicUsize::new(0);
static R_SURF_SUPPORT: AtomicUsize = AtomicUsize::new(0);
static R_QFP: AtomicUsize = AtomicUsize::new(0);

fn recording() -> bool {
    REC.try_with(|r| r.get()).unwrap_or(false)
}
fn rec(line: impl FnOnce() -> String) {
    if recording() {
        let _ = catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Ok(mut g) = REC_LINES.lock() {
                if g.len() < 64 {
                    g.push(line());
                }
            }
        }));
    }
}
/// The real swap-chain that holds the window right now: FidelityFX's next real create takes the
/// window over from it (as oldSwapchain). 0 = none.
static HAND_OVER: AtomicU64 = AtomicU64::new(0);
pub fn hand_over(swapchain: u64) {
    HAND_OVER.store(swapchain, SeqCst);
}
/// Clears the hand-over; true if FidelityFX's real create used it (that swap-chain is then
/// retired, even if the create failed, and must not be handed over again).
pub fn hand_over_used() -> bool {
    HAND_OVER.swap(0, SeqCst) == 0
}

/// VkSwapchainPresentScalingCreateInfoKHR/EXT sType (swap-chain maintenance 1)
const ST_PRESENT_SCALING: u32 = 1_000_275_004;
/// The game's present-scaling struct (0x20 bytes, pNext cleared) for FidelityFX's next real
/// create. FidelityFX refuses create-info extensions, but without this one a swap-chain smaller
/// than the screen (fullscreen at a lower resolution) is shown unscaled in the top-left corner,
/// so it is added back to FidelityFX's own real vkCreateSwapchainKHR (x_create_sc).
static SCALING: Mutex<Option<[u64; 4]>> = Mutex::new(None);

/// Remembers the present-scaling struct of the game's create-info chain `first` (or none).
fn set_scaling_from_chain(first: u64) {
    let mut found = None;
    let mut p = first as usize;
    for _ in 0..8 {
        let mut s = [0u64; 4];
        // SAFETY: s is 0x20 bytes; safe_read validates the source range.
        let b = unsafe { std::slice::from_raw_parts_mut(s.as_mut_ptr() as *mut u8, 0x20) };
        if p == 0 || !safe_read(p, &mut b[..0x1c]) {
            break;
        }
        let next = s[1] as usize;
        if s[0] as u32 == ST_PRESENT_SCALING {
            s[1] = 0;
            s[3] &= 0xffff_ffff; // presentGravityY; the rest is padding
            found = Some(s);
            break;
        }
        p = next;
    }
    if let Ok(mut g) = SCALING.lock() {
        *g = found;
    }
}

unsafe extern "system" fn x_create_sc(dev: usize, ci: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // VkSwapchainCreateInfoKHR is 0x68 bytes: sType @0, pNext @8, oldSwapchain @0x60
    let mut copy = [0u64; 13];
    let mut used = ci;
    // lives until the real call returns (the copy may point to it)
    let mut scaling = SCALING.lock().ok().and_then(|mut g| g.take());
    if HAND_OVER.load(SeqCst) != 0 || scaling.is_some() {
        // SAFETY: copy is 0x68 bytes; safe_read validates the source range.
        let bytes = unsafe { std::slice::from_raw_parts_mut(copy.as_mut_ptr() as *mut u8, 0x68) };
        if safe_read(ci as usize, bytes) && copy[0] as u32 == 1000001000 {
            if copy[12] == 0 && HAND_OVER.load(SeqCst) != 0 {
                copy[12] = HAND_OVER.swap(0, SeqCst);
            }
            if let Some(s) = scaling.as_mut() {
                if !super::realsc::pnext_types(copy[1]).contains(&ST_PRESENT_SCALING) {
                    s[1] = copy[1];
                    copy[1] = s.as_ptr() as u64;
                    log(&format!(
                        "FSR: the game's present scaling (behaviour {:#x}, gravity {:#x}/{:#x}) added to FidelityFX's real swap-chain",
                        s[2] & 0xffff_ffff,
                        s[2] >> 32,
                        s[3] & 0xffff_ffff
                    ));
                }
            }
            used = copy.as_ptr() as *const c_void;
        }
    }
    // an oldSwapchain with present scaling: the new one keeps it (realsc::keep_old_scaling)
    let mut copy2 = [0u64; 13];
    let mut st = [0u64; 4];
    let used = super::realsc::keep_old_scaling(used, &mut copy2, &mut st);
    // SAFETY: the real System32 function (stored before this wrapper was installed); `used` is
    // the caller's struct or our full copy of it (copy / copy2, with st), which outlive the call.
    let r = unsafe { std::mem::transmute::<usize, F>(R_CREATE_SC.load(SeqCst))(dev, used, al, out) };
    super::realsc::note_export_create(dev, used, out, r);
    if recording() {
        let mut h = 0u64;
        let _ = safe_read(out as usize, bytemuck_u64(&mut h));
        if r == 0 && h != 0 {
            if let Ok(mut g) = REC_LIVE.lock() {
                g.push(h);
            }
        }
        rec(|| format!("vkCreateSwapchainKHR (real swap-chain) -> {r}, handle {h:#x}"));
    }
    r
}
// ---- window hand-over from a FidelityFX swap-chain
// Destroying a swap-chain and then creating the next one WITHOUT oldSwapchain can leave the
// window busy for good (VK_ERROR_NATIVE_WINDOW_IN_USE_KHR on every later create, e.g. after a
// switch to windowed mode while FSR FG was on). So when the game drops a FidelityFX swap-chain,
// FidelityFX's destroy of its REAL swap-chain is held back (`teardown_keep_window`); the next
// swap-chain, FidelityFX or Streamline, takes the window over from it as oldSwapchain and it is
// destroyed right after (fg.rs). Device / surface destroy flush it first.
static KEEP_REAL: AtomicBool = AtomicBool::new(false);
static RETIRED: Mutex<Option<(usize, u64)>> = Mutex::new(None);

/// `teardown`, but the real swap-chain under the FidelityFX one stays alive (see above).
pub fn teardown_keep_window(dev: usize, why: &str) {
    KEEP_REAL.store(true, SeqCst);
    teardown(dev, why);
    KEEP_REAL.store(false, SeqCst);
}

/// The held-back real swap-chain handle (0 = none; log only, never waits).
pub fn retired_handle() -> String {
    match RETIRED.try_lock() {
        Ok(g) => g.map(|(_, sc)| format!("{sc:#x}")).unwrap_or_else(|| "none".into()),
        Err(_) => "(busy)".into(),
    }
}

/// The held-back real swap-chain (device, handle), if any; the caller now owns it.
pub fn take_retired() -> Option<(usize, u64)> {
    RETIRED.lock().ok().and_then(|mut g| g.take())
}

/// Destroys a real swap-chain with the System32 loader's function.
pub fn destroy_real(dev: usize, sc: u64, why: &str) {
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    let d = R_DESTROY_SC.load(SeqCst);
    if sc == 0 || d == 0 {
        return;
    }
    if let Some(v) = Vk::get() {
        vk!(v.wait_idle, fn(usize) -> i32, v.dev);
    }
    super::realsc::note_destroyed(sc);
    // SAFETY: real vkDestroySwapchainKHR on a real swap-chain FidelityFX created and gave up
    // (its own destroy was held back); nobody presents to it; GPU idle.
    unsafe { std::mem::transmute::<usize, F>(d)(dev, sc, std::ptr::null()) };
    log(&format!("FSR: real swap-chain {sc:#x} of the old FidelityFX swap-chain destroyed ({why})"));
}

/// Destroys the held-back real swap-chain, if any (device / surface going away).
pub fn flush_retired(why: &str) {
    if let Some((dev, sc)) = take_retired() {
        destroy_real(dev, sc, why);
    }
}

unsafe extern "system" fn x_destroy_sc(dev: usize, sc: u64, al: *const c_void) {
    type F = unsafe extern "system" fn(usize, u64, *const c_void);
    if sc != 0 && KEEP_REAL.load(SeqCst) {
        if let Ok(mut g) = RETIRED.lock() {
            if g.is_none() {
                *g = Some((dev, sc));
                log(&format!("FSR: real swap-chain {sc:#x} kept alive: the next swap-chain takes the window over from it"));
                return;
            }
        }
    }
    super::realsc::note_destroyed(sc);
    if sc != 0 {
        if let Ok(mut g) = REC_LIVE.lock() {
            g.retain(|&x| x != sc);
        }
    }
    rec(|| format!("vkDestroySwapchainKHR {sc:#x}"));
    // SAFETY: as above.
    unsafe { std::mem::transmute::<usize, F>(R_DESTROY_SC.load(SeqCst))(dev, sc, al) }
}
unsafe extern "system" fn x_get_images(dev: usize, sc: u64, n: *mut u32, imgs: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
    // SAFETY: as above.
    let r = unsafe { std::mem::transmute::<usize, F>(R_GET_IMAGES.load(SeqCst))(dev, sc, n, imgs) };
    if recording() {
        let mut c = [0u8; 4];
        let _ = safe_read(n as usize, &mut c);
        rec(|| format!("vkGetSwapchainImagesKHR {sc:#x} -> {r}, count {}", u32::from_le_bytes(c)));
    }
    r
}
unsafe extern "system" fn x_create_sem(dev: usize, ci: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: as above.
    let r = unsafe { std::mem::transmute::<usize, F>(R_CREATE_SEM.load(SeqCst))(dev, ci, al, out) };
    if r != 0 {
        rec(|| format!("vkCreateSemaphore -> {r}"));
    }
    r
}
unsafe extern "system" fn x_create_img(dev: usize, ci: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: as above.
    let r = unsafe { std::mem::transmute::<usize, F>(R_CREATE_IMG.load(SeqCst))(dev, ci, al, out) };
    if r != 0 {
        rec(|| format!("vkCreateImage -> {r}"));
    }
    r
}
unsafe extern "system" fn x_alloc_mem(dev: usize, ai: *const c_void, al: *const c_void, out: *mut u64) -> i32 {
    type F = unsafe extern "system" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: as above.
    let r = unsafe { std::mem::transmute::<usize, F>(R_ALLOC_MEM.load(SeqCst))(dev, ai, al, out) };
    if r != 0 {
        rec(|| format!("vkAllocateMemory -> {r}"));
    }
    r
}
unsafe extern "system" fn x_surf_support(pd: usize, fam: u32, surf: u64, out: *mut u32) -> i32 {
    type F = unsafe extern "system" fn(usize, u32, u64, *mut u32) -> i32;
    // SAFETY: as above.
    let r = unsafe { std::mem::transmute::<usize, F>(R_SURF_SUPPORT.load(SeqCst))(pd, fam, surf, out) };
    if recording() {
        let mut c = [0u8; 4];
        let _ = safe_read(out as usize, &mut c);
        rec(|| format!("vkGetPhysicalDeviceSurfaceSupportKHR family {fam} -> {r}, supported {}", u32::from_le_bytes(c)));
    }
    r
}
unsafe extern "system" fn x_qfp(pd: usize, n: *mut u32, props: *mut c_void) {
    type F = unsafe extern "system" fn(usize, *mut u32, *mut c_void);
    // SAFETY: as above.
    unsafe { std::mem::transmute::<usize, F>(R_QFP.load(SeqCst))(pd, n, props) };
    if recording() && props.is_null() {
        let mut c = [0u8; 4];
        let _ = safe_read(n as usize, &mut c);
        rec(|| format!("queue families: {}", u32::from_le_bytes(c)));
    }
}
fn bytemuck_u64(v: &mut u64) -> &mut [u8] {
    // SAFETY: u64 is 8 plain bytes.
    unsafe { std::slice::from_raw_parts_mut(v as *mut u64 as *mut u8, 8) }
}
/// Installs the recorder (once, before the FidelityFX DLLs are loaded). A name whose real
/// function cannot be found is simply not wrapped.
fn install_recorder() {
    let list: [(&std::ffi::CStr, &AtomicUsize, usize); 8] = [
        (c"vkCreateSwapchainKHR", &R_CREATE_SC, x_create_sc as *const () as usize),
        (c"vkDestroySwapchainKHR", &R_DESTROY_SC, x_destroy_sc as *const () as usize),
        (c"vkGetSwapchainImagesKHR", &R_GET_IMAGES, x_get_images as *const () as usize),
        (c"vkCreateSemaphore", &R_CREATE_SEM, x_create_sem as *const () as usize),
        (c"vkCreateImage", &R_CREATE_IMG, x_create_img as *const () as usize),
        (c"vkAllocateMemory", &R_ALLOC_MEM, x_alloc_mem as *const () as usize),
        (c"vkGetPhysicalDeviceSurfaceSupportKHR", &R_SURF_SUPPORT, x_surf_support as *const () as usize),
        (c"vkGetPhysicalDeviceQueueFamilyProperties", &R_QFP, x_qfp as *const () as usize),
    ];
    let mut n = 0;
    for (name, slot, wrapper) in list {
        let real = crate::export_real(name);
        if real != 0 {
            slot.store(real, SeqCst);
            if crate::set_export(name, wrapper) {
                n += 1;
            }
        }
    }
    log(&format!("FSR: Vulkan call recorder installed ({n}/8)"));
}

/// The System32 loader's vkDestroySwapchainKHR export (0 if the recorder is not installed).
pub fn real_destroy_swapchain() -> usize {
    R_DESTROY_SC.load(SeqCst)
}

/// Real System32 vkGetSwapchainImagesKHR count of a swap-chain (bypasses Streamline). None = the
/// function is unknown here.
pub fn native_image_count(dev: usize, sc: u64) -> Option<(i32, u32)> {
    let mut f = R_GET_IMAGES.load(SeqCst);
    if f == 0 {
        f = crate::export_real(c"vkGetSwapchainImagesKHR");
    }
    if f == 0 || sc == 0 {
        return None;
    }
    type F = unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
    let mut n = 0u32;
    // SAFETY: real loader function; count query only (null image array).
    let r = unsafe { std::mem::transmute::<usize, F>(f)(dev, sc, &mut n, std::ptr::null_mut()) };
    Some((r, n))
}

fn ffx() -> Option<&'static Ffx> {
    FFX.get_or_init(|| {
        let dir = &dirs().1;
        let (ld, fg) = (dir.join(DLL_LOADER), dir.join(DLL_FG));
        if !ld.exists() || !fg.exists() {
            log("FSR: FidelityFX DLLs missing in the mod folder -> FSR frame generation unavailable");
            return None;
        }
        install_recorder();
        // provider first, by full path: the loader then finds the already loaded module when it
        // asks for it by name (it would not search our folder by itself)
        // SAFETY: absolute, NUL-terminated paths; signed AMD DLLs from our own folder.
        let m_fg = unsafe { LoadLibraryW(wide(&fg).as_ptr()) };
        let m = if m_fg.is_null() { std::ptr::null_mut() } else { unsafe { LoadLibraryW(wide(&ld).as_ptr()) } };
        let p = |n: &str| proc(m, n);
        let (c, d, cf, q, ds) = (p("ffxCreateContext"), p("ffxDestroyContext"), p("ffxConfigure"), p("ffxQuery"), p("ffxDispatch"));
        log(&format!("FSR: FidelityFX loaded (provider {m_fg:?}, loader {m:?}): create={c:#x} destroy={d:#x} configure={cf:#x} query={q:#x} dispatch={ds:#x}"));
        if [c, d, cf, q, ds].contains(&0) {
            return None;
        }
        // SAFETY: documented ffx_api.h exports with exactly these signatures.
        Some(unsafe {
            Ffx {
                create: std::mem::transmute::<usize, FnCreate>(c),
                destroy: std::mem::transmute::<usize, FnDestroy>(d),
                configure: std::mem::transmute::<usize, FnConfigure>(cf),
                query: std::mem::transmute::<usize, FnQuery>(q),
                dispatch: std::mem::transmute::<usize, FnDispatch>(ds),
            }
        })
    })
    .as_ref()
}

// ------------------------------------------------------------------ session state
static FAILED: AtomicBool = AtomicBool::new(false);
static ERRORS: AtomicU32 = AtomicU32::new(0);
/// queue + family of the two queues added at device creation (0 / u32::MAX = none)
static PRESENT_Q: AtomicUsize = AtomicUsize::new(0);
static PRESENT_FAM: AtomicU32 = AtomicU32::new(u32::MAX);
static ACQ_Q: AtomicUsize = AtomicUsize::new(0);
static ACQ_FAM: AtomicU32 = AtomicU32::new(u32::MAX);
/// queue the game presents on (the "game queue" FidelityFX submits its work to)
static GAME_QUEUE: AtomicUsize = AtomicUsize::new(0);
/// every queue the game fetched -> its family
static QUEUE_FAMS: Mutex<Vec<(usize, u32)>> = Mutex::new(Vec::new());
/// generation wanted this frame (selected + the game delivers inputs), set by pre_present
static GENERATE: AtomicBool = AtomicBool::new(false);
/// frames shown for the last game frame (overlay)
static SHOWN: AtomicU32 = AtomicU32::new(0);
/// the FidelityFX swap-chain handle while one exists (lock-free owner check)
static CHAIN_HANDLE: AtomicU64 = AtomicU64::new(0);
/// FG context for the frame generation callback (0 while none)
static FG_CTX: AtomicUsize = AtomicUsize::new(0);
/// hud.rs: frame number (hud::FRAME_NO) the hud-less image was last written + the image
pub static HUD_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
pub static HUD_IMAGE: AtomicU64 = AtomicU64::new(0);

pub fn fail(why: &str) {
    if !FAILED.swap(true, SeqCst) {
        log(&format!("FSR: switched off for this session: {why} (the game gets a normal swap-chain again at its next re-creation)"));
    }
}
pub fn failed() -> bool {
    FAILED.load(Relaxed)
}
fn note_error(what: &str, r: impl std::fmt::Display) {
    let n = ERRORS.fetch_add(1, Relaxed) + 1;
    if n <= 10 || n % 500 == 0 {
        log(&format!("FSR: {what} -> {r} (error #{n})"));
    }
    if n >= 100 {
        fail("too many FidelityFX errors");
    }
}

/// FSR can be offered in the menu (extra queues exist, FidelityFX loaded, not failed).
pub fn available() -> bool {
    !failed() && PRESENT_Q.load(Relaxed) != 0 && ACQ_Q.load(Relaxed) != 0 && ffx().is_some() && super::orig(super::W_DESTROY_SWAPCHAIN) != 0
}
/// A FidelityFX swap-chain can be made right now (game queue known).
fn can_make_chain() -> bool {
    available() && game_queue_family().is_some()
}
fn game_queue_family() -> Option<u32> {
    let q = GAME_QUEUE.load(Relaxed);
    if q == 0 {
        return None;
    }
    QUEUE_FAMS.lock().ok()?.iter().find(|(qq, _)| *qq == q).map(|(_, f)| *f)
}
/// The current swap-chain is ours (FidelityFX).
pub fn active() -> bool {
    CHAIN_HANDLE.load(Relaxed) != 0
}
/// The FidelityFX swap-chain handle (0 = none; log only).
pub fn chain_handle() -> u64 {
    CHAIN_HANDLE.load(Relaxed)
}
pub fn owns(sc: u64) -> bool {
    sc != 0 && CHAIN_HANDLE.load(Relaxed) == sc
}
/// Should the game's swap-chain be a FidelityFX one? (`backend` = effective requested backend)
pub fn want_chain(backend: u32) -> bool {
    if failed() {
        return false;
    }
    match backend {
        2 => can_make_chain(),
        1 => false,
        _ => active(), // off: keep whatever exists
    }
}
pub fn set_generate(on: bool) {
    GENERATE.store(on, Relaxed);
}
pub fn shown() -> Option<u32> {
    match SHOWN.load(Relaxed) {
        0 => None,
        n => Some(n),
    }
}

// ------------------------------------------------------------------ queues (vkCreateDevice)
pub struct QueuePlan {
    /// VkDeviceCreateInfo copy (0x48 bytes) pointing at `infos`
    pub ci: Vec<u64>,
    _infos: Vec<u64>,
    _prios: Vec<Vec<f32>>,
    present: (u32, u32),
    acquire: (u32, u32),
}

/// Adds a present queue and an image-acquire queue to the game's device create info. None =
/// leave the create info as it is (FSR then stays unavailable).
pub fn plan_queues(pd: usize, ci: usize) -> Option<QueuePlan> {
    if !super::cfg().fsr || FILES.iter().any(|f| !dirs().1.join(f).exists()) {
        log("FSR: not offered (fsr=0 or FidelityFX DLLs missing) -> no extra queues");
        return None;
    }
    let s = sys()?;
    let mut c = [0u64; 9];
    // SAFETY: c is 0x48 bytes; safe_read validates the source range.
    let cb = unsafe { std::slice::from_raw_parts_mut(c.as_mut_ptr() as *mut u8, 0x48) };
    if !safe_read(ci, cb) || u32::from_le_bytes(cb[0..4].try_into().ok()?) != 3 {
        return None;
    }
    let n = u32::from_le_bytes(cb[0x14..0x18].try_into().ok()?) as usize;
    let arr = u64::from_le_bytes(cb[0x18..0x20].try_into().ok()?) as usize;
    if n == 0 || n > 32 || arr == 0 {
        return None;
    }
    // the game's VkDeviceQueueCreateInfo entries (0x28 bytes): family @0x14, count @0x18, prios @0x20
    let mut entries: Vec<[u8; 0x28]> = Vec::new();
    for i in 0..n {
        let mut e = [0u8; 0x28];
        if !safe_read(arr + i * 0x28, &mut e) {
            return None;
        }
        entries.push(e);
    }
    let fam_of = |e: &[u8; 0x28]| u32::from_le_bytes(e[0x14..0x18].try_into().unwrap_or_default());
    let cnt_of = |e: &[u8; 0x28]| u32::from_le_bytes(e[0x18..0x1c].try_into().unwrap_or_default());
    let flags_of = |e: &[u8; 0x28]| u32::from_le_bytes(e[0x10..0x14].try_into().unwrap_or_default());
    // queue families (VkQueueFamilyProperties: 24 bytes, flags @0, count @4)
    let fprops = proc(s.module, "vkGetPhysicalDeviceQueueFamilyProperties");
    let fpresent = proc(s.module, "vkGetPhysicalDeviceWin32PresentationSupportKHR");
    if fprops == 0 || fpresent == 0 {
        return None;
    }
    let mut nf = 0u32;
    vk!(fprops, fn(usize, *mut u32, *mut u8), pd, &mut nf, std::ptr::null_mut());
    let nf = nf.min(16);
    let mut props = vec![0u8; 24 * nf as usize];
    let mut nf2 = nf;
    vk!(fprops, fn(usize, *mut u32, *mut u8), pd, &mut nf2, props.as_mut_ptr());
    let fams: Vec<(u32, u32, bool)> = (0..nf2.min(nf) as usize)
        .map(|f| {
            let flags = u32::from_le_bytes(props[f * 24..f * 24 + 4].try_into().unwrap_or_default());
            let count = u32::from_le_bytes(props[f * 24 + 4..f * 24 + 8].try_into().unwrap_or_default());
            let present = vk!(fpresent, fn(usize, u32) -> u32, pd, f as u32) != 0;
            (flags, count, present)
        })
        .collect();
    let used = |f: u32| entries.iter().filter(|e| fam_of(e) == f).map(cnt_of).sum::<u32>();
    let mut spare: Vec<i64> = fams
        .iter()
        .enumerate()
        .map(|(f, (_, count, _))| *count as i64 - used(f as u32) as i64 - if *count >= 8 { 2 } else { 0 })
        .collect();
    let desc: Vec<String> = fams.iter().enumerate().map(|(f, (fl, c, p))| format!("#{f} flags={fl:#x} queues={c} present={p} game={}", used(f as u32))).collect();
    log(&format!("FSR: queue families: {}", desc.join(", ")));
    let pick = |spare: &Vec<i64>, want: &dyn Fn(u32, bool) -> bool| (0..fams.len()).find(|&f| spare[f] >= 1 && want(fams[f].0, fams[f].2));
    // present: a graphics family that can present, else a compute family that can present
    let present = pick(&spare, &|fl, p| p && fl & 1 != 0).or_else(|| pick(&spare, &|fl, p| p && fl & 2 != 0))?;
    spare[present] -= 1;
    // image acquire: no capability needed; prefer a family the game does not render on
    let acquire = pick(&spare, &|fl, _| fl & 1 == 0 && fl & 2 != 0).or_else(|| pick(&spare, &|fl, _| fl & 3 == 0 && fl & 4 != 0)).or_else(|| pick(&spare, &|_, _| true))?;
    // build the new queue create infos: add to the family's flags==0 entry, or append one
    let mut prios: Vec<Vec<f32>> = Vec::new();
    let mut infos: Vec<[u8; 0x28]> = entries.clone();
    let index_of = |fam: u32, infos: &mut Vec<[u8; 0x28]>, prios: &mut Vec<Vec<f32>>| -> Option<u32> {
        match infos.iter().position(|e| fam_of(e) == fam && flags_of(e) == 0) {
            Some(i) => {
                let old = cnt_of(&infos[i]);
                let p_old = u64::from_le_bytes(infos[i][0x20..0x28].try_into().ok()?) as usize;
                let mut p = vec![0f32; old as usize];
                // SAFETY: p is `old` f32s; safe_read validates the source range.
                let pb = unsafe { std::slice::from_raw_parts_mut(p.as_mut_ptr() as *mut u8, old as usize * 4) };
                if old > 0 && !safe_read(p_old, pb) {
                    return None;
                }
                p.push(1.0);
                infos[i][0x18..0x1c].copy_from_slice(&(old + 1).to_le_bytes());
                infos[i][0x20..0x28].copy_from_slice(&(p.as_ptr() as u64).to_le_bytes());
                prios.push(p);
                Some(old)
            }
            None => {
                let p = vec![1.0f32];
                let mut e = [0u8; 0x28];
                e[0..4].copy_from_slice(&2u32.to_le_bytes());
                e[0x14..0x18].copy_from_slice(&fam.to_le_bytes());
                e[0x18..0x1c].copy_from_slice(&1u32.to_le_bytes());
                e[0x20..0x28].copy_from_slice(&(p.as_ptr() as u64).to_le_bytes());
                infos.push(e);
                prios.push(p);
                Some(0)
            }
        }
    };
    let pi = index_of(present as u32, &mut infos, &mut prios)?;
    let ai = index_of(acquire as u32, &mut infos, &mut prios)?;
    // u64 storage keeps the 8-byte alignment Vulkan expects
    let mut ib = vec![0u64; infos.len() * 5];
    for (k, e) in infos.iter().enumerate() {
        for j in 0..5 {
            ib[k * 5 + j] = u64::from_le_bytes(e[j * 8..j * 8 + 8].try_into().ok()?);
        }
    }
    let mut new_ci = c.to_vec();
    // queueCreateInfoCount @0x14 (high half of word 2), pQueueCreateInfos @0x18 (word 3)
    new_ci[2] = (new_ci[2] & 0xffff_ffff) | ((infos.len() as u64) << 32);
    new_ci[3] = ib.as_ptr() as u64;
    log(&format!("FSR: adding queues for the FidelityFX swap-chain: present = family {present} #{pi}, image acquire = family {acquire} #{ai}"));
    Some(QueuePlan { ci: new_ci, _infos: ib, _prios: prios, present: (present as u32, pi), acquire: (acquire as u32, ai) })
}

/// After the device was created with the plan: fetch our two queues.
pub fn device_created(dev: usize, plan: &QueuePlan) {
    let gq = crate::sys_gdpa(dev, c"vkGetDeviceQueue".as_ptr());
    if gq == 0 {
        return;
    }
    let mut p = 0usize;
    let mut a = 0usize;
    vk!(gq, fn(usize, u32, u32, *mut usize), dev, plan.present.0, plan.present.1, &mut p);
    vk!(gq, fn(usize, u32, u32, *mut usize), dev, plan.acquire.0, plan.acquire.1, &mut a);
    log(&format!("FSR: extra queues: present {p:#x} (family {}), image acquire {a:#x} (family {})", plan.present.0, plan.acquire.0));
    if p != 0 && a != 0 && p != a {
        PRESENT_FAM.store(plan.present.0, SeqCst);
        ACQ_FAM.store(plan.acquire.0, SeqCst);
        PRESENT_Q.store(p, SeqCst);
        ACQ_Q.store(a, SeqCst);
    }
}

/// vkGetDeviceQueue(2) wrapper: remember the family of every queue the game uses.
pub fn note_queue(queue: usize, family: u32) {
    if queue == 0 {
        return;
    }
    if let Ok(mut g) = QUEUE_FAMS.lock() {
        if !g.iter().any(|(q, _)| *q == queue) && g.len() < 64 {
            g.push((queue, family));
        }
    }
}
/// Called for every present with the game's queue.
pub fn note_present_queue(queue: usize) {
    let old = GAME_QUEUE.swap(queue, Relaxed);
    if old != queue && old != 0 {
        log(&format!("FSR: the game presents on another queue now ({old:#x} -> {queue:#x})"));
        if active() {
            fail("the game changed its present queue");
        }
    }
}

// ------------------------------------------------------------------ the FidelityFX swap-chain
struct Chain {
    handle: u64,
    sc_ctx: usize,
    fg_ctx: usize,
    f: Funcs,
    w: u32,
    h: u32,
    hudless: bool,
    /// swap-chain VkFormat (the hud-less image must have it)
    fmt: u32,
    frame_id: u64,
    last_count: u64,
    last_present: Option<std::time::Instant>,
    gen_logged: u32,
}
static CHAIN: Mutex<Option<Chain>> = Mutex::new(None);

/// FidelityFX surface format of a swap-chain VkFormat (0 = not supported).
pub(super) fn surface_format(vkfmt: u32) -> u32 {
    match vkfmt {
        37 => 10, // R8G8B8A8_UNORM
        43 => 12, // R8G8B8A8_SRGB
        44 => 14, // B8G8R8A8_UNORM
        50 => 15, // B8G8R8A8_SRGB
        64 => 17, // A2B10G10R10_UNORM -> R10G10B10A2_UNORM
        97 => 4,  // R16G16B16A16_SFLOAT
        _ => 0,
    }
}

/// Creates the FidelityFX swap-chain + frame generation context. `ci` = the game's create info
/// (oldSwapchain already 0). None = could not (FSR is then switched off; caller falls back).
pub fn create_chain(dev: usize, ci: &[u64; 13]) -> Option<u64> {
    let r = catch_unwind(|| create_chain_inner(dev, ci));
    match r {
        Ok(Some(h)) => Some(h),
        Ok(None) => {
            fail("the FidelityFX swap-chain could not be created");
            None
        }
        Err(_) => {
            fail("panic while creating the FidelityFX swap-chain (caught)");
            None
        }
    }
}

fn create_chain_inner(dev: usize, ci: &[u64; 13]) -> Option<u64> {
    let f = ffx()?;
    let s = sys()?;
    let gq = GAME_QUEUE.load(SeqCst);
    let gfam = game_queue_family()?;
    let pd = PHYS_DEV.load(SeqCst);
    // FidelityFX's swap-chain takes no create-info extensions: it fails on the game's
    // VkSwapchainLatencyCreateInfoNV (own Reflex; reflex.rs keeps those calls away from it, the
    // mod runs Reflex then), wherever it sits in the chain, e.g. behind
    // VkSwapchainPresentScalingCreateInfoEXT. The whole chain is left out; present() drops the
    // present-time pNext as well. Logged below as "game pNext".
    // Exception: the present-scaling struct goes to the driver's real create (x_create_sc).
    let game_chain = ci[1];
    let mut ci = *ci;
    ci[1] = 0;
    // SAFETY: ci is 0x68 bytes of plain data.
    let cib = unsafe { std::slice::from_raw_parts(ci.as_ptr() as *const u8, 0x68) };
    let u = |o: usize| u32::from_le_bytes(cib[o..o + 4].try_into().unwrap_or_default());
    let (fmt, cs, w, h) = (u(0x24), u(0x28), u(0x2c), u(0x30));
    let bb = surface_format(fmt);
    if bb == 0 || w == 0 || h == 0 {
        log(&format!("FSR: swap-chain format {fmt} / size {w}x{h} not supported"));
        return None;
    }
    let mut sc = 0u64;
    let ver = Version { h: hdr(T_SC_VERSION, std::ptr::null()), version: SC_VERSION };
    let mut desc = ScCreate {
        h: hdr(T_SC_CREATE, &ver.h),
        pd,
        dev,
        swapchain: &mut sc,
        alloc: 0,
        ci,
        game: QueueInfo { queue: gq, family: gfam, submit: 0 },
        async_compute: QueueInfo::default(),
        present: QueueInfo { queue: PRESENT_Q.load(SeqCst), family: PRESENT_FAM.load(SeqCst), submit: 0 },
        acquire: QueueInfo { queue: ACQ_Q.load(SeqCst), family: ACQ_FAM.load(SeqCst), submit: 0 },
    };
    // what the game asked for (FidelityFX gets none of it, see above)
    let mut chain = Vec::new();
    let mut p = game_chain as usize;
    while p != 0 && chain.len() < 8 {
        let mut b = [0u8; 16];
        if !safe_read(p, &mut b) {
            chain.push("unreadable".to_string());
            break;
        }
        chain.push(u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()).to_string());
        p = u64::from_le_bytes(b[8..16].try_into().unwrap_or_default()) as usize;
    }
    log(&format!(
        "FSR: creating the FidelityFX swap-chain: flags {:#x}, minImageCount {}, usage {:#x}, sharing {}, present mode {}, game pNext [{}] (left out), present queue {:#x} (family {}), acquire queue {:#x} (family {})",
        u(0x10), u(0x20), u(0x38), u(0x3c), u(0x58), chain.join(","),
        desc.present.queue, desc.present.family, desc.acquire.queue, desc.acquire.family
    ));
    if let Ok(mut g) = REC_LINES.lock() {
        g.clear();
    }
    if let Ok(mut g) = REC_LIVE.lock() {
        g.clear();
    }
    let mut sc_ctx = 0usize;
    set_scaling_from_chain(game_chain);
    let _ = REC.try_with(|r| r.set(true));
    // SAFETY: documented ffxCreateContext; desc + chained version struct live on our stack.
    let r = in_sl(|| unsafe { (f.create)(&mut sc_ctx, &mut desc.h, 0) });
    let _ = REC.try_with(|r| r.set(false));
    // only for this create (normally taken by it already)
    if let Ok(mut g) = SCALING.lock() {
        *g = None;
    }
    let lines = REC_LINES.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
    // ffx_api.h return codes
    let rname = match r {
        0 => "OK",
        1 => "ERROR",
        2 => "ERROR_UNKNOWN_DESCTYPE",
        3 => "ERROR_RUNTIME_ERROR",
        4 => "NO_PROVIDER",
        5 => "ERROR_MEMORY",
        6 => "ERROR_PARAMETER",
        _ => "other",
    };
    log(&format!("FSR: swap-chain context -> {r} {rname} (ctx {sc_ctx:#x}, swap-chain {sc:#x}, {w}x{h} format {fmt} colour space {cs}, game queue {gq:#x} family {gfam})"));
    if r != 0 || sc_ctx == 0 || sc == 0 {
        for l in &lines {
            log(&format!("FSR:   FidelityFX Vulkan call: {l}"));
        }
        // a real swap-chain FidelityFX left behind holds the window: the first one is handed over
        // to the fallback (its oldSwapchain, see take_retired), any other one is destroyed
        let left = REC_LIVE.lock().map(|mut g| std::mem::take(&mut *g)).unwrap_or_default();
        for h in left {
            if let Ok(mut g) = RETIRED.lock() {
                if g.is_none() {
                    *g = Some((dev, h));
                    log(&format!("FSR: the real swap-chain {h:#x} FidelityFX left behind is kept: the fallback takes the window over from it"));
                    continue;
                }
            }
            log(&format!("FSR: destroying the real swap-chain {h:#x} FidelityFX left behind"));
            type FD = unsafe extern "system" fn(usize, u64, *const c_void);
            let d = R_DESTROY_SC.load(SeqCst);
            super::realsc::note_destroyed(h);
            if d != 0 {
                // SAFETY: real System32 vkDestroySwapchainKHR on a swap-chain FidelityFX created
                // on this device and no longer owns (its create failed).
                unsafe { std::mem::transmute::<usize, FD>(d)(dev, h, std::ptr::null()) };
            }
        }
        return None;
    }
    if let Ok(mut g) = REC_LIVE.lock() {
        g.clear();
    }
    let mut q = FuncsQuery { h: hdr(T_SC_FUNCS, std::ptr::null()), f: Funcs::default() };
    // SAFETY: documented ffxQuery on the context just created.
    let rq = in_sl(|| unsafe { (f.query)(&mut sc_ctx, &mut q.h) });
    let fs = q.f;
    if rq != 0 || [fs.destroy, fs.get_images, fs.acquire, fs.present].contains(&0) {
        log(&format!("FSR: swap-chain functions query -> {rq} ({:#x} {:#x} {:#x} {:#x})", fs.destroy, fs.get_images, fs.acquire, fs.present));
        let mut c = sc_ctx;
        // its real swap-chain already took the window over: kept for the fallback (KEEP_REAL)
        KEEP_REAL.store(true, SeqCst);
        // SAFETY: context created above; the swap-chain is destroyed through its own function.
        unsafe { (f.destroy)(&mut c, 0) };
        if fs.destroy != 0 {
            vk!(fs.destroy, fn(usize, u64, usize, usize), dev, sc, 0, 0);
        }
        KEEP_REAL.store(false, SeqCst);
        return None;
    }
    // frame generation context
    let hdr_cs = matches!(cs, 1000104002 | 1000104008); // extended sRGB linear / HDR10 ST2084
    // hud-less colour: HDR from the game's composite pass (hud.rs replay), SDR copied before the
    // game's first UI pass; same format as the swap-chain either way
    let hudless = !super::hud::disabled() && (fmt == 64 || (cs == 0 && surface_format(fmt) != 0));
    let hud = Hudless { h: hdr(T_FG_HUDLESS, std::ptr::null()), format: surface_format(fmt) };
    let backend = Backend { h: hdr(T_BACKEND_VK, if hudless { &hud.h } else { std::ptr::null() }), dev, pd, gdpa: s.gdpa };
    let fver = Version { h: hdr(T_FG_VERSION, &backend.h), version: FG_VERSION };
    let mut fdesc = FgCreate {
        h: hdr(T_FG_CREATE, &fver.h),
        flags: FG_DEPTH_INVERTED | FG_DEPTH_INFINITE | if hdr_cs { FG_HDR } else { 0 },
        display: [w, h],
        max_render: [w, h],
        bb_format: bb,
    };
    let mut fg_ctx = 0usize;
    // SAFETY: documented ffxCreateContext; the chained structs live on our stack.
    let r = in_sl(|| unsafe { (f.create)(&mut fg_ctx, &mut fdesc.h, 0) });
    log(&format!("FSR: frame generation context -> {r} (ctx {fg_ctx:#x}, HDR={hdr_cs}, hud-less={hudless})"));
    if r != 0 || fg_ctx == 0 {
        let mut c = sc_ctx;
        // its real swap-chain already took the window over: kept for the fallback (KEEP_REAL)
        KEEP_REAL.store(true, SeqCst);
        // SAFETY: as above.
        unsafe { (f.destroy)(&mut c, 0) };
        vk!(fs.destroy, fn(usize, u64, usize, usize), dev, sc, 0, 0);
        KEEP_REAL.store(false, SeqCst);
        return None;
    }
    FG_CTX.store(fg_ctx, SeqCst);
    let set_hdr_fn = fs.set_hdr;
    if let Ok(mut g) = CHAIN.lock() {
        *g = Some(Chain { handle: sc, sc_ctx, fg_ctx, f: fs, w, h, hudless, fmt, frame_id: 0, last_count: 0, last_present: None, gen_logged: 0 });
    }
    CHAIN_HANDLE.store(sc, SeqCst);
    ERRORS.store(0, SeqCst);
    if hdr_cs && set_hdr_fn != 0 {
        let (meta, from_game) = hdr_meta_for_new_chain();
        let lum = |o: usize| f32::from_le_bytes(meta[o..o + 4].try_into().unwrap_or_default());
        let one = sc;
        vk!(set_hdr_fn, fn(usize, u32, *const u64, *const u8), dev, 1, &one, meta.as_ptr());
        log(&format!(
            "FSR: HDR metadata applied to the FidelityFX swap-chain ({}: max {} nits, min {} nits)",
            if from_game { "the game's" } else { "HDR10 default, the game set none yet" },
            lum(0x30),
            lum(0x34)
        ));
    }
    log("FSR: FidelityFX swap-chain active");
    Some(sc)
}

fn configure(f: &Ffx, c: &Chain, enabled: bool, hudless: FfxRes) -> u32 {
    let cfg = FgConfigure {
        h: hdr(T_FG_CONFIGURE, std::ptr::null()),
        swapchain: c.handle as usize,
        present_cb: 0,
        present_ctx: 0,
        fg_cb: Some(fg_callback),
        fg_ctx: 0,
        enabled,
        allow_async: false,
        hudless,
        flags: 0,
        only_generated: false,
        rect: [0, 0, c.w as i32, c.h as i32],
        frame_id: c.frame_id,
    };
    let mut ctx = c.fg_ctx;
    // SAFETY: documented ffxConfigure on our live FG context; struct on our stack.
    in_sl(|| unsafe { (f.configure)(&mut ctx, &cfg.h) })
}

/// FidelityFX asks us to dispatch frame generation (inside its present): forward to the context.
unsafe extern "C" fn fg_callback(params: *mut Header, _ctx: *mut c_void) -> u32 {
    catch_unwind(|| {
        let mut ctx = FG_CTX.load(SeqCst);
        match (ffx(), ctx != 0 && !params.is_null()) {
            // SAFETY: FidelityFX's own dispatch description, forwarded unchanged to our context.
            (Some(f), true) => in_sl(|| unsafe { (f.dispatch)(&mut ctx, params) }),
            _ => 1,
        }
    })
    .unwrap_or(1)
}

/// Destroys the FidelityFX swap-chain and contexts (the game's swap-chain is gone afterwards).
pub fn teardown(dev: usize, why: &str) {
    let _ = catch_unwind(|| {
        let Some(c) = CHAIN.lock().ok().and_then(|mut g| g.take()) else { return };
        CHAIN_HANDLE.store(0, SeqCst);
        log(&format!("FSR: destroying the FidelityFX swap-chain ({why})"));
        let Some(f) = ffx() else { return };
        // stop generation first: waits for queued presents and ends the presenter thread
        let _ = configure(f, &c, false, FfxRes::default());
        if let Some(v) = Vk::get() {
            vk!(v.wait_idle, fn(usize) -> i32, v.dev);
        }
        FG_CTX.store(0, SeqCst);
        let mut fc = c.fg_ctx;
        let mut sc = c.sc_ctx;
        // SAFETY: our contexts, destroyed once, frame generation first (FidelityFX order).
        let (a, b) = in_sl(|| unsafe { ((f.destroy)(&mut fc, 0), (f.destroy)(&mut sc, 0)) });
        vk!(c.f.destroy, fn(usize, u64, usize, usize), dev, c.handle, 0, 0);
        log(&format!("FSR: contexts destroyed ({a}/{b}), swap-chain destroyed"));
        SHOWN.store(0, Relaxed);
    });
}

// ------------------------------------------------------------------ replacement functions
pub fn get_images(dev: usize, sc: u64, count: *mut u32, images: *mut u64) -> Option<i32> {
    let g = CHAIN.lock().ok()?;
    let c = g.as_ref().filter(|c| c.handle == sc)?;
    Some(vk!(c.f.get_images, fn(usize, u64, *mut u32, *mut u64) -> i32, dev, sc, count, images))
}
pub fn acquire(dev: usize, sc: u64, timeout: u64, sem: u64, fence: u64, idx: *mut u32) -> Option<i32> {
    let f = CHAIN.lock().ok()?.as_ref().filter(|c| c.handle == sc).map(|c| c.f.acquire)?;
    // not under the lock: acquire may block until an image is free
    let r = vk!(f, fn(usize, u64, u64, u64, u64, *mut u32) -> i32, dev, sc, timeout, sem, fence, idx);
    // FidelityFX can report SURFACE_LOST for its own reasons; the game re-creates its swap-chain
    // on OUT_OF_DATE, while SURFACE_LOST would make it rebuild the whole surface
    Some(if r == -1_000_000_000 { VK_ERROR_OUT_OF_DATE_KHR } else { r })
}
/// The game's last VkHdrMetadataEXT (0x40 bytes), whichever swap-chain it was set on.
static HDR_META: Mutex<Option<[u8; 0x40]>> = Mutex::new(None);

/// Keeps a copy of the game's HDR metadata (fg.rs w_set_hdr, every call).
pub fn remember_hdr(meta: *const c_void) {
    let mut b = [0u8; 0x40];
    if safe_read(meta as usize, &mut b) && u32::from_le_bytes(b[0..4].try_into().unwrap_or_default()) == 1000105000 {
        b[8..16].copy_from_slice(&[0u8; 8]); // pNext: not ours to keep
        if let Ok(mut g) = HDR_META.lock() {
            *g = Some(b);
        }
    }
}

/// HDR metadata for a new FidelityFX swap-chain: the game's, else HDR10 defaults (BT.2020,
/// 1000 nits). FidelityFX starts with max luminance 0, and its HUD restore in generated frames
/// divides by it: without metadata every generated frame loses the HUD.
fn hdr_meta_for_new_chain() -> ([u8; 0x40], bool) {
    if let Some(b) = HDR_META.lock().ok().and_then(|g| *g) {
        return (b, true);
    }
    let mut b = [0u8; 0x40];
    b[0..4].copy_from_slice(&1000105000u32.to_le_bytes());
    let f = [0.708f32, 0.292, 0.170, 0.797, 0.131, 0.046, 0.3127, 0.3290, 1000.0, 0.001, 1000.0, 400.0];
    for (i, v) in f.iter().enumerate() {
        b[16 + i * 4..20 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    (b, false)
}

pub fn set_hdr(dev: usize, sc: u64, meta: *const c_void) -> bool {
    let Some(f) = CHAIN.lock().ok().and_then(|g| g.as_ref().filter(|c| c.handle == sc).map(|c| c.f.set_hdr)) else { return false };
    if f != 0 {
        vk!(f, fn(usize, u32, *const u64, *const c_void), dev, 1, &sc, meta);
    }
    true
}

// ------------------------------------------------------------------ per frame
struct FrameInput {
    inp: Inputs,
    depth_fmt: u32,
    depth_layout: u32,
    mv_layout: u32,
}
static INPUT: Mutex<Option<FrameInput>> = Mutex::new(None);

/// The game destroyed this image or view: a stashed input that uses it must never be used.
pub fn forget_texture(handle: u64) {
    if let Ok(mut g) = INPUT.lock() {
        if g.as_ref().is_some_and(|f| [f.inp.depth.img, f.inp.depth.view, f.inp.mv.img, f.inp.mv.view].contains(&handle)) {
            *g = None;
        }
    }
}

/// This frame's inputs (from the upscaler hook, consumed at present).
pub fn stash(inp: Inputs, depth_fmt: u32, depth_layout: u32, mv_layout: u32) {
    if let Ok(mut g) = INPUT.lock() {
        *g = Some(FrameInput { inp, depth_fmt, depth_layout, mv_layout });
    }
}

struct Gpu {
    pipe: gpu::Pipe,
    sampler: u64,
    ring: Ring,
    family: u32,
    mv: gpu::Img,
}
static GPU: Mutex<Option<Gpu>> = Mutex::new(None);
static MV_SPV: &[u8] = include_bytes!("../../shaders/mv_convert.spv");

fn gpu_for(v: &Vk, family: u32) -> Option<std::sync::MutexGuard<'static, Option<Gpu>>> {
    let mut g = GPU.lock().ok()?;
    if g.as_ref().map(|x| x.family != family).unwrap_or(true) {
        if g.is_some() {
            return None; // family changed: never expected (note_present_queue fails FSR first)
        }
        let made = || {
            let pipe = gpu::compute_pipeline(v, "FSR motion vectors", MV_SPV, &[gpu::DT_COMBINED, gpu::DT_STORAGE_IMAGE], 0, 8)?;
            let sampler = gpu::make_sampler(v)?;
            Some((pipe, sampler, gpu::make_ring(v, family, 8)?))
        };
        let Some((pipe, sampler, ring)) = made() else {
            // not tried again every frame: each try would build (and lose) the first parts again
            fail("its GPU objects cannot be created");
            return None;
        };
        *g = Some(Gpu { pipe, sampler, ring, family, mv: gpu::Img::default() });
    }
    Some(g)
}

/// Records + submits the motion-vector conversion and FidelityFX's prepare pass on the game's
/// queue, waiting the present's semaphores. Returns the semaphore present must wait on instead.
fn prepare(f: &Ffx, c: &Chain, queue: usize, family: u32, fi: &FrameInput, wait: &[u64], frame_ms: f32) -> Option<u64> {
    let v = Vk::get()?;
    let inp = &fi.inp;
    let cam = inp.cam?;
    // the context was created with max render size = display size (Render Scale <= 100 %)
    if inp.rw > c.w || inp.rh > c.h {
        static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            log(&format!("FSR: render size {}x{} is larger than the display {}x{} (Render Scale above 100 %) -> no frame generation", inp.rw, inp.rh, c.w, c.h));
        }
        return None;
    }
    let state_of = |layout: u32| match layout {
        5 => Some(STATE_READ),
        1 => Some(STATE_UAV),
        _ => None,
    };
    let depth_state = state_of(fi.depth_layout)?;
    state_of(fi.mv_layout)?;
    let (depth_ffx_fmt, depth_usage) = match fi.depth_fmt {
        100 => (SF_R32_FLOAT, 0),          // R32_SFLOAT (the game's resolved depth)
        126 => (SF_R32_FLOAT, USAGE_DEPTH), // D32_SFLOAT
        _ => return None,
    };
    // the motion-vector image could not be created (video memory full): retried every 600 frames
    static MV_RETRY_AT: AtomicU64 = AtomicU64::new(0);
    static MV_FAILS: AtomicU32 = AtomicU32::new(0);
    let frame_no = super::hud::FRAME_NO.load(Relaxed);
    if frame_no < MV_RETRY_AT.load(Relaxed) {
        return None;
    }
    let mut g = gpu_for(v, family)?;
    let gp = g.as_mut()?;
    let (mw, mh) = (inp.mv.w, inp.mv.h);
    if gp.mv.w != mw || gp.mv.h != mh {
        // size changed: wait until our older command buffers are done before freeing
        if gp.mv.image != 0 {
            if !gp.ring.drain(v) {
                return None;
            }
            gpu::free_image(v, gp.mv);
            gp.mv = gpu::Img::default();
        }
        // R16G16_SFLOAT, STORAGE | SAMPLED
        let Some(mv) = gpu::make_image(v, mw, mh, 83, 0x08 | 0x04) else {
            MV_RETRY_AT.store(frame_no + 600, Relaxed);
            if MV_FAILS.fetch_add(1, Relaxed) + 1 >= 3 {
                fail("its motion-vector image cannot be created");
            }
            return None;
        };
        gp.mv = mv;
        MV_FAILS.store(0, Relaxed);
        log(&format!("FSR: motion-vector image {mw}x{mh} R16G16_SFLOAT created"));
    }
    let (i, cmd) = gp.ring.begin(v)?;
    let mv = gp.mv;
    // the game's frame (depth, motion vectors) finished writing before we read it
    gpu::barrier(v, cmd, mv.image, 0, 1, 0, gpu::A_SHADER_WRITE, gpu::ST_ALL, gpu::ST_COMPUTE, Some((gpu::A_MEM_WRITE, gpu::A_SHADER_READ | gpu::A_MEM_READ)));
    let set = gp.pipe.sets[gp.pipe.next % gp.pipe.sets.len()];
    gp.pipe.next += 1;
    gpu::write_set(v, set, &[Desc::Image(0, gpu::DT_COMBINED, gp.sampler, inp.mv.view, fi.mv_layout), Desc::Image(1, gpu::DT_STORAGE_IMAGE, 0, mv.view, 1)]);
    vk!(v.bind_pipeline, fn(usize, u32, u64), cmd, 1, gp.pipe.pipe);
    vk!(v.bind_sets, fn(usize, u32, u64, u32, u32, *const u64, u32, usize), cmd, 1, gp.pipe.layout, 0, 1, &set, 0, 0);
    vk!(v.dispatch, fn(usize, u32, u32, u32), cmd, mw.div_ceil(8), mh.div_ceil(8), 1);
    gpu::barrier(v, cmd, mv.image, 1, 5, gpu::A_SHADER_WRITE, gpu::A_SHADER_READ, gpu::ST_COMPUTE, gpu::ST_COMPUTE, None);
    const K: f64 = 1.0 / 4294967296.0;
    let ax = super::axes(cam.q);
    let v3 = |a: [f64; 3]| [a[0] as f32, a[1] as f32, a[2] as f32];
    let p = PrepareV2 {
        h: hdr(T_FG_PREPARE_V2, std::ptr::null()),
        frame_id: c.frame_id,
        flags: 0,
        cmd,
        render: [inp.rw, inp.rh],
        jitter: inp.jitter,
        mv_scale: [inp.rw as f32, inp.rh as f32],
        frame_ms,
        reset: inp.reset,
        near: cam.near,
        far: cam.far,
        fov: cam.fov,
        meters: 1.0,
        depth: tex(inp.depth.img, depth_ffx_fmt, inp.depth.w, inp.depth.h, depth_usage, depth_state),
        mv: tex(mv.image, SF_R16G16_FLOAT, mw, mh, USAGE_UAV, STATE_READ),
        pos: [(cam.pos[0] as f64 * K) as f32, (cam.pos[1] as f64 * K) as f32, (cam.pos[2] as f64 * K) as f32],
        up: v3(ax[1]),
        right: v3(ax[0]),
        fwd: v3(ax[2]),
    };
    let mut ctx = c.fg_ctx;
    // SAFETY: documented ffxDispatch on our live FG context, recording into our command buffer.
    let r = in_sl(|| unsafe { (f.dispatch)(&mut ctx, &p.h) });
    // whatever was recorded must be submitted to keep the semaphores consistent
    let rs = gp.ring.submit(v, i, queue, wait, true);
    if rs != 0 {
        note_error("vkQueueSubmit (prepare)", rs);
        return None;
    }
    if r != 0 {
        note_error("ffxDispatch(prepare)", r);
    }
    // the prepare result is only valid if it succeeded; the semaphore is valid either way
    Some(gp.ring.sems[i] | if r == 0 { 0 } else { 1u64 << 63 })
}

/// vkQueuePresentKHR for our swap-chain. None = `sc` is not ours.
pub fn present(queue: usize, info: *const c_void, sc: u64) -> Option<i32> {
    let f = ffx()?;
    let mut g = CHAIN.lock().ok()?;
    let c = g.as_mut().filter(|c| c.handle == sc)?;
    // VkPresentInfoKHR (0x40): pNext @8, waitSemaphoreCount @0x10, pWaitSemaphores @0x18,
    // swapchainCount @0x20. FidelityFX does not support pNext (present ids): dropped.
    let mut pi = [0u64; 8];
    // SAFETY: pi is 0x40 bytes; safe_read validates the source range.
    let pb = unsafe { std::slice::from_raw_parts_mut(pi.as_mut_ptr() as *mut u8, 0x40) };
    if !safe_read(info as usize, pb) {
        return Some(-3); // VK_ERROR_INITIALIZATION_FAILED: unreadable present info (never expected)
    }
    // what FidelityFX does not get (logged once): a present fence (1000275001) would never be
    // signalled
    static PNEXT_LOGGED: AtomicBool = AtomicBool::new(false);
    if pi[1] != 0 && !PNEXT_LOGGED.swap(true, Relaxed) {
        let types = super::realsc::pnext_types(pi[1]);
        log(&format!(
            "FSR: the game's present pNext {types:?} is left out (FidelityFX does not take it){}",
            if types.contains(&1_000_275_001) { " - WARNING: it includes a present fence" } else { "" }
        ));
    }
    pi[1] = 0;
    let nwait = (pi[2] & 0xffff_ffff) as usize;
    let mut wait = vec![0u64; nwait.min(16)];
    for (k, w) in wait.iter_mut().enumerate() {
        *w = safe_read_u64(pi[3] as usize + k * 8).unwrap_or(0);
    }
    let now = std::time::Instant::now();
    let frame_ms = c.last_present.map(|t| now.duration_since(t).as_secs_f32() * 1000.0).unwrap_or(16.7).clamp(1.0, 200.0);
    c.last_present = Some(now);
    c.frame_id += 1;
    let fam = game_queue_family();
    let input = INPUT.lock().ok().and_then(|mut g| g.take());
    // (more than 16 wait semaphores never happens; we would not wait all of them, so no prepare)
    let want = GENERATE.load(Relaxed) && queue == GAME_QUEUE.load(Relaxed) && !failed() && nwait <= 16;
    let mut generate = false;
    let mut our_sem = 0u64;
    if let (true, Some(fi), Some(fam)) = (want, input.as_ref(), fam) {
        if let Some(s) = catch_unwind(AssertUnwindSafe(|| prepare(f, c, queue, fam, fi, &wait, frame_ms))).ok().flatten() {
            our_sem = s & !(1u64 << 63);
            generate = s >> 63 == 0;
        }
    }
    // hud-less colour: only if hud.rs wrote it for this very frame, in this swap-chain's format
    // (HDR: left in GENERAL by a compute pass; SDR: SHADER_READ_ONLY after a copy, read-only)
    let hfmt = super::hud::HUD_FMT.load(Relaxed);
    let hudless = if c.hudless && generate && hfmt == c.fmt && HUD_FRAME.load(Relaxed) == super::hud::FRAME_NO.load(Relaxed) {
        if super::hud::HUD_LAYOUT.load(Relaxed) == 1 {
            tex(HUD_IMAGE.load(Relaxed), surface_format(hfmt), c.w, c.h, USAGE_UAV, STATE_UAV)
        } else {
            tex(HUD_IMAGE.load(Relaxed), surface_format(hfmt), c.w, c.h, 0, STATE_READ)
        }
    } else {
        FfxRes::default()
    };
    // every switch of frameGenerationEnabled makes FidelityFX wait for the GPU: count them
    static LAST_GEN: AtomicBool = AtomicBool::new(false);
    static FLIPS: AtomicU32 = AtomicU32::new(0);
    if LAST_GEN.swap(generate, Relaxed) != generate {
        FLIPS.fetch_add(1, Relaxed);
    }
    if c.frame_id % 3600 == 0 {
        let n = FLIPS.swap(0, Relaxed);
        if n > 0 {
            log(&format!("FSR: frame generation switched on/off {n} time(s) in the last 3600 frames"));
        }
    }
    let rc = configure(f, c, generate, hudless);
    if rc != 0 {
        note_error("ffxConfigure(frame generation)", rc);
    }
    if generate && c.gen_logged < 3 {
        c.gen_logged += 1;
        log(&format!("FSR: generating (frame {}, render {}x{}, hud-less {})", c.frame_id, input.as_ref().map(|i| i.inp.rw).unwrap_or(0), input.as_ref().map(|i| i.inp.rh).unwrap_or(0), hudless.resource != 0));
    }
    let sem_arr = [our_sem];
    if our_sem != 0 {
        pi[2] = (pi[2] & !0xffff_ffff) | 1;
        pi[3] = sem_arr.as_ptr() as u64;
    }
    let r = vk!(c.f.present, fn(usize, *const u64) -> i32, queue, pi.as_ptr());
    // VkPresentInfoKHR pResults @0x38 (one per swap-chain): FidelityFX never fills it
    let (count, results) = ((pi[4] & 0xffff_ffff) as usize, pi[7] as usize);
    if results != 0 && count > 0 && count <= 16 && crate::writable(results, count * 4) {
        for k in 0..count {
            // SAFETY: the game's pResults array, checked writable for `count` VkResults.
            unsafe { ((results + k * 4) as *mut i32).write_unaligned(r) };
        }
    }
    if c.f.last_count != 0 {
        let n = vk!(c.f.last_count, fn(u64) -> u64, sc);
        SHOWN.store((n.saturating_sub(c.last_count)).min(8) as u32, Relaxed);
        c.last_count = n;
    }
    Some(r)
}

pub fn selftest() -> bool {
    let ok = surface_format(64) == 17 && surface_format(44) == 14 && surface_format(1) == 0 && FG_VERSION == 0x0100_0002 && SC_VERSION == 0x0100_0000;
    // with the AMD DLLs in the folder: they must load and export the whole API
    let present = FILES.iter().all(|f| dirs().1.join(f).exists());
    let loads = !present || ffx().is_some();
    log(&format!("SELFTEST fsr: ids/formats={ok} dlls present={present} load+exports={loads}"));
    ok && loads
}
