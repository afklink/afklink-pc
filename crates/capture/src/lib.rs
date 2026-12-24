//! Screen capture via Windows.Graphics.Capture (the `windows-capture` crate).
//!
//! Captures one monitor (the primary unless another is chosen), or one game window, in the user's
//! own session (no SYSTEM
//! service). Frames are delivered as BGRA8 (tightly packed) to a channel. A DXGI Desktop
//! Duplication implementation (dirty rects, secure desktop) would fit behind the same
//! [`Capturer`] trait.

use std::sync::mpsc::Sender;
use std::sync::Arc;

use afklink_core::game::{GameCaptureRequest, GameCapturer, WindowSource};
use afklink_core::places::{MonitorChoice, MonitorFacts, MonitorLister};
use afklink_core::quality::QualityTarget;
use afklink_core::stills::StillSourceRef;
use afklink_core::traits::Capturer;
use afklink_core::types::Frame;
use anyhow::Result;

pub mod pace;

/// The monitors of this PC with a stable id each, and the choice of the monitor a capture starts
/// on. See the module.
pub mod monitors;

pub use monitors::{CaptureTarget, CapturedMonitor, MonitorId, MonitorInfo};

/// The WGC session's optional properties (cursor, border, secondary windows): each set only where
/// this Windows has it, so a property Windows 10 lacks never stops a capture. Every WGC start goes
/// through [`session_options::start`]. See the module.
pub mod session_options;

/// «Only the game window»: the window list, the window capture and the picker's list. See the
/// module, and `afklink_core::game` for the platform-free half.
#[cfg(windows)]
pub mod game;

/// The exe paths `game` has read, by process instance. See the module.
#[cfg(any(windows, test))]
mod exe_paths;

#[cfg(windows)]
mod wgc;

/// A step-by-step WGC start of the game's window, logged once per failure kind when the crate's
/// start fails with no `CreateForWindow` error recorded. See the module.
#[cfg(windows)]
mod start_probe;

/// The game window capture's last frame, kept on the GPU for the resend after a background hold.
/// See the module.
#[cfg(windows)]
mod retain;

/// One capture per still of the viewer's tiles (`afklink_core::stills`). See the module.
#[cfg(windows)]
mod stills;

/// The still source of this PC (`afklink_core::stills`), its monitor ids keyed by `salt` as
/// [`monitor_lister`]'s are. `None` — the build answers no still — elsewhere than Windows, and on a
/// Windows whose capture border cannot be turned off.
pub fn still_source(salt: Vec<u8>) -> Option<StillSourceRef> {
    #[cfg(windows)]
    {
        stills::WgcStills::new(salt).map(|s| Arc::new(s) as StillSourceRef)
    }
    #[cfg(not(windows))]
    {
        let _ = salt;
        None
    }
}

/// The capturer of a session in game mode: the bound game's window only, black frames whenever it
/// cannot be shown (`afklink_core::game::GameCapturer`, over the Win32 window list and the WGC
/// window capture). Nothing it can do captures the monitor.
pub fn game_capturer(request: &GameCaptureRequest) -> Box<dyn Capturer> {
    #[cfg(windows)]
    {
        Box::new(GameCapturer::new(
            request,
            Box::new(game::Win32Windows::new()),
            Box::new(game::WgcWindowBackend::default()),
        ))
    }
    #[cfg(not(windows))]
    {
        Box::new(GameCapturer::new(
            request,
            Box::new(unsupported::NoWindows),
            Box::new(unsupported::NoWindows),
        ))
    }
}

/// The window list the PC-wide window table is refreshed with (`afklink_core::game::WindowTable`,
/// only where places are on): the Win32 one; elsewhere than Windows none can be read.
pub fn window_source() -> Box<dyn WindowSource> {
    #[cfg(windows)]
    {
        Box::new(game::Win32Windows::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(unsupported::NoWindows)
    }
}

/// Elsewhere than Windows there is no window to find: the game is absent, the frames black.
#[cfg(not(windows))]
mod unsupported {
    use afklink_core::game::{
        GameBinding, WindowCapture, WindowCaptureBackend, WindowCaptureContext, WindowGeometry,
        WindowInfo, WindowSource,
    };

    pub struct NoWindows;

    impl WindowSource for NoWindows {
        fn windows(&mut self, _binding: &GameBinding) -> Result<Vec<WindowInfo>, String> {
            Err("window capture is only available on Windows".into())
        }
        fn windows_of(
            &mut self,
            _bindings: &[GameBinding],
            _launchers: &[GameBinding],
        ) -> Result<afklink_core::game::TableRead, String> {
            Err("window capture is only available on Windows".into())
        }
        fn geometry(&mut self, _hwnd: usize) -> Result<WindowGeometry, String> {
            Err("window capture is only available on Windows".into())
        }
    }

    impl WindowCaptureBackend for NoWindows {
        fn start(&mut self, _ctx: WindowCaptureContext) -> anyhow::Result<Box<dyn WindowCapture>> {
            Err(anyhow::anyhow!(
                "window capture is only available on Windows"
            ))
        }
    }
}

/// The capturer of the monitor a session chose (`afklink_core::places`), its ids keyed by `salt`.
/// The primary is captured exactly as before monitors could be chosen ([`WgcCapturer::new`]: no
/// list read); a chosen monitor through [`WgcCapturer::with_target`], which falls back to the
/// primary when it is not connected at the start and says so ([`Capturer::fell_back`]).
///
/// # Errors
/// The chosen id is not a monitor id (it came from this crate's own list, so this does not happen;
/// refused rather than captured as something else).
pub fn monitor_capturer(choice: &MonitorChoice, salt: &[u8]) -> Result<WgcCapturer> {
    match choice {
        MonitorChoice::Primary => Ok(WgcCapturer::new()),
        MonitorChoice::Monitor(id) => match MonitorId::parse(id) {
            Some(id) => Ok(WgcCapturer::with_target(
                CaptureTarget::Monitor(id),
                salt.to_vec(),
            )),
            None => Err(anyhow::anyhow!("not a monitor id: {id:?}")),
        },
    }
}

/// This PC's monitors for the sessions' places (`afklink_core::places`), ids keyed by `salt`: what
/// [`monitors::enumerate`] reads, without the names. Blocking, as it is: call it on a thread of its
/// own, never on an async worker and never under a lock another thread waits on.
pub fn monitor_lister(salt: Vec<u8>) -> MonitorLister {
    Arc::new(move || {
        Ok(monitors::enumerate(&salt)?
            .into_iter()
            .map(|m| MonitorFacts {
                id: m.id.as_str().to_string(),
                id_stable: m.id_stable,
                number: m.number,
                x: m.rect.left,
                y: m.rect.top,
                w: m.rect.width(),
                h: m.rect.height(),
                primary: m.primary,
            })
            .collect())
    })
}

/// Hand-run probes for the "game window only" mode: ignored tests, built only into this crate's
/// test binary. See `probe/mod.rs`.
#[cfg(all(test, windows))]
mod probe;

/// Windows.Graphics.Capture-backed capturer of one monitor.
///
/// Frames are delivered already scaled to fit `(max_w, max_h)`. That is deliberate and is where
/// the scale belongs: capture and encode run on separate threads, so the pipeline runs at the
/// speed of the slower one, and doing the scale here both balances the two and removes a copy
/// of the full-resolution frame. See `wgc::Handler` for the measurements.
///
/// [`WgcCapturer::new`] captures the primary monitor, as every capture did before monitors could be
/// chosen. [`WgcCapturer::with_target`] captures a chosen one, falling back to the primary when it is
/// not connected at the start ([`CapturedMonitor::fell_back`]). `start` is blocking (the monitor
/// list and the WGC start, tens of ms): call it on a thread of its own, never on an async worker.
pub struct WgcCapturer {
    target: CaptureTarget,
    /// The key of the monitor ids; `None` for [`WgcCapturer::new`], which never reads ids.
    #[cfg_attr(
        not(windows),
        allow(dead_code, reason = "read by the Windows capture start")
    )]
    salt: Option<Vec<u8>>,
    /// What the last start captures; `None` before a start and after `stop`.
    captured: Option<CapturedMonitor>,
    #[cfg(windows)]
    control: Option<wgc::Control>,
}

impl WgcCapturer {
    /// A capturer of the primary monitor.
    #[must_use]
    pub fn new() -> Self {
        WgcCapturer {
            target: CaptureTarget::Primary,
            salt: None,
            captured: None,
            #[cfg(windows)]
            control: None,
        }
    }

    /// A capturer of `target`, the monitor ids keyed by `salt` (see [`monitors::enumerate`]).
    ///
    /// Its `start` reads the monitor list, whose display-configuration calls have no timeout and can
    /// block for as long as a display mode change takes: start it on a thread of its own, and do not
    /// hold a lock another thread waits on meanwhile.
    #[must_use]
    pub fn with_target(target: CaptureTarget, salt: Vec<u8>) -> Self {
        WgcCapturer {
            target,
            salt: Some(salt),
            captured: None,
            #[cfg(windows)]
            control: None,
        }
    }

    /// What this capturer was asked to capture.
    #[must_use]
    pub fn target(&self) -> &CaptureTarget {
        &self.target
    }

    /// What the last start captures (monitor and whether it fell back); `None` before a start and
    /// after `stop`. A capture that ended by itself (`check` errs) keeps it, naming what closed.
    #[must_use]
    pub fn captured(&self) -> Option<&CapturedMonitor> {
        self.captured.as_ref()
    }
}

impl Default for WgcCapturer {
    fn default() -> Self {
        Self::new()
    }
}

impl Capturer for WgcCapturer {
    fn start(&mut self, sink: Sender<Frame>, target: Arc<QualityTarget>) -> Result<()> {
        #[cfg(windows)]
        {
            let chosen = wgc::choose(&self.target, self.salt.as_deref())?;
            let control = wgc::start(sink, target, &chosen)?;
            self.control = Some(control);
            self.captured = Some(chosen.captured);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = (sink, target);
            Err(anyhow::anyhow!("WGC capture is only available on Windows"))
        }
    }

    fn stop(&mut self) {
        #[cfg(windows)]
        {
            if let Some(control) = self.control.take() {
                wgc::stop(control);
            }
        }
        self.captured = None;
    }

    /// The last start captures the primary because the chosen monitor was not connected; `true`
    /// when that came from the monitor list it read (the monitor is not in it).
    fn fell_back(&self) -> Option<bool> {
        self.captured
            .as_ref()
            .filter(|c| c.fell_back)
            .map(|c| c.monitor.is_some())
    }

    /// Whether the WGC thread is still running. See [`Capturer::check`].
    ///
    /// The capture thread exits on its own when the frame handler returns an error (a frame buffer
    /// that could not be mapped, a scale that failed), when the captured monitor closes, or when
    /// its message loop fails — and nothing else in the process noticed, because the frame sender
    /// lives on inside the handler that `CaptureControl` still holds, so the channel the encode
    /// thread waits on never closes. That is the frozen-picture-with-no-message failure.
    fn check(&mut self) -> Result<()> {
        #[cfg(windows)]
        {
            match self.control.take() {
                Some(control) if control.is_finished() => Err(wgc::reap(control)),
                Some(control) => {
                    self.control = Some(control);
                    Ok(())
                }
                None => Err(anyhow::anyhow!("WGC capture is not running")),
            }
        }
        #[cfg(not(windows))]
        {
            Ok(())
        }
    }
}
