//! Windows tests of the monitor reads.
//!
//! `physical_scope_*` runs in every `cargo test` (no desktop needed). The `live_*` tests are
//! ignored: the display APIs see no monitors from a service or SSH session, so they run by hand in
//! the interactive desktop session, the `live_capture_*` ones with a second monitor connected. Each
//! writes what it saw to `agent\target\monitors-live-<test>.txt` before it asserts, so a run
//! started without a console still leaves its result.

use std::path::Path;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use afklink_core::quality::{QualityTarget, Rung};
use afklink_core::traits::Capturer;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    DPI_AWARENESS_CONTEXT_UNAWARE,
};

use super::super::{bounds, enumerate, CaptureTarget, MonitorId, MonitorInfo, TEST_ONLY_SALT};
use super::{in_physical_pixels, virtual_screen};
use crate::WgcCapturer;

fn thread_is(context: DPI_AWARENESS_CONTEXT) -> bool {
    // SAFETY: a query of the calling thread and a comparison with a predefined context.
    unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), context).as_bool() }
}

/// Run `f` on a fresh thread whose DPI awareness is `context`.
fn on_thread_with<T: Send + 'static>(
    context: DPI_AWARENESS_CONTEXT,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let context = context.0 as isize;
    std::thread::spawn(move || {
        // SAFETY: changes only this new thread.
        let previous = unsafe {
            SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT(context as *mut std::ffi::c_void))
        };
        assert!(
            !previous.0.is_null(),
            "could not set the thread's DPI awareness"
        );
        f()
    })
    .join()
    .expect("test thread")
}

fn report(test: &str, lines: &[String]) {
    let target = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("target");
    let _ = std::fs::create_dir_all(&target);
    let _ = std::fs::write(
        target.join(format!("monitors-live-{test}.txt")),
        lines.join("\n") + "\n",
    );
    for l in lines {
        println!("{l}");
    }
}

fn describe(list: &[MonitorInfo]) -> Vec<String> {
    list.iter()
        .map(|m| {
            format!(
                "monitor {} id {} rect {} scale {}%{} name {}",
                m.number,
                m.id,
                m.rect,
                m.scale_percent,
                if m.primary { " PRIMARY" } else { "" },
                m.name
            )
        })
        .collect()
}

#[test]
fn physical_scope_enters_per_monitor_v2_and_restores_the_thread() {
    on_thread_with(DPI_AWARENESS_CONTEXT_UNAWARE, || {
        let inside = in_physical_pixels(|| thread_is(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
            .expect("scope");
        assert!(inside, "the reads did not run per-monitor-v2 aware");
        assert!(
            thread_is(DPI_AWARENESS_CONTEXT_UNAWARE),
            "the thread's own awareness was not restored"
        );
    });
    on_thread_with(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, || {
        let inside = in_physical_pixels(|| thread_is(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))
            .expect("scope");
        assert!(inside);
        assert!(thread_is(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2));
    });
}

#[test]
fn physical_scope_restores_the_thread_when_the_read_unwinds() {
    on_thread_with(DPI_AWARENESS_CONTEXT_UNAWARE, || {
        let unwound = std::panic::catch_unwind(|| {
            in_physical_pixels::<()>(|| panic!("a read that fails by unwinding"))
        });
        assert!(unwound.is_err());
        assert!(
            thread_is(DPI_AWARENESS_CONTEXT_UNAWARE),
            "the thread's own awareness was not restored after unwinding"
        );
    });
}

#[test]
#[ignore = "needs the interactive desktop session; run by hand, see the module docs"]
fn live_enumeration_has_exactly_one_primary() {
    let list = enumerate(TEST_ONLY_SALT).expect("enumerate");
    let virt = virtual_screen().expect("virtual screen");
    let mut lines = describe(&list);
    lines.push(format!(
        "virtual screen {virt}, bounds of the list {:?}",
        bounds(&list).map(|r| r.to_string())
    ));
    let primaries: Vec<&MonitorInfo> = list.iter().filter(|m| m.primary).collect();
    let mut numbers: Vec<u32> = list.iter().map(|m| m.number).collect();
    numbers.sort_unstable();
    numbers.dedup();
    let mut ids: Vec<&MonitorId> = list.iter().map(|m| &m.id).collect();
    ids.sort();
    ids.dedup();
    let pass = !list.is_empty()
        && primaries.len() == 1
        && primaries[0].rect.left == 0
        && primaries[0].rect.top == 0
        && numbers.len() == list.len()
        && numbers.iter().all(|n| *n >= 1)
        && ids.len() == list.len()
        && bounds(&list) == Some(virt);
    lines.push(format!("verdict: {}", if pass { "PASS" } else { "FAIL" }));
    report("enumeration", &lines);
    assert!(pass, "{}", lines.join("\n"));
}

#[test]
#[ignore = "needs the interactive desktop session; run by hand, see the module docs"]
fn live_ids_are_stable_across_enumerations() {
    let first = enumerate(TEST_ONLY_SALT).expect("first enumeration");
    let second = enumerate(TEST_ONLY_SALT).expect("second enumeration");
    let other_salt = enumerate(b"another salt").expect("enumeration with another salt");
    let mut lines = describe(&first);
    let same = first == second;
    let unrelated = first
        .iter()
        .all(|m| other_salt.iter().all(|o| o.id != m.id));
    lines.push(format!(
        "same list twice: {same}; ids differ under another salt: {unrelated}"
    ));
    let pass = !first.is_empty() && same && unrelated;
    lines.push(format!("verdict: {}", if pass { "PASS" } else { "FAIL" }));
    report("ids", &lines);
    assert!(pass, "{}", lines.join("\n"));
}

#[test]
#[ignore = "needs the interactive desktop session; run by hand, see the module docs"]
fn live_rects_do_not_depend_on_dpi_awareness() {
    // The test process has no DPI manifest (unaware), like the CLI agent; the desktop app is
    // per-monitor-v2 aware (set at run time by its window library). Both must list the same
    // physical rectangles and scales.
    let unaware = on_thread_with(DPI_AWARENESS_CONTEXT_UNAWARE, || enumerate(TEST_ONLY_SALT))
        .expect("unaware enumeration");
    let aware = on_thread_with(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, || {
        enumerate(TEST_ONLY_SALT)
    })
    .expect("aware enumeration");
    let mut lines = vec!["unaware thread:".to_owned()];
    lines.extend(describe(&unaware));
    lines.push("per-monitor-v2 thread:".to_owned());
    lines.extend(describe(&aware));
    let pass = !aware.is_empty() && unaware == aware;
    lines.push(format!("verdict: {}", if pass { "PASS" } else { "FAIL" }));
    report("dpi", &lines);
    assert!(pass, "{}", lines.join("\n"));
}

/// Start a capture of `target`, wait for its first frame; what it captured and the source size.
fn first_frame(
    target: CaptureTarget,
) -> (
    Option<crate::CapturedMonitor>,
    Option<(u32, u32)>,
    Option<String>,
) {
    let quality = Arc::new(QualityTarget::new(Rung {
        max_h: 8640,
        fps: 1000,
    }));
    let (tx, rx) = mpsc::channel();
    let mut capturer = WgcCapturer::with_target(target, TEST_ONLY_SALT.to_vec());
    if let Err(e) = capturer.start(tx, quality.clone()) {
        return (None, None, Some(format!("start failed: {e:#}")));
    }
    let captured = capturer.captured().cloned();
    let frame = rx.recv_timeout(Duration::from_secs(5));
    capturer.stop();
    match frame {
        Ok(_) => (captured, quality.source(), None),
        Err(e) => (captured, None, Some(format!("no frame within 5 s: {e}"))),
    }
}

#[test]
#[ignore = "needs the interactive desktop session and a second monitor; run by hand, see the module docs"]
fn live_capture_starts_on_the_second_monitor() {
    let list = enumerate(TEST_ONLY_SALT).expect("enumerate");
    let mut lines = describe(&list);
    let Some(second) = list.iter().find(|m| !m.primary).cloned() else {
        lines.push("verdict: FAIL (no second monitor connected)".to_owned());
        report("capture-second", &lines);
        unreachable!("no second monitor connected");
    };
    let (captured, source, error) = first_frame(CaptureTarget::Monitor(second.id.clone()));
    lines.push(format!("captured: {captured:?}"));
    lines.push(format!(
        "first frame source size: {source:?}; error: {error:?}"
    ));
    let pass = error.is_none()
        && captured
            .as_ref()
            .is_some_and(|c| !c.fell_back && c.monitor.as_ref().is_some_and(|m| m.id == second.id))
        && source == Some((second.rect.width(), second.rect.height()));
    lines.push(format!("verdict: {}", if pass { "PASS" } else { "FAIL" }));
    report("capture-second", &lines);
    assert!(pass, "{}", lines.join("\n"));
}

#[test]
#[ignore = "needs the interactive desktop session; run by hand, see the module docs"]
fn live_capture_of_a_missing_monitor_falls_back_to_the_primary() {
    let list = enumerate(TEST_ONLY_SALT).expect("enumerate");
    let mut lines = describe(&list);
    let missing = MonitorId::derive("no such monitor", TEST_ONLY_SALT);
    let (captured, source, error) = first_frame(CaptureTarget::Monitor(missing));
    lines.push(format!("captured: {captured:?}"));
    lines.push(format!(
        "first frame source size: {source:?}; error: {error:?}"
    ));
    let primary = list.iter().find(|m| m.primary);
    let pass = error.is_none()
        && captured
            .as_ref()
            .is_some_and(|c| c.fell_back && c.monitor.as_ref().is_some_and(|m| m.primary))
        && primary.is_some_and(|p| source == Some((p.rect.width(), p.rect.height())));
    lines.push(format!("verdict: {}", if pass { "PASS" } else { "FAIL" }));
    report("capture-fallback", &lines);
    assert!(pass, "{}", lines.join("\n"));
}
