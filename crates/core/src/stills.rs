//! Stills: one picture of one place in answer to one request of the connected viewer, for the
//! overview's and the strip's tiles. The model is the contract's `places.ts`, rule 11; the wire is
//! `afklink_protocol::places`; what may be taken is `PlacesCell::still_target`, asked before the
//! still is taken and again before the send. The platform ([`StillSource`]) hands over raw material
//! only — captures that keep their last frame, and the reads of the window around it — and
//! [`Captures::picture`], the one function that makes a still of it, decides whether it is what a
//! guest may see, before a pixel is read back.
//!
//! ## The open captures
//!
//! A target's capture stays open while the viewer asks for it ([`Captures`], one per session, by
//! [`StillTarget`]: places of one target share it), so that where Windows draws a border around
//! what is captured it is steady, not a flash per still. Only a request for a place the session is
//! offered opens one; whether one stays open is ONE rule, `Captures::prune`. The session owns them,
//! not the job that takes a still: a stuck job keeps none open.
//!
//! On Windows 10 a capture that ran beside the session's own of the same window or monitor may get
//! no frame more once the session's stops, and a still window looks the same from here. So the stop of
//! the session's own — by a switch, the background hold, a restart — closes the captures of its
//! place opened before it ([`Crossed`]), and while a switch is under way none is opened of the place
//! left or entered. The active place's is otherwise like
//! any other: a viewer that shows another PC asks for it.
//!
//! ## Threads and locks
//!
//! - [`StillGate::ask`]: on the session's event task; one atomic swap and a `try_send` into a
//!   channel of one. No lock, no wait.
//! - [`stills_task`]: one tokio task per session; never blocks. Two halves, and the first to end
//!   ends it and closes every capture:
//!   - `answers` reserves a place in the peer's control queue waiting at most
//!     `crate::places::SEND_WITHIN`, outside every lock, and only then has `still_target` looked at
//!     the second time, looks at `stop`, opens the gate and sends through the reserved place;
//!   - `Captures::watch` looks at `stop` and at what needs no window list every [`WATCH_EVERY`], and
//!     has the places looked at again every [`LOOK_EVERY`] while a capture is open, on a blocking
//!     thread it does not wait for.
//! - Two `spawn_blocking` jobs per still, one at a time per session: the first look, the picture,
//!   the scaling, the JPEG and its chunks; then the second look. `answers` waits for a job at most
//!   [`JOB_WITHIN`], then answers `no` and says so. A job past that is kept: until it returns, every
//!   request is answered `no` at once and no other job starts.
//! - A look (`still_target`) takes `PlacesCell`'s lock for a short section, then walks the windows
//!   for a game place with no lock held, then takes the table's lock. The session's window reader
//!   is moved into the job and comes back with its answer.
//! - The lock of [`Captures`] covers its own list only: a capture is opened, read and closed outside
//!   it, and the switch is looked at ([`StillPlaces::crossed`], the cell's lock for a short section)
//!   outside it too; under it the access generation is read, an atomic, and what a capture says of
//!   itself ([`StillCapture::ended`], [`StillCapture::frames`]). A close joins the capture's
//!   thread, so each runs on a thread of its own
//!   (`crate::offload::detach`, which says how long it took and when it is stuck).
//!
//! ## Logs
//!
//! Never a place's name, a window's title or a program, never the picture's bytes. Each still, and
//! the detail of each `no`, at trace; the first `no` of each reason in a session at debug (a late
//! job at warn); a capture opened or closed, and why, at debug, a close with the frames it got; an
//! asked-for capture with no new frame for [`FROZEN_AFTER`], once, and its next frame, at debug;
//! the counts once, when the task ends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use afklink_protocol::{
    AgentDataMessage, GameWindowState, Still, STILL_BYTES_MAX, STILL_CHUNK_BYTES, STILL_PC_GAP_MS,
    STILL_SIDE_MAX,
};
use afklink_transport::PeerControl;
use base64::Engine as _;
use tokio::sync::mpsc;

use crate::game::{client_crop, shown_state, Crop, WindowGeometry, WindowSource};
use crate::places::{PlacesCell, SEND_WITHIN};
use crate::scale::Scaler;
use crate::sync::lock;
use crate::types::Frame;

/// The PC answers a session's requests at least this far apart (`STILL_LIMITS.pcGapMs`).
pub const PC_GAP: Duration = Duration::from_millis(STILL_PC_GAP_MS);

/// What a still's job has to take its picture, from before it is handed to a blocking thread: one
/// that waited past it opens no capture.
pub const STILL_WITHIN: Duration = Duration::from_millis(500);

/// How long the task waits for one still's job (picture, scaling, JPEG) before it answers `no`.
pub const JOB_WITHIN: Duration = Duration::from_secs(2);

/// The JPEG's quality (the contract's `bytesMax` was measured at it).
pub const JPEG_QUALITY: u8 = 60;

/// With no `sq` in the session for this long, every capture is closed. Longer than the viewer's own
/// wait for a lost answer (10 s): one lost answer closes nothing.
const SESSION_QUIET: Duration = Duration::from_secs(12);

/// With no `sq` for a target for this long, its capture is closed: longer than a round over nine
/// places with an answer lost in it.
const TARGET_QUIET: Duration = Duration::from_secs(30);

/// How often the task looks at `stop` and at what [`Captures::prune`] needs no window list for.
const WATCH_EVERY: Duration = Duration::from_millis(100);

/// How often the places are looked at while a capture is open and no `sq` has had them looked at.
const LOOK_EVERY: Duration = Duration::from_secs(1);

/// With this many of the session's closes not finished, no capture is opened: a close that hangs
/// costs a thread and may leave a capture running, so they do not pile up.
const CLOSING_MAX: usize = 2;

/// A capture asked for with no new frame for this long is said, once until the next one: whether it
/// is frozen or its window is still cannot be told here, so nothing is decided by it.
const FROZEN_AFTER: Duration = Duration::from_secs(5);

/// What a still is taken of: the answer of `PlacesCell::still_target`. Its `Debug` names a
/// monitor's id or a window's handle and process, never a title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StillTarget {
    /// A monitor whole, by its stable id: a screen session's place.
    Monitor(String),
    /// A window: its handle and the process it must still belong to when it is captured.
    Window { hwnd: usize, pid: u32 },
}

/// Why a request got no still.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StillMiss {
    /// The session is ending: nothing is answered.
    Stopping,
    /// Answered `no`; the reason's name for the log and the counts: `protected`, `minimized`,
    /// `gone` or `crop unknown` ([`Captures::picture`]), `failed` (its detail logged where it
    /// happened, without titles), `not offered`, `changed`, `closing` (closes not finished:
    /// nothing opens), `switching` (the session is leaving or entering the place, or its
    /// capture of it has stopped since the request: nothing opens),
    /// `too large` or `late`.
    No(&'static str),
}

/// The seam to the platform's capture: raw material only, never a finished still —
/// [`Captures::picture`] makes it, and holds every check.
///
/// Blocking: called only on a blocking thread.
pub trait StillSource: Send + Sync {
    /// A window reader: the window table's looks, and a window's process, state and geometry around
    /// its frame.
    fn windows(&self) -> Box<dyn WindowSource>;

    /// Start a capture of `target` that keeps its last frame until it is stopped: of the window
    /// itself, whichever process its handle is of now, or of the monitor with that stable id (one
    /// not in the list is `gone`, never the primary instead). Without the cursor and without a
    /// border drawn on the PC where this Windows can leave them out; no other windows in a
    /// window's. `baseline`: the window's geometry read just before, for its [`Settling`]. `go` is
    /// asked once the device is made (which can take seconds), right before the capture starts: a
    /// refusal and it does not. The session's capture, the background hold, the focus and the order
    /// of windows are not touched.
    fn open(
        &self,
        target: &StillTarget,
        baseline: Option<WindowGeometry>,
        go: Go,
    ) -> Result<Arc<dyn StillCapture>, StillMiss>;

    /// Whether the PC's input is on the ordinary desktop now, else why not
    /// (`crate::secure_desktop::ordinary`, by this process's watcher).
    fn ordinary_desktop(&self) -> Result<(), &'static str> {
        use crate::secure_desktop::{installed, ordinary, ANSWERS_WITHIN};
        ordinary(installed(), Instant::now(), ANSWERS_WITHIN)
    }
}

/// A session's still source.
pub type StillSourceRef = Arc<dyn StillSource>;

/// Whether a capture being opened may start still.
pub type Go = Arc<dyn Fn() -> Result<(), StillMiss> + Send + Sync>;

/// What the captures ask of the session's places (`PlacesCell`).
pub trait StillPlaces: Send + Sync {
    /// The generation of the session's access: raised whenever its capture mode changes, so what
    /// was captured before a change is told from what was after it, the change undone included.
    /// Never blocks.
    fn rights(&self) -> u64;

    /// Where the session's own capture starts and stops. One short lock.
    fn crossed(&self) -> Crossed;
}

/// No session around the captures: nothing changes hands.
impl StillPlaces for () {
    fn rights(&self) -> u64 {
        0
    }

    fn crossed(&self) -> Crossed {
        Crossed::default()
    }
}

/// The session's switches between places, as targets of a still.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Crossed {
    /// The place left and the place entered by the switch under way.
    pub under_way: Vec<StillTarget>,
    /// What the session's own capture was of, and when it stopped.
    pub stopped: Vec<(StillTarget, Instant)>,
}

impl Crossed {
    /// The session's own capture of `target` has stopped after `since`.
    fn stopped_after(&self, target: &StillTarget, since: Instant) -> bool {
        (self.stopped.iter()).any(|(still, at)| still == target && since < *at)
    }
}

/// The frames an open capture has got.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frames {
    pub count: u64,
    /// When the last one came.
    pub last: Option<Instant>,
}

impl Frames {
    pub fn came(&mut self, now: Instant) {
        self.count += 1;
        self.last = Some(now);
    }
}

/// What is known of a kept frame without its pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameFacts {
    /// The whole frame's size.
    pub size: (u32, u32),
    /// The window's geometry read as the frame came; `None` for a monitor, and when it could not
    /// be read.
    pub geometry: Option<WindowGeometry>,
    /// The client area in the frame, by [`client_crop`] of `geometry`: the part that is kept.
    /// `None` when there is none: the frame is kept whole.
    pub crop: Option<Crop>,
    /// The geometry was the same, but for a move, at the reading before: `crop` is of these pixels ([`Settling`]).
    pub settled: bool,
}

impl FrameFacts {
    /// A monitor's frame: whole, nothing around it to change.
    pub fn whole(size: (u32, u32)) -> Self {
        Self {
            size,
            geometry: None,
            crop: None,
            settled: true,
        }
    }
}

/// Tells the frames of a window that was changing. A frame is drawn before the window's geometry is
/// read for it, so where the reading differs from the one before (the first: from the one made
/// before the capture opened) the frame may show the window as it was — a menu where the client
/// area is now. Such a frame is unsettled; the next one with the same geometry is settled. A window
/// only moved is the same ([`WindowGeometry::same_but_moved`]).
pub struct Settling {
    last: Option<WindowGeometry>,
}

impl Settling {
    pub fn new(baseline: Option<WindowGeometry>) -> Self {
        Self { last: baseline }
    }

    /// A frame of `size` came, and the window's geometry was `read` for it.
    pub fn frame(&mut self, size: (u32, u32), read: Result<WindowGeometry, String>) -> FrameFacts {
        let geometry = read
            .map_err(|why| tracing::trace!("stills: a frame without its window's geometry: {why}"))
            .ok();
        let settled = (geometry.as_ref().zip(self.last.as_ref()))
            .is_some_and(|(now, last)| now.same_but_moved(last));
        if geometry.is_some() {
            self.last = geometry;
        }
        FrameFacts {
            size,
            geometry,
            crop: geometry
                .and_then(|g| client_crop(size.0, size.1, &g).ok())
                .map(|plan| plan.crop),
            settled,
        }
    }
}

/// Why an open capture gave no frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameMiss {
    /// Not now (none by the deadline, the GPU busy): the capture stays.
    Wait(StillMiss),
    /// Its last frame is of no use, or it will give no more, and why: it is closed, so that the
    /// next `sq` opens a new one.
    Close(StillMiss, &'static str),
}

/// An open capture. Dropped, it stops.
pub trait StillCapture: Send + Sync {
    /// The last frame that came, the first one waited for until `deadline` while [`go_on`] says so:
    /// what [`FrameFacts`] says is kept of it, tightly packed BGRA. `wanted` is asked about that
    /// very frame before any pixel is read back; a refusal is the answer. It neither blocks nor
    /// calls back. Blocking.
    fn last(
        &self,
        deadline: Instant,
        stop: &AtomicBool,
        wanted: &dyn Fn(&FrameFacts) -> Result<(), FrameMiss>,
    ) -> Result<Frame, FrameMiss>;

    /// Its thread has ended by itself (the window closed, the device was lost): no frame comes any
    /// more. Never blocks.
    fn ended(&self) -> bool;

    /// The frames that came so far. Never blocks.
    fn frames(&self) -> Frames;

    /// Stop it and wait for its thread, without a bound; again does nothing.
    fn stop(&self);
}

/// Whether a still is still to be taken at `now`: not once the session is ending, nor past its
/// `deadline`. Asked before a capture is opened, and while its frame is waited for.
pub fn go_on(stop: &AtomicBool, deadline: Instant, now: Instant) -> Result<(), StillMiss> {
    if stop.load(Ordering::SeqCst) {
        return Err(StillMiss::Stopping);
    }
    if now >= deadline {
        tracing::trace!("stills: no frame by the deadline");
        return Err(StillMiss::No("failed"));
    }
    Ok(())
}

/// Whether a kept frame is the window's client area as the window is `now`: settled, cropped, and
/// the window the same since but for a move. Its own crop is what is shown, never one worked out
/// from `now`: a move changes nothing in the frame, while [`client_crop`] may give a stretched
/// window's crop a pixel or two less in one place of the screen than in another. A frame of the
/// window as it is that has no crop is refused for as long as neither changes, so its capture
/// stays: a new one would only be refused again.
fn shows(facts: &FrameFacts, now: &WindowGeometry) -> Result<(), FrameMiss> {
    let miss = StillMiss::No("crop unknown");
    let same = (facts.geometry).is_some_and(|then| then.same_but_moved(now));
    let refused = if !facts.settled {
        FrameMiss::Close(miss, "its last frame came as the window changed")
    } else if !same {
        FrameMiss::Close(miss, "the window changed since its last frame")
    } else if facts.crop.is_none() {
        FrameMiss::Wait(miss)
    } else {
        return Ok(());
    };
    tracing::trace!(?facts, ?now, ?refused, "stills: a kept frame is not shown");
    Err(refused)
}

/// `switching` for an `sq` of `since` while a switch leaves or enters `target`: a capture opened now
/// would run beside the session's own of it, which stops or starts at that very time. And once the
/// session's own has stopped after `since`: [`Captures::prune`] would close it at once.
fn unswitched(
    places: &dyn StillPlaces,
    target: &StillTarget,
    since: Instant,
) -> Result<(), StillMiss> {
    let crossed = places.crossed();
    if crossed.under_way.contains(target) || crossed.stopped_after(target, since) {
        return Err(StillMiss::No("switching"));
    }
    Ok(())
}

/// A capture of the session's, open.
struct Open {
    target: StillTarget,
    capture: Arc<dyn StillCapture>,
    /// [`StillPlaces::rights`] as it was before the target was looked up.
    rights: u64,
    /// The `sq` it was opened for.
    since: Instant,
    /// The last `sq` for the target.
    asked: Instant,
    /// Said to have no new frame ([`FROZEN_AFTER`]): its frames then.
    frozen: Option<Frames>,
}

impl Open {
    /// An `sq` for it came at `now`: the one place where a freeze is said.
    fn asked(&mut self, now: Instant, sid: &str) {
        self.asked = now;
        let frames = self.capture.frames();
        let idle = now.saturating_duration_since(frames.last.unwrap_or(self.since));
        if self.frozen.is_none() && idle >= FROZEN_AFTER {
            self.frozen = Some(frames);
            tracing::debug!(session = %sid, target = ?self.target, frames = frames.count, idle_ms = idle.as_millis() as u64, "stills: a capture asked for has had no new frame (frozen, or its window is still); said once until one comes");
        }
    }

    /// The one place where the end of a freeze is said.
    fn look_for_frames(&mut self, sid: &str) {
        let Some(then) = self.frozen else { return };
        let frames = self.capture.frames();
        if frames.count != then.count {
            self.frozen = None;
            let idle = (frames.last)
                .map(|at| at.saturating_duration_since(then.last.unwrap_or(self.since)));
            tracing::debug!(session = %sid, target = ?self.target, frames = frames.count, idle_ms = ?idle.map(|t| t.as_millis() as u64), "stills: a capture gets frames again");
        }
    }
}

struct OpenList {
    open: Vec<Open>,
    /// The session's last `sq`, for whichever place.
    heard: Instant,
    /// When the last look at the places began.
    looked: Instant,
    /// The session is over: nothing opens any more.
    over: bool,
    /// The closes handed over, those finished let go when a capture is to be opened.
    closing: Vec<crate::offload::JobDone>,
    /// [`CLOSING_MAX`] was said.
    closing_said: bool,
}

/// The session's open captures, and the pictures made of them. See the module.
pub struct Captures {
    source: StillSourceRef,
    stop: Arc<AtomicBool>,
    places: Arc<dyn StillPlaces>,
    sid: String,
    list: Mutex<OpenList>,
}

impl Captures {
    pub fn new(
        source: StillSourceRef,
        stop: Arc<AtomicBool>,
        places: Arc<dyn StillPlaces>,
        sid: String,
    ) -> Self {
        let now = Instant::now();
        Self {
            source,
            stop,
            places,
            sid,
            list: Mutex::new(OpenList {
                open: Vec::new(),
                heard: now,
                looked: now,
                over: false,
                closing: Vec::new(),
                closing_said: false,
            }),
        }
    }

    fn list(&self) -> MutexGuard<'_, OpenList> {
        lock(&self.list)
    }

    /// An `sq` came, whichever place it names.
    fn heard(&self, now: Instant) {
        self.list().heard = now;
    }

    /// The ONE rule of whether a capture stays open: its thread runs, the session's access is the
    /// one it was opened under, the session's own capture of its target has not stopped since, the
    /// session had an `sq` within [`SESSION_QUIET`] and this target one within [`TARGET_QUIET`], and
    /// — where the places were looked at, from `now` on — one of them still has this target. Any
    /// other is closed.
    fn prune(&self, now: Instant, offered: Option<&[(String, StillTarget)]>) {
        let rights = self.places.rights();
        let none_open = self.list().open.is_empty();
        let crossed = match none_open {
            true => Crossed::default(),
            false => self.places.crossed(),
        };
        let mut closed = Vec::new();
        {
            let mut list = self.list();
            if offered.is_some() {
                list.looked = now;
            }
            let quiet = now.saturating_duration_since(list.heard) >= SESSION_QUIET;
            list.open.retain_mut(|o| {
                o.look_for_frames(&self.sid);
                let why = if o.capture.ended() {
                    "its thread ended"
                } else if o.rights != rights {
                    "the session's access changed"
                } else if crossed.stopped_after(&o.target, o.since) {
                    "the session's own capture of it has stopped"
                } else if quiet {
                    "the viewer asks for no still"
                } else if now.saturating_duration_since(o.asked) >= TARGET_QUIET {
                    "the viewer asks for no still of it"
                } else if o.asked <= now
                    && offered.is_some_and(|all| all.iter().all(|(_, t)| *t != o.target))
                {
                    "no place has it any more"
                } else {
                    return true;
                };
                closed.push((o.target.clone(), o.capture.clone(), why));
                false
            });
        }
        for (target, capture, why) in closed {
            self.shut(&target, capture, why);
        }
    }

    /// The places looked at now, once for all of them, and the captures they do not keep closed:
    /// the access generation from before the look, and each place's target. Blocking.
    fn look(
        &self,
        cell: &PlacesCell,
        now: Instant,
        windows: &mut dyn WindowSource,
    ) -> (u64, Vec<(String, StillTarget)>) {
        let rights = self.places.rights();
        let offered = cell.still_targets(windows);
        self.prune(now, Some(&offered));
        (rights, offered)
    }

    /// Close `target`'s capture now.
    fn close(&self, target: &StillTarget, why: &'static str) {
        let closed: Vec<Open> = {
            let mut list = self.list();
            list.open.extract_if(.., |o| o.target == *target).collect()
        };
        for o in closed {
            self.shut(target, o.capture, why);
        }
    }

    /// The session is over: every capture is closed, and one still being opened will be.
    pub fn close_all(&self) {
        let closed = {
            let mut list = self.list();
            list.over = true;
            std::mem::take(&mut list.open)
        };
        for o in closed {
            self.shut(&o.target, o.capture, "the session ended");
        }
    }

    /// Stop a capture taken out of the list, on a thread of its own.
    fn shut(&self, target: &StillTarget, capture: Arc<dyn StillCapture>, why: &'static str) {
        let frames = capture.frames();
        let last_ms_ago = frames.last.map(|at| at.elapsed().as_millis() as u64);
        tracing::debug!(session = %self.sid, ?target, why, frames = frames.count, ?last_ms_ago, "stills: a capture closes");
        let job = crate::offload::detach("still-capture-stop", &self.sid, move || capture.stop());
        self.list().closing.push(job);
    }

    /// `target`'s open capture, asked for at `now`; a new one where none is open under `rights`,
    /// the window's geometry just read being `baseline`. It starts only while there is still time
    /// by `deadline`, the access is still `rights` and [`unswitched`] says so, and is kept only
    /// if it is so then too.
    fn opened(
        &self,
        target: &StillTarget,
        baseline: Option<WindowGeometry>,
        rights: u64,
        now: Instant,
        deadline: Instant,
    ) -> Result<Arc<dyn StillCapture>, StillMiss> {
        let switching = unswitched(&*self.places, target, now);
        {
            let mut list = self.list();
            let mine = |o: &&Open| o.target == *target && o.rights == rights;
            if let Some(o) = list.open.iter().find(mine) {
                return Ok(o.capture.clone());
            }
            switching?;
            list.closing.retain(|job| !job.is_done());
            let closing = list.closing.len();
            if closing >= CLOSING_MAX {
                if !std::mem::replace(&mut list.closing_said, true) {
                    tracing::debug!(session = %self.sid, closing, "stills: closes not finished; no capture opens until fewer are left, and every sq that needs one is answered no; said once a session");
                }
                return Err(StillMiss::No("closing"));
            }
        }
        let started = Instant::now();
        let (stop, places, of) = (self.stop.clone(), self.places.clone(), target.clone());
        let go: Go = Arc::new(move || {
            go_on(&stop, deadline, Instant::now())?;
            if places.rights() != rights {
                tracing::trace!("stills: the session's access changed while a capture was opened");
                return Err(StillMiss::No("changed"));
            }
            unswitched(&*places, &of, now)
        });
        let capture = self.source.open(target, baseline, go)?;
        let switching = unswitched(&*self.places, target, now);
        let refused = {
            let mut list = self.list();
            if list.over {
                Some((StillMiss::Stopping, "the session ended while it was opened"))
            } else if self.places.rights() != rights {
                Some((
                    StillMiss::No("changed"),
                    "the session's access changed while it was opened",
                ))
            } else if let Err(miss) = switching {
                Some((
                    miss,
                    "the session left or entered its place while it was opened",
                ))
            } else {
                list.open.push(Open {
                    target: target.clone(),
                    capture: capture.clone(),
                    rights,
                    since: now,
                    asked: now,
                    frozen: None,
                });
                tracing::debug!(
                    session = %self.sid,
                    ?target,
                    open = list.open.len(),
                    took_ms = started.elapsed().as_millis() as u64,
                    "stills: a capture opened"
                );
                None
            }
        };
        if let Some((miss, why)) = refused {
            self.shut(target, capture, why);
            return Err(miss);
        }
        Ok(capture)
    }

    /// The PC's input on the ordinary desktop, or `protected`, and `target`'s capture closed: what
    /// it kept from before is not shown after.
    fn unprotected(&self, target: &StillTarget) -> Result<(), StillMiss> {
        self.source.ordinary_desktop().map_err(|why| {
            tracing::trace!("stills: a protected screen: {why}");
            self.close(target, "a protected screen is shown");
            StillMiss::No("protected")
        })
    }

    /// Window `hwnd` is `pid`'s and on screen by the rule of the session's own capture; else `gone`
    /// or `minimized`, and its capture closed: what it kept from before is not shown after.
    fn on_screen(
        &self,
        windows: &mut dyn WindowSource,
        (hwnd, pid): (usize, u32),
        when: &str,
    ) -> Result<(), StillMiss> {
        let refused = match windows.window_info(hwnd).filter(|w| w.pid == pid) {
            None => Some((
                "gone",
                "the window is gone or another process's".to_string(),
            )),
            Some(info) => match shown_state(&info) {
                (GameWindowState::Shown, _) => None,
                (_, why) => Some(("minimized", why.to_string())),
            },
        };
        let Some((miss, why)) = refused else {
            return Ok(());
        };
        tracing::trace!(hwnd = %format!("{hwnd:#x}"), pid, when, "stills: no picture: {why}");
        self.close(&StillTarget::Window { hwnd, pid }, miss);
        Err(StillMiss::No(miss))
    }

    /// The ONE rule of what a still shows: `target` as a guest may see it, for an `sq` handled at
    /// `now` under the access `rights`, within [`STILL_WITHIN`] of it — or why not, the checks in
    /// the order they stand here. A window is on screen and of the process asked for before its
    /// capture is opened, after, and after the frame; its geometry is the same, but for a move, before and after the
    /// frame, and the frame is shown by [`shows`]. Any doubt about the crop is `crop unknown`, never
    /// the window whole.
    ///
    /// The capture stays open for the next `sq`, but where what it keeps could be shown wrongly
    /// later: a protected screen, a window `gone` or `minimized`, a [`FrameMiss::Close`].
    pub fn picture(
        &self,
        windows: &mut dyn WindowSource,
        target: &StillTarget,
        rights: u64,
        now: Instant,
    ) -> Result<Frame, StillMiss> {
        let deadline = now + STILL_WITHIN;
        for o in &mut self.list().open {
            if o.target == *target {
                o.asked(now, &self.sid);
            }
        }
        go_on(&self.stop, deadline, Instant::now())?;
        self.unprotected(target)?;
        let last = |capture: &dyn StillCapture, wanted: &dyn Fn(&FrameFacts) -> _| {
            (capture.last(deadline, &self.stop, wanted)).map_err(|miss| match miss {
                FrameMiss::Wait(miss) => miss,
                FrameMiss::Close(miss, why) => {
                    self.close(target, why);
                    miss
                }
            })
        };
        let StillTarget::Window { hwnd, pid } = *target else {
            let capture = self.opened(target, None, rights, now, deadline)?;
            return last(&*capture, &|_| Ok(()));
        };
        let crop_unknown = |why: String| {
            tracing::trace!(hwnd = %format!("{hwnd:#x}"), "stills: no picture: {why}");
            StillMiss::No("crop unknown")
        };
        self.on_screen(windows, (hwnd, pid), "before the capture")?;
        let before = windows
            .geometry(hwnd)
            .map_err(|e| crop_unknown(format!("the geometry before the frame: {e}")))?;
        let capture = self.opened(target, Some(before), rights, now, deadline)?;
        self.on_screen(windows, (hwnd, pid), "once its capture was open")?;
        let frame = last(&*capture, &|facts| shows(facts, &before))?;
        let after = windows.geometry(hwnd);
        self.on_screen(windows, (hwnd, pid), "after the frame")?;
        let after =
            after.map_err(|e| crop_unknown(format!("the geometry after the frame: {e}")))?;
        if !before.same_but_moved(&after) {
            return Err(crop_unknown("the window changed meanwhile".into()));
        }
        Ok(frame)
    }

    /// Until `stop` is up: what [`Self::prune`] can tell at once every [`WATCH_EVERY`], and the
    /// places looked at every [`LOOK_EVERY`] while a capture is open. Never blocks: a look runs on a
    /// blocking thread and is not waited for, and no second one starts beside it.
    async fn watch(self: &Arc<Self>, cell: &Arc<PlacesCell>) {
        let mut every = tokio::time::interval(WATCH_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut reader: Option<Reader> = None;
        let mut looking: Option<(Instant, tokio::task::JoinHandle<Reader>)> = None;
        let mut late_said = false;
        loop {
            every.tick().await;
            if self.stop.load(Ordering::SeqCst) {
                return;
            }
            let now = Instant::now();
            self.prune(now, None);
            if let Some((since, look)) = looking.take() {
                if !look.is_finished() {
                    if now - since >= JOB_WITHIN && !std::mem::replace(&mut late_said, true) {
                        tracing::warn!(session = %self.sid, within_ms = JOB_WITHIN.as_millis() as u64, "stills: the look at the places of the open captures is late; until it returns they are closed by the other rules only; said once a session");
                    }
                    looking = Some((since, look));
                    continue;
                }
                reader = match look.await {
                    Ok(reader) => Some(reader),
                    Err(e) => {
                        tracing::debug!(session = %self.sid, "stills: the look at the places did not finish: {e}");
                        None
                    }
                };
            }
            let due = {
                let list = self.list();
                !list.open.is_empty() && now.saturating_duration_since(list.looked) >= LOOK_EVERY
            };
            if due {
                let (this, cell, reader) = (self.clone(), cell.clone(), reader.take());
                let look = tokio::task::spawn_blocking(move || {
                    let mut windows = reader.unwrap_or_else(|| this.source.windows());
                    this.look(&cell, now, &mut *windows);
                    windows
                });
                looking = Some((now, look));
            }
        }
    }
}

/// One still, scaled to fit [`STILL_SIDE_MAX`] a side, as a JPEG of [`JPEG_QUALITY`]: its bytes
/// and size. A frame whose buffer does not hold its pixels fails; one over [`STILL_BYTES_MAX`] is
/// `too large`.
pub fn encode(frame: &Frame, scaler: &mut Scaler) -> Result<(Vec<u8>, u32, u32), StillMiss> {
    let failed = |why: String| {
        tracing::trace!("stills: no JPEG: {why}");
        StillMiss::No("failed")
    };
    let (w, h) = (frame.width, frame.height);
    if w == 0 || h == 0 || frame.data.len() < w as usize * h as usize * 4 {
        return Err(failed(format!(
            "a frame of {w}x{h} with {} bytes",
            frame.data.len()
        )));
    }
    let mut bgra = Vec::new();
    let (sw, sh) = scaler
        .fit_into(&frame.data, w, h, STILL_SIDE_MAX, STILL_SIDE_MAX, &mut bgra)
        .map_err(|e| failed(format!("scaling: {e:#}")))?;
    let rgb: Vec<u8> = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|[b, g, r, _]| [*r, *g, *b])
        .collect();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
        .encode(&rgb, sw, sh, image::ExtendedColorType::Rgb8)
        .map_err(|e| failed(format!("JPEG: {e}")))?;
    if jpeg.len() > STILL_BYTES_MAX {
        tracing::trace!(
            bytes = jpeg.len(),
            max = STILL_BYTES_MAX,
            w = sw,
            h = sh,
            "stills: the JPEG is larger than the contract's bound; answered no"
        );
        return Err(StillMiss::No("too large"));
    }
    Ok((jpeg, sw, sh))
}

/// The `st` messages of one still for request `n` (rule 11e): [`STILL_CHUNK_BYTES`] a chunk, each
/// in base64, `i` from 0. At most `STILL_CHUNKS_MAX` for a JPEG within [`STILL_BYTES_MAX`].
pub fn chunks(n: u32, jpeg: &[u8]) -> Vec<Still> {
    let of = u32::try_from(jpeg.len().div_ceil(STILL_CHUNK_BYTES)).unwrap_or(u32::MAX);
    (0..)
        .zip(jpeg.chunks(STILL_CHUNK_BYTES))
        .map(|(i, piece)| Still {
            n,
            i: Some(i),
            of: Some(of),
            d: Some(base64::engine::general_purpose::STANDARD.encode(piece)),
            no: false,
        })
        .collect()
}

/// One request, as the event task hands it over.
#[derive(Debug)]
pub struct StillAsk {
    pub n: u32,
    pub id: String,
}

/// The one-outstanding gate between the session's event task and its still task.
pub struct StillGate {
    session: String,
    /// A request is taken and not answered yet.
    busy: AtomicBool,
    /// Requests dropped because one was outstanding: a count only.
    dropped: AtomicU64,
    tx: mpsc::Sender<StillAsk>,
}

impl StillGate {
    /// The gate, and the receiving end for [`stills_task`].
    pub fn new(session: &str) -> (Arc<Self>, mpsc::Receiver<StillAsk>) {
        let (tx, rx) = mpsc::channel(1);
        (
            Arc::new(Self {
                session: session.to_string(),
                busy: AtomicBool::new(false),
                dropped: AtomicU64::new(0),
                tx,
            }),
            rx,
        )
    }

    /// The viewer's `sq`: taken when none is outstanding (true), else dropped and counted. No lock.
    pub fn ask(&self, n: u32, id: String) -> bool {
        if self.busy.swap(true, Ordering::SeqCst) {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            tracing::trace!(session = %self.session, n, "stills: sq dropped: one is outstanding");
            return false;
        }
        match self.tx.try_send(StillAsk { n, id }) {
            Ok(()) => true,
            Err(e) => {
                self.busy.store(false, Ordering::SeqCst);
                tracing::debug!(session = %self.session, n, "stills: sq not taken: the still task is gone ({e})");
                false
            }
        }
    }

    /// The request taken is answered: the next one may come.
    fn done(&self) {
        self.busy.store(false, Ordering::SeqCst);
    }

    /// Requests dropped so far.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// What a session's still jobs work with.
struct Taker {
    cell: Arc<PlacesCell>,
    captures: Arc<Captures>,
}

/// A still ready to send, the target it was taken of and the access it was taken under.
struct Shot {
    /// Its chunks as JSON texts.
    texts: Vec<String>,
    /// The JPEG's size, width and height.
    bytes: usize,
    w: u32,
    h: u32,
    target: StillTarget,
    rights: u64,
}

impl Taker {
    /// The first job, for a request handled at `now`: the first look, the picture, `stop` again,
    /// the JPEG and its chunks.
    fn take(
        &self,
        ask: &StillAsk,
        now: Instant,
        windows: &mut dyn WindowSource,
    ) -> Result<Shot, StillMiss> {
        let (rights, offered) = self.captures.look(&self.cell, now, windows);
        let target = offered
            .into_iter()
            .find_map(|(place, target)| (place == ask.id).then_some(target))
            .ok_or(StillMiss::No("not offered"))?;
        tracing::trace!(n = ask.n, target = ?target, "stills: taking a still");
        let frame = self.captures.picture(windows, &target, rights, now)?;
        if self.captures.stop.load(Ordering::SeqCst) {
            return Err(StillMiss::Stopping);
        }
        let (jpeg, w, h) = encode(&frame, &mut Scaler::new())?;
        let texts = chunks(ask.n, &jpeg)
            .into_iter()
            .map(|s| AgentDataMessage::Still(s).to_json())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                tracing::trace!("stills: a chunk could not be serialised: {e}");
                StillMiss::No("failed")
            })?;
        Ok(Shot {
            texts,
            bytes: jpeg.len(),
            w,
            h,
            target,
            rights,
        })
    }

    /// The second job: `shot` only while its place still has the same target, the session's access
    /// has not changed since, not even there and back, and no protected screen came.
    fn confirm(
        &self,
        ask: &StillAsk,
        shot: Shot,
        windows: &mut dyn WindowSource,
    ) -> Result<Shot, StillMiss> {
        if self.cell.still_target(&ask.id, windows).as_ref() != Some(&shot.target)
            || self.captures.places.rights() != shot.rights
        {
            return Err(StillMiss::No("changed"));
        }
        self.captures.unprotected(&shot.target)?;
        Ok(shot)
    }
}

type Reader = Box<dyn WindowSource>;
type Job = tokio::task::JoinHandle<(Reader, Result<Shot, StillMiss>)>;

/// The session's blocking jobs, one at a time.
struct Jobs {
    taker: Arc<Taker>,
    /// The session's window reader, kept for the exe paths it has read; a late job keeps it, and
    /// the next one gets a new one.
    windows: Option<Reader>,
    /// A job that did not return in time.
    stuck: Option<Job>,
    sid: String,
}

impl Jobs {
    /// `job` on a blocking thread, waited for at most [`JOB_WITHIN`]; past it, and at once while a
    /// late one has not returned, `late`.
    async fn run(
        &mut self,
        job: impl FnOnce(&Taker, &mut dyn WindowSource) -> Result<Shot, StillMiss> + Send + 'static,
    ) -> Result<Shot, StillMiss> {
        if let Some(late) = &self.stuck {
            if !late.is_finished() {
                return Err(StillMiss::No("late"));
            }
            tracing::debug!(session = %self.sid, "stills: the late still's job returned; stills go on");
            self.stuck = None;
        }
        let taker = self.taker.clone();
        let mut windows = (self.windows.take()).unwrap_or_else(|| taker.captures.source.windows());
        let mut running: Job = tokio::task::spawn_blocking(move || {
            let done = job(&taker, &mut *windows);
            (windows, done)
        });
        match tokio::time::timeout(JOB_WITHIN, &mut running).await {
            Err(_) => {
                self.stuck = Some(running);
                Err(StillMiss::No("late"))
            }
            Ok(Err(e)) => {
                tracing::debug!(session = %self.sid, "stills: the job did not finish: {e}");
                Err(StillMiss::No("failed"))
            }
            Ok(Ok((windows, done))) => {
                self.windows = Some(windows);
                done
            }
        }
    }
}

/// What a session's stills came to, for the task's last line.
#[derive(Default)]
struct Counts {
    sent: u64,
    bytes: u64,
    lost: u64,
    no: BTreeMap<&'static str, u64>,
}

/// The session's stills: each request the gate hands over answered (`answers`), and the captures
/// they are taken from kept or closed (`Captures::watch`). Ends with the session (`stop`) or the
/// peer, and closes every capture then, whatever a job is doing; nothing is answered after that.
/// Started only for a session that answers stills (`crate::agent`).
pub async fn stills_task(
    cell: Arc<PlacesCell>,
    gate: Arc<StillGate>,
    asks: mpsc::Receiver<StillAsk>,
    source: StillSourceRef,
    control_tx: mpsc::Sender<PeerControl>,
    stop: Arc<AtomicBool>,
    sid: String,
) {
    let captures = Arc::new(Captures::new(source, stop, cell.clone(), sid.clone()));
    let jobs = Jobs {
        taker: Arc::new(Taker {
            cell: cell.clone(),
            captures: captures.clone(),
        }),
        windows: None,
        stuck: None,
        sid: sid.clone(),
    };
    let mut counts = Counts::default();
    tracing::debug!(session = %sid, gap_ms = PC_GAP.as_millis() as u64, "stills task: started");
    tokio::select! {
        () = answers(jobs, &gate, asks, control_tx, &mut counts) => {}
        () = captures.watch(&cell) => {
            tracing::debug!(session = %sid, "stills task: the session is ending");
        }
    }
    captures.close_all();
    tracing::debug!(
        session = %sid,
        sent = counts.sent,
        bytes = counts.bytes,
        no = ?counts.no,
        lost = counts.lost,
        dropped = gate.dropped(),
        "stills task: ended; its counts"
    );
}

/// Takes each request the gate hands over, in turn, and answers it — the still's chunks or `no` —
/// on the reliable `input` channel. Ends with the session or the peer.
async fn answers(
    mut jobs: Jobs,
    gate: &StillGate,
    mut asks: mpsc::Receiver<StillAsk>,
    control_tx: mpsc::Sender<PeerControl>,
    counts: &mut Counts,
) {
    let sid = jobs.sid.clone();
    let captures = jobs.taker.captures.clone();
    let stop = captures.stop.clone();
    let mut last_answer: Option<Instant> = None;
    let mut send_lost_said = false;
    // The gate holds the sender as long as the task holds the gate: only `stop` or the peer ends it.
    while let Some(ask) = asks.recv().await {
        captures.heard(Instant::now());
        // The gap after the last answer: the request waits, it is not lost.
        if let Some(due) = last_answer.map(|at| at + PC_GAP) {
            if Instant::now() < due {
                tracing::trace!(session = %sid, n = ask.n, "stills: sq waits for the gap after the last answer");
                tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
            }
        }
        if stop.load(Ordering::SeqCst) {
            tracing::debug!(session = %sid, n = ask.n, "stills task: the session is ending; the sq goes unanswered");
            break;
        }
        let started = Instant::now();
        let ask = Arc::new(ask);
        let asked = ask.clone();
        let take = move |t: &Taker, w: &mut dyn WindowSource| t.take(&asked, started, w);
        let taken = match jobs.run(take).await {
            Ok(taken) => Ok(taken),
            Err(StillMiss::No(why)) => Err(why),
            Err(StillMiss::Stopping) => {
                tracing::debug!(session = %sid, n = ask.n, "stills task: the session is ending; the sq goes unanswered");
                break;
            }
        };
        // A place in the peer's queue first, then the second look: nothing old goes out after a
        // wait, and the gate opens only with the answer handed over.
        let permit = match tokio::time::timeout(SEND_WITHIN, control_tx.reserve()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => {
                tracing::debug!(session = %sid, "stills task: the peer is gone");
                break;
            }
            Err(_) => {
                if !std::mem::replace(&mut send_lost_said, true) {
                    tracing::warn!(
                        session = %sid,
                        n = ask.n,
                        within_ms = SEND_WITHIN.as_millis() as u64,
                        "stills: the peer's control queue stayed full; this answer is lost (the \
                         viewer gives the request up after its own wait); said once a session"
                    );
                }
                counts.lost += 1;
                last_answer = Some(Instant::now());
                gate.done();
                continue;
            }
        };
        // The place may have left the session while the still was taken or the queue was full.
        let taken = match taken {
            Err(why) => Err(why),
            Ok(shot) => {
                let asked = ask.clone();
                let look = move |t: &Taker, w: &mut dyn WindowSource| t.confirm(&asked, shot, w);
                jobs.run(look).await.map_err(|miss| match miss {
                    StillMiss::No(why) => why,
                    StillMiss::Stopping => "changed",
                })
            }
        };
        // Nothing is awaited from here to the send: the access is the still's own as it goes.
        let taken = taken.and_then(|shot| match captures.places.rights() == shot.rights {
            true => Ok(shot),
            false => Err("changed"),
        });
        if stop.load(Ordering::SeqCst) {
            tracing::debug!(session = %sid, n = ask.n, "stills task: the session is ending; the sq goes unanswered");
            break;
        }
        let texts = match taken {
            Ok(shot) => {
                tracing::trace!(
                    session = %sid,
                    n = ask.n,
                    bytes = shot.bytes,
                    w = shot.w,
                    h = shot.h,
                    chunks = shot.texts.len(),
                    took_ms = started.elapsed().as_millis() as u64,
                    "stills: still sent"
                );
                counts.sent += 1;
                counts.bytes += shot.bytes as u64;
                shot.texts
            }
            Err(why) => {
                let count = counts.no.entry(why).or_default();
                *count += 1;
                if *count == 1 && why == "late" {
                    tracing::warn!(
                        session = %sid,
                        n = ask.n,
                        within_ms = JOB_WITHIN.as_millis() as u64,
                        "stills: a still was not taken in time; answered no, and until its job \
                         returns every sq is answered no and no other still is taken"
                    );
                } else if *count == 1 {
                    tracing::debug!(session = %sid, n = ask.n, why, "stills: answered no (the first for this reason in the session; the rest are counted)");
                } else {
                    tracing::trace!(session = %sid, n = ask.n, why, "stills: answered no");
                }
                match AgentDataMessage::Still(Still::none(ask.n)).to_json() {
                    Ok(json) => vec![json],
                    Err(e) => {
                        tracing::warn!(session = %sid, "stills: a no could not be serialised: {e}");
                        Vec::new()
                    }
                }
            }
        };
        // Before the send: the viewer may ask again as soon as it has the answer.
        last_answer = Some(Instant::now());
        gate.done();
        permit.send(PeerControl::SendReliable(texts));
    }
}

#[cfg(test)]
pub(crate) mod tests;
