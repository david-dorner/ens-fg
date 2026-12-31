//! Only in test builds (cargo feature "testhooks"): lets a small program feed made-up frames, so
//! DLSS FG runs without the game. Never part of a release.
use super::*;

/// One frame's depth and motion vectors (images made through this mod's Vulkan functions).
#[no_mangle]
pub unsafe extern "system" fn ens_test_inputs(depth: u64, depth_view: u64, depth_fmt: u32, mv: u64, mv_view: u64, mv_fmt: u32, w: u32, h: u32) {
    let t = |img, view, fmt| Tex { img, view, fmt, w, h, mips: 1, layers: 1 };
    push_inputs(Inputs {
        depth: t(depth, depth_view, depth_fmt),
        mv: t(mv, mv_view, mv_fmt),
        jitter: [0.0; 2],
        rw: w,
        rh: h,
        mvs: [1.0; 2],
        reset: false,
        cam: Some(Cam { pos: [0; 3], q: [0.0, 0.0, 0.0, 1.0], fov: 1.0, aspect: w as f32 / h as f32, near: 0.1, far: 10000.0 }),
        view_cam: true,
    });
}

/// The frame's image without UI and (HDR) its UI image, as hud.rs hands them out.
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "system" fn ens_test_hud(cmd: usize, image: u64, view: u64, fmt: u32, layout: u32, ui: u64, ui_view: u64, w: u32, h: u32) {
    hud::test_publish(cmd, hud::HudImg { image, view, fmt, layout, usage: 0x0f }, ui, ui_view, w, h);
}

/// This frame's image without UI as the frame generations get it (0: there is none), and its layout.
#[no_mangle]
pub unsafe extern "system" fn ens_test_hudless(layout: *mut u32) -> u64 {
    let Some(h) = hud::current() else { return 0 };
    // SAFETY: the test program's variable.
    unsafe { layout.write(h.layout) };
    h.image
}

/// The game's UI image as stretched for DLSS FG (0: there is none), in SHADER_READ_ONLY.
#[no_mangle]
pub extern "system" fn ens_test_ui() -> u64 {
    hud::test_ui()
}

/// ENS_LOST=n: from the n-th wait for the GPU on, the device counts as lost. ENS_LOST=xess: from the
/// first wait on after XeSS FG was chosen.
pub(super) fn lost_device(r: i32) -> i32 {
    static WAITS: AtomicU32 = AtomicU32::new(0);
    let n = WAITS.fetch_add(1, SeqCst) + 1;
    let Ok(from) = std::env::var("ENS_LOST") else { return r };
    let now = if from == "xess" { wanted_output() == Output::XeFG } else { from.parse().is_ok_and(|from: u32| n >= from) };
    if now || gpu::lost() { gpu::DEVICE_LOST } else { r }
}
