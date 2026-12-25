//! What a log needs to explain a problem by itself: why frame generation paused, what it cost to
//! come back, frames that took too long, and a summary of the session.
//!
//! Only counts and writes log lines; nothing here changes what the mod does. Lock order: FRAME may
//! be held when this module's lock is taken, never the other way round.
use super::*;
use std::time::Instant;

/// Why a frame had no usable inputs for frame generation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Miss {
    /// the game did not run its upscaler step this frame (menu, loading), or our hook there is gone
    NotCalled,
    /// only another view was upscaled (output w, h, swap-chain w, h)
    OtherView(u32, u32, u32, u32),
    Params,
    Textures,
    /// inputs were there, but the game destroyed an image of them before the present
    Dropped,
    Camera(camera::Report),
    Matrix,
    /// inputs are there, but Streamline reported this DLSS-G status: off for a while
    Status(u32),
}
const KINDS: [&str; 9] = ["upscaler step not run", "other view", "parameters unreadable", "textures unreadable", "inputs dropped", "camera refused", "camera matrix", "Streamline error status", "window or swap-chain change"];
const K_WINDOW: usize = 8;
impl Miss {
    /// index into KINDS; the higher one of several in a frame is the one that counts
    fn kind(&self) -> usize {
        match self {
            Miss::NotCalled => 0,
            Miss::OtherView(..) => 1,
            Miss::Params => 2,
            Miss::Textures => 3,
            Miss::Dropped => 4,
            Miss::Camera(_) => 5,
            Miss::Matrix => 6,
            Miss::Status(_) => 7,
        }
    }
    pub fn text(&self) -> String {
        match self {
            Miss::NotCalled => "the game did not run its upscaler step this frame (menu or loading; or another mod took over our hook)".into(),
            Miss::OtherView(ow, oh, w, h) => format!("only another view was upscaled ({ow}x{oh}, swap-chain {w}x{h})"),
            Miss::Params => "upscaler parameters unreadable".into(),
            Miss::Textures => "depth / motion-vector textures unreadable".into(),
            Miss::Dropped => "the game destroyed the frame's depth / motion vectors before the present".into(),
            Miss::Camera(r) => r.text(),
            Miss::Matrix => "the camera gives no usable matrix".into(),
            Miss::Status(s) => format!("Streamline reported DLSS-G status {s:#x}"),
        }
    }
}

static MISS: Mutex<Option<Miss>> = Mutex::new(None);
/// frames presented so far
static FRAMES: AtomicU64 = AtomicU64::new(0);
pub fn frame() -> u64 {
    FRAMES.load(Relaxed)
}

/// Notes why (part of) the frame being rendered has no inputs.
pub fn miss(m: Miss) {
    if let Ok(mut g) = MISS.lock() {
        if g.is_none_or(|o| o.kind() <= m.kind()) {
            *g = Some(m);
        }
    }
}
/// The reason for the frame now presented (and starts the next one).
pub fn take_miss() -> Miss {
    MISS.lock().ok().and_then(|mut g| g.take()).unwrap_or(Miss::NotCalled)
}

struct Pause {
    since: Instant,
    frame: u64,
    kinds: [u32; 9],
    longest: f32,
    logged: bool,
}
/// Frames right after frame generation came back.
struct Probe {
    left: u32,
    worst: f32,
    present: f32,
    head: String,
    kept: Option<bool>,
    /// the game made a new swap-chain during the pause: DLSS-G has to be loaded again
    swapped: bool,
    logged: bool,
}
struct Diag {
    start: Option<Instant>,
    last_end: Option<Instant>,
    times: [f32; 64],
    n: usize,
    since_swapchain: u32,
    running: bool,
    pause: Option<Pause>,
    probe: Option<Probe>,
    /// wanted, but not running and not paused: frames in a row
    waiting: u32,
    pauses: u32,
    kinds: [u32; 9],
    paused_ms: f64,
    reloads: u32,
    hitches: u32,
    worst: f32,
    cuts: u32,
    summary_at: Option<Instant>,
}
static DIAG: Mutex<Diag> = Mutex::new(Diag {
    start: None,
    last_end: None,
    times: [0.0; 64],
    n: 0,
    since_swapchain: 0,
    running: false,
    pause: None,
    probe: None,
    waiting: 0,
    pauses: 0,
    kinds: [0; 9],
    paused_ms: 0.0,
    reloads: 0,
    hitches: 0,
    worst: 0.0,
    cuts: 0,
    summary_at: None,
});

/// The first 20, then every 50th.
fn worth_logging(n: u32) -> bool {
    n <= 20 || n % 50 == 0
}
fn ms(from: Instant, to: Instant) -> f32 {
    to.duration_since(from).as_secs_f32() * 1000.0
}
fn kinds_text(k: &[u32; 9]) -> String {
    let t: Vec<String> = k.iter().zip(KINDS).filter(|(n, _)| **n > 0).map(|(n, s)| format!("{s} {n}x")).collect();
    if t.is_empty() { "none".into() } else { t.join(", ") }
}

/// Once per frame, before the present: is frame generation running, and does the user want it?
/// `miss` = this frame had no inputs; `kept` = DLSS-G's resources were kept during the pause
/// (None: FSR FG).
pub fn state(running: bool, wanted: bool, miss: Option<&Miss>, resume_wait: u32, kept: Option<bool>) {
    let Ok(mut g) = DIAG.lock() else { return };
    let d = &mut *g;
    let was = std::mem::replace(&mut d.running, running);
    if !wanted {
        if let Some(p) = d.pause.take() {
            d.paused_ms += ms(p.since, Instant::now()) as f64;
        }
        d.probe = None;
        d.waiting = 0;
        return;
    }
    let now = Instant::now();
    if was && !running {
        d.pauses += 1;
        let logged = worth_logging(d.pauses);
        if logged {
            log(&format!("FG: auto-off at frame {} (#{}): {}", frame(), d.pauses, miss.map(Miss::text).unwrap_or_else(|| format!("window or swap-chain change (waiting {resume_wait} frames)"))));
        }
        d.pause = Some(Pause { since: now, frame: frame(), kinds: [0; 9], longest: 0.0, logged });
        d.kinds[miss.map_or(K_WINDOW, Miss::kind)] += 1;
        d.probe = None;
    }
    if let (false, Some(p)) = (running, d.pause.as_mut()) {
        let k = miss.map_or(K_WINDOW, Miss::kind);
        // a later frame without inputs for another reason is worth a line too
        if let (true, Some(m), 0) = (p.logged && p.kinds.iter().any(|n| *n > 0), miss, p.kinds[k]) {
            log(&format!("FG: still off, now because: {}", m.text()));
        }
        if miss.is_some() || resume_wait > 0 {
            p.kinds[k] += 1;
        }
    }
    // selected, but it did not even start (not a pause): say why, now and then
    d.waiting = if running || d.pause.is_some() { 0 } else { d.waiting.saturating_add(1) };
    if d.waiting == 300 || (d.waiting % 3000 == 0 && (1..=30_000).contains(&d.waiting)) {
        log(&format!("FG: selected but not started yet: {}", miss.map(Miss::text).unwrap_or_else(|| "inputs are there, waiting for the swap-chain or Streamline".into())));
    }
    if running && !was {
        if let Some(p) = d.pause.take() {
            let len = ms(p.since, now);
            d.paused_ms += len as f64;
            d.probe = Some(Probe {
                left: 8,
                worst: 0.0,
                present: 0.0,
                head: format!("FG: back on after {} frames / {len:.0} ms (longest frame {:.0} ms; {})", frame() - p.frame, p.longest, kinds_text(&p.kinds)),
                kept,
                swapped: d.since_swapchain as u64 <= frame() - p.frame + 1,
                logged: p.logged,
            });
        }
    }
}

/// A new swap-chain: the frames around it are slow anyway.
pub fn new_swapchain() {
    if let Ok(mut g) = DIAG.lock() {
        g.since_swapchain = 0;
    }
}

fn median(t: &[f32]) -> f32 {
    let mut v = t.to_vec();
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// Time the last slReflexSleep took (µs): a wait on purpose, not work of this mod.
static SLEEP_US: AtomicU32 = AtomicU32::new(0);
pub fn note_sleep(t: std::time::Duration) {
    SLEEP_US.store(t.as_micros().min(u32::MAX as u128) as u32, Relaxed);
}

/// After each present of the game: `begin` = our present wrapper was entered, `call` / `called` =
/// around the real present.
pub fn frame_end(begin: Instant, call: Instant, called: Instant) {
    FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    let sleep = SLEEP_US.swap(0, Relaxed) as f32 / 1000.0;
    let mut lines: Vec<String> = Vec::new();
    {
        let Ok(mut g) = DIAG.lock() else { return };
        let d = &mut *g;
        let start = *d.start.get_or_insert(now);
        d.summary_at.get_or_insert(now);
        d.since_swapchain = d.since_swapchain.saturating_add(1);
        let Some(last) = d.last_end.replace(now) else { return };
        let total = ms(last, now);
        let present = ms(call, called);
        let ours = (ms(begin, call) + ms(called, now) - sleep).max(0.0);
        if let Some(p) = d.pause.as_mut() {
            p.longest = p.longest.max(total);
        }
        if let Some(p) = d.probe.as_mut() {
            p.worst = p.worst.max(total);
            p.present = p.present.max(present);
            p.left -= 1;
            if p.left == 0 {
                let slow = p.worst > 100.0;
                if slow && !p.swapped {
                    d.reloads += 1;
                }
                if p.logged || (slow && !p.swapped) {
                    lines.push(format!(
                        "{}; {}; slowest of the next 8 frames {:.0} ms (present call {:.0} ms){}",
                        p.head,
                        match p.kept {
                            Some(true) => "DLSS FG stayed loaded",
                            Some(false) => "DLSS FG was released meanwhile",
                            None => "FSR FG",
                        },
                        p.worst,
                        p.present,
                        match (slow, p.swapped) {
                            (true, false) => " -> a visible FREEZE",
                            (true, true) => " (loading for the new resolution, HDR or frame generation type: expected)",
                            _ => "",
                        }
                    ));
                }
                d.probe = None;
            }
        }
        // needs a full history, and not the first seconds or a new swap-chain
        if total > 100.0 && d.n >= 64 && d.since_swapchain > 60 && ms(start, now) > 10_000.0 && total > 3.0 * median(&d.times) {
            d.hitches += 1;
            d.worst = d.worst.max(total);
            if worth_logging(d.hitches) {
                lines.push(format!(
                    "HITCH #{} at frame {}: {total:.0} ms (usual {:.0} ms): present call {present:.0} ms, this mod {ours:.0} ms, Reflex wait {sleep:.0} ms, game and the rest {:.0} ms; frame generation {}",
                    d.hitches,
                    frame(),
                    median(&d.times),
                    (total - present - ours - sleep).max(0.0),
                    if d.running { "running" } else if d.pause.is_some() { "paused" } else { "off" }
                ));
            }
        }
        d.times[d.n % 64] = total;
        d.n += 1;
        if d.summary_at.is_some_and(|t| ms(t, now) > 600_000.0) {
            d.summary_at = Some(now);
            lines.push(summary_text(d));
        }
    }
    for l in lines {
        log(&l);
    }
}

fn summary_text(d: &Diag) -> String {
    let paused = d.paused_ms + d.pause.as_ref().map_or(0.0, |p| ms(p.since, Instant::now()) as f64);
    format!(
        "SUMMARY: {} frames, frame generation paused {}x ({:.1} s in total; {}), freezes when it came back {}, camera cuts {}, hitches {} (longest {:.0} ms)",
        frame(),
        d.pauses,
        paused / 1000.0,
        kinds_text(&d.kinds),
        d.reloads,
        d.cuts,
        d.hitches,
        d.worst
    )
}
pub fn summary() {
    let t = DIAG.lock().map(|d| summary_text(&d));
    if let Ok(t) = t {
        log(&t);
    }
}

pub fn cut(old: &Cam, new: &Cam) {
    let n = {
        let Ok(mut d) = DIAG.lock() else { return };
        d.cuts += 1;
        d.cuts
    };
    if worth_logging(n) {
        log(&format!(
            "FG: camera cut #{n} at frame {}: pos {} -> {}, fov {:.3} -> {:.3}, near {} -> {} (this frame is not blended with the one before)",
            frame(),
            camera::pos_text(&old.pos),
            camera::pos_text(&new.pos),
            old.fov,
            new.fov,
            old.near,
            new.near
        ));
    }
}

// ------------------------------------------------------------------ other mods
/// "name.dll 1.2.3.4" (or without a version).
pub fn dll_text(p: &Path) -> String {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match crate::dlss::file_version(p) {
        Some((a, b, c, d)) => format!("{name} {a}.{b}.{c}.{d}"),
        None => name,
    }
}

fn by_folder(files: &[PathBuf]) -> Vec<(PathBuf, Vec<&PathBuf>)> {
    let mut out: Vec<(PathBuf, Vec<&PathBuf>)> = Vec::new();
    for p in files {
        let d = p.parent().unwrap_or(Path::new(""));
        match out.iter_mut().find(|(o, _)| o == d) {
            Some((_, v)) => v.push(p),
            None => out.push((d.to_path_buf(), vec![p])),
        }
    }
    out
}

/// Lists the DLLs in the game's process that belong neither to Windows, the graphics driver nor
/// this mod (other mods, overlays, launchers), by folder; each once per session, 200 at most. Of
/// Kiln's own many parts only the number.
pub fn list_mods(own: &Path) {
    #[link(name = "kernel32")]
    extern "system" {
        fn K32EnumProcessModules(p: *mut c_void, m: *mut HMODULE, cb: u32, needed: *mut u32) -> i32;
        fn GetWindowsDirectoryW(buf: *mut u16, n: u32) -> u32;
    }
    static SEEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let mut mods: Vec<HMODULE> = vec![std::ptr::null_mut(); 1024];
    let mut need = 0u32;
    let mut win = [0u16; 260];
    // SAFETY: buffers valid for the sizes given.
    let (ok, n) = unsafe {
        (K32EnumProcessModules(GetCurrentProcess(), mods.as_mut_ptr(), (mods.len() * size_of::<HMODULE>()) as u32, &mut need), GetWindowsDirectoryW(win.as_mut_ptr(), 260) as usize)
    };
    if ok == 0 || n == 0 || n >= win.len() {
        return;
    }
    let lower = |p: &Path| p.to_string_lossy().to_ascii_lowercase();
    let win = String::from_utf16_lossy(&win[..n]).to_ascii_lowercase();
    let own = lower(own);
    let me = crate::own_module();
    let mut new = Vec::new();
    // the first one is the exe
    for m in mods.iter().take(need as usize / size_of::<HMODULE>()).skip(1) {
        let mut buf = [0u16; 1024];
        // SAFETY: buffer valid for its length; a module unloaded meanwhile only makes this fail.
        let n = unsafe { GetModuleFileNameW(*m, buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if *m as usize == me || n == 0 || n >= buf.len() {
            continue;
        }
        let p = PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]));
        let l = lower(&p);
        if l.starts_with(&win) || l.starts_with(&own) {
            continue;
        }
        let Ok(mut seen) = SEEN.lock() else { return };
        if seen.len() < 200 && !seen.contains(&p) {
            seen.push(p.clone());
            new.push(p);
        }
    }
    if !new.is_empty() {
        for (dir, files) in by_folder(&new) {
            let l = lower(&dir);
            let t = if l.ends_with("\\kiln\\services") || l.ends_with("\\kiln\\plugins") {
                format!("{} parts of Kiln", files.len())
            } else {
                files.iter().map(|p| dll_text(p)).collect::<Vec<_>>().join(", ")
            };
            log(&format!("OTHER DLLS in the game: {}: {t}", dir.display()));
        }
    }
}

/// Once, about 30 s after the first frame (mods and overlays that load late are there by then).
/// On its own thread: it reads files.
pub fn list_mods_later() {
    static DONE: AtomicBool = AtomicBool::new(false);
    let due = DIAG.lock().ok().and_then(|d| d.start).is_some_and(|t| t.elapsed().as_secs() >= 30);
    if due && !DONE.swap(true, Relaxed) {
        let _ = std::thread::Builder::new().name("ens-fg-list".into()).spawn(|| {
            let _ = catch_unwind(|| list_mods(&crate::dirs().1));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons() {
        // the most telling reason of a frame wins, and is taken once
        miss(Miss::Textures);
        miss(Miss::OtherView(1, 1, 2, 2));
        assert_eq!(take_miss(), Miss::Textures);
        assert_eq!(take_miss(), Miss::NotCalled);
        assert_eq!(kinds_text(&[0; 9]), "none");
        assert_eq!(kinds_text(&[2, 0, 0, 0, 0, 1, 0, 0, 0]), "upscaler step not run 2x, camera refused 1x");
    }

    #[test]
    fn pause_is_counted_once_and_ends() {
        let count = || DIAG.lock().unwrap().pauses;
        let before = count();
        state(true, true, None, 0, Some(false));
        state(false, true, Some(&Miss::NotCalled), 0, Some(true));
        state(false, true, Some(&Miss::NotCalled), 0, Some(true));
        assert_eq!(count(), before + 1);
        assert!(DIAG.lock().unwrap().pause.is_some());
        state(true, true, None, 0, Some(true));
        let d = DIAG.lock().unwrap();
        assert!(d.pause.is_none() && d.probe.as_ref().is_some_and(|p| p.kept == Some(true)));
        drop(d);
        // switched off by the user: not a pause
        state(false, false, None, 0, None);
        assert_eq!(count(), before + 1);
        assert!(DIAG.lock().unwrap().probe.is_none());
    }

    #[test]
    fn folders() {
        let f: Vec<PathBuf> = [r"C:\a\1.dll", r"C:\b\2.dll", r"C:\a\3.dll"].iter().map(PathBuf::from).collect();
        let g = by_folder(&f);
        assert_eq!(g.iter().map(|(d, v)| (d.to_str().unwrap(), v.len())).collect::<Vec<_>>(), [(r"C:\a", 2), (r"C:\b", 1)]);
    }

    #[test]
    fn medians() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[]), 0.0);
    }
}
