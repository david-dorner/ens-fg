//! Which GeForce generation the graphics cards are. NVIDIA's own answer (NVAPI architecture id),
//! read before Streamline starts, decides whether the MFG-Unlocker companion is loaded at all:
//! only for RTX 20 / 30 / 40. RTX 50 (and anything newer), GTX, AMD and Intel never load it.
//! Later the Vulkan device the game picked is matched to one of these cards by its PCI device id.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    /// AMD, Intel, GTX, unknown, or NVAPI not available
    Other,
    /// RTX 20 (TU102 / TU104 / TU106)
    Turing,
    /// RTX 30 (GA102 .. GA107)
    Ampere,
    /// RTX 40
    Ada,
    /// RTX 50 and newer: multi frame generation without help
    Native,
}

/// NV_GPU_ARCH_INFO architecture + implementation -> family. GTX 16 (TU116 / TU117), GA100 and
/// the Tegra parts have no DLSS Frame Generation route and count as Other.
fn family_of(arch: u32, implementation: u32) -> Family {
    match (arch, implementation) {
        (0x160, 2 | 4 | 6) => Family::Turing,
        (0x170, 2 | 3 | 4 | 6 | 7) => Family::Ampere,
        (0x190, _) => Family::Ada,
        (0x1b0.., _) => Family::Native,
        _ => Family::Other,
    }
}

impl Family {
    /// Its NV_GPU_ARCH_INFO architecture (the lowest one for `Native`), None = not an RTX card.
    pub fn arch(self) -> Option<u32> {
        match self {
            Family::Other => None,
            Family::Turing => Some(0x160),
            Family::Ampere => Some(0x170),
            Family::Ada => Some(0x190),
            Family::Native => Some(0x1b0),
        }
    }
}

/// (PCI device id, family) of every NVIDIA card; empty without an NVIDIA driver.
fn cards() -> &'static [(u32, Family)] {
    static CARDS: OnceLock<Vec<(u32, Family)>> = OnceLock::new();
    CARDS.get_or_init(|| catch_unwind(read_cards).unwrap_or(None).unwrap_or_default())
}

fn read_cards() -> Option<Vec<(u32, Family)>> {
    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryExW(name: *const u16, file: usize, flags: u32) -> HMODULE;
    }
    const SEARCH_SYSTEM32: u32 = 0x800;
    // SAFETY: NUL-terminated name, System32 only. Never freed (Streamline uses it as well).
    let m = unsafe { LoadLibraryExW(wide(Path::new("nvapi64.dll")).as_ptr(), 0, SEARCH_SYSTEM32) };
    if m.is_null() {
        return None;
    }
    let q = proc(m, "nvapi_QueryInterface");
    if q == 0 {
        return None;
    }
    type Query = unsafe extern "C" fn(u32) -> usize;
    // SAFETY: nvapi64.dll's one documented export: interface id -> function (0 = unknown id).
    let query = |id: u32| unsafe { std::mem::transmute::<usize, Query>(q)(id) };
    // ids from NVIDIA's public nvapi_interface.h
    let (init, enumerate, arch, pci) = (query(0x0150_e828), query(0xe5ac_921f), query(0xd826_5d24), query(0x2ddf_b66e));
    if init == 0 || enumerate == 0 || arch == 0 || pci == 0 {
        return None;
    }
    type Init = unsafe extern "C" fn() -> i32;
    type Enumerate = unsafe extern "C" fn(*mut usize, *mut u32) -> i32;
    type Arch = unsafe extern "C" fn(usize, *mut [u32; 4]) -> i32;
    type Pci = unsafe extern "C" fn(usize, *mut u32, *mut u32, *mut u32, *mut u32) -> i32;
    let mut gpus = [0usize; 64];
    let mut n = 0u32;
    // SAFETY: documented signatures (nvapi.h); gpus has NVAPI_MAX_PHYSICAL_GPUS (64) entries.
    unsafe {
        if std::mem::transmute::<usize, Init>(init)() != 0 || std::mem::transmute::<usize, Enumerate>(enumerate)(gpus.as_mut_ptr(), &mut n) != 0 {
            return None;
        }
    }
    let mut out = Vec::new();
    for &g in gpus.iter().take((n as usize).min(64)) {
        // NV_GPU_ARCH_INFO v2: version (size | 2 << 16), architecture, implementation, revision
        let mut a = [16 | 2 << 16, 0, 0, 0];
        let (mut dev, mut sub, mut rev, mut ext) = (0u32, 0u32, 0u32, 0u32);
        // SAFETY: handles from the enumeration above, writable structs of the documented size.
        let (ra, rp) = unsafe {
            (std::mem::transmute::<usize, Arch>(arch)(g, &mut a), std::mem::transmute::<usize, Pci>(pci)(g, &mut dev, &mut sub, &mut rev, &mut ext))
        };
        let family = if ra == 0 { family_of(a[1], a[2]) } else { Family::Other };
        // GetPCIIdentifiers: device id in the high half, vendor in the low half
        let id = if rp == 0 { dev >> 16 } else { 0 };
        log(&format!("GPU: NVIDIA device {id:#06x}, architecture {:#x}/{:#x} -> {family:?} (rc {ra}/{rp})", a[1], a[2]));
        out.push((id, family));
    }
    Some(out)
}

/// Load the companion for this set of cards? Some older RTX card, and no RTX 50 or newer: which
/// one the game will use is not known yet, and an RTX 50 must run exactly as without it.
fn wants_unlocker(cards: &[(u32, Family)]) -> bool {
    cards.iter().any(|(_, f)| matches!(f, Family::Turing | Family::Ampere | Family::Ada)) && !cards.iter().any(|(_, f)| *f == Family::Native)
}
pub fn unlocker_wanted() -> bool {
    wants_unlocker(cards())
}

fn match_device(cards: &[(u32, Family)], vendor: u32, device: u32) -> Family {
    if vendor != 0x10de {
        return Family::Other;
    }
    if let Some((_, f)) = cards.iter().find(|(d, _)| *d == device && device != 0) {
        return *f;
    }
    // no id match: still certain when all NVIDIA cards are of one generation
    match cards.split_first() {
        Some(((_, f), rest)) if rest.iter().all(|(_, g)| g == f) => *f,
        _ => Family::Other,
    }
}

/// Family of the card the game created its Vulkan device on (Other until then).
pub fn game_family() -> Family {
    static FAMILY: OnceLock<Family> = OnceLock::new();
    if let Some(f) = FAMILY.get() {
        return *f;
    }
    let pd = fg::PHYS_DEV.load(std::sync::atomic::Ordering::SeqCst);
    if coexist::instance() == 0 || pd == 0 {
        return Family::Other;
    }
    *FAMILY.get_or_init(|| {
        let Some((vendor, device)) = ids_of(pd) else { return Family::Other };
        let family = match_device(cards(), vendor, device);
        log(&format!("GPU: the game uses vendor {vendor:#x} device {device:#06x} -> {family:?}"));
        family
    })
}

/// The game runs on an Intel card (false until its Vulkan device exists).
pub fn game_on_intel() -> bool {
    static INTEL: OnceLock<bool> = OnceLock::new();
    if let Some(v) = INTEL.get() {
        return *v;
    }
    let Some((vendor, _)) = ids_of(fg::PHYS_DEV.load(std::sync::atomic::Ordering::SeqCst)) else { return false };
    *INTEL.get_or_init(|| vendor == 0x8086)
}

/// PCI vendor and device id of a physical device of the game's instance.
fn ids_of(pd: usize) -> Option<(u32, u32)> {
    let instance = coexist::instance();
    if instance == 0 || pd == 0 {
        return None;
    }
    let f = sys_gipa(instance, c"vkGetPhysicalDeviceProperties".as_ptr());
    if f == 0 {
        return None;
    }
    type Props = unsafe extern "system" fn(usize, *mut u32);
    // VkPhysicalDeviceProperties is 824 bytes: vendorID @8, deviceID @12
    let mut p = [0u32; 512];
    // SAFETY: the system loader's function for the game's live instance and its physical device.
    unsafe { std::mem::transmute::<usize, Props>(f)(pd, p.as_mut_ptr()) };
    Some((p[2], p[3]))
}

/// Family of any physical device of the game's instance (Other if unknown).
pub fn family_of_device(pd: usize) -> Family {
    ids_of(pd).map_or(Family::Other, |(vendor, device)| match_device(cards(), vendor, device))
}

pub fn selftest() -> bool {
    use Family::*;
    let families = [
        family_of(0x160, 2) == Turing,
        family_of(0x160, 6) == Turing,
        family_of(0x160, 8) == Other, // GTX 16 (TU116)
        family_of(0x170, 0) == Other, // GA100
        family_of(0x170, 4) == Ampere,
        family_of(0x190, 2) == Ada,
        family_of(0x1b0, 3) == Native,
        family_of(0x1d0, 1) == Native, // a future generation is never patched
        family_of(0, 0) == Other,
        family_of(0x140, 0) == Other,
    ]
    .iter()
    .all(|b| *b);
    let load = wants_unlocker(&[(1, Ampere)])
        && wants_unlocker(&[(1, Turing), (2, Other)])
        && wants_unlocker(&[(1, Ada)])
        && !wants_unlocker(&[(1, Native)])
        && !wants_unlocker(&[(1, Native), (2, Ampere)])
        && !wants_unlocker(&[(1, Other)])
        && !wants_unlocker(&[]);
    let c = [(0x2204, Ampere), (0x2684, Ada)];
    let device = match_device(&c, 0x10de, 0x2684) == Ada && match_device(&c, 0x1002, 0x2684) == Other && match_device(&c, 0x10de, 0x9999) == Other && match_device(&[(0, Ada)], 0x10de, 0) == Ada && match_device(&[(0, Ada)], 0x1002, 0) == Other && match_device(&[], 0x10de, 1) == Other;
    let real = cards();
    log(&format!("SELFTEST gpu: families={families} load-rule={load} device-match={device}; this PC {real:?} -> companion wanted={}", wants_unlocker(real)));
    families && load && device
}
