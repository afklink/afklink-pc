//! Reads in physical pixels whatever the process's DPI awareness.
//!
//! The desktop app's process is per-monitor aware, the command-line agent's is not: there Windows
//! answers `GetCursorInfo`, `GetSystemMetrics` and `WindowFromPoint` in pixels scaled as for a 100 %
//! display, while the monitor list (`afklink_capture`'s monitors, read in a per-monitor-v2 scope of
//! their own) is in physical pixels. Every read of the cursor and the screen the input side compares
//! with a monitor's rectangle goes through [`in_physical_pixels`], so both builds agree with the
//! list on every monitor, at any scale and any origin. A copy of the capture crate's scope (neither
//! crate depends on the other), with the same contract: only the calling thread changes, only for
//! the read, and its own context is restored after — the process's awareness is never touched.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Run `read` with the calling thread per-monitor-v2 DPI aware; the thread's previous context is
/// restored after, on every exit. If the scope cannot be entered (Windows refused the context), the
/// read runs in the thread's own context — said once per process at `warn`: the positions may then
/// be scaled on a monitor above 100 %.
pub(crate) fn in_physical_pixels<T>(read: impl FnOnce() -> T) -> T {
    let _scope = PhysicalScope::enter();
    read()
}

static ENTER_FAILED_SAID: AtomicBool = AtomicBool::new(false);

/// The calling thread made per-monitor-v2 aware until this is dropped, restoring the context it
/// replaced (`None`: no change was needed, or it failed). Not `Send`: it holds a raw context.
struct PhysicalScope(Option<DPI_AWARENESS_CONTEXT>);

impl PhysicalScope {
    fn enter() -> Self {
        let physical = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        // SAFETY: a query of the calling thread and a comparison with a predefined context.
        if unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), physical) }
            .as_bool()
        {
            return Self(None);
        }
        // A failed call returns null; not `is_invalid()`, which also takes -1, the unaware context.
        // SAFETY: changes only this thread; the drop restores the prior context.
        let previous = unsafe { SetThreadDpiAwarenessContext(physical) };
        if previous.0.is_null() && !ENTER_FAILED_SAID.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "input: could not make this thread per-monitor-v2 DPI aware for a cursor read \
                 ({}); positions follow the thread's own awareness (said once)",
                std::io::Error::last_os_error()
            );
        }
        Self((!previous.0.is_null()).then_some(previous))
    }
}

impl Drop for PhysicalScope {
    fn drop(&mut self) {
        if let Some(previous) = self.0 {
            // SAFETY: restores the context `enter` replaced, on the same thread. Restoring a context
            // Windows just gave back does not fail; if it did, the thread would stay
            // per-monitor-v2 aware, the view every read of this crate asks for anyway.
            let _ = unsafe { SetThreadDpiAwarenessContext(previous) };
        }
    }
}

/// The rectangle of the monitor that holds the point `(x, y)` as Windows has it now, physical
/// pixels, right and bottom exclusive; `None` when no monitor does (it was unplugged, the desktop
/// re-arranged).
pub(crate) fn monitor_at(x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONULL,
    };
    in_physical_pixels(|| {
        // SAFETY: plain call; a point on no monitor answers null.
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a live MONITORINFO with its size set; a null monitor fails the call.
        let read = !monitor.0.is_null() && unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool();
        let r = info.rcMonitor;
        read.then_some((r.left, r.top, r.right, r.bottom))
    })
}
