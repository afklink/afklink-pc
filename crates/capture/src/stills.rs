//! The Windows half of the tiles' stills (`afklink_core::stills`): one WGC capture per still, of the
//! window itself or of one monitor, its first frame read back, and the capture stopped. Raw
//! material only: `afklink_core::stills::picture` reads the window around it, crops and decides.
//!
//! A capture of its own beside the session's: measured on Windows 11 26100, a second capture of a
//! window the session captures leaves the first at its frame rate, a still window gives a first
//! frame too, and a still takes 70–140 ms. Nothing is kept between stills.
//!
//! ## Threads
//!
//! Everything runs on the caller's blocking thread but the frame handler, which runs on the thread
//! `windows-capture` starts for the capture and holds no lock of ours. The start waits for that
//! thread to make its device and come up, the stop for it to end, neither with a timeout (the still
//! task bounds the whole job, `afklink_core::stills::JOB_WITHIN`): so that thread asks [`go_on`]
//! itself, with the device made and the capture not started. The wait for the first frame ends at
//! the still's deadline and looks at `stop` every [`STOP_LOOK`].

use std::ffi::c_void;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::game::WindowSource;
use afklink_core::stills::{go_on, StillMiss, StillSource};
use afklink_core::sync::lock;
use afklink_core::types::Frame;
use windows_capture::capture::{CaptureControl, Context as WgcContext, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame as WgcFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, GraphicsCaptureItemType,
    MinimumUpdateIntervalSettings, Settings,
};

use crate::game::{GameItem, Win32Windows};
use crate::monitors;
use crate::session_options::{presence, windows_build, Plan, Presence, Resolved, SessionOption};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// How often the wait for a first frame looks at `stop`.
const STOP_LOOK: Duration = Duration::from_millis(20);

/// A still's capture settings: no cursor (said explicitly: WGC's default draws it), no border, no
/// other windows. `None` where the border is not known to turn off (Windows 10): it would flash
/// around the window at every still.
fn settings(presence: impl FnMut(SessionOption) -> Presence) -> Option<Resolved> {
    let wanted = [SessionOption::NoBorder, SessionOption::NoSecondaryWindows];
    let plan = Plan::decide(&wanted, presence);
    plan.sets(SessionOption::NoBorder).then(|| Resolved {
        cursor: CursorCaptureSettings::WithoutCursor,
        ..Resolved::of(&plan)
    })
}

/// The still source of a Windows whose capture border turns off.
pub struct WgcStills {
    /// The key of the monitor ids, the monitor list's.
    salt: Vec<u8>,
    options: Resolved,
}

impl WgcStills {
    /// The source, or `None` where a still's capture would draw the yellow border.
    pub fn new(salt: Vec<u8>) -> Option<Self> {
        let options = settings(presence);
        tracing::info!(build = ?windows_build(), ?options, "stills: how they are captured (None: off, this Windows cannot turn the capture border off)");
        options.map(|options| Self { salt, options })
    }

    /// The first frame of a capture of `item`, which is stopped on every way out. `item_error`: why
    /// the item could not be made, where it says.
    fn first_frame<T>(
        &self,
        item: T,
        item_error: &Mutex<Option<String>>,
        deadline: Instant,
        stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss>
    where
        T: TryInto<GraphicsCaptureItemType> + Send + 'static,
    {
        go_on(stop, deadline, Instant::now())?;
        let (tx, rx) = sync_channel(1);
        // Not `session_options::start`: it would start again without an option Windows refused, and
        // a still with the border drawn, or the cursor, is not taken.
        let started = OneShot::start_free_threaded(Settings::new(
            item,
            self.options.cursor,
            self.options.border,
            self.options.secondary,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            (tx, stop.clone(), deadline),
        ));
        let _running = match started {
            Ok(control) => Running(Some(control)),
            Err(e) => {
                go_on(stop, deadline, Instant::now())?;
                let item = lock(item_error).take();
                return Err(failed(&format!(
                    "the capture did not start: {e} (item: {item:?})"
                )));
            }
        };
        loop {
            let now = Instant::now();
            go_on(stop, deadline, now)?;
            match rx.recv_timeout((deadline - now).min(STOP_LOOK)) {
                Ok(frame) => return frame.map_err(|e| failed(&e)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(failed("the capture ended")),
            }
        }
    }
}

fn failed(why: &str) -> StillMiss {
    tracing::trace!("stills: no frame: {why}");
    StillMiss::No("failed")
}

impl StillSource for WgcStills {
    fn windows(&self) -> Box<dyn WindowSource> {
        Box::new(Win32Windows::new())
    }

    fn window_frame(
        &self,
        hwnd: usize,
        deadline: Instant,
        stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss> {
        let error = Arc::new(Mutex::new(None));
        let item = GameItem {
            hwnd,
            error: error.clone(),
        };
        self.first_frame(item, &error, deadline, stop)
    }

    fn monitor_frame(
        &self,
        id: &str,
        deadline: Instant,
        stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss> {
        let listed = monitors::system::list(&self.salt)
            .map_err(|e| failed(&format!("the monitor list: {e:#}")))?;
        let Some(found) = monitors::connected(id, &listed, |l| &l.info) else {
            tracing::trace!(
                id,
                monitors = listed.len(),
                "stills: the monitor is not connected"
            );
            return Err(StillMiss::No("gone"));
        };
        let monitor = Monitor::from_raw_hmonitor(found.handle as *mut c_void);
        self.first_frame(monitor, &Mutex::new(None), deadline, stop)
    }
}

/// A running capture, stopped when dropped.
struct Running(Option<CaptureControl<OneShot, BoxError>>);

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(Err(e)) = self.0.take().map(CaptureControl::stop) {
            tracing::trace!("stills: stopping a still's capture: {e}");
        }
    }
}

type Answer = Result<Frame, String>;

/// The frame handler: the capture's first frame, whole, handed over once; the rest are not read.
struct OneShot(Option<SyncSender<Answer>>);

impl GraphicsCaptureApiHandler for OneShot {
    type Flags = (SyncSender<Answer>, Arc<AtomicBool>, Instant);
    type Error = BoxError;

    /// Made once the device is, before the capture starts: a refusal here and none does.
    fn new(ctx: WgcContext<Self::Flags>) -> Result<Self, Self::Error> {
        let (tx, stop, deadline) = ctx.flags;
        go_on(&stop, deadline, Instant::now()).map_err(|why| format!("given up: {why:?}"))?;
        Ok(Self(Some(tx)))
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut WgcFrame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let Some(tx) = self.0.take() else {
            return Ok(());
        };
        let read = frame.buffer().map(|buffer| Frame {
            data: buffer.as_nopadding_buffer(&mut Vec::new()).to_vec(),
            width: buffer.width(),
            height: buffer.height(),
            timestamp_ms: 0,
        });
        if tx
            .try_send(read.map_err(|e| format!("reading the frame back: {e}")))
            .is_err()
        {
            tracing::trace!("stills: a frame came after its still was given up; dropped");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use windows_capture::settings::{DrawBorderSettings, SecondaryWindowSettings};

    use super::*;

    /// No cursor, no border, no other windows (the default has none where Windows cannot be told);
    /// no source where the border is not known to turn off.
    #[test]
    fn a_still_is_captured_without_cursor_border_or_other_windows() {
        let on = |present: &'static [SessionOption]| {
            settings(move |o| {
                if present.contains(&o) {
                    Presence::Present
                } else {
                    Presence::Absent
                }
            })
        };
        let windows_11_24h2 = on(&SessionOption::ALL).expect("a source");
        assert_eq!(windows_11_24h2.cursor, CursorCaptureSettings::WithoutCursor);
        assert_eq!(windows_11_24h2.border, DrawBorderSettings::WithoutBorder);
        assert_eq!(windows_11_24h2.secondary, SecondaryWindowSettings::Exclude);
        let before = on(&[SessionOption::Cursor, SessionOption::NoBorder]).expect("a source");
        assert_eq!(before.cursor, CursorCaptureSettings::WithoutCursor);
        assert_eq!(before.border, DrawBorderSettings::WithoutBorder);
        assert_eq!(before.secondary, SecondaryWindowSettings::Default);
        assert!(on(&[SessionOption::Cursor]).is_none(), "Windows 10");
        assert!(settings(|_| Presence::Unknown("0x80004005".into())).is_none());
    }
}
