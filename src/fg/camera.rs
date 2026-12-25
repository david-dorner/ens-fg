//! The camera of a rendered frame: where it is read from, what counts as usable, and when the
//! picture jumped to another camera (a cut).
//!
//! Other mods may move the camera (a photo from high above with a narrow field of view, a map
//! view). Such a camera is still the one the frame was rendered with, so it is used; only values no
//! frame can be rendered with are refused. A refused camera pauses frame generation.
use super::*;

/// Position (i64x3 fixed point 32.32, metres) and orientation of a transform block (the camera
/// build's `xf`, or view+0x38).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Xf {
    pub pos: [i64; 3],
    pub q: [f32; 4],
}
/// Projection of a frame. aspect 0 = unknown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Proj {
    pub aspect: f32,
    pub near: f32,
    pub far: f32,
    pub fov: f32,
}

/// Why a camera was refused: the check that failed and the value it saw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fault {
    pub what: &'static str,
    pub value: f32,
}

fn f32_at(b: &[u8], o: usize) -> f32 {
    b.get(o..o + 4).and_then(|s| s.try_into().ok()).map(f32::from_le_bytes).unwrap_or(0.0)
}

pub fn read_xf(at: usize) -> Option<Xf> {
    let mut b = [0u8; 0x28];
    if at == 0 || !safe_read(at, &mut b) {
        return None;
    }
    let i = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap_or_default());
    Some(Xf { pos: [i(0), i(8), i(16)], q: [f32_at(&b, 0x18), f32_at(&b, 0x1c), f32_at(&b, 0x20), f32_at(&b, 0x24)] })
}

/// The camera control object's projection (+0x20b8 aspect, near, far, fov). Written after the
/// frame was rendered, so it can be one frame old.
pub fn read_ctrl(ctrl: usize) -> Option<Proj> {
    let mut c = [0u8; 16];
    if ctrl == 0 || !safe_read(ctrl.wrapping_add(0x20b8), &mut c) {
        return None;
    }
    Some(Proj { aspect: f32_at(&c, 0), near: f32_at(&c, 4), far: f32_at(&c, 8), fov: f32_at(&c, 12) })
}

/// The projection in the frame's view (+0x70 near, +0x74 far, +0x78 fov; no aspect there).
pub fn read_view(view: usize) -> Option<Proj> {
    let mut c = [0u8; 12];
    if view == 0 || !safe_read(view.wrapping_add(0x70), &mut c) {
        return None;
    }
    Some(Proj { aspect: 0.0, near: f32_at(&c, 0), far: f32_at(&c, 4), fov: f32_at(&c, 8) })
}

fn aspect_ok(a: f32) -> bool {
    a > 0.2 && a < 8.0
}

/// The projection of exactly this frame, from the upscaler parameters (`p`: far +0x90, near +0x94,
/// fov +0x98). The game copies them from the frame's view: used only if both are bit-identical,
/// which also proves these offsets on game builds that were not looked at. Aspect: the control
/// object's, else the output's.
pub fn frame_proj(p: &[u8; 0xa0], view: Option<Proj>, ctrl: Option<Proj>, out: Option<(u32, u32)>) -> Option<Proj> {
    let v = view?;
    let (far, near, fov) = (f32_at(p, 0x90), f32_at(p, 0x94), f32_at(p, 0x98));
    if (far.to_bits(), near.to_bits(), fov.to_bits()) != (v.far.to_bits(), v.near.to_bits(), v.fov.to_bits()) {
        return None;
    }
    let aspect = match (ctrl, out) {
        (Some(c), _) if aspect_ok(c.aspect) => c.aspect,
        (_, Some((w, h))) if h > 0 => w as f32 / h as f32,
        _ => return None,
    };
    Some(Proj { aspect, near, far, fov })
}

/// A camera from both parts if a frame can be rendered with it. The limits only keep out what is
/// not a camera at all (e.g. the control object's start value, fov 60.0, before a world is loaded).
pub fn check(x: &Xf, p: &Proj) -> Result<Cam, Fault> {
    let fault = |what, value| Err(Fault { what, value });
    let qn: f32 = x.q.iter().map(|v| v * v).sum();
    if !(qn > 0.8 && qn < 1.2) {
        return fault("orientation length", qn);
    }
    if !aspect_ok(p.aspect) {
        return fault("aspect", p.aspect);
    }
    if !(p.fov > 0.005 && p.fov < 3.1) {
        return fault("fov", p.fov);
    }
    if !(p.near > 1e-4 && p.near.is_finite()) {
        return fault("near", p.near);
    }
    if !(p.far > p.near) {
        return fault("far", p.far);
    }
    Ok(Cam { pos: x.pos, q: x.q, fov: p.fov, aspect: p.aspect, near: p.near, far: p.far })
}

/// Everything known about one frame's camera, for the log.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    pub fault: Fault,
    pub view: usize,
    pub xf: usize,
    pub ctrl: usize,
    pub view_xf: Option<Xf>,
    pub hook_xf: Option<Xf>,
    pub frame: Option<Proj>,
    pub view_proj: Option<Proj>,
    pub ctrl_proj: Option<Proj>,
    /// frames since the camera hook last ran
    pub hook_age: u64,
}
impl Report {
    pub fn text(&self) -> String {
        let xf = |x: &Option<Xf>| match x {
            Some(x) => format!("pos {} q ({:.4},{:.4},{:.4},{:.4})", pos_text(&x.pos), x.q[0], x.q[1], x.q[2], x.q[3]),
            None => "unreadable".into(),
        };
        let pr = |p: &Option<Proj>| match p {
            Some(p) => format!("fov {} near {} far {} aspect {}", p.fov, p.near, p.far, p.aspect),
            None => "none".into(),
        };
        format!(
            "camera refused: {} = {} | view {:#x} {} [{}] | camera hook {:#x} {} ({} frames ago) | control {:#x} [{}] | frame projection [{}]",
            self.fault.what, self.fault.value, self.view, xf(&self.view_xf), pr(&self.view_proj), self.xf, xf(&self.hook_xf), self.hook_age, self.ctrl, pr(&self.ctrl_proj), pr(&self.frame)
        )
    }
}

/// Picks the frame's camera: its own view with its own projection first, then the camera hook's
/// transform, then the control object's projection. Ok((camera, from the frame's view)).
/// Without a camera control object (main menu) there is none.
pub fn choose(r: &mut Report) -> Result<(Cam, bool), Fault> {
    if r.ctrl_proj.is_none() {
        r.fault = Fault { what: "no camera control object (main menu or loading)", value: 0.0 };
        return Err(r.fault);
    }
    let mut first = None;
    for proj in [r.frame, r.ctrl_proj].iter().flatten() {
        for (xf, own) in [(r.view_xf, true), (r.hook_xf, false)] {
            let Some(xf) = xf else { continue };
            match check(&xf, proj) {
                Ok(c) => return Ok((c, own)),
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
    }
    r.fault = first.unwrap_or(Fault { what: "no camera transform readable", value: 0.0 });
    Err(r.fault)
}

const FIX: f64 = 1.0 / 4294967296.0;
pub fn pos_text(p: &[i64; 3]) -> String {
    format!("({:.1},{:.1},{:.1})", p[0] as f64 * FIX, p[1] as f64 * FIX, p[2] as f64 * FIX)
}

/// The picture jumped: nothing of the previous frame can be used to generate one in between.
/// (20 m within one frame is far beyond any movement in the game.)
pub fn is_cut(old: &Cam, new: &Cam) -> bool {
    let d2: f64 = (0..3).map(|i| (new.pos[i].wrapping_sub(old.pos[i]) as f64 * FIX).powi(2)).sum();
    let ratio = |a: f32, b: f32, lo: f32, hi: f32| !(a / b > lo && a / b < hi);
    d2 > 400.0 || ratio(new.fov, old.fov, 0.67, 1.5) || ratio(new.near, old.near, 0.25, 4.0)
}

/// `fg_test_pause=1` (hidden, not in the ini): every 600 frames one of the situations that made
/// frame generation pause: a camera high above with a narrow view for 30 frames, then a missing
/// camera for 3, 12 and 300 frames. Shows in the log whether the mod gets through them.
pub fn test_disturb(cam: Result<(Cam, bool), Fault>) -> Result<(Cam, bool), Fault> {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Relaxed);
    let (round, at) = (n / 600, n % 600);
    let len = [30, 3, 12, 300][(round % 4) as usize];
    if round == 0 || at >= len {
        return cam;
    }
    if at == 0 {
        log(&format!("TEST: {} for {len} frames", if round % 4 == 0 { "camera 1500 m up with a narrow view" } else { "no camera" }));
    }
    if round % 4 == 0 {
        cam.map(|(mut c, own)| {
            c.pos[1] = c.pos[1].wrapping_add(1500i64 << 32);
            c.fov = 0.05;
            (c, own)
        })
    } else {
        Err(Fault { what: "test", value: 0.0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const XF: Xf = Xf { pos: [0; 3], q: [0.0, 0.0, 0.0, 1.0] };
    const PR: Proj = Proj { aspect: 1.78, near: 0.1, far: 10000.0, fov: 1.0 };

    fn report() -> Report {
        Report { fault: Fault { what: "", value: 0.0 }, view: 1, xf: 1, ctrl: 1, view_xf: Some(XF), hook_xf: Some(XF), frame: Some(PR), view_proj: None, ctrl_proj: Some(PR), hook_age: 0 }
    }

    #[test]
    fn limits() {
        assert!(check(&XF, &PR).is_ok());
        // a map mod's photo from 1500 m: fov 0.035, and a view with near 74 m
        assert!(check(&XF, &Proj { fov: 0.0349, ..PR }).is_ok());
        assert!(check(&XF, &Proj { near: 74.0, ..PR }).is_ok());
        for (p, what) in [
            (Proj { fov: 60.0, ..PR }, "fov"),
            (Proj { fov: 0.0, ..PR }, "fov"),
            (Proj { fov: f32::NAN, ..PR }, "fov"),
            (Proj { near: 0.0, ..PR }, "near"),
            (Proj { near: f32::INFINITY, ..PR }, "near"),
            (Proj { far: 0.05, ..PR }, "far"),
            (Proj { far: f32::NAN, ..PR }, "far"),
            (Proj { aspect: 0.0, ..PR }, "aspect"),
        ] {
            assert_eq!(check(&XF, &p).err().map(|f| f.what), Some(what));
        }
        assert!(check(&Xf { q: [0.0; 4], ..XF }, &PR).is_err());
        assert!(check(&Xf { q: [f32::NAN; 4], ..XF }, &PR).is_err());
    }

    #[test]
    fn narrow_and_far_cameras_give_matrices() {
        let c = check(&XF, &Proj { fov: 0.0349, near: 74.0, ..PR }).unwrap();
        let k = build_constants(&c, &c, [0.0; 2], [1.0; 2], false).unwrap();
        for (i, v) in k.clip_to_prev_clip.iter().enumerate() {
            assert!((v - if i % 5 == 0 { 1.0 } else { 0.0 }).abs() < 1e-3);
        }
    }

    #[test]
    fn frame_projection_needs_identical_bits() {
        let mut p = [0u8; 0xa0];
        p[0x90..0x94].copy_from_slice(&5000f32.to_le_bytes());
        p[0x94..0x98].copy_from_slice(&0.2f32.to_le_bytes());
        p[0x98..0x9c].copy_from_slice(&0.05f32.to_le_bytes());
        let v = Proj { aspect: 0.0, near: 0.2, far: 5000.0, fov: 0.05 };
        assert_eq!(frame_proj(&p, Some(v), Some(PR), None), Some(Proj { aspect: 1.78, ..v }));
        assert_eq!(frame_proj(&p, Some(v), None, Some((200, 100))), Some(Proj { aspect: 2.0, ..v }));
        assert_eq!(frame_proj(&p, Some(v), None, None), None);
        assert_eq!(frame_proj(&p, Some(Proj { near: 0.21, ..v }), Some(PR), None), None);
        assert_eq!(frame_proj(&p, None, Some(PR), None), None);
    }

    #[test]
    fn choice() {
        // main menu: no control object
        assert!(choose(&mut Report { ctrl_proj: None, ..report() }).is_err());
        // the control object still holds the photo camera or its start values: the frame's own counts
        let c = choose(&mut Report { ctrl_proj: Some(Proj { fov: 60.0, ..PR }), ..report() }).unwrap();
        assert!(c.1 && c.0.fov == 1.0);
        // no frame projection: the control object, as before
        assert!(choose(&mut Report { frame: None, ..report() }).unwrap().1);
        // no view: the camera hook
        assert!(!choose(&mut Report { view_xf: None, frame: None, ..report() }).unwrap().1);
        let mut r = Report { frame: None, ctrl_proj: Some(Proj { fov: 60.0, ..PR }), ..report() };
        assert_eq!(choose(&mut r).err(), Some(Fault { what: "fov", value: 60.0 }));
        assert!(r.text().contains("fov = 60"));
    }

    #[test]
    fn cuts() {
        let a = check(&XF, &PR).unwrap();
        let moved = |m: i64| Cam { pos: [0, m << 32, 0], ..a };
        assert!(!is_cut(&a, &a) && !is_cut(&a, &moved(3)) && is_cut(&a, &moved(1500)) && is_cut(&moved(1500), &a));
        assert!(is_cut(&a, &Cam { fov: 0.05, ..a }) && !is_cut(&a, &Cam { fov: 0.8, ..a }));
        assert!(is_cut(&a, &Cam { near: 10.0, ..a }));
    }
}
