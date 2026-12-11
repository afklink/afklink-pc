//! Live checks of input on a monitor other than the primary, on a real Windows PC with at least two
//! monitors, and probes of "Enhance pointer precision" (its switch, and what it costs relative moves
//! on the primary). The checks are `#[ignore]`d: they move the real cursor. Each is short, puts the cursor
//! back where it was, never presses a button, and writes `target\input-live-<name>.txt` with what it measured
//! and a last line `verdict: pass | fail | skip — why`.
//!
//! ```powershell
//! cargo test -p afklink-input --lib monitor_live -- --ignored --nocapture --test-threads=1
//! ```
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetWindowThreadProcessId, PeekMessageW, RegisterClassW, SendMessageW,
    SetCursorPos, SystemParametersInfoW, UnregisterClassW, MSG, PM_REMOVE, SPI_GETMOUSE,
    SPI_GETMOUSESPEED, SPI_SETMOUSE, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_STYLE,
    WM_SETTINGCHANGE, WNDCLASSW, WS_EX_TOOLWINDOW,
};

use super::{platform, State};
use crate::cursor_sync::system::SystemCursor;
use crate::cursor_sync::{CursorSync, Placement, Plan, RelEvent, RelPath, Space};
use crate::physical::in_physical_pixels;

/// The router's bounds for a placement (`PLACE_MAX_STEPS`, `PLACE_MAX_WAIT`), and its look period.
use super::{ORDER_POLL, PLACE_MAX_STEPS, PLACE_MAX_WAIT};

/// A monitor as Windows has it: its rectangle (physical pixels), whether it is the primary, its scale.
#[derive(Clone, Copy, Debug)]
struct Monitor {
    space: Space,
    primary: bool,
    dpi: u32,
}

unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the `Vec` `monitors` passed, alive for the enumeration.
    let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
    list.push(h);
    BOOL::from(true)
}

/// Every monitor, in physical pixels.
fn monitors() -> Vec<Monitor> {
    in_physical_pixels(|| {
        let mut handles: Vec<HMONITOR> = Vec::new();
        // SAFETY: the callback writes into `handles`, alive for the call.
        let _ = unsafe {
            EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut handles as isize))
        };
        handles
            .into_iter()
            .filter_map(|h| {
                let mut info = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                // SAFETY: a live MONITORINFO with its size set.
                if !unsafe { GetMonitorInfoW(h, &mut info) }.as_bool() {
                    return None;
                }
                let (mut dx, mut dy) = (96u32, 96u32);
                // SAFETY: plain query into two locals.
                let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
                let r = info.rcMonitor;
                Some(Monitor {
                    space: Space::from_edges(r.left, r.top, r.right, r.bottom)?,
                    primary: info.dwFlags & 1 != 0,
                    dpi: dx,
                })
            })
            .collect()
    })
}

fn physical_cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: writes into a local POINT.
    in_physical_pixels(|| unsafe { GetCursorPos(&mut p) }).unwrap();
    (p.x, p.y)
}

/// The cursor read in the thread's own DPI context (the test binary's: not aware).
fn own_context_cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: writes into a local POINT.
    unsafe { GetCursorPos(&mut p) }.unwrap();
    (p.x, p.y)
}

fn warp((x, y): (i32, i32)) {
    // SAFETY: plain call; physical pixels in a per-monitor-v2 scope.
    in_physical_pixels(|| unsafe { SetCursorPos(x, y) }).unwrap();
}

/// Puts the cursor back where it was when made, on every exit (a failed assert included).
struct RestoreCursor((i32, i32));

impl RestoreCursor {
    fn new() -> Self {
        Self(physical_cursor())
    }
}

impl Drop for RestoreCursor {
    fn drop(&mut self) {
        // SAFETY: plain call.
        let _ = in_physical_pixels(|| unsafe { SetCursorPos(self.0 .0, self.0 .1) });
    }
}

/// What a check measured, written to `target\input-live-<name>.txt` with its verdict.
struct Record {
    name: &'static str,
    text: String,
}

impl Record {
    fn new(name: &'static str) -> Self {
        let mut text = String::new();
        let _ = writeln!(text, "input live check: {name}");
        for m in monitors() {
            let _ = writeln!(
                text,
                "monitor {}x{} at {},{} dpi {}{}",
                m.space.width,
                m.space.height,
                m.space.left,
                m.space.top,
                m.dpi,
                if m.primary { " (primary)" } else { "" }
            );
        }
        Self { name, text }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
    }

    /// Writes the record with its verdict and prints it.
    fn verdict(mut self, verdict: &str) {
        self.line(format!("verdict: {verdict}"));
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("input-live-{}.txt", self.name));
        std::fs::write(&path, &self.text).unwrap();
        println!("{}\n(written to {})", self.text, path.display());
    }
}

/// The first monitor that is not the primary; `None` with only one.
fn second_monitor() -> Option<Monitor> {
    monitors().into_iter().find(|m| !m.primary)
}

/// A 5×5 grid of the monitor's pixels, corners and edges included, and a row of its edge pixels
/// (the first, second and third from each corner along each edge) — monitor-relative.
fn grid(m: Space) -> Vec<(i32, i32)> {
    let at = |n: i32, size: i32| (i64::from(n) * i64::from(size - 1) / 4) as i32;
    let mut points: Vec<(i32, i32)> = (0..5)
        .flat_map(|j| (0..5).map(move |i| (at(i, m.width), at(j, m.height))))
        .collect();
    let (w, h) = (m.width, m.height);
    for d in [1, 2] {
        points.extend([(d, 0), (w - 1 - d, 0), (d, h - 1), (w - 1 - d, h - 1)]);
        points.extend([(0, d), (0, h - 1 - d), (w - 1, d), (w - 1, h - 1 - d)]);
    }
    points
}

fn pause(d: Duration) {
    std::thread::sleep(d);
}

/// The 1 ms timer period while a check runs, so its 0.5 ms looks are real (as the mouse and click
/// probes do).
struct FineTimer;

impl FineTimer {
    fn new() -> Self {
        // SAFETY: plain call; undone on drop.
        unsafe { windows::Win32::Media::timeBeginPeriod(1) };
        Self
    }
}

impl Drop for FineTimer {
    fn drop(&mut self) {
        // SAFETY: undoes `new`.
        unsafe { windows::Win32::Media::timeEndPeriod(1) };
    }
}

/// One grid through `SendInput`: `send` puts the cursor on a pixel; the error per point, the worst,
/// and how many landed off the target monitor.
fn grid_run(
    record: &mut Record,
    label: &str,
    m: Space,
    send: &dyn Fn((i32, i32)) -> bool,
) -> (i32, usize) {
    let mut worst = 0i32;
    let mut off = 0usize;
    for (x, y) in grid(m) {
        let target = (m.left + x, m.top + y);
        if !send(target) {
            record.line(format!("{label} {target:?}: not sent (refused)"));
            worst = i32::MAX;
            continue;
        }
        pause(Duration::from_millis(30));
        let at = physical_cursor();
        let error = (at.0 - target.0).abs().max((at.1 - target.1).abs());
        let on = m.contains(at.0, at.1);
        off += usize::from(!on);
        worst = worst.max(error);
        record.line(format!(
            "{label} {target:?} -> {at:?} error {error} px{}",
            if on { "" } else { "  OFF THE MONITOR" }
        ));
    }
    record.line(format!("{label}: worst {worst} px, {off} off the monitor"));
    (worst, off)
}

fn send_built(input: Option<INPUT>) -> bool {
    match input {
        // SAFETY: one mouse move built by the helper.
        Some(input) => unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) == 1 },
        None => false,
    }
}

/// `SendInput` with `MOUSEEVENTF_VIRTUALDESK` onto a grid of the second monitor (its edge pixels
/// included), three ways: (a) the event built in physical pixels and sent from this test's own
/// thread context (DPI-unaware: the build before the fix); (b) built and sent in one
/// per-monitor-v2 scope (`imp::send_desktop_pixel`, what the agent does); (c) from a thread that is
/// per-monitor-v2 for its whole life (the desktop app's context). Pass: (c) 0 px, (b) at most 1 px,
/// neither ever off the monitor. Today's primary path (`m` as fractions of the primary,
/// `imp::absolute_input`) is measured beside it in the test's own context and in (c), for the
/// record only.
#[test]
#[ignore = "moves the real cursor (never clicks); needs a second monitor"]
fn live_sendinput_virtualdesk_grid() {
    let _timer = FineTimer::new();
    let mut record = Record::new("sendinput-virtualdesk-grid");
    let Some(m) = second_monitor() else {
        return record.verdict("skip — only one monitor");
    };
    let primary = monitors().into_iter().find(|m| m.primary).map(|m| m.space);
    let _restore = RestoreCursor::new();
    let (worst_a, _) = grid_run(&mut record, "(a) own context", m.space, &|(x, y)| {
        send_built(crate::imp::desktop_pixel_input(x, y))
    });
    let (worst_b, off_b) = grid_run(&mut record, "(b) one scope", m.space, &|(x, y)| {
        crate::imp::send_desktop_pixel(x, y) == Some(true)
    });
    let primary_fraction = |p: Space| {
        move |(x, y): (i32, i32)| {
            let fx = (f64::from(x - p.left) + 0.5) / f64::from(p.width);
            let fy = (f64::from(y - p.top) + 0.5) / f64::from(p.height);
            send_built(Some(crate::imp::absolute_input(fx, fy)))
        }
    };
    if let Some(p) = primary {
        grid_run(
            &mut record,
            "(today, own context) primary m",
            p,
            &primary_fraction(p),
        );
    }
    // (c) and today's primary path in it, on a thread made per-monitor-v2 for its whole life.
    let space = m.space;
    let (text, worst_c, off_c) = std::thread::spawn(move || {
        use windows::Win32::UI::HiDpi::{
            SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        // SAFETY: changes only this thread, which ends with the check.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let mut inner = Record {
            name: "inner",
            text: String::new(),
        };
        let (worst, off) = grid_run(&mut inner, "(c) per-monitor-v2 thread", space, &|(x, y)| {
            send_built(crate::imp::desktop_pixel_input(x, y))
        });
        if let Some(p) = primary {
            grid_run(
                &mut inner,
                "(today, per-monitor-v2) primary m",
                p,
                &primary_fraction(p),
            );
        }
        (inner.text, worst, off)
    })
    .join()
    .unwrap();
    record.text.push_str(&text);
    record.line(format!(
        "worst: (a) {worst_a} px, (b) {worst_b} px, (c) {worst_c} px"
    ));
    let pass = worst_c == 0 && worst_b <= 1 && off_b == 0 && off_c == 0;
    record.verdict(&if pass {
        "pass — (c) exact, (b) within 1 px, never off the monitor".to_owned()
    } else {
        format!("fail — (b) {worst_b} px / {off_b} off, (c) {worst_c} px / {off_c} off")
    });
    assert!(pass);
}

/// The placements' starting points: the primary's top-left (a long way, across the seam), and the
/// primary's pixel just beside the monitor's top-left and bottom-left corner where there is one
/// (the corners where Windows holds the cursor).
fn starts(m: Space) -> Vec<(i32, i32)> {
    let mut out = vec![(1, 1)];
    let primary = monitors().into_iter().find(|m| m.primary).map(|m| m.space);
    for p in [
        (m.left - 1, m.top),
        (m.left + m.width, m.top),
        (m.left, m.top + m.height),
        (m.left, m.top - 1),
    ] {
        if primary.is_some_and(|s| s.contains(p.0, p.1)) {
            out.push(p);
        }
    }
    out
}

/// The HID placement's closed loop onto a grid of the second monitor (its edge pixels included),
/// from each start in [`starts`], as the router works it: the first relative step, a look every
/// 0.5 ms, a correction once the last step showed, at most 12 steps and 80 ms. Every step is
/// written down (its counts, the cursor before and after, the monitor each is on: the pixels a
/// count moved across the seam), with the pointer settings in force. Skipped when the driver is
/// not installed or another process holds it (a running agent).
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); needs a second monitor"]
fn live_hid_placement_grid() {
    hid_placement_grid("hid-placement-grid", false);
}

/// [`live_hid_placement_grid`] as a session sees it: the product's pointer-precision hold taken for
/// its duration ([`session_hold`]) — on a PC whose stored setting has acceleration on, it is off
/// while the grid runs.
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); needs a second monitor; switches the pointer precision off for its duration when the PC has it on and gives the stored setting back"]
fn live_hid_placement_grid_in_session() {
    hid_placement_grid("hid-placement-grid-in-session", true);
}

fn hid_placement_grid(name: &'static str, in_session: bool) {
    let _timer = FineTimer::new();
    let mut record = Record::new(name);
    let Some(m) = second_monitor() else {
        return record.verdict("skip — only one monitor");
    };
    let device = match platform::Device::open() {
        Ok(Some(device)) => device,
        Ok(None) => return record.verdict("skip — the FakerInput driver is not installed"),
        Err(error) => {
            return record.verdict(&format!(
                "skip — the driver could not be opened (held by a running agent?): {error:#}"
            ))
        }
    };
    let mut state = State::new(device);
    let _restore = RestoreCursor::new();
    // Declared before the hold, so it puts back the exact live value after the hold's give-back.
    let _mouse = in_session.then(RestoreMouse::new);
    let hold = in_session.then(|| session_hold(&mut record));
    let mut world = SystemCursor;
    let mut sync = CursorSync::new();
    let now = Instant::now();
    sync.begin_session(&mut world, now);
    sync.set_monitor(Some(m.space));
    let which = |p: (i32, i32)| {
        monitors()
            .iter()
            .position(|m| m.space.contains(p.0, p.1))
            .map_or("none".to_owned(), |i| format!("monitor {i}"))
    };
    let (mut failed, mut tried) = (0, 0);
    let mut worst_steps = 0;
    let mut worst_ms = 0.0f64;
    for start in starts(m.space) {
        for (x, y) in grid(m.space) {
            tried += 1;
            warp(start);
            pause(Duration::from_millis(60));
            let target = (m.space.left + x, m.space.top + y);
            let t = (
                (f64::from(x) + 0.5) / f64::from(m.space.width),
                (f64::from(y) + 0.5) / f64::from(m.space.height),
            );
            let mut trail = Vec::new();
            let started = Instant::now();
            let mut steps = 0u32;
            let mut last = physical_cursor();
            match sync.absolute_plan(t, RelPath::Hid, &mut world, started) {
                Some(Plan::Place { cx, cy, .. }) => {
                    state.movement(cx, cy).unwrap();
                    trail.push(((cx, cy), last));
                    steps = 1;
                }
                Some(Plan::Nothing) => {}
                other => unreachable!("{other:?}"),
            }
            let mut moves = Vec::new();
            let outcome = loop {
                pause(ORDER_POLL);
                let now = Instant::now();
                let at = physical_cursor();
                if at != last {
                    moves.push((last, at));
                    last = at;
                }
                let age = now - started;
                let may_step = age < PLACE_MAX_WAIT && steps < PLACE_MAX_STEPS;
                match sync.place(target, may_step, &mut world, now) {
                    Placement::There { error } => break Ok(error),
                    Placement::Off {
                        step: Some((cx, cy)),
                        ..
                    } => {
                        state.movement(cx, cy).unwrap();
                        trail.push(((cx, cy), at));
                        steps += 1;
                    }
                    Placement::InFlight if age < PLACE_MAX_WAIT => {}
                    Placement::InFlight => break Err("a step did not show in time".to_owned()),
                    Placement::Off { error, step: None } => {
                        break Err(format!("stopped {error:?} off"))
                    }
                    Placement::Unreadable => break Err("the cursor is unreadable".to_owned()),
                }
            };
            let ms = started.elapsed().as_secs_f64() * 1000.0;
            worst_steps = worst_steps.max(steps);
            worst_ms = worst_ms.max(ms);
            let at = physical_cursor();
            let on = m.space.contains(at.0, at.1);
            match outcome {
                Ok(error) if on => record.line(format!(
                    "from {start:?} to {target:?}: there at {at:?}, error {error:?}, {steps} \
                     steps, {ms:.1} ms"
                )),
                other => {
                    failed += 1;
                    record.line(format!(
                        "from {start:?} to {target:?}: NOT there ({other:?}, on the monitor: \
                         {on}) at {at:?}, {steps} steps, {ms:.1} ms"
                    ));
                }
            }
            for ((cx, cy), from) in &trail {
                record.line(format!(
                    "    step counts ({cx}, {cy}) from {from:?} ({})",
                    which(*from)
                ));
            }
            for (from, to) in &moves {
                record.line(format!(
                    "    moved {from:?} ({}) -> {to:?} ({})",
                    which(*from),
                    which(*to)
                ));
            }
        }
    }
    record.line(format!(
        "pointer settings {:?}; tolerance {} px; worst {worst_steps} steps, {worst_ms:.1} ms",
        sync.settings(),
        sync.place_tolerance()
    ));
    if let Some(hold) = hold {
        drop(hold);
        record.line(format!(
            "the hold released: SPI_GETMOUSE {:?}",
            try_read_mouse()
        ));
    }
    let pass = failed == 0;
    record.verdict(&if pass {
        "pass — every point placed on the monitor within the tolerance and the bounds".to_owned()
    } else {
        format!("fail — {failed} of {tried} points not placed")
    });
    assert!(pass);
}

/// The cursor read the input side compares with the monitor list: on every monitor (scaled ones
/// with a negative origin included), the per-monitor-v2 read and the agent's cursor sample are the
/// pixel the cursor was put on; the read in the test binary's own (unaware) context is recorded
/// beside it, to show what a scaled read would have said.
#[test]
#[ignore = "moves the real cursor (never clicks)"]
fn live_cursor_read_dpi_equality() {
    let mut record = Record::new("cursor-read-dpi-equality");
    let _restore = RestoreCursor::new();
    let mut failed = 0;
    for m in monitors() {
        let s = m.space;
        for (fx, fy) in [(0, 0), (1, 1), (2, 2), (0, 2), (2, 0)] {
            let p = (
                s.left + (i64::from(fx) * i64::from(s.width - 1) / 2) as i32,
                s.top + (i64::from(fy) * i64::from(s.height - 1) / 2) as i32,
            );
            warp(p);
            pause(Duration::from_millis(20));
            let physical = physical_cursor();
            let own = own_context_cursor();
            let sample = crate::imp::cursor_sample().map(|c| (c.x, c.y));
            // The HID router's read (its ordering wait and the activation click).
            let router = platform::cursor_pos().ok();
            let ok = physical == p && sample == Some(p) && router == Some(p);
            failed += usize::from(!ok);
            record.line(format!(
                "dpi {} {p:?}: physical {physical:?}, sample {sample:?}, router {router:?}, own                  context {own:?}{}",
                m.dpi,
                if ok { "" } else { "  MISMATCH" }
            ));
        }
    }
    let pass = failed == 0;
    record.verdict(&if pass {
        "pass — the physical read and the sample are the pixel on every monitor".to_owned()
    } else {
        format!("fail — {failed} reads differ")
    });
    assert!(pass);
}

/// The exact (finger) mode on the second monitor, through `SendInput` relative moves as the planner
/// plans them: pushed far past each edge the cursor stops on it — never onto the neighbouring
/// monitor — and 30 px of hand back moves it about 30 px back at once (no carry kept at the edge).
#[test]
#[ignore = "moves the real cursor (never clicks); needs a second monitor"]
fn live_relative_clamp_edges() {
    let mut record = Record::new("relative-clamp-edges");
    let Some(m) = second_monitor() else {
        return record.verdict("skip — only one monitor");
    };
    let _restore = RestoreCursor::new();
    let s = m.space;
    let mut failed = 0;
    for (dir, edge) in [
        ((-1.0, 0.0), "left"),
        ((1.0, 0.0), "right"),
        ((0.0, -1.0), "top"),
        ((0.0, 1.0), "bottom"),
    ] {
        warp((s.left + s.width / 2, s.top + s.height / 2));
        pause(Duration::from_millis(60));
        let mut world = SystemCursor;
        let mut sync = CursorSync::new();
        sync.begin_session(&mut world, Instant::now());
        sync.set_monitor(Some(s));
        let hand = |k: f64| RelEvent {
            dx: dir.0 * k / f64::from(s.width),
            dy: dir.1 * k / f64::from(s.height),
            x: None,
            y: None,
            s: None,
        };
        let send = |cx: i32, cy: i32| {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: cx,
                        dy: cy,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            // SAFETY: one relative mouse move.
            unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        };
        let mut left_it = None;
        let strokes = (f64::from(s.width.max(s.height)) / 37.3) as usize + 20;
        for _ in 0..strokes {
            let plan = sync.plan(
                hand(37.3),
                false,
                RelPath::SendInput,
                &mut world,
                Instant::now(),
            );
            if let Plan::Relative { cx, cy } = plan {
                send(cx, cy);
            }
            pause(Duration::from_millis(16));
            let at = physical_cursor();
            if !s.contains(at.0, at.1) && left_it.is_none() {
                left_it = Some(at);
            }
        }
        pause(Duration::from_millis(40));
        let at_edge = physical_cursor();
        // On the edge pixel, or as near as whole counts reach (a count is 1.25 px at 125 %).
        let short = match edge {
            "left" => at_edge.0 - s.left,
            "right" => s.left + s.width - 1 - at_edge.0,
            "top" => at_edge.1 - s.top,
            _ => s.top + s.height - 1 - at_edge.1,
        };
        let on_edge = (0..=1).contains(&short);
        let plan = sync.plan(
            hand(-30.0),
            false,
            RelPath::SendInput,
            &mut world,
            Instant::now(),
        );
        let counts = match plan {
            Plan::Relative { cx, cy } => {
                send(cx, cy);
                (cx, cy)
            }
            _ => (0, 0),
        };
        pause(Duration::from_millis(40));
        let back = physical_cursor();
        let moved = (back.0 - at_edge.0).abs() + (back.1 - at_edge.1).abs();
        let ok = on_edge && left_it.is_none() && (27..=33).contains(&moved);
        failed += usize::from(!ok);
        let per_count = f64::from(moved) / f64::from(counts.0.abs().max(counts.1.abs()).max(1));
        record.line(format!(
            "{edge}: stopped at {at_edge:?} (on the edge: {on_edge}), left the monitor: {left_it:?}, \
             30 px back: counts {counts:?}, moved {moved} px ({per_count:.2} px per count){}",
            if ok { "" } else { "  FAIL" }
        ));
    }
    let pass = failed == 0;
    record.verdict(&if pass {
        "pass — every edge held, and the way back is immediate".to_owned()
    } else {
        format!("fail — {failed} of 4 edges")
    });
    assert!(pass);
}

// ── "Enhance pointer precision": the toggle and what the setting costs ─────────────────────────
//
// The probes below read the setting first and put back exactly what they read on every exit (a
// guard, also on a failed assert or a panic); they set it with `fWinIni = 0` only (nothing written
// to the registry, no broadcast asked for). A sign-out also brings the stored value back.

/// `SPI_GETMOUSE`: the two thresholds and the acceleration (non-zero: "Enhance pointer precision").
fn read_mouse() -> [i32; 3] {
    try_read_mouse().unwrap()
}

/// `SPI_SETMOUSE` for this session only (`fWinIni = 0`): whether Windows took it, and how long the
/// call took.
fn write_mouse(mut mouse: [i32; 3]) -> (windows::core::Result<()>, Duration) {
    let started = Instant::now();
    // SAFETY: SPI_SETMOUSE reads three ints from `mouse`, live for the call.
    let result = unsafe {
        SystemParametersInfoW(
            SPI_SETMOUSE,
            0,
            Some(mouse.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    (result, started.elapsed())
}

/// The pointer speed slider (1..=20).
fn read_speed() -> u32 {
    try_read_speed().unwrap()
}

/// Windows' own setting for the acceleration, on when the probe needs it on: the default
/// thresholds of "Enhance pointer precision".
const PRECISION_ON: [i32; 3] = [6, 10, 1];
const PRECISION_OFF: [i32; 3] = [0, 0, 0];

/// Puts back the `SPI_GETMOUSE` values read when made, on every exit.
struct RestoreMouse([i32; 3]);

impl RestoreMouse {
    fn new() -> Self {
        Self(read_mouse())
    }
}

impl Drop for RestoreMouse {
    fn drop(&mut self) {
        if let (Err(error), _) = write_mouse(self.0) {
            println!(
                "could not put the pointer settings back to {:?}: {error}",
                self.0
            );
        }
    }
}

/// `HKCU\Control Panel\Mouse` values the toggle must leave alone, as stored.
fn stored_mouse() -> Vec<(&'static str, String)> {
    ["MouseSpeed", "MouseThreshold1", "MouseThreshold2"]
        .into_iter()
        .map(|name| {
            let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
            let mut buffer = [0u16; 32];
            let mut bytes = std::mem::size_of_val(&buffer) as u32;
            // SAFETY: `buffer` and `bytes` describe a live buffer; the names are NUL-terminated.
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Control Panel\\Mouse"),
                    PCWSTR(wide.as_ptr()),
                    RRF_RT_REG_SZ,
                    None,
                    Some(buffer.as_mut_ptr().cast()),
                    Some(&mut bytes),
                )
            };
            let value = if status.is_ok() {
                let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                String::from_utf16_lossy(&buffer[..len])
            } else {
                format!("<unreadable: {status:?}>")
            };
            (name, value)
        })
        .collect()
}

/// `WM_SETTINGCHANGE` messages the probe's hidden window received, and their `wParam`s.
static SETTING_CHANGES: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());

unsafe extern "system" fn settings_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_SETTINGCHANGE {
        if let Ok(mut seen) = SETTING_CHANGES.lock() {
            seen.push(wparam.0);
        }
    }
    // SAFETY: forwarding the window's own message.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// A hidden top-level window of the probe's own (a broadcast reaches top-level windows only, not
/// message-only ones), pumped by [`SettingsWindow::pump`] on the probe's thread; destroyed on drop.
struct SettingsWindow {
    hwnd: HWND,
    instance: HINSTANCE,
}

const SETTINGS_CLASS: PCWSTR = w!("AfkLinkPrecisionProbeSettings");

impl SettingsWindow {
    fn new() -> Self {
        // SAFETY: the null name asks for this executable's module.
        let instance = HINSTANCE(unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap().0);
        let class = WNDCLASSW {
            lpfnWndProc: Some(settings_window_proc),
            hInstance: instance,
            lpszClassName: SETTINGS_CLASS,
            ..Default::default()
        };
        // SAFETY: `class` and its static name are live for the call. A second registration (a probe
        // run before in this process) fails harmlessly: the class is the same.
        let _ = unsafe { RegisterClassW(&class) };
        // SAFETY: the class is registered; a top-level window that is never shown.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                SETTINGS_CLASS,
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
        }
        .unwrap();
        SETTING_CHANGES.lock().unwrap().clear();
        Self { hwnd, instance }
    }

    /// Delivers what was sent or posted to the thread's windows.
    fn pump(&self) {
        let mut message = MSG::default();
        // SAFETY: a live MSG; messages of this thread's windows.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: the message just taken.
            unsafe { DispatchMessageW(&message) };
        }
    }

    /// One `WM_SETTINGCHANGE` sent to itself: the count works (the control, taken off after).
    fn control(&self) -> bool {
        let before = SETTING_CHANGES.lock().unwrap().len();
        // SAFETY: the window is live and this thread's.
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETTINGCHANGE,
                Some(WPARAM(SPI_SETMOUSE.0 as usize)),
                Some(LPARAM(0)),
            )
        };
        let mut seen = SETTING_CHANGES.lock().unwrap();
        let counted = seen.len() == before + 1;
        seen.truncate(before);
        counted
    }

    fn received(&self) -> Vec<usize> {
        self.pump();
        SETTING_CHANGES.lock().unwrap().clone()
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        // SAFETY: the window and class this made.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(SETTINGS_CLASS, Some(self.instance));
        }
    }
}

/// The primary monitor.
fn primary() -> Monitor {
    monitors().into_iter().find(|m| m.primary).unwrap()
}

/// What one relative HID report did: px moved along x and y, and when it showed (`None`: not within
/// the bound).
struct Shown {
    moved: (i32, i32),
    after: Option<Duration>,
}

/// Sends one relative report and looks at the cursor about every 0.5 ms until it moves, at most
/// `bound`; then once more 3 ms later, for the whole of the move.
fn one_report(state: &mut State<platform::Device>, counts: (i32, i32), bound: Duration) -> Shown {
    let from = physical_cursor();
    state.movement(counts.0, counts.1).unwrap();
    let sent = Instant::now();
    let after = loop {
        if physical_cursor() != from {
            break Some(sent.elapsed());
        }
        if sent.elapsed() >= bound {
            break None;
        }
        pause(Duration::from_micros(500));
    };
    pause(Duration::from_millis(3));
    let to = physical_cursor();
    Shown {
        moved: (to.0 - from.0, to.1 - from.1),
        after,
    }
}

/// Min, median and max of `values`.
fn spread(values: &mut [f64]) -> (f64, f64, f64) {
    values.sort_by(f64::total_cmp);
    match values {
        [] => (0.0, 0.0, 0.0),
        _ => (
            values[0],
            values[values.len() / 2],
            values[values.len() - 1],
        ),
    }
}

/// The HID device, or why a probe is skipped.
fn device_or_skip() -> Result<State<platform::Device>, String> {
    match platform::Device::open() {
        Ok(Some(device)) => Ok(State::new(device)),
        Ok(None) => Err("skip — the FakerInput driver is not installed".to_owned()),
        Err(error) => Err(format!(
            "skip — the driver could not be opened (held by a running agent?): {error:#}"
        )),
    }
}

/// The counts of one probe report, and the share of linear it must be within to count as linear.
const PROBE_COUNTS: i32 = 300;
const LINEAR_WITHIN: f64 = 0.01;

/// One report's px against linear: "linear", "accelerated" (over 1.5 times) or "other".
fn kind_of(px: i32, linear: f64) -> &'static str {
    let ratio = f64::from(px) / linear;
    if (ratio - 1.0).abs() <= LINEAR_WITHIN {
        "linear"
    } else if ratio > 1.5 {
        "accelerated"
    } else {
        "other"
    }
}

/// Does switching "Enhance pointer precision" act at once and leave no trace? One 300-count
/// relative HID report along x from a quarter into the primary, right after `SPI_SETMOUSE`: 100
/// times switched off from on (it must be linear, `300 × dpi/96 × the speed's factor`) and 50 more
/// with a 2 ms pause first, then 100 times switched back on right after a linear report showed (it
/// must be accelerated again) and 50 more with the pause. Written down: every trial's px and time to
/// show, how many differ from linear by over 1 %, the cost of each call, the stored
/// `HKCU\Control Panel\Mouse` values before and after, and the `WM_SETTINGCHANGE` messages a hidden
/// window of the probe's own received. When the PC has precision off, the probe switches it on first
/// and back off at the end. Runs about 15 s; moves the cursor across a quarter of the primary.
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); switches the pointer precision for this session and puts it back"]
fn live_precision_toggle_timing() {
    let _timer = FineTimer::new();
    let mut record = Record::new("precision-toggle-timing");
    let mut state = match device_or_skip() {
        Ok(state) => state,
        Err(skip) => return record.verdict(&skip),
    };
    let _cursor = RestoreCursor::new();
    let stored_before = stored_mouse();
    let restore = RestoreMouse::new();
    let read_before = restore.0;
    let window = SettingsWindow::new();
    let control = window.control();
    let p = primary();
    let speed = read_speed();
    let linear =
        f64::from(PROBE_COUNTS) * f64::from(p.dpi) / 96.0 * crate::cursor_sync::speed_factor(speed);
    record.line(format!(
        "SPI_GETMOUSE before {read_before:?}; speed {speed}; primary dpi {}; linear for \
         {PROBE_COUNTS} counts {linear:.1} px; stored before {stored_before:?}; the settings \
         window's own control counted: {control}",
        p.dpi
    ));
    let mut costs = Vec::new();
    let set = |mouse: [i32; 3], costs: &mut Vec<f64>| {
        let (result, took) = write_mouse(mouse);
        costs.push(took.as_secs_f64() * 1000.0);
        result.unwrap();
    };
    if read_before[2] == 0 {
        set(PRECISION_ON, &mut costs);
        record.line("precision was off at the PC: switched on for the probe");
        pause(Duration::from_millis(20));
    }
    let start = (
        p.space.left + p.space.width / 4,
        p.space.top + p.space.height / 2,
    );
    let bound = Duration::from_millis(50);
    // (switched to, pause after the call) → trials
    let mut summary = Vec::new();
    for (to, wait, trials) in [
        (PRECISION_OFF, Duration::ZERO, 100),
        (PRECISION_OFF, Duration::from_millis(2), 50),
        (PRECISION_ON, Duration::ZERO, 100),
        (PRECISION_ON, Duration::from_millis(2), 50),
    ] {
        let (mut linear_n, mut accelerated_n, mut other_n, mut late) = (0, 0, 0, 0);
        let mut times = Vec::new();
        let mut first_kind = "";
        for trial in 0..trials {
            warp(start);
            pause(Duration::from_millis(15));
            window.pump();
            // From the other setting: on before switching off; off and a report shown right before
            // switching on (the 300 counts then start 30 counts further along).
            if to == PRECISION_OFF {
                set(PRECISION_ON, &mut costs);
                pause(Duration::from_millis(10));
            } else {
                set(PRECISION_OFF, &mut costs);
                pause(Duration::from_millis(10));
                let _ = one_report(&mut state, (30, 0), bound);
            }
            set(to, &mut costs);
            if !wait.is_zero() {
                pause(wait);
            }
            let shown = one_report(&mut state, (PROBE_COUNTS, 0), bound);
            let kind = kind_of(shown.moved.0, linear);
            if trial == 0 {
                first_kind = kind;
            }
            match kind {
                "linear" => linear_n += 1,
                "accelerated" => accelerated_n += 1,
                _ => other_n += 1,
            }
            match shown.after {
                Some(after) => times.push(after.as_secs_f64() * 1000.0),
                None => late += 1,
            }
            record.line(format!(
                "  {} pause {:?} trial {trial}: moved {:?} px ({:.3} of linear), shown after {}, {kind}",
                if to == PRECISION_OFF { "off" } else { "on " },
                wait,
                shown.moved,
                f64::from(shown.moved.0) / linear,
                shown
                    .after
                    .map_or("not within 50 ms".to_owned(), |a| format!("{:.2} ms", a.as_secs_f64() * 1000.0)),
            ));
        }
        let (lo, mid, hi) = spread(&mut times);
        let line = format!(
            "switched {} with pause {wait:?}: {trials} trials — linear {linear_n}, accelerated \
             {accelerated_n}, other {other_n}, not shown within 50 ms {late}; the first trial \
             {first_kind}; time to show min {lo:.2} / median {mid:.2} / max {hi:.2} ms",
            if to == PRECISION_OFF { "off" } else { "on" }
        );
        record.line(&line);
        summary.push((to, linear_n, accelerated_n, trials, line));
    }
    let received = window.received();
    drop(restore);
    let read_after = read_mouse();
    let stored_after = stored_mouse();
    let (lo, mid, hi) = spread(&mut costs);
    record.line(format!(
        "SPI_SETMOUSE calls {}: min {lo:.3} / median {mid:.3} / max {hi:.3} ms",
        costs.len()
    ));
    record.line(format!(
        "WM_SETTINGCHANGE received during the probe: {} (wParam {received:?})",
        received.len()
    ));
    record.line(format!(
        "SPI_GETMOUSE after the restore {read_after:?} (before {read_before:?}); stored after \
         {stored_after:?}"
    ));
    let off_ok = summary
        .iter()
        .filter(|s| s.0 == PRECISION_OFF)
        .all(|s| s.1 == s.3);
    let on_ok = summary
        .iter()
        .filter(|s| s.0 == PRECISION_ON)
        .all(|s| s.2 == s.3);
    let restored = read_after == read_before;
    let stored = stored_after == stored_before;
    let quiet = received.is_empty();
    let pass = off_ok && on_ok && restored && stored && quiet && control;
    record.verdict(&if pass {
        "pass — every report after switching off was linear and after switching on accelerated, \
         the call cost is above, nothing stored changed, no WM_SETTINGCHANGE, the setting is back"
            .to_owned()
    } else {
        format!(
            "fail — off always linear: {off_ok}; on always accelerated: {on_ok}; restored: \
             {restored}; stored unchanged: {stored}; no WM_SETTINGCHANGE: {quiet}; the window's \
             control counted: {control}"
        )
    });
}

/// The foreground window's process: its id, and its elevation and integrity as read.
fn foreground_facts() -> (u32, serde_json::Value) {
    // SAFETY: plain calls; `pid` is a live output.
    let pid = unsafe {
        let window = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        pid
    };
    (pid, super::mouse_probe::process_facts(pid))
}

/// `live_precision_toggle_timing`'s switch off with an elevated window in front: 20 times, on →
/// off → one 300-count report → linear? Nothing here calls `SetCursorPos` (Windows refuses it to a
/// process that is not elevated while an elevated window has the front): the cursor is placed, and
/// put back, by the driver's absolute report; a refused Win32 call ends the probe with a verdict
/// that names it, the setting put back all the same. The probe does not start that window; it reads the
/// foreground window's integrity before and after and is "not measured" when it reads lower than
/// high (one it cannot read is measured, and said so). Written down: whether `SPI_SETMOUSE` succeeded each time, every report's px. Runs about
/// 2 s; moves the cursor across a quarter of the primary, over whatever window is there.
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); switches the pointer precision for this session and puts it back; needs an elevated window in front"]
fn live_precision_toggle_under_elevated() {
    let _timer = FineTimer::new();
    let mut record = Record::new("precision-toggle-under-elevated");
    let (pid, facts) = foreground_facts();
    record.line(format!("foreground process {pid}: {facts}"));
    // Unreadable is measured all the same, and said: a process that is not elevated may be refused
    // an elevated one's token.
    let integrity = facts.get("integrity").and_then(serde_json::Value::as_str);
    let unreadable = integrity.is_none();
    if !unreadable && !matches!(integrity, Some("high" | "system")) {
        return record.verdict("skip — not measured: the foreground window is not elevated");
    }
    let mut state = match device_or_skip() {
        Ok(state) => state,
        Err(skip) => return record.verdict(&skip),
    };
    let Some(p) = monitors().into_iter().find(|m| m.primary) else {
        return record.verdict("not measured: no primary monitor was found");
    };
    // No `SetCursorPos` here: Windows refuses it to a process that is not elevated while an
    // elevated window has the front. The cursor is placed by the driver's absolute report.
    let original = match try_cursor() {
        Ok(at) => at,
        Err(error) => {
            record.line(format!("GetCursorPos: {error}"));
            return record.verdict(
                "not measured: GetCursorPos refused under the elevated window (no travel to read)",
            );
        }
    };
    let read_before = match try_read_mouse() {
        Ok(mouse) => mouse,
        Err(error) => {
            record.line(format!("SPI_GETMOUSE: {error}"));
            return record.verdict("not measured: SPI_GETMOUSE refused under the elevated window");
        }
    };
    let restore = RestoreMouse(read_before);
    let speed = try_read_speed();
    let factor = speed
        .as_ref()
        .map_or(1.0, |&speed| crate::cursor_sync::speed_factor(speed));
    let linear = f64::from(PROBE_COUNTS) * f64::from(p.dpi) / 96.0 * factor;
    record.line(format!(
        "cursor at the start {original:?}; SPI_GETMOUSE before {read_before:?}; speed {speed:?}; \
         primary dpi {}; linear {linear:.1} px",
        p.dpi
    ));
    let start = (
        p.space.left + p.space.width / 4,
        p.space.top + p.space.height / 2,
    );
    let outcome = elevated_trials(&mut record, &mut state, p.space, start, linear);
    drop(restore);
    let read_after = try_read_mouse();
    record.line(format!(
        "SPI_GETMOUSE after the restore {read_after:?} (before {read_before:?})"
    ));
    // The cursor back where it was, by the driver too (report 4 reaches the primary only).
    if p.space.contains(original.0, original.1) {
        if let Err(error) = place_by_driver(&mut state, p.space, original) {
            record.line(format!("putting the cursor back: {error}"));
        }
    } else {
        record.line(format!(
            "the cursor started at {original:?}, off the primary: left where the probe ended"
        ));
    }
    let (_, facts_after) = foreground_facts();
    record.line(format!("foreground after: {facts_after}"));
    let restored = read_after.as_ref().is_ok_and(|&after| after == read_before);
    let caveat = if unreadable {
        "the foreground window's integrity was unreadable (see above); "
    } else {
        ""
    };
    record.verdict(&match outcome {
        Err(refused) => {
            format!("not measured: {refused} under the elevated window; restored: {restored}")
        }
        Ok(t) if t.linear == 20 && t.set_refused == 0 && t.read_back_differs == 0 && restored => {
            format!(
                "pass — {caveat}with that window in front every SPI_SETMOUSE succeeded and read \
                 back, every report after switching off was linear; the setting is back"
            )
        }
        Ok(t) => format!(
            "fail — {caveat}linear {} of 20; SPI_SETMOUSE refused {}; read back otherwise {}; \
             restored: {restored}",
            t.linear, t.set_refused, t.read_back_differs
        ),
    });
}

/// What [`live_precision_toggle_under_elevated`]'s trials found.
struct ElevatedTrials {
    linear: usize,
    set_refused: usize,
    read_back_differs: usize,
}

/// 20 times: the cursor to `start` by the driver, precision on, off (each call's result and what
/// `SPI_GETMOUSE` reads back after it), one 300-count report. `Err`: the Win32 call refused, after
/// which nothing is measured.
fn elevated_trials(
    record: &mut Record,
    state: &mut State<platform::Device>,
    primary: Space,
    start: (i32, i32),
    linear: f64,
) -> Result<ElevatedTrials, String> {
    let mut t = ElevatedTrials {
        linear: 0,
        set_refused: 0,
        read_back_differs: 0,
    };
    for trial in 0..20 {
        place_by_driver(state, primary, start)?;
        pause(Duration::from_millis(15));
        let mut switch = |to: [i32; 3]| {
            let (result, took) = write_mouse(to);
            let read = try_read_mouse();
            t.set_refused += usize::from(result.is_err());
            t.read_back_differs += usize::from(read.as_ref().ok() != Some(&to));
            format!(
                "SPI_SETMOUSE {to:?} {} in {:.3} ms, read back {read:?}",
                match &result {
                    Ok(()) => "succeeded".to_owned(),
                    Err(error) => format!("failed ({error})"),
                },
                took.as_secs_f64() * 1000.0
            )
        };
        let on = switch(PRECISION_ON);
        pause(Duration::from_millis(10));
        let off = switch(PRECISION_OFF);
        let shown = try_one_report(state, (PROBE_COUNTS, 0), Duration::from_millis(50))?;
        let kind = kind_of(shown.moved.0, linear);
        t.linear += usize::from(kind == "linear");
        record.line(format!(
            "  trial {trial}: on: {on}; off: {off}; moved {:?} px ({:.3} of linear), shown after \
             {}, {kind}",
            shown.moved,
            f64::from(shown.moved.0) / linear,
            shown
                .after
                .map_or("not within 50 ms".to_owned(), |a| format!(
                    "{:.2} ms",
                    a.as_secs_f64() * 1000.0
                )),
        ));
    }
    Ok(t)
}

/// The cursor, in physical pixels, or why it could not be read.
fn try_cursor() -> Result<(i32, i32), String> {
    let mut p = POINT::default();
    // SAFETY: writes into a local POINT.
    in_physical_pixels(|| unsafe { GetCursorPos(&mut p) })
        .map(|()| (p.x, p.y))
        .map_err(|e| format!("GetCursorPos refused: {e}"))
}

/// [`read_mouse`], or why it could not be read.
fn try_read_mouse() -> Result<[i32; 3], String> {
    let mut mouse = [0i32; 3];
    // SAFETY: SPI_GETMOUSE writes three ints into `mouse`.
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSE,
            0,
            Some(mouse.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map(|()| mouse)
    .map_err(|e| format!("SPI_GETMOUSE refused: {e}"))
}

/// [`read_speed`], or why it could not be read.
fn try_read_speed() -> Result<u32, String> {
    let mut speed = 0i32;
    // SAFETY: SPI_GETMOUSESPEED writes one int into `speed`.
    unsafe {
        SystemParametersInfoW(
            SPI_GETMOUSESPEED,
            0,
            Some((&raw mut speed).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map(|()| u32::try_from(speed).unwrap_or(0))
    .map_err(|e| format!("SPI_GETMOUSESPEED refused: {e}"))
}

/// The cursor onto pixel `at` of the primary by the driver's absolute report (report 4, as the
/// product places it there), then seen there within 50 ms.
fn place_by_driver(
    state: &mut State<platform::Device>,
    primary: Space,
    at: (i32, i32),
) -> Result<(), String> {
    state
        .position(at.0, at.1, primary.width, primary.height)
        .map_err(|e| format!("the driver's absolute report failed: {e:#}"))?;
    let sent = Instant::now();
    loop {
        let now = try_cursor()?;
        if (now.0 - at.0).abs() <= 1 && (now.1 - at.1).abs() <= 1 {
            return Ok(());
        }
        if sent.elapsed() >= Duration::from_millis(50) {
            return Err(format!(
                "the driver's absolute report onto {at:?} left the cursor at {now:?}"
            ));
        }
        pause(Duration::from_micros(500));
    }
}

/// [`one_report`] with every failure a reason instead of a panic.
fn try_one_report(
    state: &mut State<platform::Device>,
    counts: (i32, i32),
    bound: Duration,
) -> Result<Shown, String> {
    let from = try_cursor()?;
    state
        .movement(counts.0, counts.1)
        .map_err(|e| format!("the driver's relative report failed: {e:#}"))?;
    let sent = Instant::now();
    let after = loop {
        if try_cursor()? != from {
            break Some(sent.elapsed());
        }
        if sent.elapsed() >= bound {
            break None;
        }
        pause(Duration::from_micros(500));
    };
    pause(Duration::from_millis(3));
    let to = try_cursor()?;
    Ok(Shown {
        moved: (to.0 - from.0, to.1 - from.1),
        after,
    })
}

/// A person's hand moves on the primary, for [`live_exact_mode_accuracy`]: (px along x, along y,
/// ms before the next), about 150 of them — small (2–10 px), medium (30–120) and large (300–800) in
/// mixed directions, slow (60 ms apart) and fast (8 ms) — the same every run.
fn hand_script() -> Vec<(f64, f64, u64)> {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut moves = Vec::new();
    for i in 0..150 {
        let (lo, hi) = match i % 3 {
            0 => (2.0, 10.0),
            1 => (30.0, 120.0),
            _ => (300.0, 800.0),
        };
        let length: f64 = lo + (hi - lo) * next();
        let angle = std::f64::consts::TAU * next();
        let pace = if (i / 25) % 2 == 0 { 60 } else { 8 };
        moves.push((length * angle.cos(), length * angle.sin(), pace));
    }
    moves
}

/// One size class's errors: px and share of the asked length.
#[derive(Default)]
struct Errors {
    px: Vec<f64>,
    share: Vec<f64>,
    drift: Vec<f64>,
}

/// The released touchpad (exact) mode on the primary, through the real planner on the HID path:
/// [`hand_script`]'s moves, kept a fifth of the monitor away from its edges (a move that would leave
/// that box goes the other way). For each move the px asked, the px the cursor moved and the error;
/// per size class the median and worst error, in px and as a share of the move, and the drift — the
/// cursor against where the hand has taken it since the start, after the planner's own correction
/// in the moves before. Run twice in one go, precision on and then off (a fresh planner each), the
/// setting put back after. No pass or fail beyond running to the end. Runs about 10 s; moves the
/// cursor over the middle of the primary.
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); switches the pointer precision for this session and puts it back"]
fn live_exact_mode_accuracy() {
    let _timer = FineTimer::new();
    let mut record = Record::new("exact-mode-accuracy");
    let mut state = match device_or_skip() {
        Ok(state) => state,
        Err(skip) => return record.verdict(&skip),
    };
    let _cursor = RestoreCursor::new();
    let restore = RestoreMouse::new();
    let read_before = restore.0;
    let p = primary().space;
    record.line(format!(
        "SPI_GETMOUSE before {read_before:?}; speed {}",
        read_speed()
    ));
    let mut medians = Vec::new();
    for (label, mouse) in [
        ("precision on", PRECISION_ON),
        ("precision off", PRECISION_OFF),
    ] {
        write_mouse(mouse).0.unwrap();
        pause(Duration::from_millis(30));
        medians.push((label, exact_run(&mut record, &mut state, label, p)));
    }
    drop(restore);
    let read_after = read_mouse();
    record.line(format!(
        "SPI_GETMOUSE after the restore {read_after:?} (before {read_before:?})"
    ));
    record.verdict(&format!(
        "ran to the end — median error {}; the setting is back: {}",
        medians
            .iter()
            .map(|(label, m)| format!("{label} {:.1} %", 100.0 * m))
            .collect::<Vec<_>>()
            .join(", "),
        read_after == read_before
    ));
}

/// [`live_exact_mode_accuracy`] as a session sees it: one run with the PC's own setting under the
/// product's pointer-precision hold ([`session_hold`]) — on a PC whose stored setting has
/// acceleration on, it is off while the moves run. Runs about 5 s.
#[test]
#[ignore = "moves the real cursor through the FakerInput driver (never clicks); switches the pointer precision off for its duration when the PC has it on and gives the stored setting back"]
fn live_exact_mode_accuracy_in_session() {
    let _timer = FineTimer::new();
    let mut record = Record::new("exact-mode-accuracy-in-session");
    let mut state = match device_or_skip() {
        Ok(state) => state,
        Err(skip) => return record.verdict(&skip),
    };
    let _cursor = RestoreCursor::new();
    let restore = RestoreMouse::new();
    let read_before = restore.0;
    let p = primary().space;
    record.line(format!(
        "SPI_GETMOUSE before {read_before:?}; speed {}",
        read_speed()
    ));
    let hold = session_hold(&mut record);
    pause(Duration::from_millis(30));
    let median = exact_run(&mut record, &mut state, "in session", p);
    drop(hold);
    let released = try_read_mouse();
    drop(restore);
    let read_after = read_mouse();
    record.line(format!(
        "the hold released: SPI_GETMOUSE {released:?}; after the restore {read_after:?} (before \
         {read_before:?})"
    ));
    record.verdict(&format!(
        "ran to the end — median error in session {:.1} %; the setting is back: {}",
        100.0 * median,
        read_after == read_before
    ));
}

/// A session's pointer-precision hold for the duration of a check — the product's own
/// (`afklink_core::pointer_precision` on [`crate::pointer_precision::SystemPrecision`]):
/// acceleration switched off when the PC's stored setting has it on, the stored setting given back
/// when the guard drops (a failed assert or a panic too). Its marker goes beside the records, not
/// into the data directory a running agent uses; acceleration a program switches on meanwhile is
/// not switched off again here (the planner asks the process's own hold).
fn session_hold(record: &mut Record) -> afklink_core::pointer_precision::PrecisionGuard {
    use afklink_core::pointer_precision::{MarkerFile, PointerPrecisionHold};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let _ = std::fs::create_dir_all(&dir);
    let hold = std::sync::Arc::new(PointerPrecisionHold::new(Box::new(
        crate::pointer_precision::SystemPrecision(MarkerFile(Some(dir))),
    )));
    let before = try_read_mouse();
    let guard = hold.acquire();
    record.line(format!(
        "as in a session: the hold taken; stored {:?}; SPI_GETMOUSE before {before:?}, under the \
         hold {:?}",
        stored_mouse(),
        try_read_mouse()
    ));
    guard
}

/// One run of [`live_exact_mode_accuracy`]'s moves with the setting in force, a fresh planner:
/// every move and the classes' errors into `record` under `label`; the median error's share.
fn exact_run(
    record: &mut Record,
    state: &mut State<platform::Device>,
    label: &str,
    p: Space,
) -> f64 {
    let (w, h) = (f64::from(p.width), f64::from(p.height));
    let inner = (
        p.left + p.width / 5,
        p.top + p.height / 5,
        p.left + p.width * 4 / 5,
        p.top + p.height * 4 / 5,
    );
    let centre = (p.left + p.width / 2, p.top + p.height / 2);
    warp(centre);
    pause(Duration::from_millis(60));
    let mut world = SystemCursor;
    let mut sync = CursorSync::new();
    sync.begin_session(&mut world, Instant::now());
    record.line(format!("{label}: pointer settings {:?}", sync.settings()));
    let mut classes: [Errors; 3] = Default::default();
    let mut hand = (f64::from(centre.0), f64::from(centre.1));
    let mut at = physical_cursor();
    for (i, &(dx, dy, pace)) in hand_script().iter().enumerate() {
        // Kept inside the box: a move that would leave it goes the other way on that axis.
        let flip = |p: f64, d: f64, lo: i32, hi: i32| {
            if p + d < f64::from(lo) || p + d > f64::from(hi) {
                -d
            } else {
                d
            }
        };
        let (dx, dy) = (
            flip(hand.0, dx, inner.0, inner.2),
            flip(hand.1, dy, inner.1, inner.3),
        );
        hand = (hand.0 + dx, hand.1 + dy);
        let plan = sync.plan(
            RelEvent {
                dx: dx / w,
                dy: dy / h,
                x: None,
                y: None,
                s: None,
            },
            false,
            RelPath::Hid,
            &mut world,
            Instant::now(),
        );
        if let Plan::Relative { cx, cy } = plan {
            state.movement(cx, cy).unwrap();
        }
        pause(Duration::from_millis(pace));
        let now = physical_cursor();
        let moved = (f64::from(now.0 - at.0), f64::from(now.1 - at.1));
        at = now;
        let asked = dx.hypot(dy);
        let error = (moved.0 - dx).hypot(moved.1 - dy);
        let drift = (f64::from(now.0) - hand.0).hypot(f64::from(now.1) - hand.1);
        let class = match i % 3 {
            0 => 0,
            1 => 1,
            _ => 2,
        };
        classes[class].px.push(error);
        classes[class].share.push(error / asked);
        classes[class].drift.push(drift);
        record.line(format!(
            "  {label} move {i}: asked ({dx:.1}, {dy:.1}) px, plan {plan:?}, moved ({:.0}, {:.0}) \
             px, error {error:.1} px ({:.1} %), drift {drift:.1} px, {pace} ms",
            moved.0,
            moved.1,
            100.0 * error / asked
        ));
    }
    let mut all = Vec::new();
    for (name, errors) in ["small 2–10 px", "medium 30–120 px", "large 300–800 px"]
        .iter()
        .zip(classes.iter_mut())
    {
        all.extend(errors.share.iter().copied());
        let (_, px_med, px_max) = spread(&mut errors.px);
        let (_, share_med, share_max) = spread(&mut errors.share);
        let (_, drift_med, drift_max) = spread(&mut errors.drift);
        record.line(format!(
            "{label}, {name}: error median {px_med:.1} px ({:.1} %), worst {px_max:.1} px ({:.1} \
             %); drift median {drift_med:.1} px, worst {drift_max:.1} px",
            100.0 * share_med,
            100.0 * share_max
        ));
    }
    let (_, median, _) = spread(&mut all);
    median
}
