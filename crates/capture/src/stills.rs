//! The Windows half of the tiles' stills (`afklink_core::stills`): a WGC capture of a window or of
//! one monitor that stays open and keeps its last frame, read back when a still is asked for. Raw
//! material only: `afklink_core::stills::Captures` opens and closes them, reads the window around a
//! frame and decides.
//!
//! A capture of its own beside the session's: measured on Windows 11 26100, a second capture of a
//! window the session captures leaves the first at its frame rate, and a still window gives a first
//! frame too.
//!
//! Every frame that comes is kept, on the GPU ([`crate::retain`], which says why every one): a
//! window's by its own client area, from the geometry read as the frame came, with what
//! `afklink_core::stills::Settling` says of it. Nothing is read back until a still is asked for and
//! the frame is found to be one to show.
//!
//! ## Threads
//!
//! [`WgcStills::open`], [`StillCapture::last`] and [`StillCapture::stop`] run on their caller's
//! blocking thread, the frame handler on the thread `windows-capture` starts for the capture. The
//! open waits for that thread to make its device and come up, the stop for it to end, neither with
//! a timeout: `afklink_core::stills` waits for the first at most its `JOB_WITHIN` and gives the
//! second a thread of its own. The handler is under the crate's lock for each frame and each
//! read-back, both waits bounded by the still's deadline. The capture's own lock ([`Kept`]) covers
//! taking its control out or looking at it, never a wait; so does the lock of its count of frames,
//! apart from the handler's so that a read-back holds up nobody who asks for it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::game::{Crop, WindowGeometry, WindowSource};
use afklink_core::stills::{
    go_on, FrameFacts, FrameMiss, Frames, Go, Settling, StillCapture, StillMiss, StillSource,
    StillTarget,
};
use afklink_core::sync::lock;
use afklink_core::types::Frame;
use windows::Win32::UI::WindowsAndMessaging::PostQuitMessage;
use windows_capture::capture::{
    CaptureControl, CaptureControlError, Context as WgcContext, GraphicsCaptureApiHandler,
};
use windows_capture::frame::Frame as WgcFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, DirtyRegionSettings, GraphicsCaptureItemType, MinimumUpdateIntervalSettings,
    Settings,
};

use crate::game::{window_geometry_physical, GameItem, Win32Windows};
use crate::monitors;
use crate::retain::{ReadError, Retainer, MAP_DEADLINE};
use crate::session_options::{self, SessionOption};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// How often the wait for a first frame looks for it, and at `stop`.
const FRAME_LOOK: Duration = Duration::from_millis(10);

/// What a still's capture leaves out of the picture and off the PC's screen, each where this
/// Windows can: where it cannot, the capture runs with it.
pub(crate) const WANTED: [SessionOption; 3] = [
    SessionOption::NoCursor,
    SessionOption::NoBorder,
    SessionOption::NoSecondaryWindows,
];

/// The still source of this PC.
pub struct WgcStills {
    /// The key of the monitor ids, the monitor list's.
    salt: Vec<u8>,
    wanted: &'static [SessionOption],
}

impl WgcStills {
    pub fn new(salt: Vec<u8>) -> Self {
        Self::wanting(salt, &WANTED)
    }

    /// A source whose captures ask for `wanted` only (the probe's can leave the border on).
    pub(crate) fn wanting(salt: Vec<u8>, wanted: &'static [SessionOption]) -> Self {
        Self { salt, wanted }
    }

    /// Start a capture of the item `item` makes, a window's with its handle and its geometry.
    /// `item_error`: why the item could not be made, where it says.
    fn start<T>(
        &self,
        window: Option<(usize, Option<WindowGeometry>)>,
        item: impl Fn() -> T,
        item_error: &Mutex<Option<String>>,
        go: &Go,
    ) -> Result<Arc<dyn StillCapture>, StillMiss>
    where
        T: TryInto<GraphicsCaptureItemType> + Send + 'static,
    {
        let over = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(Mutex::new(Frames::default()));
        let started = session_options::start::<Keeper, T>("a tile's still", self.wanted, |o| {
            Settings::new(
                item(),
                o.cursor,
                o.border,
                o.secondary,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                KeeperFlags {
                    window,
                    go: go.clone(),
                    over: over.clone(),
                    frames: frames.clone(),
                },
            )
        });
        match started {
            Ok(control) => Ok(Arc::new(Kept {
                control: Mutex::new(Some(control)),
                over,
                frames,
            })),
            Err(e) => {
                // Refused by it, most likely: its own answer then.
                go()?;
                let item = lock(item_error).take();
                Err(failed(&format!(
                    "the capture did not start: {e} (item: {item:?})"
                )))
            }
        }
    }
}

fn failed(why: &str) -> StillMiss {
    tracing::trace!("stills: no frame: {why}");
    StillMiss::No("failed")
}

/// What a failed read-back means for the capture: only a busy GPU leaves it open. A frame that
/// cannot be read back now (the device lost, for one) would keep a still window's tile as it is for
/// good.
fn miss_of(e: &ReadError) -> FrameMiss {
    let miss = failed(&format!("reading the frame back: {e:?}"));
    match e {
        ReadError::Busy(_) => FrameMiss::Wait(miss),
        ReadError::Unusable(_) | ReadError::Failed(_) => {
            FrameMiss::Close(miss, "its frame cannot be read back")
        }
    }
}

impl StillSource for WgcStills {
    fn windows(&self) -> Box<dyn WindowSource> {
        Box::new(Win32Windows::new())
    }

    fn open(
        &self,
        target: &StillTarget,
        baseline: Option<WindowGeometry>,
        go: Go,
    ) -> Result<Arc<dyn StillCapture>, StillMiss> {
        let id = match target {
            StillTarget::Window { hwnd, .. } => {
                let error = Arc::new(Mutex::new(None));
                let item = || GameItem {
                    hwnd: *hwnd,
                    error: error.clone(),
                };
                return self.start(Some((*hwnd, baseline)), item, &error, &go);
            }
            StillTarget::Monitor(id) => id,
        };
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
        let handle = found.handle;
        let item = || Monitor::from_raw_hmonitor(handle as *mut c_void);
        self.start(None, item, &Mutex::new(None), &go)
    }
}

/// An open capture.
struct Kept {
    /// `None` once stopped.
    control: Mutex<Option<CaptureControl<Keeper, BoxError>>>,
    /// The handler's word to end the capture by itself at its next frame.
    over: Arc<AtomicBool>,
    frames: Arc<Mutex<Frames>>,
}

impl StillCapture for Kept {
    fn last(
        &self,
        deadline: Instant,
        stop: &AtomicBool,
        wanted: &dyn Fn(&FrameFacts) -> Result<(), FrameMiss>,
    ) -> Result<Frame, FrameMiss> {
        let ended = |why: &'static str| FrameMiss::Close(failed(why), why);
        let handler = lock(&self.control).as_ref().map(CaptureControl::callback);
        let handler = handler.ok_or_else(|| ended("the capture is stopped"))?;
        loop {
            let now = Instant::now();
            go_on(stop, deadline, now).map_err(FrameMiss::Wait)?;
            let frame = handler
                .try_lock_for(deadline - now)
                .ok_or_else(|| FrameMiss::Wait(failed("the frame handler stayed busy")))?
                .read(deadline, wanted)?;
            if let Some(frame) = frame {
                return Ok(frame);
            }
            if self.ended() {
                return Err(ended("the capture ended before its first frame"));
            }
            std::thread::sleep(FRAME_LOOK);
        }
    }

    fn ended(&self) -> bool {
        lock(&self.control)
            .as_ref()
            .is_none_or(CaptureControl::is_finished)
    }

    fn frames(&self) -> Frames {
        *lock(&self.frames)
    }

    fn stop(&self) {
        // Taken out first: the stop joins the capture's thread, outside this lock.
        let Some(control) = lock(&self.control).take() else {
            return;
        };
        self.over.store(true, Ordering::SeqCst);
        let halted = control.halt_handle();
        match control.stop() {
            Ok(()) => {}
            Err(CaptureControlError::FailedToPostThreadMessage) => {
                // The crate has halted the capture, and hands a halted one's frames to nobody: let
                // them through again, and the handler ends it at the next one (`over`).
                halted.store(false, Ordering::SeqCst);
                tracing::warn!(
                    "stills: Windows refused the stop of a capture; it ends at its next frame"
                );
            }
            Err(e) => tracing::debug!("stills: a capture had failed before its stop: {e}"),
        }
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.stop();
    }
}

/// What a [`Keeper`] is made with.
struct KeeperFlags {
    /// The window captured and its geometry just before; `None` for a monitor.
    window: Option<(usize, Option<WindowGeometry>)>,
    go: Go,
    over: Arc<AtomicBool>,
    frames: Arc<Mutex<Frames>>,
}

/// The frame handler: keeps each frame as the last one.
struct Keeper {
    window: Option<(usize, Settling)>,
    over: Arc<AtomicBool>,
    frames: Arc<Mutex<Frames>>,
    retainer: Retainer,
    /// The last frame's; `None` before the first.
    facts: Option<FrameFacts>,
}

impl Keeper {
    /// The last frame if it is `wanted`, read back by `deadline`; `None` before the first.
    fn read(
        &self,
        deadline: Instant,
        wanted: &dyn Fn(&FrameFacts) -> Result<(), FrameMiss>,
    ) -> Result<Option<Frame>, FrameMiss> {
        let Some(facts) = &self.facts else {
            return Ok(None);
        };
        wanted(facts)?;
        let region = facts.crop.unwrap_or(Crop {
            x: 0,
            y: 0,
            w: facts.size.0,
            h: facts.size.1,
        });
        let mut data = Vec::new();
        let within = deadline.saturating_duration_since(Instant::now());
        self.retainer
            .read_within(region, &mut data, within.min(MAP_DEADLINE))
            .map_err(|e| miss_of(&e))?;
        Ok(Some(Frame {
            data,
            width: region.w,
            height: region.h,
            timestamp_ms: 0,
        }))
    }
}

impl GraphicsCaptureApiHandler for Keeper {
    type Flags = KeeperFlags;
    type Error = BoxError;

    /// Made once the device is, which can take seconds, and before the capture starts: a refusal
    /// here and none does.
    fn new(ctx: WgcContext<Self::Flags>) -> Result<Self, Self::Error> {
        let KeeperFlags {
            window,
            go,
            over,
            frames,
        } = ctx.flags;
        let hwnd = window.map_or(0, |(hwnd, _)| hwnd);
        let retainer = Retainer::new(ctx.device, ctx.device_context, hwnd, "a tile's still");
        go().map_err(|why| format!("given up: {why:?}"))?;
        Ok(Self {
            window: window.map(|(hwnd, baseline)| (hwnd, Settling::new(baseline))),
            over,
            frames,
            retainer,
            facts: None,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut WgcFrame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        if self.over.load(Ordering::SeqCst) {
            tracing::debug!("stills: a frame after its capture's stop; the capture ends itself");
            // Not `InternalCaptureControl`: it posts a message to this very thread, as the stop did,
            // and may be refused as it was. This ends the thread's loop with nothing to post.
            // SAFETY: a plain call, on the capture's own thread: its loop dispatched this frame.
            unsafe { PostQuitMessage(0) };
            return Ok(());
        }
        lock(&self.frames).came(Instant::now());
        let size = (frame.width(), frame.height());
        let facts = match &mut self.window {
            Some((hwnd, settling)) => {
                let read = window_geometry_physical(*hwnd).map(|(geometry, _)| geometry);
                settling.frame(size, read)
            }
            None => FrameFacts::whole(size),
        };
        // A frame that cannot be kept ends the capture: the next still opens a new one.
        self.retainer
            .keep(frame, facts.crop, Instant::now(), false)
            .ok_or("the last frame could not be kept")?;
        self.facts = Some(facts);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use windows_capture::settings::{
        CursorCaptureSettings, DrawBorderSettings, SecondaryWindowSettings,
    };

    use super::*;
    use crate::retain::tests::{expect_rows, retaining};
    use crate::session_options::{Plan, Presence, Resolved};

    fn crop(x: u32, y: u32, w: u32, h: u32) -> Crop {
        Crop { x, y, w, h }
    }

    /// A handler whose last frame, of `size` on a WARP device, is kept by `kept`, its facts saying
    /// `said`.
    fn keeper(size: (u32, u32), kept: Crop, said: Crop) -> Keeper {
        Keeper {
            window: None,
            over: Arc::new(AtomicBool::new(false)),
            frames: Arc::default(),
            retainer: retaining(size, kept, 7),
            facts: Some(FrameFacts {
                crop: Some(said),
                ..FrameFacts::whole(size)
            }),
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[test]
    fn a_wanted_frame_is_read_back_by_its_crop() {
        let own = crop(5, 9, 61, 29);
        let mut k = keeper((77, 41), own, own);
        let frame = k.read(soon(), &|_| Ok(())).expect("read").expect("a frame");
        assert_eq!((frame.width, frame.height), (61, 29));
        expect_rows(&frame.data, own, 7);
        k.facts = None;
        let none = k.read(soon(), &|_| panic!("asked about no frame"));
        assert!(matches!(none, Ok(None)), "before the first frame");
    }

    /// The region said is not the one kept, so any read of it closes the capture: a refusal comes
    /// back as it was given, so nothing was read.
    #[test]
    fn a_refused_frame_is_not_read_back() {
        let k = keeper((77, 41), crop(5, 9, 61, 29), crop(0, 0, 77, 41));
        let refusal = FrameMiss::Wait(StillMiss::No("test: refused"));
        let refused = k.read(soon(), &|_| Err(refusal));
        assert_eq!(refused.map(|_| ()), Err(refusal));
        let unusable = k.read(soon(), &|_| Ok(()));
        assert!(matches!(unusable, Err(FrameMiss::Close(..))), "unusable");
    }

    /// No time left for the GPU to finish a large copy: the capture stays. Tried a few times, for a
    /// copy done before the first look at it.
    #[test]
    fn a_busy_gpu_keeps_the_capture() {
        let whole = crop(0, 0, 4096, 4096);
        let k = keeper((4096, 4096), whole, whole);
        let busy = (0..20).any(|_| match k.read(Instant::now(), &|_| Ok(())) {
            Ok(_) => false,
            Err(FrameMiss::Wait(_)) => true,
            Err(close) => panic!("closed: {close:?}"),
        });
        assert!(busy, "the GPU was never found busy");
    }

    #[test]
    fn only_a_busy_gpu_keeps_the_capture() {
        let why = || "test".to_string();
        assert!(matches!(
            miss_of(&ReadError::Busy(why())),
            FrameMiss::Wait(_)
        ));
        for e in [ReadError::Failed(why()), ReadError::Unusable(why())] {
            assert!(matches!(miss_of(&e), FrameMiss::Close(..)), "{e:?}");
        }
    }

    /// No cursor, no border, no other windows, each where this Windows can; a Windows that cannot
    /// captures all the same, with WGC's default.
    #[test]
    fn a_still_is_captured_on_every_windows() {
        let on = |present: &'static [SessionOption]| {
            Resolved::of(&Plan::decide(&WANTED, |o| {
                if present.contains(&o) {
                    Presence::Present
                } else {
                    Presence::Absent
                }
            }))
        };
        let windows_11_24h2 = on(&WANTED);
        assert_eq!(windows_11_24h2.cursor, CursorCaptureSettings::WithoutCursor);
        assert_eq!(windows_11_24h2.border, DrawBorderSettings::WithoutBorder);
        assert_eq!(windows_11_24h2.secondary, SecondaryWindowSettings::Exclude);
        let windows_10 = on(&[SessionOption::NoCursor]);
        assert_eq!(windows_10.cursor, CursorCaptureSettings::WithoutCursor);
        assert_eq!(windows_10.border, DrawBorderSettings::Default);
        assert_eq!(windows_10.secondary, SecondaryWindowSettings::Default);
        let before_2004 = on(&[]);
        assert_eq!(before_2004.cursor, CursorCaptureSettings::Default);
        assert_eq!(before_2004.border, DrawBorderSettings::Default);
        assert!(crate::still_source(b"salt".to_vec()).is_some());
    }
}
