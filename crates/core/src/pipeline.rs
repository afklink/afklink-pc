//! Pipeline supervision: whether capture -> encode is alive, bringing it back when it is not, and
//! the heartbeat that tells the viewer which.
//!
//! ## The blind spot this closes
//!
//! The agent captures on change. A desktop nobody touches produces no frames, so it sends no video,
//! and that is by design. A capture thread that has died produces no frames either — and so does an
//! encoder that fails every frame — while the WebRTC link stays perfectly healthy. The viewer, which
//! can only see what arrives, got the same frozen picture in all three cases and no message in any
//! of them; the agent went on logging `capture_fps=0.0` as if the screen were merely still.
//!
//! ## What can actually be observed here, and what is done about each
//!
//! | observation | meaning | action |
//! |---|---|---|
//! | [`Capturer::check`] fails | the capture ended on its own: the WGC thread exits when its frame handler fails, when the captured monitor closes, or when its message loop fails | restart at once (`capture_lost`); back off on repeated failure; end the session after [`MAX_CAPTURE_FAILURES`] in a row with no frame between them |
//! | creating or starting a capturer fails | no capture to be had right now (a display being reconfigured, a GPU reset) | the same backoff and the same limit |
//! | pointer moved, no frame | WGC composites the cursor, so an absolute move on the captured screen is a change it must deliver — silence then is not a still screen | one restart (`capture_stalled`), rate-limited, never session-ending: a cursor can also fail to move for reasons no restart fixes (input blocked by an elevated window, the secure desktop) |
//! | [`ENCODE_ERRORS_BEFORE_RESTART`] encode errors in a row, or one panic | the encoder is broken | recreate it (`encoder_error`); end the session after [`MAX_ENCODER_FAILURES`] |
//! | an encode or a restart has not returned for [`BUSY_STALL_AFTER`] | stuck in a call nothing here can interrupt | report `stalled`; end the session at [`BUSY_FATAL_AFTER`] |
//! | the session's first capture is still starting ([`start_first_capture`]) | a PC busy with something else brings a capture up in half a minute | nothing, the state stays `ok`; end the session at [`CAPTURE_START_FATAL_AFTER`], with no second try |
//! | no frames and no input | a still screen | nothing |
//! | the PC's input is on a secure desktop (`crate::secure_desktop`: a UAC prompt, the lock screen) | the capture sees only the ordinary desktop and the viewer's moves reach nothing | no stall evidence while it lasts (the moves are set aside), so no `capture_stalled` restart; `ok` and `still` — the heartbeat's `secure_desktop` says why |
//! | the session's background hold is published (`crate::bg_hold`) | the viewer's page is hidden past its grace: no video on purpose | stop the capture (the game capturer, which can hold, delivers nothing, keeps a live window capture running and keeps watching its window), and no check, no stall evidence, no mode change while it lasts; on its end start the capture again in the mode in force then (or release the game capturer), the next frame a keyframe — `ok` throughout, not a restart |
//!
//! After every recovery the next frame is a keyframe, because the viewer's decoder has no reference
//! to predict the first frame of a new capture from.
//!
//! ## Who runs what
//!
//! [`Supervisor`] lives on the encode thread (`crate::agent::encode_loop`), which already owns the
//! encoder and wakes at least every [`SUPERVISE_EVERY`] even with no frame to encode. It is the only
//! writer of the pipeline's state. [`PipelineHealth`] is what it shares: timestamps and the state,
//! read once a second by the heartbeat task, which is also the one place that can notice the encode
//! thread itself being stuck — the thread cannot report on itself from inside a call that never
//! returns.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;

use afklink_protocol::{Heartbeat, InputMessage, PipelineCause, PipelineState};
use tokio::sync::Notify;

use crate::game::SessionCapture;
use crate::quality::QualityTarget;
use crate::sync::lock;
use crate::traits::{Capturer, Encoder};
use crate::types::Frame;

/// The longest the encode thread waits for a frame before supervising anyway.
///
/// A tenth of a second: the dead-capture check runs every [`CAPTURE_CHECK_EVERY`] and a stop
/// request is noticed within this, while an idle thread waking ten times a second costs nothing
/// measurable.
pub const SUPERVISE_EVERY: Duration = Duration::from_millis(100);

/// How often the capturer is asked whether it is still running. See [`Capturer::check`].
const CAPTURE_CHECK_EVERY: Duration = Duration::from_millis(250);

/// Hard capture failures in a row — dead, or refusing to start — with no frame in between, after
/// which the session is ended rather than retried.
///
/// Six, with [`capture_retry_delay`] between them: attempts at 0, 1, 2, 4 and 8 seconds, so about
/// fifteen seconds of trying. Long enough to ride out a display reconfiguration or a driver reset,
/// short enough that the viewer's own deadline (`PIPELINE_RECOVERY_TIMEOUT_MS`, 20 s) is the
/// backstop and not the rule.
pub const MAX_CAPTURE_FAILURES: u32 = 6;

/// How long after a restart the pipeline reports `restarting` while waiting for a frame to prove
/// the new capture works.
///
/// A first frame normally follows within tens of milliseconds, and it ends the wait. Its absence is
/// not proof of failure — a still screen may send nothing — so when this runs out the capture is
/// taken as running, and only a new observation can condemn it again.
pub const RESTART_SETTLE: Duration = Duration::from_secs(2);

/// Pointer moves unanswered by any frame for this long are a stalled capture...
pub const INPUT_STALL_AFTER: Duration = Duration::from_secs(3);

/// ...provided the moves themselves kept coming for at least this long.
///
/// So a single move, or one burst, cannot condemn a capture: the capturer's pacing gate
/// legitimately discards a frame that arrives before its slot, and a burst of moves inside one
/// frame interval can produce one frame that is then discarded. Half a second is four intervals at
/// the slowest rung (8 fps); a move that late always finds its slot open.
pub const INPUT_STALL_SPREAD: Duration = Duration::from_millis(500);

/// Two pointer positions closer than this, in normalised screen units, may be the same pixel, and
/// a move to where the cursor already is changes nothing on screen.
const POINTER_EPSILON: f64 = 0.001;

/// The least time between two stall-triggered restarts, doubling on each one up to
/// [`STALL_GAP_MAX`], and back to this after [`STALL_GAP_RESET`] without one.
///
/// Rate-limited because the evidence is ambiguous in one direction: a cursor that does not move
/// (input refused by an elevated window, the secure desktop, a game that pins it) produces no frame
/// either, and no number of restarts fixes that. Each restart costs a keyframe, so this bounds what
/// a misread can cost to one keyframe every minute.
const STALL_GAP_MIN: Duration = Duration::from_secs(10);
const STALL_GAP_MAX: Duration = Duration::from_secs(60);
const STALL_GAP_RESET: Duration = Duration::from_secs(300);

/// Encode errors in a row that condemn an encoder. One could be a bad frame; three is the encoder.
pub const ENCODE_ERRORS_BEFORE_RESTART: u32 = 3;

/// Encoder failures in a row — condemned, or refusing to be created — with no successful encode in
/// between, after which the session is ended. Recreations at 0, 1 and 2 seconds.
pub const MAX_ENCODER_FAILURES: u32 = 4;

/// A pipeline call — an encode, or a restart — that has not returned for this long is reported as
/// `stalled`. An encode takes milliseconds and a restart well under a second.
pub const BUSY_STALL_AFTER: Duration = Duration::from_secs(5);

/// And for this long, the session is ended. Nothing in this process can interrupt the call.
pub const BUSY_FATAL_AFTER: Duration = Duration::from_secs(15);

/// The session's first capture not up after this ends the session (`capture_error`).
///
/// Measured starts on busy PCs took 11, 26 and about 32 s, and a second start made beside the first
/// hung with it, so there is one attempt and it gets the time: what is left of the 45 s the viewer's
/// page gives the whole attempt is for the first frame.
pub const CAPTURE_START_FATAL_AFTER: Duration = Duration::from_secs(40);

/// Nothing captured for this long, with the pipeline healthy, is reported as a still screen.
pub const STILL_AFTER_MS: u64 = 1_000;

/// The heartbeat's `cursor_hold`. True only in a build whose SCTP library limits its acknowledgements to
/// the packet: with another, many lost moves outgrow it and the connection fails.
const ACKS_FIT_A_PACKET: bool = false;

/// How long after a background hold's end the capture started again has to deliver its first
/// frame before that is worth a warning.
///
/// A fresh WGC capture delivers the screen as it is on start — 31 ms after it in measured logs,
/// the start itself 83-430 ms for the monitor and about 10 ms for a game's window — and a
/// game capture with no window to show sends a black frame at once; one that kept its window
/// capture through the hold sends the window's next frame, or — a still window sends none — the
/// frame it retained, after [`crate::game::RESUME_FIRST_FRAME_WITHIN`] (300 ms), never starting
/// the capture again for it. A second is several times each. Not a failure on its own (the capture
/// is then taken as running, as after a restart's settle), but the viewer is looking at the picture
/// from before the hold until a frame comes: the cases left are a kept capture that has received
/// no frame at all yet, and one whose retained frame could not be read back, which then have
/// nothing to send until the window draws.
pub const HOLD_FIRST_FRAME_WITHIN: Duration = Duration::from_secs(1);

/// The delay before the next capture attempt after `failures` hard failures in a row.
fn capture_retry_delay(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::ZERO,
        n => Duration::from_secs(1u64 << (n - 2).min(3)),
    }
}

/// The delay before the next encoder attempt after `failures` failures in a row.
fn encoder_retry_delay(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::ZERO,
        n => Duration::from_secs(u64::from(n - 1).min(2)),
    }
}

/// The `session_end` reason for a pipeline that could not be brought back.
///
/// Agreed values from `SESSION_END_REASONS` in the contract (`afklink_protocol::end_reason`), which
/// the viewer maps to a sentence.
pub fn end_reason(cause: PipelineCause) -> &'static str {
    use afklink_protocol::end_reason;
    match cause {
        PipelineCause::CaptureLost | PipelineCause::CaptureStalled => end_reason::CAPTURE_LOST,
        PipelineCause::EncoderError | PipelineCause::EncoderStalled => end_reason::ENCODER_ERROR,
    }
}

/// A call the encode thread is inside of, for the stuck-call check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Busy {
    Encode,
    CaptureRestart,
    EncoderRestart,
    /// The session's first capture ([`start_first_capture`]): never `stalled`, only fatal.
    CaptureStart,
}

impl Busy {
    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CaptureRestart,
            2 => Self::EncoderRestart,
            3 => Self::CaptureStart,
            _ => Self::Encode,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Encode => 0,
            Self::CaptureRestart => 1,
            Self::EncoderRestart => 2,
            Self::CaptureStart => 3,
        }
    }

    /// What a call stuck here is, in the heartbeat's terms.
    pub fn cause(self) -> PipelineCause {
        match self {
            Self::Encode | Self::EncoderRestart => PipelineCause::EncoderStalled,
            Self::CaptureRestart | Self::CaptureStart => PipelineCause::CaptureStalled,
        }
    }

    /// The `session_end` reason when a call stuck here, or a panic in it, ends the session.
    pub fn end_reason(self) -> &'static str {
        match self {
            Self::CaptureStart => afklink_protocol::end_reason::CAPTURE_ERROR,
            _ => end_reason(self.cause()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Encode => "encode",
            Self::CaptureRestart => "capture restart",
            Self::EncoderRestart => "encoder restart",
            Self::CaptureStart => "capture start",
        }
    }
}

/// What the heartbeat task concludes about a call the encode thread is stuck in.
///
/// `episode` identifies the call (it is when the call began), so a reader can tell the same stuck
/// call seen twice from two different calls. The heartbeat task acts on `Fatal` only when it has
/// seen the same episode on an earlier tick too: after the machine sleeps, a call that was in
/// flight when it went down reads as ancient for the moment before the thread gets to finish it,
/// and that moment must not end a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusyVerdict {
    /// Not inside a call, or not for long.
    Clear,
    /// Past [`BUSY_STALL_AFTER`]: reported as `stalled`.
    Stalled {
        what: Busy,
        for_ms: u64,
        episode: u64,
    },
    /// Past [`BUSY_FATAL_AFTER`] ([`CAPTURE_START_FATAL_AFTER`] for the first capture): the session
    /// has to end.
    Fatal {
        what: Busy,
        for_ms: u64,
        episode: u64,
    },
}

fn state_to_u8(s: PipelineState) -> u8 {
    match s {
        PipelineState::Ok => 0,
        PipelineState::Restarting => 1,
        PipelineState::Stalled => 2,
        PipelineState::Failed => 3,
    }
}

fn state_from_u8(v: u8) -> PipelineState {
    match v {
        1 => PipelineState::Restarting,
        2 => PipelineState::Stalled,
        3 => PipelineState::Failed,
        _ => PipelineState::Ok,
    }
}

fn cause_to_u8(c: Option<PipelineCause>) -> u8 {
    match c {
        None => 0,
        Some(PipelineCause::CaptureLost) => 1,
        Some(PipelineCause::CaptureStalled) => 2,
        Some(PipelineCause::EncoderError) => 3,
        Some(PipelineCause::EncoderStalled) => 4,
    }
}

fn cause_from_u8(v: u8) -> Option<PipelineCause> {
    match v {
        1 => Some(PipelineCause::CaptureLost),
        2 => Some(PipelineCause::CaptureStalled),
        3 => Some(PipelineCause::EncoderError),
        4 => Some(PipelineCause::EncoderStalled),
        _ => None,
    }
}

/// `-` for no cause, the wire spelling otherwise. For log fields.
pub fn cause_str(c: Option<PipelineCause>) -> &'static str {
    c.map_or("-", PipelineCause::as_str)
}

/// The pipeline's state as the heartbeat task sees it: written by the encode thread (and by the
/// event task, for pointer moves), read once a second.
///
/// Atomics, because the writer is on the per-frame path. Instants are stored as milliseconds since
/// [`Self::new`] plus one, so that zero can mean "never" without a sentinel that could also be a
/// time.
#[derive(Debug)]
pub struct PipelineHealth {
    epoch: Instant,
    last_capture: AtomicU64,
    last_encode: AtomicU64,
    busy_since: AtomicU64,
    busy_what: AtomicU8,
    state: AtomicU8,
    cause: AtomicU8,
    restarts: AtomicU32,
    /// Capture restarts that brought the capture back (the `capture restarted` line), and the cause
    /// of the last one: the session summary's `capture_restart` episodes (`crate::summary`), read by
    /// the control task on its tick.
    capture_restarts: AtomicU32,
    capture_restart_cause: AtomicU8,
    pointer_moves: AtomicU64,
    /// Wakes the heartbeat task on a state change, so a failure or a recovery reaches the viewer
    /// at once rather than on the next one-second tick.
    changed: Notify,
}

impl PipelineHealth {
    pub fn new(now: Instant) -> Self {
        Self {
            epoch: now,
            last_capture: AtomicU64::new(0),
            last_encode: AtomicU64::new(0),
            busy_since: AtomicU64::new(0),
            busy_what: AtomicU8::new(0),
            state: AtomicU8::new(state_to_u8(PipelineState::Ok)),
            cause: AtomicU8::new(cause_to_u8(None)),
            restarts: AtomicU32::new(0),
            capture_restarts: AtomicU32::new(0),
            capture_restart_cause: AtomicU8::new(cause_to_u8(None)),
            pointer_moves: AtomicU64::new(0),
            changed: Notify::new(),
        }
    }

    /// The capture was restarted and is running again, after `cause`. The cause goes first, and the
    /// count after it with release ordering, so a reader that sees the count move sees its cause.
    fn note_capture_restart(&self, cause: PipelineCause) {
        self.capture_restart_cause
            .store(cause_to_u8(Some(cause)), Ordering::Relaxed);
        self.capture_restarts.fetch_add(1, Ordering::Release);
    }

    /// Capture restarts that brought the capture back, and the last one's cause.
    pub fn capture_restarts(&self) -> (u32, Option<PipelineCause>) {
        let n = self.capture_restarts.load(Ordering::Acquire);
        (
            n,
            cause_from_u8(self.capture_restart_cause.load(Ordering::Relaxed)),
        )
    }

    fn stamp(&self, now: Instant) -> u64 {
        let ms = now.saturating_duration_since(self.epoch).as_millis();
        u64::try_from(ms).unwrap_or(u64::MAX - 1) + 1
    }

    /// Milliseconds from a stored stamp to `now`, or `None` for "never".
    fn age(&self, stamp: u64, now: Instant) -> Option<u64> {
        (stamp != 0).then(|| self.stamp(now).saturating_sub(stamp))
    }

    pub fn note_capture(&self, now: Instant) {
        self.last_capture.store(self.stamp(now), Ordering::Relaxed);
    }

    pub fn note_encode(&self, now: Instant) {
        self.last_encode.store(self.stamp(now), Ordering::Relaxed);
    }

    /// Milliseconds since the capturer last delivered a frame, `None` before the first.
    pub fn since_capture_ms(&self, now: Instant) -> Option<u64> {
        self.age(self.last_capture.load(Ordering::Relaxed), now)
    }

    /// Milliseconds since the encoder last produced a frame, `None` before the first.
    pub fn since_encode_ms(&self, now: Instant) -> Option<u64> {
        self.age(self.last_encode.load(Ordering::Relaxed), now)
    }

    /// The encode thread is about to make a call that could, in principle, never return.
    pub fn enter(&self, what: Busy, now: Instant) {
        self.busy_what.store(what.as_u8(), Ordering::Relaxed);
        // Release, so a reader that sees the new stamp also sees which call it belongs to.
        self.busy_since.store(self.stamp(now), Ordering::Release);
    }

    /// ...and it did.
    pub fn leave(&self) {
        self.busy_since.store(0, Ordering::Release);
    }

    /// The call the encode thread is inside of, and for how long.
    pub fn busy(&self, now: Instant) -> Option<(Busy, Duration)> {
        let since = self.busy_since.load(Ordering::Acquire);
        let for_ms = self.age(since, now)?;
        let what = Busy::from_u8(self.busy_what.load(Ordering::Relaxed));
        Some((what, Duration::from_millis(for_ms)))
    }

    /// An absolute pointer move to a new position was injected. Written by the event task.
    pub fn note_pointer_move(&self) {
        self.pointer_moves.fetch_add(1, Ordering::Relaxed);
    }

    pub fn pointer_moves(&self) -> u64 {
        self.pointer_moves.load(Ordering::Relaxed)
    }

    pub fn restarts(&self) -> u32 {
        self.restarts.load(Ordering::Relaxed)
    }

    fn note_restart(&self) {
        self.restarts.fetch_add(1, Ordering::Relaxed);
    }

    /// The state as the encode thread last published it.
    pub fn state(&self) -> (PipelineState, Option<PipelineCause>) {
        (
            state_from_u8(self.state.load(Ordering::Relaxed)),
            cause_from_u8(self.cause.load(Ordering::Relaxed)),
        )
    }

    /// Publish a state. True if it changed, in which case the heartbeat task is woken.
    ///
    /// The supervisor is the only writer in production; crate-visible for the heartbeat task's
    /// tests.
    pub(crate) fn publish(&self, state: PipelineState, cause: Option<PipelineCause>) -> bool {
        let s = state_to_u8(state);
        let c = cause_to_u8(cause);
        let changed = self.state.swap(s, Ordering::Relaxed) != s;
        let changed = self.cause.swap(c, Ordering::Relaxed) != c || changed;
        if changed {
            self.changed.notify_one();
        }
        changed
    }

    /// Resolves on the next state change. For the heartbeat task's `select!`.
    pub fn changed(&self) -> &Notify {
        &self.changed
    }

    /// Whether the encode thread is stuck, and how badly. See [`BUSY_STALL_AFTER`].
    pub fn busy_verdict(&self, now: Instant) -> BusyVerdict {
        // One load: the stamp is both the episode and the start, and must not change in between.
        let episode = self.busy_since.load(Ordering::Acquire);
        let Some(for_ms) = self.age(episode, now) else {
            return BusyVerdict::Clear;
        };
        let what = Busy::from_u8(self.busy_what.load(Ordering::Relaxed));
        let d = Duration::from_millis(for_ms);
        let fatal_after = match what {
            Busy::CaptureStart => CAPTURE_START_FATAL_AFTER,
            _ => BUSY_FATAL_AFTER,
        };
        if d >= fatal_after {
            BusyVerdict::Fatal {
                what,
                for_ms,
                episode,
            }
        } else if d >= BUSY_STALL_AFTER && what != Busy::CaptureStart {
            BusyVerdict::Stalled {
                what,
                for_ms,
                episode,
            }
        } else {
            BusyVerdict::Clear
        }
    }

    /// The heartbeat to send now, and the stuck-call verdict it was built on.
    ///
    /// The published state, overlaid with what only this reader can see: an encode thread stuck
    /// inside a call reports nothing about itself, so a stuck call turns the heartbeat `stalled`
    /// here — but for the first capture's start: a page ends a session that says `stalled` for long,
    /// just as its picture may be coming. `failed` stays the supervisor's word alone — it means the
    /// session is being ended — and the heartbeat task says it by ending the session, not by
    /// predicting it.
    pub fn heartbeat(&self, now: Instant, seq: u64, h: u32, fps: u32) -> (Heartbeat, BusyVerdict) {
        let (mut state, mut cause) = self.state();
        let verdict = self.busy_verdict(now);
        match verdict {
            BusyVerdict::Clear => {}
            BusyVerdict::Stalled { what, .. } | BusyVerdict::Fatal { what, .. } => {
                if state != PipelineState::Failed && what != Busy::CaptureStart {
                    state = PipelineState::Stalled;
                    cause = Some(what.cause());
                }
            }
        }
        let since_capture_ms = self.since_capture_ms(now);
        let since_encode_ms = self.since_encode_ms(now);
        let still =
            state == PipelineState::Ok && since_capture_ms.is_none_or(|ms| ms >= STILL_AFTER_MS);
        (
            Heartbeat {
                seq,
                state,
                cause,
                since_capture_ms,
                since_encode_ms,
                still,
                h,
                fps,
                restarts: self.restarts(),
                // The pipeline's own state says nothing about the network; the heartbeat task sets
                // it from the controller's drain mode.
                net_stall: false,
                // This build's input moves a visible cursor by exactly the `r` fraction and honours
                // `r.x`/`r.y` (`afklink_input`'s cursor sync): the viewer steers it 1:1.
                rel_exact: true,
                cursor_hold: ACKS_FIT_A_PACKET,
                // The pipeline knows nothing of the game window; the heartbeat task sets it from
                // the session's `crate::game::GameStatus`.
                game: None,
                // Nor of the input driver: the heartbeat task sets both from the injector
                // (`crate::input_reach`).
                no_driver: false,
                input_blocked: false,
                // This build honours the viewer's `vis` (`crate::bg_hold`): the viewer sends one
                // only after seeing this.
                vis_ok: true,
                // The pipeline does not decide the hold; the heartbeat task sets it from the
                // session's published flag. `still` above is true through a hold — healthy, and
                // nothing captured for longer than a still screen's second — and this says why.
                bg_hold: false,
                // Nor which desktop has the input: the heartbeat task sets it from the PC's
                // secure-desktop watch (`crate::secure_desktop`).
                secure_desktop: None,
                // Nor the session's places: the heartbeat task sets `pl` from them
                // (`crate::places`), only while the session has them.
                pl: None,
                ps: None,
                gave_up: None,
                input_held: None,
            },
            verdict,
        )
    }
}

/// Counts the pointer moves that should have changed the captured screen. Owned by the event task.
///
/// Only absolute moves (`m`), and only to a new position: WGC composites the cursor, so moving it
/// on the captured monitor is a change the capture must deliver. Relative moves are not counted —
/// in a game the cursor is often hidden and pinned, and a camera that does not turn is not a
/// capture failure — and neither are clicks, keys or the wheel, which may change nothing visible.
pub struct PointerProbe {
    health: Arc<PipelineHealth>,
    last: Option<(f64, f64)>,
}

impl PointerProbe {
    pub fn new(health: Arc<PipelineHealth>) -> Self {
        Self { health, last: None }
    }

    /// Look at one input message on its way to the injector.
    pub fn observe(&mut self, msg: &InputMessage) {
        if let InputMessage::Move { x, y } = *msg {
            let moved = self.last.is_none_or(|(lx, ly)| {
                (x - lx).abs() > POINTER_EPSILON || (y - ly).abs() > POINTER_EPSILON
            });
            self.last = Some((x, y));
            if moved {
                self.health.note_pointer_move();
            }
        }
    }
}

/// Where the capture stands.
#[derive(Debug, Clone, Copy)]
enum Capture {
    /// Running, as far as anything shows.
    Running,
    /// Restarted at `since`; waiting for a first frame to prove the new capture works.
    Settling {
        since: Instant,
        cause: PipelineCause,
    },
    /// Not running. The next attempt is due at `retry_at`.
    Down {
        cause: PipelineCause,
        retry_at: Instant,
    },
    /// The background hold (`crate::bg_hold`): stopped on purpose since `since` — or, when the
    /// capturer can hold (`watching`, the game capturer), alive and delivering nothing. Not a
    /// failure: no check, no stall evidence, no mode change until it ends; reported `ok`.
    Held { since: Instant, watching: bool },
    /// Started again at `since` after a hold, or replaced because the session's chosen monitor
    /// changed (`crate::places`), waiting for its first frame. Not a failure: reported `ok`, not
    /// counted as a restart nor toward [`MAX_CAPTURE_FAILURES`]; checked like a running capture.
    Resuming { since: Instant },
}

/// Watches the capture and the encoder from the encode thread, and puts them back when they fail.
///
/// See the module documentation for what counts as a failure and what is done about each. The
/// encode loop calls [`Self::poll`] every time round, with or without a frame, and reports every
/// frame and every encode through the other methods; everything this decides is published to
/// [`PipelineHealth`] and logged, transitions at info and each decision at debug.
pub struct Supervisor {
    health: Arc<PipelineHealth>,
    /// How this session makes capturers — the monitor, or the bound game's window only — and the
    /// encoder factory beside them. The only way a capturer is made here (`crate::game`).
    capture_source: SessionCapture,
    /// Shared with the session so that ending it can stop the capture even while this thread is
    /// stuck in an encode. Held here only across a check or a restart, never across an encode.
    capturer: Arc<Mutex<Box<dyn Capturer>>>,
    /// A sender into the encode thread's own channel, for each new capturer.
    frame_tx: Sender<Frame>,
    target: Arc<QualityTarget>,
    /// The same flag a viewer's PLI sets: the next encoded frame is a keyframe.
    pending_kf: Arc<AtomicBool>,
    /// Moves on whenever the frame channel is emptied. See [`Self::capture_epoch`].
    capture_epoch: u64,
    capture: Capture,
    /// The place generation the capture that runs was made for; `None` once it is stopped. The
    /// background hold of a capturer that watches stops none.
    live: Option<u64>,
    capture_failures: u32,
    next_check: Instant,
    /// The pointer-move count as last seen, and as it stood at the last frame.
    moves_seen: u64,
    moves_at_frame: u64,
    /// The first and the latest time moves were seen with no frame after them.
    unanswered: Option<(Instant, Instant)>,
    /// When a stall may next restart the capture, and the gap after that one.
    stall_restart_after: Option<Instant>,
    stall_gap: Duration,
    last_stall_restart: Option<Instant>,
    /// Some while the encoder is condemned: when to try making a new one.
    encoder_retry_at: Option<Instant>,
    encoder_failures: u32,
    encode_errors_in_row: u32,
    /// Set once the pipeline has been given up on. The session ends with this cause's reason.
    fatal: Option<PipelineCause>,
    /// Frames refused since the capture mode changed under the running capture (see
    /// [`Self::admits_frame`]): counted for one line when the capture is replaced.
    refused_frames: u64,
    /// Which desktop has the PC's input (`crate::secure_desktop`): while it is a secure one, the
    /// pointer's moves reach nothing and no frame comes, and that is no stalled capture.
    secure: crate::secure_desktop::View,
    /// The last secure desktop this supervisor set the pointer's evidence aside for, for the log.
    secure_seen: Option<afklink_protocol::SecureDesktopKind>,
}

impl Supervisor {
    /// For a capture already started (made by `capture_source`) and an encoder already made — the
    /// session's first ones.
    pub fn new(
        health: Arc<PipelineHealth>,
        capture_source: SessionCapture,
        capturer: Arc<Mutex<Box<dyn Capturer>>>,
        frame_tx: Sender<Frame>,
        target: Arc<QualityTarget>,
        pending_kf: Arc<AtomicBool>,
        now: Instant,
    ) -> Self {
        let moves = health.pointer_moves();
        tracing::debug!(
            capture = %capture_source.mode().describe(),
            pointer_stall_evidence = capture_source.answers_pointer_moves(),
            "pipeline supervisor started"
        );
        let live = capture_source.place_generation();
        capture_source.places().capture_started(live);
        Self {
            health,
            capture_source,
            capturer,
            frame_tx,
            target,
            pending_kf,
            capture_epoch: 0,
            capture: Capture::Running,
            live: Some(live),
            capture_failures: 0,
            next_check: now + CAPTURE_CHECK_EVERY,
            moves_seen: moves,
            moves_at_frame: moves,
            unanswered: None,
            stall_restart_after: None,
            stall_gap: STALL_GAP_MIN,
            last_stall_restart: None,
            encoder_retry_at: None,
            encoder_failures: 0,
            encode_errors_in_row: 0,
            fatal: None,
            refused_frames: 0,
            secure: crate::secure_desktop::view(),
            secure_seen: None,
        }
    }

    /// Read the secure desktop from `view` rather than the process's watcher (tests).
    #[cfg(test)]
    pub(crate) fn with_secure_view(mut self, view: crate::secure_desktop::View) -> Self {
        self.secure = view;
        self
    }

    /// Whether a frame just received may go on to the encoder: only while the capture mode it was
    /// captured in is still the one in force (`SessionCapture::admits_frames`). The owner who turns
    /// «only the game window» on mid-session has the monitor's frames stopped here at once — not
    /// only once the next [`Self::poll`] has replaced the capture — so none of the desktop reaches
    /// the viewer after the setting flipped. The first refusal is said at `debug`, the rest counted
    /// into the replacement's line.
    pub fn admits_frame(&mut self) -> bool {
        if self.capture_source.admits_frames() {
            if self.refused_frames > 0 {
                // Flipped back before the capture was replaced: its frames are right again.
                tracing::debug!(
                    refused = std::mem::take(&mut self.refused_frames),
                    "frames admitted again: the capture mode is back to this capture's"
                );
            }
            return true;
        }
        self.refused_frames += 1;
        if self.refused_frames == 1 {
            tracing::debug!(
                capture = %self.capture_source.mode().describe(),
                "frame refused: the capture mode changed and this capture was made for the old \
                 one; it is replaced at the supervisor's next look"
            );
        } else {
            tracing::trace!(
                refused = self.refused_frames,
                "frame refused: the capture mode changed"
            );
        }
        false
    }

    /// The shared state, for the encode loop's busy markers.
    pub fn health(&self) -> &PipelineHealth {
        &self.health
    }

    /// The flag that makes the next encoded frame a keyframe — the same one a viewer's PLI sets,
    /// and the one this supervisor sets after a capture restart.
    pub fn keyframe_flag(&self) -> Arc<AtomicBool> {
        self.pending_kf.clone()
    }

    /// Which stretch of capture the frames received now belong to: a frame kept from an earlier one
    /// (before a hold, a restart, another monitor or mode) must not be sent again.
    #[must_use]
    pub fn capture_epoch(&self) -> u64 {
        self.capture_epoch
    }

    /// Why the session has to end, once the pipeline has been given up on.
    pub fn fatal_reason(&self) -> Option<&'static str> {
        self.fatal.map(end_reason)
    }

    /// Supervise: check the capture, weigh the pointer evidence, and make any restart that is due.
    ///
    /// `frames` is the encode thread's channel, emptied during a capture restart: what the old
    /// capture left in it shows the screen before the failure, and must not be taken as proof that
    /// the new one works.
    pub fn poll(&mut self, now: Instant, frames: &Receiver<Frame>) {
        if self.fatal.is_some() {
            return;
        }
        // The background hold, before anything else here: while it lasts the capture is stopped on
        // purpose, and nothing below may read that as a failure, a stall or a moment to replace it.
        if self.target.bg_hold() {
            if !matches!(self.capture, Capture::Held { .. }) {
                self.begin_hold(now, frames);
            }
            self.publish();
            return;
        }
        if let Capture::Held { since, watching } = self.capture {
            self.end_hold(now, since, watching, frames);
        }
        self.gather_pointer_evidence(now);

        // The session's places first: a switch's deadline, and the capability — a policy change seen
        // here withdraws them, so the capture replaced just below is made for the primary.
        self.capture_source.places().tick(now);

        // The owner switched «only the game window» on or off (or bound another game) while this
        // session runs: the capture is replaced at once, before anything else here can make one of
        // the old kind.
        self.apply_mode_change(now, frames);

        // The chosen monitor, if it changed, replaces the capture — at once, before anything below
        // could restart the old one. A mode change that came meanwhile is taken right after it: a
        // monitor capture is never made in game mode (`SessionCapture::make`).
        self.apply_place_changes(now, frames);
        self.apply_mode_change(now, frames);

        // Is the capture still running?
        if matches!(
            self.capture,
            Capture::Running | Capture::Settling { .. } | Capture::Resuming { .. }
        ) && now >= self.next_check
        {
            self.next_check = now + CAPTURE_CHECK_EVERY;
            let checked = lock(&self.capturer).check();
            if let Err(e) = checked {
                self.capture_failed(now, PipelineCause::CaptureLost, &format!("{e:#}"));
            }
        }

        // A restart that is due, including one just scheduled with no delay.
        if let Capture::Down { cause, retry_at } = self.capture {
            if now >= retry_at {
                self.restart_capture(now, cause, "the capture failed", frames);
            }
        }

        // A restart that has had long enough to show a frame, and has not.
        if let Capture::Settling { since, cause } = self.capture {
            if now.saturating_duration_since(since) >= RESTART_SETTLE {
                tracing::debug!(
                    cause = cause.as_str(),
                    settle_ms = RESTART_SETTLE.as_millis() as u64,
                    "no frame since capture was restarted; nothing says it failed (a still screen \
                     sends none either), so it is taken as running"
                );
                self.capture = Capture::Running;
            }
        }

        // A capture started again after a hold, or on the chosen monitor, that has not shown its first
        // frame in the time a fresh capture takes several times over. Not a failure — nothing says
        // it failed (a switch has its own deadline, `crate::places`) — but the viewer is still
        // looking at the picture from before.
        if let Capture::Resuming { since } = self.capture {
            let waited = now.saturating_duration_since(since);
            if waited >= HOLD_FIRST_FRAME_WITHIN {
                tracing::warn!(
                    waited_ms = waited.as_millis() as u64,
                    within_ms = HOLD_FIRST_FRAME_WITHIN.as_millis() as u64,
                    game_only = self.capture_source.mode().is_game(),
                    "the capture started again (after a hold, or on the chosen monitor) has \
                     delivered no frame; taken as running (a check or a stall restart answers it \
                     if it is not)"
                );
                self.capture = Capture::Running;
            }
        }

        // The PC's input on a secure desktop (a UAC prompt, the lock screen): the capture sees only
        // the ordinary desktop, so no frame comes, and the viewer's moves reach nothing — no number
        // of restarts changes that, and the heartbeat says why the picture stands. The pointer's
        // evidence is set aside while it lasts, and none of it counts once it is over.
        let secure = self.secure.current();
        if secure != self.secure_seen {
            tracing::debug!(
                secure_desktop = secure.map_or("none", afklink_protocol::SecureDesktopKind::as_str),
                unanswered_moves = self.unanswered.is_some(),
                "pipeline: {}",
                if secure.is_some() {
                    "the input is on a secure desktop; pointer moves without a frame are no stall \
                     while it lasts"
                } else {
                    "the input is back on the ordinary desktop; pointer moves count again"
                }
            );
            self.secure_seen = secure;
            self.forget_input_evidence();
        }
        if secure.is_some() {
            if self.unanswered.is_some() {
                tracing::trace!("pointer moves without a frame ignored: secure desktop");
                self.forget_input_evidence();
            }
        } else if matches!(self.capture, Capture::Running) {
            if self.capture_source.answers_pointer_moves() {
                self.check_input_stall(now, frames);
            } else if self.unanswered.is_some() {
                // The game's window capture: the cursor may be outside the window, and the game
                // capturer answers for its own silence (black frames). Not evidence of anything.
                tracing::trace!("pointer moves without a frame ignored in game mode");
                self.forget_input_evidence();
            }
        }
        self.publish();
    }

    /// The session's capture mode changed since its capture was made: replace the capture at once.
    /// Not a failure: the count of those starts over.
    fn apply_mode_change(&mut self, now: Instant, frames: &Receiver<Frame>) {
        if let Some(from) = self.capture_source.take_change() {
            tracing::info!(
                from = %from.describe(),
                to = %self.capture_source.mode().describe(),
                frames_refused = std::mem::take(&mut self.refused_frames),
                "capture mode changed during the session; replacing the capture"
            );
            self.capture_failures = 0;
            self.forget_input_evidence();
            self.restart_capture(
                now,
                PipelineCause::CaptureLost,
                "capture mode changed",
                frames,
            );
        }
    }

    /// A frame arrived from the capturer.
    pub fn frame_captured(&mut self, now: Instant) {
        self.health.note_capture(now);
        self.forget_input_evidence();
        // A switch waits for this capture's first frame (`crate::places`).
        let places = self.capture_source.places();
        if places.switching() {
            places.first_frame(self.capture_source.place_generation(), now);
        }
        match self.capture {
            Capture::Settling { since, cause } => {
                tracing::info!(
                    cause = cause.as_str(),
                    after_ms = now.saturating_duration_since(since).as_millis() as u64,
                    restarts = self.health.restarts(),
                    "capture restored: first frame since the restart"
                );
                self.capture = Capture::Running;
                self.capture_failures = 0;
                self.publish();
            }
            Capture::Running => {
                if self.capture_failures > 0 {
                    tracing::debug!(
                        failures = self.capture_failures,
                        "a frame arrived: the capture failure count is cleared"
                    );
                    self.capture_failures = 0;
                }
            }
            // Left in the channel by the capture that failed; the restart is still due.
            Capture::Down { cause, .. } => tracing::trace!(
                cause = cause.as_str(),
                "frame from before the capture failed; restart still pending"
            ),
            Capture::Resuming { since } => {
                tracing::debug!(
                    first_frame_ms = now.saturating_duration_since(since).as_millis() as u64,
                    game_only = self.capture_source.mode().is_game(),
                    "the capture started again (after a hold, or on the chosen monitor) delivered \
                     its first frame (the keyframe the viewer resumes on)"
                );
                self.capture = Capture::Running;
                self.capture_failures = 0;
            }
            // The encode loop takes no frame while held; one here is the stopped capture's last.
            Capture::Held { .. } => {
                tracing::trace!("frame during the background hold: from the capture just stopped");
            }
        }
    }

    /// A capture made for the place generation `gen` runs now. Every start here comes to this, after
    /// [`Self::note_stop`] for the one before.
    fn note_start(&mut self, gen: u64) {
        self.live = Some(gen);
        self.capture_source.places().capture_started(gen);
    }

    /// The capture was stopped at `at`: the session's places are told, if one ran. Every stop here
    /// comes to this, outside the capturer's lock.
    fn note_stop(&mut self, at: Instant) {
        if let Some(gen) = self.live.take() {
            self.capture_source.places().capture_stopped(gen, at);
        }
    }

    /// The background hold began: stop the capture — or, for a capturer that can hold, leave it
    /// watching and delivering nothing — and empty the channel of what it left. Inside the stuck-call
    /// marker, as a restart is: a stop that never returns is the same fault.
    fn begin_hold(&mut self, now: Instant, frames: &Receiver<Frame>) {
        let was = match self.capture {
            Capture::Running => "running",
            Capture::Settling { .. } => "settling",
            Capture::Down { .. } => "down",
            Capture::Resuming { .. } => "resuming",
            Capture::Held { .. } => "held",
        };
        let began = Instant::now();
        self.health.enter(Busy::CaptureRestart, now);
        let (watching, stale) = {
            let mut current = lock(&self.capturer);
            // A capture that is down has nothing to hold; it is collected, and started afresh after.
            let watching = !matches!(self.capture, Capture::Down { .. }) && current.hold(true);
            if !watching {
                current.stop();
            }
            (watching, discard_stale(&mut self.capture_epoch, frames))
        };
        self.health.leave();
        let took = began.elapsed();
        if !watching {
            self.note_stop(now + took);
        }
        if self.refused_frames > 0 {
            tracing::debug!(
                refused = std::mem::take(&mut self.refused_frames),
                "frames refused for a mode change before the hold; the capture is replaced after it"
            );
        }
        self.forget_input_evidence();
        self.capture = Capture::Held {
            since: now + took,
            watching,
        };
        tracing::debug!(
            was,
            watching,
            stop_ms = took.as_millis() as u64,
            stale_frames_discarded = stale,
            game_only = self.capture_source.mode().is_game(),
            failures = self.capture_failures,
            since_capture_ms = self
                .health
                .since_capture_ms(now)
                .map_or_else(|| "-".to_string(), |v| v.to_string()),
            "background hold: {}",
            if watching {
                "the game capture delivers nothing (a live window capture keeps running, its \
                 frames dropped; no black frames) and keeps watching the window; no check, no \
                 stall evidence and no mode change until the hold ends"
            } else {
                "capture stopped; no check, no stall evidence and no mode change until the hold \
                 ends"
            }
        );
    }

    /// The background hold ended: start the capture again — in the mode in force now, taken first
    /// so «Только игра» stays fail-closed through a hold — with the next frame a keyframe. Not a
    /// restart: not counted, and reported `ok` while its first frame comes. A start that fails is
    /// a capture failure like any other, and the restart path takes over.
    fn end_hold(&mut self, now: Instant, since: Instant, watching: bool, frames: &Receiver<Frame>) {
        let changed = self.capture_source.take_change();
        // The chosen monitor changed during the hold (a switch accepted while the page was hidden):
        // the capture resumes on it, and the switch, if its deadline has not passed, ends on its
        // keyframe.
        let placed = self.capture_source.take_place_change();
        if let Some(change) = &placed {
            tracing::info!(
                from = %change.from.describe(),
                to = %change.to.describe(),
                "the chosen monitor changed during the background hold; the capture resumes on it"
            );
        }
        if let Some(from) = &changed {
            tracing::info!(
                from = %from.describe(),
                to = %self.capture_source.mode().describe(),
                "capture mode changed during the background hold; the capture resumes in the new \
                 mode"
            );
            self.capture_failures = 0;
        }
        let began = Instant::now();
        self.health.enter(Busy::CaptureRestart, now);
        let (result, how, stale, stopped) = {
            let mut current = lock(&self.capturer);
            if watching && changed.is_none() && placed.is_none() && current.hold(false) {
                (Ok(()), "released", 0, None)
            } else {
                current.stop();
                let stopped = now + began.elapsed();
                let stale = discard_stale(&mut self.capture_epoch, frames);
                let result = match self.capture_source.make() {
                    Ok(mut fresh) => {
                        match fresh.start(self.frame_tx.clone(), self.target.clone()) {
                            Ok(()) => {
                                *current = fresh;
                                Ok(())
                            }
                            Err(e) => Err(format!("start: {e:#}")),
                        }
                    }
                    Err(e) => Err(format!("create: {e:#}")),
                };
                (result, "started", stale, Some(stopped))
            }
        };
        if let Some(stopped) = stopped {
            self.note_stop(stopped);
        }
        self.health.leave();
        let took = began.elapsed();
        let done = now + took;
        let held_ms = now.saturating_duration_since(since).as_millis() as u64;
        match result {
            Ok(()) => {
                self.note_start(self.capture_source.place_generation());
                // The viewer's decoder last saw the screen as it was before the hold.
                self.pending_kf.store(true, Ordering::SeqCst);
                self.capture = Capture::Resuming { since: done };
                self.note_place_start(done);
                self.next_check = done + CAPTURE_CHECK_EVERY;
                self.forget_input_evidence();
                tracing::debug!(
                    how,
                    start_ms = took.as_millis() as u64,
                    held_ms,
                    stale_frames_discarded = stale,
                    game_only = self.capture_source.mode().is_game(),
                    "background hold over: capture started again; the next frame is a keyframe"
                );
            }
            Err(why) => {
                tracing::warn!(
                    start_ms = took.as_millis() as u64,
                    held_ms,
                    place_changed = placed.is_some(),
                    "background hold over, but the capture could not start again ({why}); the \
                     restart path takes over"
                );
                // A switch waiting on this capture is told, so its gate opens at once. Then the
                // ordinary restart path, which makes the capture for the place and the mode in force.
                if let Some(change) = &placed {
                    self.capture_source.places().capture_start_failed(
                        change.generation,
                        &why,
                        done,
                    );
                }
                self.capture_failed(done, PipelineCause::CaptureLost, &why);
            }
        }
    }

    /// The encoder returned without an error. `produced` if it made a frame rather than skipping.
    pub fn encode_ok(&mut self, now: Instant, produced: bool) {
        if produced {
            self.health.note_encode(now);
        }
        self.encode_errors_in_row = 0;
        if self.encoder_failures > 0 {
            tracing::info!(
                failures = self.encoder_failures,
                "encoder restored: the new encoder is encoding"
            );
            self.encoder_failures = 0;
        }
    }

    /// The encoder returned an error, or panicked. True if it is condemned: the caller drops it,
    /// and a new one is made once [`Self::encoder_due`] says so.
    pub fn encode_failed(&mut self, now: Instant, panicked: bool, why: &str) -> bool {
        self.encode_errors_in_row += 1;
        if !panicked && self.encode_errors_in_row < ENCODE_ERRORS_BEFORE_RESTART {
            tracing::debug!(
                in_row = self.encode_errors_in_row,
                limit = ENCODE_ERRORS_BEFORE_RESTART,
                "encode error tolerated: one bad frame is not a broken encoder"
            );
            return false;
        }
        let errors = self.encode_errors_in_row;
        self.encode_errors_in_row = 0;
        self.encoder_failed(
            now,
            &format!("{why} ({errors} in a row, panicked={panicked})"),
        );
        true
    }

    /// The encoder is down and a new one is due.
    pub fn encoder_due(&self, now: Instant) -> bool {
        self.fatal.is_none() && self.encoder_retry_at.is_some_and(|t| now >= t)
    }

    /// Make a new encoder. `None` if that failed, in which case the next attempt is scheduled, or
    /// the pipeline given up on.
    pub fn recreate_encoder(&mut self, now: Instant) -> Option<Box<dyn Encoder>> {
        tracing::debug!(failures = self.encoder_failures, "recreating the encoder");
        self.health.enter(Busy::EncoderRestart, now);
        let made = (self.capture_source.backends().make_encoder)();
        self.health.leave();
        match made {
            Ok(mut encoder) => {
                // A fresh encoder opens with an IDR anyway. Asked for explicitly so that stays true
                // of a backend that does not.
                encoder.request_keyframe();
                self.encoder_retry_at = None;
                self.health.note_restart();
                tracing::info!(
                    failures = self.encoder_failures,
                    restarts = self.health.restarts(),
                    "encoder recreated; its first frame will be a keyframe"
                );
                self.publish();
                Some(encoder)
            }
            Err(e) => {
                self.encoder_failed(now, &format!("could not create one: {e:#}"));
                None
            }
        }
    }

    fn encoder_failed(&mut self, now: Instant, why: &str) {
        self.encoder_failures += 1;
        if self.encoder_failures >= MAX_ENCODER_FAILURES {
            tracing::error!(
                failures = self.encoder_failures,
                "the encoder could not be brought back ({why}); ending the session"
            );
            self.fatal = Some(PipelineCause::EncoderError);
        } else {
            let delay = encoder_retry_delay(self.encoder_failures);
            tracing::warn!(
                failures = self.encoder_failures,
                retry_in_ms = delay.as_millis() as u64,
                "encoder failed: {why}; making a new one"
            );
            self.encoder_retry_at = Some(now + delay);
        }
        self.publish();
    }

    fn capture_failed(&mut self, now: Instant, cause: PipelineCause, why: &str) {
        self.capture_failures += 1;
        if self.capture_failures >= MAX_CAPTURE_FAILURES {
            tracing::error!(
                failures = self.capture_failures,
                cause = cause.as_str(),
                "capture could not be brought back ({why}); ending the session"
            );
            self.fatal = Some(cause);
        } else {
            let delay = capture_retry_delay(self.capture_failures);
            tracing::warn!(
                failures = self.capture_failures,
                cause = cause.as_str(),
                retry_in_ms = delay.as_millis() as u64,
                "capture failed: {why}"
            );
            self.capture = Capture::Down {
                cause,
                retry_at: now + delay,
            };
        }
        self.publish();
    }

    fn restart_capture(
        &mut self,
        now: Instant,
        cause: PipelineCause,
        why: &'static str,
        frames: &Receiver<Frame>,
    ) {
        tracing::info!(
            cause = cause.as_str(),
            why,
            game_only = self.capture_source.mode().is_game(),
            failures = self.capture_failures,
            since_capture_ms = self
                .health
                .since_capture_ms(now)
                .map_or_else(|| "-".to_string(), |v| v.to_string()),
            "restarting capture"
        );
        // Timed on the real clock, and carried forward from `now` rather than read afresh, so every
        // instant this supervisor holds is on the caller's clock.
        let began = Instant::now();
        self.health.enter(Busy::CaptureRestart, now);
        let (result, stale, stopped) = {
            let mut current = lock(&self.capturer);
            // Stopped first even when it already died: that is what collects its thread.
            current.stop();
            let stopped = now + began.elapsed();
            // What the old capture left in the channel shows the screen before the failure. Emptied
            // here — after its thread is gone, before the new one can add anything — so none of it
            // passes for the new capture's first frame, and none of the new capture's is discarded.
            let stale = discard_stale(&mut self.capture_epoch, frames);
            // The session's mode decides the factory: in game mode this is the game capturer, after
            // any failure — never the monitor.
            let result = match self.capture_source.make() {
                Ok(mut fresh) => match fresh.start(self.frame_tx.clone(), self.target.clone()) {
                    Ok(()) => {
                        *current = fresh;
                        Ok(())
                    }
                    Err(e) => Err(format!("start: {e:#}")),
                },
                Err(e) => Err(format!("create: {e:#}")),
            };
            (result, stale, stopped)
        };
        self.note_stop(stopped);
        self.health.leave();
        let took = began.elapsed();
        let took_ms = took.as_millis() as u64;
        let done = now + took;
        match result {
            Ok(()) => {
                self.note_start(self.capture_source.place_generation());
                self.health.note_restart();
                self.health.note_capture_restart(cause);
                // The viewer's decoder has nothing to predict the new capture's first frame from.
                self.pending_kf.store(true, Ordering::SeqCst);
                self.capture = Capture::Settling { since: done, cause };
                self.next_check = done + CAPTURE_CHECK_EVERY;
                self.forget_input_evidence();
                self.note_place_start(done);
                tracing::info!(
                    cause = cause.as_str(),
                    took_ms,
                    stale_frames_discarded = stale,
                    restarts = self.health.restarts(),
                    "capture restarted; the next frame will be a keyframe"
                );
            }
            Err(why) => {
                tracing::debug!(
                    took_ms,
                    stale_frames_discarded = stale,
                    "capture restart attempt failed"
                );
                self.capture_failed(done, cause, &why);
            }
        }
    }

    /// A frame of this capture was encoded (`keyframe`: as a keyframe; `None`: the encoder made no
    /// frame of it). A switch waiting for its keyframe at the encoder is answered on the first one
    /// (`crate::places`); a frame that was none asks for one.
    pub fn place_frame_encoded(&mut self, now: Instant, keyframe: Option<bool>) {
        let places = self.capture_source.places();
        if !places.switching() {
            return;
        }
        let gen = self.capture_source.place_generation();
        if places.keyframe_encoded(gen, keyframe == Some(true), now) {
            self.pending_kf.store(true, Ordering::SeqCst);
        }
    }

    /// A capture just started at `done`: one that fell back to the primary in place of the chosen
    /// monitor is told to the session's places (`crate::places`), with whether its own monitor list
    /// was read without that monitor.
    fn note_place_start(&self, done: Instant) {
        let fell_back = lock(&self.capturer).fell_back();
        if let Some(listed) = fell_back {
            let gen = self.capture_source.place_generation();
            tracing::debug!(
                gen,
                listed,
                "the capture started on the primary: the chosen monitor is not connected"
            );
            self.capture_source
                .places()
                .capture_fell_back(gen, listed, done);
        }
    }

    /// Replace the capture while the session's chosen monitor differs from the one it was made for
    /// (`crate::places`), one change a look. Not a failure: not counted as a restart nor toward
    /// [`MAX_CAPTURE_FAILURES`], reported `ok`. A start that fails ends the switch waiting on it: a
    /// select goes back to its place, captured at once; otherwise the ordinary restart path takes
    /// over. Every capture made here starts with a forced keyframe.
    fn apply_place_changes(&mut self, now: Instant, frames: &Receiver<Frame>) {
        let Some(change) = self.capture_source.take_place_change() else {
            return;
        };
        tracing::info!(
            from = %change.from.describe(),
            to = %change.to.describe(),
            gen = change.generation,
            frames_refused = std::mem::take(&mut self.refused_frames),
            "the chosen monitor changed; replacing the capture (not a restart)"
        );
        self.forget_input_evidence();
        let began = Instant::now();
        self.health.enter(Busy::CaptureRestart, now);
        let (result, stale, stopped) = {
            let mut current = lock(&self.capturer);
            current.stop();
            let stopped = now + began.elapsed();
            // The old monitor's frames still in the channel never reach the encoder.
            let stale = discard_stale(&mut self.capture_epoch, frames);
            let result = match self.capture_source.make() {
                Ok(mut fresh) => match fresh.start(self.frame_tx.clone(), self.target.clone()) {
                    Ok(()) => {
                        *current = fresh;
                        Ok(())
                    }
                    Err(e) => Err(format!("start: {e:#}")),
                },
                Err(e) => Err(format!("create: {e:#}")),
            };
            (result, stale, stopped)
        };
        self.note_stop(stopped);
        self.health.leave();
        let took = began.elapsed();
        let done = now + took;
        match result {
            Ok(()) => {
                self.note_start(change.generation);
                // The viewer's decoder has nothing of this monitor to predict from; a keyframe
                // asked for meanwhile is answered by this one too.
                self.pending_kf.store(true, Ordering::SeqCst);
                self.capture = Capture::Resuming { since: done };
                self.next_check = done + CAPTURE_CHECK_EVERY;
                tracing::debug!(
                    start_ms = took.as_millis() as u64,
                    stale_frames_discarded = stale,
                    "capture moved to the chosen monitor; the next frame is a keyframe"
                );
                self.note_place_start(done);
            }
            Err(why) if !self.capture_source.mode_current() => {
                // The mode changed between the look and the start: no monitor capture was made
                // (`SessionCapture::make`). The mode change is taken next, in this same poll.
                tracing::debug!(
                    start_ms = took.as_millis() as u64,
                    "no capture of the chosen monitor: the capture mode changed meanwhile \
                     ({why}); the new mode's capture follows"
                );
            }
            Err(why) => {
                tracing::debug!(
                    start_ms = took.as_millis() as u64,
                    stale_frames_discarded = stale,
                    "the capture of the chosen monitor did not start: {why}"
                );
                let places = self.capture_source.places().clone();
                if places.capture_start_failed(change.generation, &why, done) {
                    // The failed select goes back to its place: captured now, so its first frame
                    // is a forced keyframe and no stopped capture is left for the check below. Its
                    // own failure has no switch left to end, so this recurses once at most.
                    self.apply_place_changes(done, frames);
                } else {
                    self.capture_failed(done, PipelineCause::CaptureLost, &why);
                }
            }
        }
    }

    fn gather_pointer_evidence(&mut self, now: Instant) {
        let moves = self.health.pointer_moves();
        if moves == self.moves_seen {
            return;
        }
        self.moves_seen = moves;
        if moves > self.moves_at_frame {
            match &mut self.unanswered {
                Some((_, last)) => *last = now,
                None => self.unanswered = Some((now, now)),
            }
        }
    }

    fn forget_input_evidence(&mut self) {
        let moves = self.health.pointer_moves();
        self.moves_seen = moves;
        self.moves_at_frame = moves;
        self.unanswered = None;
    }

    fn check_input_stall(&mut self, now: Instant, frames: &Receiver<Frame>) {
        let Some((first, last)) = self.unanswered else {
            return;
        };
        let waited = now.saturating_duration_since(first);
        let spread = last.saturating_duration_since(first);
        if waited < INPUT_STALL_AFTER || spread < INPUT_STALL_SPREAD {
            return;
        }
        let moves = self.moves_seen.saturating_sub(self.moves_at_frame);
        let since_capture = self
            .health
            .since_capture_ms(now)
            .map_or_else(|| "-".to_string(), |v| v.to_string());
        if let Some(after) = self.stall_restart_after {
            if now < after {
                tracing::debug!(
                    moves,
                    waited_ms = waited.as_millis() as u64,
                    since_capture_ms = %since_capture,
                    next_restart_in_ms = after.saturating_duration_since(now).as_millis() as u64,
                    "capture looks stalled again, but it was restarted for that recently; the \
                     cursor may simply not be moving (input refused, secure desktop), so waiting"
                );
                self.forget_input_evidence();
                return;
            }
        }
        if self
            .last_stall_restart
            .is_some_and(|t| now.saturating_duration_since(t) >= STALL_GAP_RESET)
        {
            tracing::debug!("no stall restart for a long while; the gap between them is reset");
            self.stall_gap = STALL_GAP_MIN;
        }
        tracing::warn!(
            moves,
            waited_ms = waited.as_millis() as u64,
            spread_ms = spread.as_millis() as u64,
            since_capture_ms = %since_capture,
            next_gap_s = self.stall_gap.as_secs(),
            "capture stalled: the pointer moved on the captured screen and no frame followed; \
             restarting capture"
        );
        self.last_stall_restart = Some(now);
        self.stall_restart_after = Some(now + self.stall_gap);
        self.stall_gap = (self.stall_gap * 2).min(STALL_GAP_MAX);
        self.restart_capture(
            now,
            PipelineCause::CaptureStalled,
            "pointer moves with no frame",
            frames,
        );
    }

    /// The state this supervisor's knowledge amounts to.
    fn status(&self) -> (PipelineState, Option<PipelineCause>) {
        if let Some(cause) = self.fatal {
            return (PipelineState::Failed, Some(cause));
        }
        match self.capture {
            Capture::Down { cause, .. } | Capture::Settling { cause, .. } => {
                (PipelineState::Restarting, Some(cause))
            }
            Capture::Running | Capture::Held { .. } | Capture::Resuming { .. }
                if self.encoder_retry_at.is_some() =>
            {
                (PipelineState::Restarting, Some(PipelineCause::EncoderError))
            }
            // A hold is on purpose, and the capture started after it is no restart; nor is a
            // capture moved to the monitor the viewer chose.
            Capture::Running | Capture::Held { .. } | Capture::Resuming { .. } => {
                (PipelineState::Ok, None)
            }
        }
    }

    fn publish(&self) {
        let (state, cause) = self.status();
        let (was, was_cause) = self.health.state();
        if self.health.publish(state, cause) {
            tracing::info!(
                from = was.as_str(),
                from_cause = cause_str(was_cause),
                to = state.as_str(),
                cause = cause_str(cause),
                restarts = self.health.restarts(),
                "pipeline state changed"
            );
        }
    }
}

/// What a session's shared cell holds until its first capture is up.
pub(crate) struct NotStarted;

impl Capturer for NotStarted {
    fn start(&mut self, _: Sender<Frame>, _: Arc<QualityTarget>) -> anyhow::Result<()> {
        anyhow::bail!("a placeholder captures nothing")
    }
    fn stop(&mut self) {}
}

/// Make and start the session's first capture into its shared cell (`capturer`), on its encode
/// thread, before there is a [`Supervisor`]. `Ok(false)`: the session ended meanwhile and nothing
/// is started. `Err`: the `session_end` reason; there is no second try.
///
/// The session's end sets `stop` and then only tries the cell's lock (`agent::stop_capture`), which
/// is held here throughout: so `stop` is read once the lock is taken. An end during the start leaves
/// the capture to this thread: the encode loop reads `stop` before anything else, and the
/// supervisor's `Drop` stops the capture.
pub(crate) fn start_first_capture(
    health: &PipelineHealth,
    source: &mut SessionCapture,
    capturer: &Mutex<Box<dyn Capturer>>,
    frame_tx: &Sender<Frame>,
    target: &Arc<QualityTarget>,
    stop: &AtomicBool,
    session: &str,
) -> Result<bool, &'static str> {
    let began = Instant::now();
    health.enter(Busy::CaptureStart, began);
    let mut current = lock(capturer);
    if stop.load(Ordering::SeqCst) {
        tracing::debug!(session, "capture not started: the session is over already");
        health.leave();
        return Ok(false);
    }
    // A change once the start is under way is the supervisor's first poll's to apply; until then no
    // frame of this capture is admitted (`Supervisor::admits_frame`).
    if let Some(from) = source.take_change() {
        tracing::info!(
            session,
            from = %from.describe(),
            "capture mode changed before the first capture; it is made for the new one"
        );
    }
    let made = source.make().context("capturer init");
    let make_ms = began.elapsed().as_millis() as u64;
    let started = made.and_then(|mut fresh| {
        fresh
            .start(frame_tx.clone(), target.clone())
            .context("capture start")?;
        Ok(fresh)
    });
    let start_ms = (began.elapsed().as_millis() as u64).saturating_sub(make_ms);
    tracing::info!(
        session,
        make_ms,
        start_ms,
        ok = started.is_ok(),
        session_over = stop.load(Ordering::SeqCst),
        "capture start returned"
    );
    let outcome = match started {
        Ok(fresh) => {
            *current = fresh;
            Ok(true)
        }
        Err(e) => {
            tracing::error!(session, "{e:#}; ending the session");
            Err(Busy::CaptureStart.end_reason())
        }
    };
    health.leave();
    outcome
}

/// Empty the frame channel of what a capture stopped or held left in it, ending its epoch
/// ([`Supervisor::capture_epoch`]): the one way the channel is emptied. The frames discarded.
fn discard_stale(epoch: &mut u64, frames: &Receiver<Frame>) -> usize {
    *epoch += 1;
    frames.try_iter().count()
}

impl Drop for Supervisor {
    /// The capture must not outlive the pipeline that consumes it: every exit from the encode
    /// thread — the session ending, the pipeline given up on, a panic unwinding — passes here.
    ///
    /// `try_lock`, not a wait: the only other holder of the capturer is the session's capture-stop
    /// thread (`agent::stop_capture`), which holds it exactly while it stops this capture — and a
    /// stop can join a capture thread without a bound. Waiting here would keep this thread, the
    /// encoder and the media sender alive behind it for nothing: the capture is being stopped.
    fn drop(&mut self) {
        match self.capturer.try_lock() {
            Ok(mut c) => {
                c.stop();
                tracing::debug!("pipeline supervisor finished; capture stopped");
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                p.into_inner().stop();
                tracing::debug!(
                    "pipeline supervisor finished; capture stopped (its lock was poisoned by a panic)"
                );
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                tracing::debug!(
                    "pipeline supervisor finished; the capture is being stopped by the session's \
                     capture-stop thread (it holds the capturer), not waited for here"
                );
            }
        }
    }
}

/// Scriptable capturers and encoders, for tests here and in `crate::agent` that drive the real
/// supervision and encode loop through the failures it exists for.
#[cfg(test)]
pub(crate) mod fakes {
    use super::*;
    use crate::agent::Backends;
    use crate::game::{CaptureMode, CaptureModeCell, GameStatus};
    use crate::traits::InputInjector;
    use crate::types::EncodedFrame;

    /// How a session over `backends` makes capturers in `mode`, with the cell a test flips to
    /// change the mode mid-session.
    pub(crate) fn session_capture(
        backends: Arc<Backends>,
        mode: CaptureMode,
    ) -> (SessionCapture, Arc<CaptureModeCell>, Arc<GameStatus>) {
        let (source, modes, status, _) = session_capture_with_places(backends, mode, false);
        (source, modes, status)
    }

    /// The same, with the session's places on (`enabled`) or off, and the cell that holds them.
    pub(crate) fn session_capture_with_places(
        backends: Arc<Backends>,
        mode: CaptureMode,
        enabled: bool,
    ) -> (
        SessionCapture,
        Arc<CaptureModeCell>,
        Arc<GameStatus>,
        Arc<crate::places::PlacesCell>,
    ) {
        let modes = Arc::new(CaptureModeCell::new(mode));
        let status = Arc::new(GameStatus::new());
        let places = Arc::new(crate::places::PlacesCell::new("s1", enabled, modes.clone()));
        (
            SessionCapture::new(backends, modes.clone(), status.clone(), places.clone()),
            modes,
            status,
            places,
        )
    }

    struct NoopInjector;
    impl InputInjector for NoopInjector {
        fn inject(&self, _event: &InputMessage) -> anyhow::Result<()> {
            Ok(())
        }
        fn release_all(&self) {}
    }

    /// Everything the fake capturers do, shared with the test that scripts them.
    #[derive(Default)]
    pub(crate) struct CaptureWorld {
        /// Monitor capturers made.
        pub created: u32,
        /// Game-window capturers made.
        pub game_created: u32,
        pub starts: u32,
        pub stops: u32,
        /// What each successful start was: `"monitor"` or `"game"`, in order.
        pub started_kinds: Vec<&'static str>,
        /// The sink of the capture currently running.
        pub sink: Option<Sender<Frame>>,
        /// The running capture's thread has "exited".
        pub dead: bool,
        /// This many upcoming `start`s fail.
        pub fail_starts: u32,
        /// Background holds asked of a running game capture (`true` to hold, `false` to release),
        /// in order. Monitor captures cannot hold, as the WGC one cannot.
        pub held_calls: Vec<bool>,
        /// The monitor each monitor capturer was made for, in order (`crate::places`).
        pub chosen: Vec<crate::places::MonitorChoice>,
        /// What the running monitor capture captures; `None` while none runs.
        pub showing: Option<crate::places::MonitorChoice>,
        /// Monitors "not connected": a capture of one starts on the primary and says it fell back,
        /// as the WGC one does.
        pub unplugged: Vec<String>,
        /// Starts of a capture of this monitor fail.
        pub fail_monitor: Option<String>,
        /// Run once by the next stop of a running capture: what else happens at that moment.
        pub on_stop: Option<Box<dyn FnOnce() + Send>>,
    }

    pub(crate) struct FakeCapturer {
        world: Arc<Mutex<CaptureWorld>>,
        running: bool,
        kind: &'static str,
        choice: crate::places::MonitorChoice,
        fell_back: bool,
    }

    impl Capturer for FakeCapturer {
        fn start(
            &mut self,
            sink: Sender<Frame>,
            _target: Arc<QualityTarget>,
        ) -> anyhow::Result<()> {
            let mut w = lock(&self.world);
            if w.fail_starts > 0 {
                w.fail_starts -= 1;
                anyhow::bail!("no {} to capture right now", self.kind);
            }
            if let crate::places::MonitorChoice::Monitor(id) = &self.choice {
                if self.kind == "monitor" && w.fail_monitor.as_ref() == Some(id) {
                    anyhow::bail!("this monitor cannot be captured");
                }
            }
            w.starts += 1;
            w.started_kinds.push(self.kind);
            w.sink = Some(sink);
            w.dead = false;
            self.running = true;
            if self.kind == "monitor" {
                self.fell_back = matches!(&self.choice,
                    crate::places::MonitorChoice::Monitor(id) if w.unplugged.contains(id));
                w.showing = Some(if self.fell_back {
                    crate::places::MonitorChoice::Primary
                } else {
                    self.choice.clone()
                });
            }
            Ok(())
        }
        fn stop(&mut self) {
            if self.running {
                let hook = {
                    let mut w = lock(&self.world);
                    w.stops += 1;
                    w.sink = None;
                    if self.kind == "monitor" {
                        w.showing = None;
                    }
                    w.on_stop.take()
                };
                self.running = false;
                if let Some(hook) = hook {
                    hook();
                }
            }
        }
        fn fell_back(&self) -> Option<bool> {
            self.fell_back.then_some(true)
        }
        fn check(&mut self) -> anyhow::Result<()> {
            if !self.running {
                anyhow::bail!("not running");
            }
            if lock(&self.world).dead {
                anyhow::bail!("capture thread exited: frame buffer: device removed");
            }
            Ok(())
        }
        fn hold(&mut self, held: bool) -> bool {
            if self.kind != "game" || !self.running {
                return false;
            }
            lock(&self.world).held_calls.push(held);
            true
        }
    }

    /// Everything the fake encoders do.
    #[derive(Default)]
    pub(crate) struct EncoderWorld {
        pub created: u32,
        /// This many upcoming creations fail.
        pub fail_creates: u32,
        /// This many upcoming encodes return an error.
        pub errors: u32,
        /// This many upcoming encodes panic.
        pub panics: u32,
        /// Run once by the next encode: what else happens at that moment.
        pub on_encode: Option<Box<dyn FnOnce() + Send>>,
        /// This many upcoming encodes make a delta, whatever was asked.
        pub deltas: u32,
        pub keyframes_requested: u32,
        pub encoded: u32,
    }

    pub(crate) struct FakeEncoder {
        world: Arc<Mutex<EncoderWorld>>,
        force_key: bool,
    }

    impl Encoder for FakeEncoder {
        fn encode(&mut self, frame: &Frame) -> anyhow::Result<Option<EncodedFrame>> {
            let panic_now = {
                let mut w = lock(&self.world);
                if w.panics > 0 {
                    w.panics -= 1;
                    true
                } else {
                    false
                }
            };
            if panic_now {
                panic!("fake encoder: index out of bounds");
            }
            let mut w = lock(&self.world);
            if w.errors > 0 {
                w.errors -= 1;
                anyhow::bail!("openh264 encode: rc=-1");
            }
            w.encoded += 1;
            if let Some(hook) = w.on_encode.take() {
                hook();
            }
            let mut is_keyframe = std::mem::take(&mut self.force_key) || w.encoded == 1;
            if w.deltas > 0 {
                w.deltas -= 1;
                is_keyframe = false;
            }
            let mut data = vec![0, 0, 0, 1, if is_keyframe { 0x65 } else { 0x41 }];
            // A frame a test marked (its first byte not zero) carries the mark through.
            if let Some(&mark) = frame.data.first().filter(|&&b| b != 0) {
                data.push(mark);
            }
            Ok(Some(EncodedFrame {
                data,
                is_keyframe,
                timestamp_ms: frame.timestamp_ms,
            }))
        }
        fn request_keyframe(&mut self) {
            self.force_key = true;
            lock(&self.world).keyframes_requested += 1;
        }
    }

    pub(crate) fn fake_backends(
        capture: &Arc<Mutex<CaptureWorld>>,
        encode: &Arc<Mutex<EncoderWorld>>,
    ) -> Arc<Backends> {
        let cw = capture.clone();
        let gw = capture.clone();
        let ew = encode.clone();
        Arc::new(Backends {
            make_capturer: Box::new(move |choice| {
                let mut w = lock(&cw);
                w.created += 1;
                w.chosen.push(choice.clone());
                Ok(Box::new(FakeCapturer {
                    world: cw.clone(),
                    running: false,
                    kind: "monitor",
                    choice: choice.clone(),
                    fell_back: false,
                }) as Box<dyn Capturer>)
            }),
            list_monitors: None,
            make_game_capturer: Box::new(move |_request| {
                lock(&gw).game_created += 1;
                Ok(Box::new(FakeCapturer {
                    world: gw.clone(),
                    running: false,
                    kind: "game",
                    choice: crate::places::MonitorChoice::Primary,
                    fell_back: false,
                }) as Box<dyn Capturer>)
            }),
            make_encoder: Box::new(move || {
                let mut w = lock(&ew);
                if w.fail_creates > 0 {
                    w.fail_creates -= 1;
                    anyhow::bail!("OpenH264 would not initialise");
                }
                w.created += 1;
                Ok(Box::new(FakeEncoder {
                    world: ew.clone(),
                    force_key: false,
                }) as Box<dyn Encoder>)
            }),
            injector: Arc::new(NoopInjector),
            still_source: None,
        })
    }

    pub(crate) fn test_frame() -> Frame {
        Frame {
            data: vec![0; 16],
            width: 2,
            height: 2,
            timestamp_ms: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::*;
    use super::*;
    use std::sync::mpsc;

    struct Rig {
        t0: Instant,
        sup: Supervisor,
        health: Arc<PipelineHealth>,
        rx: Receiver<Frame>,
        capture: Arc<Mutex<CaptureWorld>>,
        encode: Arc<Mutex<EncoderWorld>>,
        kf: Arc<AtomicBool>,
        /// The owner's mode, flipped by a test to change it mid-session.
        modes: Arc<crate::game::CaptureModeCell>,
        game: Arc<crate::game::GameStatus>,
        /// Where the background hold is published, as the session's hold cell does.
        target: Arc<QualityTarget>,
        /// The session's places (off unless the rig was made with them on).
        places: Arc<crate::places::PlacesCell>,
    }

    impl Rig {
        fn at(&self, ms: u64) -> Instant {
            self.t0 + Duration::from_millis(ms)
        }
        fn poll(&mut self, ms: u64) {
            let now = self.at(ms);
            self.sup.poll(now, &self.rx);
        }
        /// The running fake capture delivers a frame, and the encode thread receives it.
        fn frame(&mut self, ms: u64) {
            let sink = lock(&self.capture)
                .sink
                .clone()
                .expect("a capture is running");
            sink.send(test_frame()).expect("channel open");
            while self.rx.try_recv().is_ok() {}
            let now = self.at(ms);
            self.sup.frame_captured(now);
        }
        fn state(&self) -> (PipelineState, Option<PipelineCause>) {
            self.health.state()
        }
    }

    fn rig() -> Rig {
        rig_in(crate::game::CaptureMode::Monitor)
    }

    /// A session whose capture the owner set to `mode`; its first capturer made the way
    /// `start_session` makes it.
    fn rig_in(mode: crate::game::CaptureMode) -> Rig {
        rig_watching(mode, crate::secure_desktop::View::detached())
    }

    /// The same, reading the secure desktop from `secure`.
    fn rig_watching(mode: crate::game::CaptureMode, secure: crate::secure_desktop::View) -> Rig {
        rig_with(mode, secure, false)
    }

    fn rig_with(
        mode: crate::game::CaptureMode,
        secure: crate::secure_desktop::View,
        places_on: bool,
    ) -> Rig {
        let t0 = Instant::now();
        let capture = Arc::new(Mutex::new(CaptureWorld::default()));
        let encode = Arc::new(Mutex::new(EncoderWorld::default()));
        let backends = fake_backends(&capture, &encode);
        let (tx, rx) = mpsc::channel();
        let target = Arc::new(QualityTarget::default());
        let (source, modes, game, places) =
            fakes::session_capture_with_places(backends, mode, places_on);
        let mut first = source.make().expect("first capturer");
        first
            .start(tx.clone(), target.clone())
            .expect("first start");
        let health = Arc::new(PipelineHealth::new(t0));
        let kf = Arc::new(AtomicBool::new(false));
        let sup = Supervisor::new(
            health.clone(),
            source,
            Arc::new(Mutex::new(first)),
            tx,
            target.clone(),
            kf.clone(),
            t0,
        )
        .with_secure_view(secure);
        Rig {
            t0,
            sup,
            health,
            rx,
            capture,
            encode,
            kf,
            modes,
            game,
            target,
            places,
        }
    }

    /// The supervisor ends (the encode thread leaves) while the session's capture-stop thread holds
    /// the capturer inside a stop that waits on the capture's thread: it does not wait for it, the
    /// stop thread's stop is the only one, and nothing is left running.
    #[test]
    fn the_supervisor_leaves_a_capture_being_stopped_to_its_stopper() {
        use crate::offload::tests::Gate;
        struct GatedStop {
            gate: Arc<Gate>,
            stops: Arc<AtomicU32>,
            running: Arc<AtomicBool>,
        }
        impl Capturer for GatedStop {
            fn start(
                &mut self,
                _sink: Sender<Frame>,
                _target: Arc<QualityTarget>,
            ) -> anyhow::Result<()> {
                self.running.store(true, Ordering::SeqCst);
                Ok(())
            }
            fn stop(&mut self) {
                self.gate.wait();
                if self.running.swap(false, Ordering::SeqCst) {
                    self.stops.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        let t0 = Instant::now();
        let capture = Arc::new(Mutex::new(CaptureWorld::default()));
        let encode = Arc::new(Mutex::new(EncoderWorld::default()));
        let (source, _modes, _game) = session_capture(
            fake_backends(&capture, &encode),
            crate::game::CaptureMode::Monitor,
        );
        let (tx, _rx) = mpsc::channel();
        let (gate, stops, running) = (
            Arc::new(Gate::default()),
            Arc::new(AtomicU32::new(0)),
            Arc::new(AtomicBool::new(true)),
        );
        let capturer: Arc<Mutex<Box<dyn Capturer>>> = Arc::new(Mutex::new(Box::new(GatedStop {
            gate: gate.clone(),
            stops: stops.clone(),
            running: running.clone(),
        })));
        let sup = Supervisor::new(
            Arc::new(PipelineHealth::new(t0)),
            source,
            capturer.clone(),
            tx,
            Arc::new(QualityTarget::default()),
            Arc::new(AtomicBool::new(false)),
            t0,
        );
        // The session's capture-stop thread, inside its stop.
        let held = capturer.clone();
        let stopper = std::thread::spawn(move || lock(&held).stop());
        let deadline = Instant::now() + Duration::from_secs(5);
        while gate.waiting.load(Ordering::SeqCst) == 0 {
            assert!(
                Instant::now() < deadline,
                "the stop thread is inside its stop"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let dropped_at = Instant::now();
        drop(sup);
        assert!(
            dropped_at.elapsed() < Duration::from_secs(1),
            "the supervisor did not wait for the stop"
        );
        assert_eq!(stops.load(Ordering::SeqCst), 0);
        gate.open();
        stopper.join().expect("the stop thread");
        assert_eq!(
            stops.load(Ordering::SeqCst),
            1,
            "stopped once, by the stop thread"
        );
        assert!(!running.load(Ordering::SeqCst), "nothing left running");
    }

    fn game_mode() -> crate::game::CaptureMode {
        crate::game::CaptureMode::GameWindow {
            binding: Some(crate::game::GameBinding::new(
                r"D:\Games\Scryde\Scryde\ScrydeGame.bin",
                "ScrydeGameUnrealWWindowsViewportWindow",
            )),
        }
    }

    /// Fail closed: in game mode the monitor capturer is never made — not at the start, not on a
    /// capture that died, not on starts that keep failing, not when the pipeline is finally given up
    /// on. The session ends (`capture_lost`) rather than fall back to the desktop.
    #[test]
    fn in_game_mode_the_monitor_is_never_captured_whatever_fails() {
        let mut r = rig_in(game_mode());
        assert_eq!(lock(&r.capture).game_created, 1);
        assert!(r.game.snapshot().active, "the heartbeat carries `game`");
        r.frame(100);

        // The game capture dies; its restart works.
        lock(&r.capture).dead = true;
        r.poll(300);
        r.frame(400);
        // Pointer moves with no frame: evidence of nothing in game mode, no restart for it.
        for (i, ms) in (500..=5_000).step_by(200).enumerate() {
            let mut probe = PointerProbe::new(r.health.clone());
            probe.observe(&InputMessage::Move {
                x: 0.1 + i as f64 * 0.01,
                y: 0.5,
            });
            r.poll(ms);
        }
        assert_eq!(
            lock(&r.capture).game_created,
            2,
            "no stall restart in game mode"
        );

        // Then it dies and cannot be started again, until the pipeline gives up.
        {
            let mut w = lock(&r.capture);
            w.fail_starts = u32::MAX;
            w.dead = true;
        }
        let mut ms = 5_100;
        while r.sup.fatal_reason().is_none() && ms < 60_000 {
            ms += 100;
            r.poll(ms);
        }
        assert_eq!(r.sup.fatal_reason(), Some("capture_lost"));
        let w = lock(&r.capture);
        assert_eq!(w.created, 0, "the monitor capturer was never made");
        assert!(w.game_created > 2);
        assert!(
            w.started_kinds.iter().all(|k| *k == "game"),
            "{:?}",
            w.started_kinds
        );
    }

    /// The owner turns the mode on during a session: the monitor capture is stopped and replaced by
    /// the game's at the next poll, with a keyframe; from then on every restart is the game's. Off
    /// again, the monitor is back.
    #[test]
    fn a_mode_change_mid_session_replaces_the_capture_at_once() {
        let mut r = rig();
        r.frame(50);
        assert_eq!(lock(&r.capture).started_kinds, vec!["monitor"]);
        assert!(!r.game.snapshot().active);

        r.modes.set(game_mode(), "test: on");
        r.poll(100);
        {
            let w = lock(&r.capture);
            assert_eq!(w.started_kinds, vec!["monitor", "game"]);
            assert!(w.stops >= 1, "the monitor capture was stopped first");
        }
        assert!(
            r.kf.load(Ordering::SeqCst),
            "the new capture opens with a keyframe"
        );
        assert!(r.game.snapshot().active);
        r.frame(150);
        assert_eq!(r.state(), (PipelineState::Ok, None));

        // A failure now brings back the game's capture, not the monitor's.
        lock(&r.capture).dead = true;
        r.poll(400);
        assert_eq!(
            lock(&r.capture).started_kinds,
            vec!["monitor", "game", "game"]
        );
        assert_eq!(lock(&r.capture).created, 1);

        // Unchanged mode: nothing happens.
        assert!(!r.modes.set(game_mode(), "test: again"));
        r.poll(700);
        assert_eq!(lock(&r.capture).started_kinds.len(), 3);

        r.modes.set(crate::game::CaptureMode::Monitor, "test: off");
        r.poll(1_000);
        assert_eq!(
            lock(&r.capture).started_kinds.last().copied(),
            Some("monitor")
        );
        assert!(
            !r.game.snapshot().active,
            "no `game` in the heartbeat any more"
        );
    }

    /// The owner turns the mode on: from that moment no frame of the monitor's capture is admitted
    /// — before the next poll replaces the capture, not after it. The game's capture's frames are.
    #[test]
    fn no_monitor_frame_is_admitted_once_game_only_is_turned_on() {
        let mut r = rig();
        r.frame(50);
        assert!(
            r.sup.admits_frame(),
            "the monitor's frames, in monitor mode"
        );
        let monitor_sink = lock(&r.capture).sink.clone().expect("running");

        r.modes.set(game_mode(), "test: on");
        // A frame the monitor captured just before (or after) the flip, not yet polled for.
        monitor_sink.send(test_frame()).expect("channel open");
        assert!(
            !r.sup.admits_frame(),
            "refused at once, before the supervisor has looked"
        );
        assert!(!r.sup.admits_frame(), "and every one after it");
        r.poll(100);
        assert_eq!(
            lock(&r.capture).started_kinds,
            vec!["monitor", "game"],
            "replaced at the poll"
        );
        assert_eq!(
            r.rx.try_iter().count(),
            0,
            "what the monitor left in the channel was discarded with it"
        );
        assert!(r.sup.admits_frame(), "the game's capture's frames pass");

        // And off again: the game's frames stop at once too.
        r.modes.set(crate::game::CaptureMode::Monitor, "test: off");
        assert!(!r.sup.admits_frame());
        r.poll(200);
        assert!(r.sup.admits_frame());
    }

    /// The case the whole module exists for: the capture thread exits on its own and the channel it
    /// fed stays open. The next check sees it, a fresh capture is started at once, the viewer is told
    /// `restarting` meanwhile, and the next frame is a keyframe.
    #[test]
    fn a_capture_that_dies_is_restarted_at_once_and_forces_a_keyframe() {
        let mut r = rig();
        r.frame(100);
        r.poll(300);
        assert_eq!(r.state(), (PipelineState::Ok, None));

        lock(&r.capture).dead = true;
        r.poll(600);
        {
            let w = lock(&r.capture);
            assert_eq!(
                w.created, 2,
                "a fresh capturer is made at once, not after a delay"
            );
            assert_eq!(w.starts, 2);
            assert!(
                w.stops >= 1,
                "the dead one is stopped, which collects its thread"
            );
        }
        assert_eq!(
            r.state(),
            (PipelineState::Restarting, Some(PipelineCause::CaptureLost)),
            "restarting until a frame proves the new capture works"
        );
        assert!(
            r.kf.load(Ordering::SeqCst),
            "the next encoded frame must be a keyframe"
        );
        assert_eq!(r.health.restarts(), 1);
        assert_eq!(
            r.health.capture_restarts(),
            (1, Some(PipelineCause::CaptureLost)),
            "the summary's capture_restart episode, with its cause"
        );

        r.frame(700);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(r.sup.fatal_reason(), None);
    }

    /// No frame after a restart is not proof of failure — a still screen sends none — so the
    /// restart is taken as good once it has had its chance, rather than retried forever.
    #[test]
    fn a_restart_followed_by_silence_settles_as_running() {
        let mut r = rig();
        lock(&r.capture).dead = true;
        r.poll(300);
        assert_eq!(r.state().0, PipelineState::Restarting);
        let settled = 300 + RESTART_SETTLE.as_millis() as u64 + 100;
        r.poll(settled);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(lock(&r.capture).created, 2, "and it is not restarted again");
    }

    /// A capture that cannot be started is retried with growing delays, and after
    /// MAX_CAPTURE_FAILURES in a row the session is ended with an agreed reason.
    #[test]
    fn a_capture_that_cannot_be_restarted_ends_the_session_as_capture_lost() {
        let mut r = rig();
        lock(&r.capture).fail_starts = 100;
        lock(&r.capture).dead = true;
        let mut ms = 300;
        r.poll(ms);
        assert_eq!(r.state().0, PipelineState::Restarting);
        // Walk the clock in 100 ms steps; the backoff decides when attempts happen.
        while r.sup.fatal_reason().is_none() && ms < 60_000 {
            ms += 100;
            r.poll(ms);
        }
        assert_eq!(r.sup.fatal_reason(), Some("capture_lost"));
        assert_eq!(
            r.state(),
            (PipelineState::Failed, Some(PipelineCause::CaptureLost))
        );
        // Attempts at +0, +1, +2, +4, +8 s after the first failure.
        assert!(
            (14_000..=17_000).contains(&ms),
            "gave up after {ms} ms; expected about fifteen seconds of trying"
        );
        assert_eq!(
            lock(&r.capture).created,
            1 + MAX_CAPTURE_FAILURES - 1,
            "one creation per retry"
        );
    }

    /// A start that fails once and then works is a restart, not an ending, and a frame clears the
    /// failure count so a later failure starts the backoff from the beginning.
    #[test]
    fn a_transient_start_failure_is_retried_and_recovers() {
        let mut r = rig();
        lock(&r.capture).fail_starts = 1;
        lock(&r.capture).dead = true;
        r.poll(300);
        assert_eq!(lock(&r.capture).starts, 1, "the first retry's start failed");
        r.poll(1_200);
        assert_eq!(
            lock(&r.capture).starts,
            1,
            "not before the one-second backoff"
        );
        // The backoff counts from when the failed attempt finished, a hair after 300 ms.
        r.poll(1_400);
        assert_eq!(lock(&r.capture).starts, 2, "retried after the backoff");
        r.frame(1_500);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(r.sup.capture_failures, 0);
    }

    /// A desktop nobody touches: no frames for a minute, no input. Nothing is wrong, nothing is
    /// restarted, and the heartbeat says the screen is still rather than that anything failed.
    #[test]
    fn a_still_screen_is_never_restarted() {
        let mut r = rig();
        r.frame(50);
        for s in 1..=60 {
            r.poll(s * 1_000);
        }
        assert_eq!(lock(&r.capture).created, 1);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        let (hb, verdict) = r.health.heartbeat(r.at(60_000), 0, 1080, 30);
        assert_eq!(verdict, BusyVerdict::Clear);
        assert_eq!(hb.state, PipelineState::Ok);
        assert!(
            hb.still,
            "no frames on a healthy pipeline is a still screen"
        );
        assert_eq!(hb.since_capture_ms, Some(59_950));
        assert_eq!(hb.since_encode_ms, None);
    }

    fn move_to(r: &Rig, x: f64) {
        let mut probe = PointerProbe::new(r.health.clone());
        probe.observe(&InputMessage::Move { x, y: 0.5 });
    }

    /// The pointer moved on the captured screen for seconds and not one frame followed — a change
    /// WGC must deliver, so the capture is stalled although its thread is running. One restart.
    #[test]
    fn pointer_moves_with_no_frame_restart_the_capture_once() {
        let mut r = rig();
        r.frame(0);
        for (i, ms) in (200..=3_600).step_by(200).enumerate() {
            move_to(&r, 0.1 + i as f64 * 0.01);
            r.poll(ms);
        }
        assert_eq!(lock(&r.capture).created, 2, "restarted for the stall");
        assert_eq!(
            r.state(),
            (
                PipelineState::Restarting,
                Some(PipelineCause::CaptureStalled)
            )
        );
        assert!(r.kf.load(Ordering::SeqCst));

        // It happens again at once — say the cursor is over an elevated window and cannot move.
        // The gap holds: no second restart inside it, and the state settles back to ok.
        for (i, ms) in (3_800..=9_000).step_by(200).enumerate() {
            move_to(&r, 0.5 + i as f64 * 0.01);
            r.poll(ms);
        }
        assert_eq!(
            lock(&r.capture).created,
            2,
            "not restarted again inside the gap"
        );
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(
            r.sup.fatal_reason(),
            None,
            "a stall never ends the session by itself"
        );
    }

    /// The PC's input on a secure desktop (a UAC prompt): the viewer's moves reach nothing and no
    /// frame comes for twelve seconds — no restart, `ok` and `still` throughout, never `stalled`.
    /// Back on the ordinary desktop, moves with no frame are evidence again, counted from then.
    #[test]
    fn a_secure_desktop_is_no_stall() {
        let state = crate::secure_desktop::SecureDesktop::new(|| false);
        let mut r = rig_watching(crate::game::CaptureMode::Monitor, state.view());
        r.frame(0);
        // Moves before the watcher saw it: set aside as it does.
        move_to(&r, 0.05);
        r.poll(100);
        state.observe(r.at(150), 1, Some(afklink_protocol::SecureDesktopKind::Uac));
        for (i, ms) in (200..=12_000).step_by(200).enumerate() {
            move_to(&r, 0.1 + i as f64 * 0.01);
            r.poll(ms);
            let (hb, _) = r.health.heartbeat(r.at(ms), 0, 1080, 30);
            assert_eq!(hb.state, PipelineState::Ok, "at {ms}");
        }
        assert_eq!(lock(&r.capture).created, 1, "never restarted");
        let (hb, _) = r.health.heartbeat(r.at(12_000), 0, 1080, 30);
        assert!(hb.still && hb.state == PipelineState::Ok, "{hb:?}");

        state.observe(r.at(12_100), 2, None);
        for (i, ms) in (12_200..=16_000).step_by(200).enumerate() {
            move_to(&r, 0.6 + i as f64 * 0.01);
            r.poll(ms);
        }
        assert_eq!(
            lock(&r.capture).created,
            2,
            "a stall again once the input is back and frames still do not come"
        );
    }

    /// Moves that frames did answer, and a single burst of moves, are not evidence.
    #[test]
    fn answered_moves_and_a_single_burst_are_not_a_stall() {
        let mut r = rig();
        r.frame(0);
        // Every move answered by a frame, for ten seconds.
        for (i, ms) in (200..=10_000).step_by(200).enumerate() {
            move_to(&r, 0.1 + i as f64 * 0.001 * 2.0);
            r.poll(ms);
            r.frame(ms + 50);
        }
        // One burst: moves within 100 ms, then nothing, for five seconds with no frame.
        for (i, ms) in (10_100..=10_200).step_by(50).enumerate() {
            move_to(&r, 0.9 - i as f64 * 0.01);
            r.poll(ms);
        }
        for ms in (10_300..=15_300).step_by(100) {
            r.poll(ms);
        }
        assert_eq!(lock(&r.capture).created, 1);
        assert_eq!(r.state(), (PipelineState::Ok, None));
    }

    #[test]
    fn a_move_to_the_same_spot_is_not_counted() {
        let r = rig();
        let mut probe = PointerProbe::new(r.health.clone());
        probe.observe(&InputMessage::Move { x: 0.5, y: 0.5 });
        probe.observe(&InputMessage::Move { x: 0.5, y: 0.5 });
        probe.observe(&InputMessage::Move { x: 0.5004, y: 0.5 });
        probe.observe(&InputMessage::Rel {
            dx: 0.1,
            dy: 0.1,
            s: None,
            x: None,
            y: None,
        });
        probe.observe(&InputMessage::Down { b: 0 });
        assert_eq!(r.health.pointer_moves(), 1);
        probe.observe(&InputMessage::Move { x: 0.6, y: 0.5 });
        assert_eq!(r.health.pointer_moves(), 2);
    }

    /// One bad frame is tolerated; three in a row condemn the encoder, which is recreated at once
    /// with a keyframe asked for, and the state says so until it encodes again.
    #[test]
    fn repeated_encode_errors_recreate_the_encoder() {
        let mut r = rig();
        let now = r.at(100);
        assert!(!r.sup.encode_failed(now, false, "rc=-1"));
        r.sup.encode_ok(now, true);
        assert!(!r.sup.encode_failed(now, false, "rc=-1"));
        assert!(!r.sup.encode_failed(now, false, "rc=-1"));
        assert!(
            r.sup.encode_failed(now, false, "rc=-1"),
            "the third in a row condemns it"
        );
        assert_eq!(
            r.state(),
            (PipelineState::Restarting, Some(PipelineCause::EncoderError))
        );
        assert!(r.sup.encoder_due(now), "the first recreation is immediate");
        let mut fresh = r.sup.recreate_encoder(now).expect("a new encoder");
        assert_eq!(lock(&r.encode).keyframes_requested, 1);
        let out = fresh
            .encode(&test_frame())
            .expect("encodes")
            .expect("a frame");
        assert!(out.is_keyframe);
        r.sup.encode_ok(r.at(150), true);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(r.health.restarts(), 1);
        assert_eq!(r.health.since_encode_ms(r.at(1_150)), Some(1_000));
    }

    #[test]
    fn a_panic_condemns_the_encoder_at_once() {
        let mut r = rig();
        assert!(r
            .sup
            .encode_failed(r.at(10), true, "panicked: index out of bounds"));
        assert!(r.sup.encoder_due(r.at(10)));
    }

    /// An encoder that cannot be made again ends the session, with the agreed reason.
    #[test]
    fn an_encoder_that_cannot_be_recreated_ends_the_session_as_encoder_error() {
        let mut r = rig();
        lock(&r.encode).fail_creates = 100;
        let mut ms = 0;
        assert!(r.sup.encode_failed(r.at(ms), true, "panicked"));
        while r.sup.fatal_reason().is_none() && ms < 30_000 {
            if r.sup.encoder_due(r.at(ms)) {
                assert!(r.sup.recreate_encoder(r.at(ms)).is_none());
            }
            ms += 100;
        }
        assert_eq!(r.sup.fatal_reason(), Some("encoder_error"));
        assert_eq!(
            r.state(),
            (PipelineState::Failed, Some(PipelineCause::EncoderError))
        );
        assert!(
            ms < 5_000,
            "gave up after {ms} ms; attempts are 0, 1 and 2 s apart"
        );
    }

    /// Only the heartbeat task can see the encode thread stuck inside a call; it overlays `stalled`
    /// and then `failed` on whatever the thread last published.
    #[test]
    fn a_call_that_never_returns_is_stalled_then_fatal() {
        let t0 = Instant::now();
        let health = PipelineHealth::new(t0);
        health.enter(Busy::Encode, t0);
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        assert_eq!(health.busy_verdict(at(4_000)), BusyVerdict::Clear);
        let (hb, v) = health.heartbeat(at(6_000), 3, 720, 30);
        assert!(matches!(
            v,
            BusyVerdict::Stalled {
                what: Busy::Encode,
                ..
            }
        ));
        assert_eq!(hb.state, PipelineState::Stalled);
        assert_eq!(hb.cause, Some(PipelineCause::EncoderStalled));
        assert!(!hb.still);
        let (hb, v) = health.heartbeat(at(16_000), 4, 720, 30);
        let BusyVerdict::Fatal {
            what: Busy::Encode,
            episode,
            ..
        } = v
        else {
            panic!("expected a fatal verdict, got {v:?}");
        };
        assert_eq!(
            hb.state,
            PipelineState::Stalled,
            "failed is the supervisor's word"
        );
        // The same call seen again is the same episode — what the heartbeat task waits for.
        assert!(matches!(
            health.busy_verdict(at(17_000)),
            BusyVerdict::Fatal { episode: e, .. } if e == episode
        ));
        health.leave();
        assert_eq!(health.busy_verdict(at(20_000)), BusyVerdict::Clear);
        // A new call is a new episode.
        health.enter(Busy::Encode, at(20_000));
        assert!(matches!(
            health.busy_verdict(at(40_000)),
            BusyVerdict::Fatal { episode: e, .. } if e != episode
        ));
    }

    /// The first capture's start may take half a minute: `ok` and no verdict until
    /// its own limit, and even past it the heartbeat never says `stalled`.
    #[test]
    fn a_starting_capture_is_never_reported_stalled() {
        let t0 = Instant::now();
        let health = PipelineHealth::new(t0);
        health.enter(Busy::CaptureStart, t0);
        for ms in [6_000, 16_000, 26_000, 39_900] {
            let (hb, v) = health.heartbeat(t0 + Duration::from_millis(ms), 1, 720, 30);
            assert_eq!(v, BusyVerdict::Clear, "{ms} ms");
            assert_eq!((hb.state, hb.cause), (PipelineState::Ok, None), "{ms} ms");
            assert_eq!(hb.since_capture_ms, None, "no frame yet");
        }
        let (hb, v) = health.heartbeat(t0 + CAPTURE_START_FATAL_AFTER, 2, 720, 30);
        assert!(
            matches!(v, BusyVerdict::Fatal { what, .. } if what.end_reason() == "capture_error"),
            "{v:?}"
        );
        assert_eq!((hb.state, hb.cause), (PipelineState::Ok, None));
    }

    /// The longer limit is the first start's alone.
    #[test]
    fn a_restart_still_fails_at_15_s() {
        let t0 = Instant::now();
        for (what, reason) in [
            (Busy::CaptureRestart, "capture_lost"),
            (Busy::Encode, "encoder_error"),
            (Busy::EncoderRestart, "encoder_error"),
        ] {
            let health = PipelineHealth::new(t0);
            health.enter(what, t0);
            let v = health.busy_verdict(t0 + Duration::from_millis(14_900));
            assert!(matches!(v, BusyVerdict::Stalled { .. }), "{v:?}");
            let v = health.busy_verdict(t0 + Duration::from_secs(15));
            assert!(
                matches!(v, BusyVerdict::Fatal { what, .. } if what.end_reason() == reason),
                "{v:?}"
            );
        }
    }

    #[test]
    fn the_session_end_reasons_are_the_agreed_ones() {
        assert_eq!(end_reason(PipelineCause::CaptureLost), "capture_lost");
        assert_eq!(end_reason(PipelineCause::CaptureStalled), "capture_lost");
        assert_eq!(end_reason(PipelineCause::EncoderError), "encoder_error");
        assert_eq!(end_reason(PipelineCause::EncoderStalled), "encoder_error");
    }

    /// The background hold: the capture is stopped, and through a minute of it — a dead capture, the
    /// pointer moving with no frame — nothing restarts it and the state stays `ok`. On its end the
    /// capture starts again with a keyframe, `ok` throughout, and is not counted as a restart.
    #[test]
    fn a_hold_stops_the_capture_and_its_end_is_not_a_restart() {
        let mut r = rig();
        r.frame(50);
        r.poll(100);
        r.target.set_bg_hold(true);
        r.poll(200);
        {
            let w = lock(&r.capture);
            assert_eq!(w.stops, 1, "stopped for the hold");
            assert!(w.sink.is_none());
        }
        assert_eq!(
            r.state(),
            (PipelineState::Ok, None),
            "a hold is not a failure"
        );
        assert!(!r.kf.load(Ordering::SeqCst));
        // A minute held: pointer moves with no frame, and the stopped capture "dead" — evidence
        // the supervisor must not read while held.
        lock(&r.capture).dead = true;
        for (i, ms) in (300..=60_000).step_by(200).enumerate() {
            move_to(&r, 0.1 + (i % 50) as f64 * 0.01);
            r.poll(ms);
        }
        assert_eq!(lock(&r.capture).created, 1, "no restart while held");
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(r.health.restarts(), 0);
        let (hb, _) = r.health.heartbeat(r.at(60_000), 0, 1080, 60);
        assert!(hb.still && hb.vis_ok && !hb.bg_hold, "{hb:?}");

        r.target.set_bg_hold(false);
        r.poll(60_100);
        {
            let w = lock(&r.capture);
            assert_eq!(w.created, 2, "a fresh capture for the resume");
            assert_eq!(w.starts, 2);
            assert!(w.sink.is_some());
        }
        assert!(
            r.kf.load(Ordering::SeqCst),
            "the resume opens with a keyframe"
        );
        assert_eq!(r.state(), (PipelineState::Ok, None), "not `restarting`");
        assert_eq!(r.health.restarts(), 0, "a resume is not a restart");
        r.frame(60_130);
        assert_eq!(r.state(), (PipelineState::Ok, None));
        // And the pointer evidence of the hold is forgotten: no stall restart from it.
        for ms in (60_200..=64_000).step_by(200) {
            r.poll(ms);
        }
        assert_eq!(lock(&r.capture).created, 2);
    }

    /// No first frame after the resume within its second: a warning, and the capture taken as
    /// running — never a restart on that alone.
    #[test]
    fn a_resume_with_no_frame_is_taken_as_running() {
        let mut r = rig();
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(100);
        r.target.set_bg_hold(false);
        r.poll(20_000);
        assert!(matches!(r.sup.capture, Capture::Resuming { .. }));
        r.poll(20_000 + HOLD_FIRST_FRAME_WITHIN.as_millis() as u64 + 50);
        assert!(matches!(r.sup.capture, Capture::Running));
        assert_eq!(r.state(), (PipelineState::Ok, None));
        assert_eq!(lock(&r.capture).created, 2);
    }

    /// «Только игра» turned on during a hold: nothing is replaced while held, and the capture that
    /// resumes is the game's — the monitor's is never started again.
    #[test]
    fn game_only_turned_on_during_a_hold_resumes_in_game_mode() {
        let mut r = rig();
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(100);
        r.modes.set(game_mode(), "test: on during the hold");
        r.poll(300);
        r.poll(5_000);
        assert_eq!(
            lock(&r.capture).started_kinds,
            vec!["monitor"],
            "no mode change while held"
        );
        r.target.set_bg_hold(false);
        r.poll(5_100);
        let w = lock(&r.capture);
        assert_eq!(w.started_kinds, vec!["monitor", "game"]);
        assert_eq!(
            w.created, 1,
            "the monitor capturer was made once, at the start"
        );
        drop(w);
        assert!(r.game.snapshot().active);
        assert!(r.kf.load(Ordering::SeqCst));
        assert!(r.sup.admits_frame());
    }

    /// The game capture can hold: it is held and released, not stopped and made again — its thread
    /// keeps watching the window. Unless the mode changed meanwhile: then it is replaced.
    #[test]
    fn a_game_capture_is_held_and_released_not_replaced() {
        let mut r = rig_in(game_mode());
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(100);
        {
            let w = lock(&r.capture);
            assert_eq!(w.held_calls, vec![true]);
            assert_eq!(w.stops, 0, "kept alive to watch the window");
        }
        r.poll(30_000);
        r.target.set_bg_hold(false);
        r.poll(30_100);
        {
            let w = lock(&r.capture);
            assert_eq!(w.held_calls, vec![true, false]);
            assert_eq!(w.game_created, 1);
            assert_eq!(w.stops, 0);
        }
        assert!(r.kf.load(Ordering::SeqCst));
        assert_eq!(r.state(), (PipelineState::Ok, None));

        // Held again, and the owner turns game-only off meanwhile: the game capture is stopped and
        // the monitor's started — the mode in force at the resume.
        r.kf.store(false, Ordering::SeqCst);
        r.target.set_bg_hold(true);
        r.poll(40_000);
        r.modes.set(
            crate::game::CaptureMode::Monitor,
            "test: off during the hold",
        );
        r.target.set_bg_hold(false);
        r.poll(50_000);
        let w = lock(&r.capture);
        assert_eq!(w.held_calls, vec![true, false, true]);
        assert_eq!(w.started_kinds, vec!["game", "monitor"]);
        assert!(w.stops >= 1);
        drop(w);
        assert!(r.kf.load(Ordering::SeqCst));
    }

    /// A capture that cannot start after the hold is a capture failure like any other: the restart
    /// path, with its backoff, takes over.
    #[test]
    fn a_failed_start_after_a_hold_takes_the_restart_path() {
        let mut r = rig();
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(100);
        lock(&r.capture).fail_starts = 1;
        r.target.set_bg_hold(false);
        r.poll(10_000);
        assert_eq!(
            r.state(),
            (PipelineState::Restarting, Some(PipelineCause::CaptureLost))
        );
        r.poll(11_200);
        assert_eq!(lock(&r.capture).starts, 2, "retried after the backoff");
        r.frame(11_300);
        assert_eq!(r.state(), (PipelineState::Ok, None));
    }

    // ── Places: a switch of monitors on the encode thread (`crate::places`) ─────────────────────

    const PRIMARY_ID: &str = "1a90f3e5aa00aa00aa00aa00aa00aa00";
    const LEFT_ID: &str = "7d31c0a2bb00bb00bb00bb00bb00bb00";

    fn left() -> crate::places::MonitorChoice {
        crate::places::MonitorChoice::Monitor(LEFT_ID.into())
    }

    /// A session served places: the primary and a monitor left of it, `input` open.
    fn places_rig() -> Rig {
        use crate::places::MonitorFacts;
        let r = rig_with(
            crate::game::CaptureMode::Monitor,
            crate::secure_desktop::View::detached(),
            true,
        );
        let facts = |id: &str, n, x, primary| MonitorFacts {
            id: id.into(),
            id_stable: true,
            number: n,
            x,
            y: 0,
            w: 1920,
            h: 1080,
            primary,
        };
        r.places.set_list(
            Ok(vec![
                facts(LEFT_ID, 2, -1920, false),
                facts(PRIMARY_ID, 1, 0, true),
            ]),
            r.at(0),
        );
        r.places.input_opened();
        assert_eq!(r.places.take_outbox().len(), 1);
        r
    }

    /// On the wire only from a build whose acknowledgements fit a packet.
    #[test]
    fn cursor_hold_is_on_the_wire_as_the_library_allows() {
        let health = PipelineHealth::new(Instant::now());
        let (hb, _) = health.heartbeat(Instant::now(), 0, 1080, 30);
        let json = afklink_protocol::AgentDataMessage::Heartbeat(hb).to_json();
        let json: serde_json::Value = serde_json::from_str(&json.unwrap()).unwrap();
        let said = ACKS_FIT_A_PACKET.then_some(serde_json::Value::Bool(true));
        assert_eq!(json.get("cursor_hold"), said.as_ref(), "{json}");
    }

    /// What the heartbeat says of the pipeline at `ms`: the fields the viewer reads as trouble.
    fn beat(r: &Rig, ms: u64) -> (PipelineState, Option<PipelineCause>, u32) {
        let (hb, _) = r.health.heartbeat(r.at(ms), 0, 1080, 60);
        (hb.state, hb.cause, hb.restarts)
    }

    const HEALTHY: (PipelineState, Option<PipelineCause>, u32) = (PipelineState::Ok, None, 0);

    /// The whole switch: the old capture's frames refused from the acceptance, the capture replaced
    /// at the supervisor's next look on the chosen monitor, its first frame a keyframe, the answer
    /// once it is encoded — and the heartbeat healthy all through: a switch is no restart.
    #[test]
    fn a_switch_replaces_the_capture_and_the_heartbeat_stays_healthy_all_through() {
        let mut r = places_rig();
        r.frame(50);
        r.poll(60);
        assert_eq!(beat(&r, 60), HEALTHY);
        assert!(r.sup.admits_frame());
        assert_eq!(
            r.places.select(LEFT_ID, 1, r.at(70)),
            crate::places::Selected::Accepted
        );
        assert!(
            !r.sup.admits_frame(),
            "no frame of the old monitor passes once the switch is accepted"
        );
        assert_eq!(beat(&r, 70), HEALTHY);
        r.poll(100);
        {
            let w = lock(&r.capture);
            assert_eq!(
                w.chosen,
                vec![crate::places::MonitorChoice::Primary, left()]
            );
            assert_eq!(w.showing, Some(left()));
            assert_eq!(w.stops, 1, "the old capture stopped first");
        }
        assert!(r.kf.load(Ordering::SeqCst), "its first frame is a keyframe");
        assert!(r.sup.admits_frame(), "the new capture's frames pass");
        assert_eq!(beat(&r, 100), HEALTHY);
        assert!(
            r.places.take_outbox().is_empty(),
            "no answer before its keyframe"
        );
        r.frame(120);
        assert_eq!(beat(&r, 120), HEALTHY);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        let sent = r.places.take_outbox();
        assert_eq!(sent.len(), 1);
        assert_eq!(
            (sent[0].re, sent[0].active.as_str(), sent[0].err),
            (Some(1), LEFT_ID, None)
        );
        r.poll(400);
        assert_eq!(beat(&r, 400), HEALTHY);
        assert_eq!(r.health.restarts(), 0, "a switch is not a restart");
        // The same encoder all through: its frames go on the session's one video stream (same
        // m-line, payload type and SSRC); a new size there is the encoder's own IDR at that size.
        assert_eq!(lock(&r.encode).created, 0, "no encoder made by a switch");
    }

    /// The answer a failed switch sends: at once, `failed`, back on the primary.
    fn assert_failed_back_on_the_primary(r: &Rig, list: &[&str]) {
        let sent = r.places.take_outbox();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let ids: Vec<&str> = sent[0]
            .list
            .iter()
            .map(afklink_protocol::Place::id)
            .collect();
        assert_eq!(
            (sent[0].re, sent[0].err, sent[0].active.as_str(), ids),
            (
                Some(1),
                Some(afklink_protocol::PlaceRefusal::Failed),
                PRIMARY_ID,
                list.to_vec()
            )
        );
        assert!(!r.places.switching(), "the gate opened with the answer");
    }

    /// A switch whose monitor cannot be captured fails: answered `failed` at once, and the place it
    /// came from is captured again in the same look — its first frame a forced keyframe, which the
    /// viewer waits for after any answer but `unknown`. The heartbeat says nothing of it.
    #[test]
    fn a_failed_switch_is_answered_at_once_and_resumes_on_a_forced_keyframe_of_its_place() {
        let mut r = places_rig();
        r.frame(50);
        r.kf.store(false, Ordering::SeqCst);
        lock(&r.capture).fail_monitor = Some(LEFT_ID.into());
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        assert_failed_back_on_the_primary(&r, &[LEFT_ID, PRIMARY_ID]);
        {
            let w = lock(&r.capture);
            assert_eq!(
                w.chosen,
                vec![
                    crate::places::MonitorChoice::Primary,
                    left(),
                    crate::places::MonitorChoice::Primary
                ]
            );
            assert_eq!(w.showing, Some(crate::places::MonitorChoice::Primary));
        }
        assert!(
            r.kf.load(Ordering::SeqCst),
            "the next frame admitted is a forced keyframe of the place it is back on"
        );
        assert!(r.sup.admits_frame(), "the new capture's frames pass");
        r.frame(120);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        assert!(r.places.take_outbox().is_empty(), "answered once");
        assert_eq!(beat(&r, 200), HEALTHY);
        assert_eq!(r.sup.capture_failures, 0, "no failure toward the breaker");
    }

    /// A monitor not connected at the start: the capture falls back to the primary, which is a
    /// failed switch, not a success on the wrong monitor — and the monitor leaves the list in the
    /// same answer. The next look captures the place it is back on with a forced keyframe.
    #[test]
    fn a_switch_to_a_monitor_not_connected_fails_with_the_shorter_list() {
        let mut r = places_rig();
        r.frame(50);
        lock(&r.capture).unplugged = vec![LEFT_ID.into()];
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        assert_failed_back_on_the_primary(&r, &[PRIMARY_ID]);
        assert!(
            !r.sup.admits_frame(),
            "the fall-back capture's frames never pass"
        );
        r.kf.store(false, Ordering::SeqCst);
        r.poll(110);
        assert!(
            r.kf.load(Ordering::SeqCst),
            "a forced keyframe of the primary"
        );
        assert!(r.sup.admits_frame());
        assert_eq!(beat(&r, 200), HEALTHY);
    }

    /// No first frame by the deadline: `failed` at once, the primary captured again in the same
    /// look, healthy all along.
    #[test]
    fn a_switch_with_no_first_frame_in_time_fails_and_the_heartbeat_stays_healthy() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        let limit = crate::places::SWITCH_WITHIN.as_millis() as u64;
        r.poll(70 + limit / 2);
        assert_eq!(beat(&r, 70 + limit / 2), HEALTHY);
        assert!(r.places.take_outbox().is_empty());
        r.poll(70 + limit);
        assert_failed_back_on_the_primary(&r, &[LEFT_ID, PRIMARY_ID]);
        assert_eq!(
            lock(&r.capture).showing,
            Some(crate::places::MonitorChoice::Primary),
            "back on the place it came from"
        );
        assert!(r.kf.load(Ordering::SeqCst));
        assert_eq!(beat(&r, 70 + limit), HEALTHY);
        assert_eq!(r.health.restarts(), 0);
    }

    /// A switch across the background hold: nothing is captured while the page is hidden, the
    /// deadline (the places task's look) answers `failed` at once, and the hold's end resumes on
    /// the place active before.
    #[test]
    fn a_switch_across_the_hold_fails_by_its_deadline_and_the_resume_takes_the_place_in_force() {
        let mut r = places_rig();
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(100);
        assert_eq!(
            r.places.select(LEFT_ID, 1, r.at(150)),
            crate::places::Selected::Accepted
        );
        for ms in (200..=2_000).step_by(500) {
            r.poll(ms);
        }
        assert_eq!(lock(&r.capture).created, 1, "nothing started while held");
        r.places.tick(r.at(150) + crate::places::SWITCH_WITHIN);
        assert_failed_back_on_the_primary(&r, &[LEFT_ID, PRIMARY_ID]);
        r.target.set_bg_hold(false);
        r.poll(30_100);
        assert_eq!(
            lock(&r.capture).chosen.last(),
            Some(&crate::places::MonitorChoice::Primary)
        );
        assert!(r.kf.load(Ordering::SeqCst));
        assert!(r.places.take_outbox().is_empty());
        assert_eq!(beat(&r, 30_200), HEALTHY);
    }

    /// «Только игра» turned on between the supervisor's look at the chosen monitor and its capture's
    /// start (here: as the old capture stops): no monitor capture is made; the game's window is
    /// captured in the same look.
    #[test]
    fn game_only_on_between_the_look_and_the_start_makes_no_monitor_capture() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        let modes = r.modes.clone();
        lock(&r.capture).on_stop = Some(Box::new(move || {
            modes.set(game_mode(), "test: on as the capture stops");
        }));
        r.poll(100);
        let w = lock(&r.capture);
        assert!(
            !w.chosen.contains(&left()),
            "no capture of the monitor: {:?}",
            w.chosen
        );
        assert_eq!(
            w.chosen,
            vec![crate::places::MonitorChoice::Primary],
            "the only monitor capture is the session's first"
        );
        assert_eq!(w.started_kinds.last().copied(), Some("game"));
        drop(w);
        assert_eq!(r.sup.capture_failures, 0, "no failure toward the breaker");
        // The next look withdraws the session's places: the switch is dropped, the gate open.
        r.poll(150);
        assert!(!r.places.switching());
        assert!(!lock(&r.capture).chosen.contains(&left()));
    }

    /// A switch accepted, then the page hidden, then «Только игра» on during the hold: the hold's end
    /// captures the game's window only — never the monitor chosen before.
    #[test]
    fn a_switch_then_game_only_during_the_hold_resumes_on_the_game_window_only() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.target.set_bg_hold(true);
        r.poll(100);
        r.modes.set(game_mode(), "test: on during the hold");
        r.poll(1_000);
        r.target.set_bg_hold(false);
        r.poll(2_000);
        r.poll(2_100);
        let w = lock(&r.capture);
        assert!(!w.chosen.contains(&left()), "{:?}", w.chosen);
        assert_eq!(w.started_kinds.last().copied(), Some("game"));
        assert!(w.showing.is_none(), "no monitor capture runs");
    }

    /// «Только игра» on, then off again: back on the primary, not on the monitor chosen before.
    #[test]
    fn game_only_on_then_off_returns_to_the_primary_not_the_earlier_choice() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        r.frame(120);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        assert_eq!(
            r.places.capture_target().0,
            crate::places::Target::Monitor(left())
        );
        r.modes.set(game_mode(), "test: on");
        r.poll(400);
        assert_eq!(lock(&r.capture).started_kinds.last().copied(), Some("game"));
        r.modes.set(crate::game::CaptureMode::Monitor, "test: off");
        r.poll(700);
        assert_eq!(
            lock(&r.capture).showing,
            Some(crate::places::MonitorChoice::Primary)
        );
        assert_eq!(r.places.capture_target().0, crate::places::Target::PRIMARY);
    }

    /// «Только игра» turned on for this viewer mid-switch: the game's window is captured, the chosen
    /// monitor never, and nothing is answered.
    #[test]
    fn a_withdrawal_mid_switch_captures_the_game_and_never_the_monitor() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.modes.set(game_mode(), "test: on for this guest");
        r.poll(100);
        r.poll(400);
        let w = lock(&r.capture);
        assert_eq!(w.started_kinds.last().copied(), Some("game"));
        assert!(
            !w.chosen.contains(&left()),
            "the monitor was never captured: {:?}",
            w.chosen
        );
        drop(w);
        assert!(r.places.take_outbox().is_empty());
        assert!(!r.places.switching());
    }

    /// A PC put in the background is asked for the place it is on, and the tile's capture opens
    /// beside the session's. The hold stops the session's: the tile's closes, and the next `sq`
    /// opens one that the hold's end leaves alone.
    #[test]
    fn a_tile_opened_before_the_hold_starts_afresh_once_the_capture_stopped() {
        let mut r = places_rig();
        let tiles = crate::stills::tests::Hand::over(r.places.clone(), r.t0);
        r.frame(50);
        assert_eq!(tiles.sq(PRIMARY_ID, 100), Ok(()));
        r.poll(1_000);
        tiles.look(1_100);
        assert_eq!(tiles.open(), 1, "the session's capture runs");
        r.target.set_bg_hold(true);
        r.poll(10_000);
        tiles.look(10_900);
        assert_eq!(tiles.open(), 0);
        assert_eq!(tiles.sq(PRIMARY_ID, 11_000), Ok(()));
        r.poll(12_000);
        r.target.set_bg_hold(false);
        r.poll(13_000);
        tiles.look(13_900);
        assert_eq!((tiles.opened(), tiles.open()), (2, 1));
    }

    /// A window's capture goes on through the hold, only silent: it has stopped once the hold ends
    /// on another place, not before.
    #[test]
    fn a_window_captured_through_the_hold_is_left_when_the_hold_ends() {
        use crate::stills::{StillPlaces as _, StillTarget};
        let mut r = places_rig();
        r.frame(50);
        let token = crate::stills::tests::handed(&r.places, &[0x200], r.at(60)).remove(0);
        r.places.select(&token, 1, r.at(70));
        r.poll(100);
        r.frame(120);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        assert!(!r.places.switching());
        r.target.set_bg_hold(true);
        r.poll(1_000);
        assert_eq!(lock(&r.capture).held_calls, [true]);
        r.places.select(PRIMARY_ID, 2, r.at(1_100));
        r.poll(1_200);
        let window_left = |r: &Rig| {
            let stopped = r.places.crossed().stopped;
            let window = |of: &StillTarget| matches!(of, StillTarget::Window { hwnd: 0x200, .. });
            stopped.iter().any(|(of, _)| window(of))
        };
        assert!(!window_left(&r), "it runs yet");
        r.target.set_bg_hold(false);
        r.poll(1_300);
        assert!(window_left(&r));
    }

    /// `n` selects of the monitor on the left, one after another from `from`, each failed by its
    /// deadline; `each` once in every one of them.
    fn timed_out_selects(r: &mut Rig, n: u64, from: u64, each: impl Fn(u64)) -> u64 {
        let within = crate::places::SWITCH_WITHIN.as_millis() as u64;
        let mut ms = from;
        for _ in 0..n {
            let accepted = r.places.select(LEFT_ID, 1, r.at(ms));
            assert_eq!(accepted, crate::places::Selected::Accepted);
            each(ms + 100);
            r.poll(ms + 200);
            r.places.tick(r.at(ms + within));
            assert!(!r.places.switching());
            ms += within + 100;
        }
        ms
    }

    /// More selects than generations are remembered, while a window's capture goes on through the
    /// hold: its real stop still closes its tile.
    #[test]
    fn many_selects_during_a_hold_do_not_forget_the_capture_that_runs() {
        let mut r = places_rig();
        let tiles = crate::stills::tests::Hand::over_a_window(r.places.clone(), r.t0);
        r.frame(50);
        let token = crate::stills::tests::handed(&r.places, &[0x100], r.at(60)).remove(0);
        r.places.select(&token, 1, r.at(70));
        r.poll(100);
        r.frame(120);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        assert_eq!(tiles.sq(&token, 500), Ok(()));
        r.target.set_bg_hold(true);
        r.poll(1_000);
        let before = r.places.generation();
        let now = timed_out_selects(&mut r, 20, 1_100, |ms| {
            assert_eq!(tiles.sq(&token, ms), Ok(()));
        });
        assert!(r.places.generation() - before > crate::places::SHOWN_MAX as u64);
        assert_eq!((tiles.opened(), tiles.open()), (1, 1), "it runs yet");
        r.places.select(PRIMARY_ID, 2, r.at(now));
        r.target.set_bg_hold(false);
        r.poll(now + 100);
        tiles.look(now + 200);
        assert_eq!(tiles.open(), 0);
    }

    /// As many while no capture runs: the one started at the hold's end is remembered.
    #[test]
    fn many_selects_during_a_hold_do_not_forget_the_capture_started_after() {
        let mut r = places_rig();
        let tiles = crate::stills::tests::Hand::over(r.places.clone(), r.t0);
        r.frame(50);
        r.target.set_bg_hold(true);
        r.poll(1_000);
        let now = timed_out_selects(&mut r, 20, 1_100, |_| {});
        r.target.set_bg_hold(false);
        r.poll(now);
        assert_eq!(tiles.sq(PRIMARY_ID, now + 100), Ok(()));
        r.places.select(LEFT_ID, 2, r.at(now + 200));
        r.poll(now + 300);
        tiles.look(now + 400);
        assert_eq!(tiles.open(), 0);
    }

    /// The capture dies and is made again: what was opened beside the old one closes, once — a
    /// start that fails stops nothing more.
    #[test]
    fn a_restart_closes_the_tile_opened_beside_the_old_capture() {
        let mut r = places_rig();
        let tiles = crate::stills::tests::Hand::over(r.places.clone(), r.t0);
        r.frame(50);
        assert_eq!(tiles.sq(PRIMARY_ID, 100), Ok(()));
        {
            let mut w = lock(&r.capture);
            w.dead = true;
            w.fail_starts = 2;
        }
        r.poll(400);
        tiles.look(500);
        assert_eq!(tiles.open(), 0);
        assert_eq!(tiles.sq(PRIMARY_ID, 1_000), Ok(()));
        for ms in (2_000..4_000).step_by(100) {
            r.poll(ms);
        }
        tiles.look(4_000);
        assert_eq!((tiles.opened(), tiles.open()), (2, 1));
    }

    /// A select fails by its deadline while the capture made for it still runs, and an `sq` comes
    /// before that one is stopped: its capture closes with the stop, and the next one stays.
    #[test]
    fn a_tile_opened_between_a_selects_timeout_and_the_stop_starts_afresh() {
        let mut r = places_rig();
        let tiles = crate::stills::tests::Hand::over(r.places.clone(), r.t0);
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        assert_eq!(lock(&r.capture).showing, Some(left()));
        r.places.tick(r.at(70) + crate::places::SWITCH_WITHIN);
        assert!(!r.places.switching());
        assert_eq!(tiles.sq(LEFT_ID, 2_600), Ok(()));
        tiles.look(2_650);
        assert_eq!(tiles.open(), 1, "the capture of it runs yet");
        r.poll(2_700);
        tiles.look(3_600);
        assert_eq!(tiles.open(), 0);
        assert_eq!(tiles.sq(LEFT_ID, 3_700), Ok(()));
        tiles.look(4_700);
        assert_eq!((tiles.opened(), tiles.open()), (2, 1));
    }

    /// The new monitor's capture dies before its first frame: the ordinary restart brings back the
    /// chosen monitor (not the previous one), and the switch completes on its frame.
    #[test]
    fn a_capture_lost_mid_switch_restarts_on_the_chosen_monitor() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        lock(&r.capture).dead = true;
        r.poll(400);
        assert_eq!(
            lock(&r.capture).chosen,
            vec![crate::places::MonitorChoice::Primary, left(), left()]
        );
        r.frame(450);
        r.sup.place_frame_encoded(r.at(460), Some(true));
        let sent = r.places.take_outbox();
        assert_eq!(
            (sent[0].re, sent[0].active.as_str(), sent[0].err),
            (Some(1), LEFT_ID, None)
        );
    }

    /// The session's monitor unplugged: its capture dies, the restart falls back to the primary,
    /// held input is released, and once the primary's keyframe is encoded one `pl` carries both the
    /// shorter list and the primary as active.
    #[test]
    fn the_sessions_monitor_unplugged_is_one_pl_with_the_shorter_list() {
        let mut r = places_rig();
        r.frame(50);
        r.places.select(LEFT_ID, 1, r.at(70));
        r.poll(100);
        r.frame(120);
        r.sup.place_frame_encoded(r.at(130), Some(true));
        assert_eq!(r.places.take_outbox().len(), 1);
        {
            let mut w = lock(&r.capture);
            w.unplugged = vec![LEFT_ID.into()];
            w.dead = true;
        }
        r.poll(400);
        assert!(
            r.places.switching(),
            "input gated until the primary is shown"
        );
        assert!(r.places.take_release(), "held input released");
        r.poll(420);
        assert_eq!(
            lock(&r.capture).showing,
            Some(crate::places::MonitorChoice::Primary)
        );
        assert!(
            r.places.take_outbox().is_empty(),
            "the pl goes with the keyframe"
        );
        r.frame(450);
        r.sup.place_frame_encoded(r.at(460), Some(true));
        let sent = r.places.take_outbox();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let ids: Vec<&str> = sent[0]
            .list
            .iter()
            .map(afklink_protocol::Place::id)
            .collect();
        assert_eq!(
            (sent[0].re, sent[0].active.as_str(), ids),
            (None, PRIMARY_ID, vec![PRIMARY_ID])
        );
        assert!(!r.places.switching());
    }

    #[test]
    fn the_supervisor_stops_the_capture_when_it_goes() {
        let r = rig();
        let capture = r.capture.clone();
        drop(r);
        assert!(lock(&capture).stops >= 1);
        assert!(lock(&capture).sink.is_none());
    }
}
