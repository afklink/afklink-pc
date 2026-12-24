//! Stills: one picture of one place in answer to one request of the connected viewer, for the
//! overview's and the strip's tiles. The model is the contract's `places.ts`, rule 11; the wire is
//! `afklink_protocol::places`; what may be taken is `PlacesCell::still_target`, asked before the
//! capture and again before the send. The platform ([`StillSource`]) hands over raw material only —
//! a capture's frame as it came and the reads of the window around it — and [`picture`], the one
//! function that makes a still of it, decides whether it is what a guest may see.
//!
//! ## Threads and locks
//!
//! - [`StillGate::ask`]: on the session's event task; one atomic swap and a `try_send` into a
//!   channel of one. No lock, no wait.
//! - [`stills_task`]: one tokio task per session; never blocks. It reserves a place in the peer's
//!   control queue waiting at most `crate::places::SEND_WITHIN`, outside every lock, and only then
//!   has `still_target` looked at the second time, looks at `stop`, opens the gate and sends
//!   through the reserved place.
//! - Two `spawn_blocking` jobs per still, one at a time per session: the first look, the capture,
//!   the scaling, the JPEG and its chunks; then the second look. The task waits for a job at most
//!   [`JOB_WITHIN`], then answers `no` and says so. A job past that is kept: until it returns, every
//!   request is answered `no` at once and no other job starts.
//! - A look (`still_target`) takes `PlacesCell`'s lock for a short section, then walks the windows
//!   for a game place with no lock held, then takes the table's lock. The session's window reader
//!   is moved into the job and comes back with its answer: nothing is locked during a capture.
//!
//! ## Logs
//!
//! Never a place's name, a window's title or a program, never the picture's bytes. Each still, and
//! the detail of each `no`, at trace; the first `no` of each reason in a session at debug (a late
//! job at warn); the counts once, when the task ends.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use afklink_protocol::{
    AgentDataMessage, GameWindowState, Still, STILL_BYTES_MAX, STILL_CHUNK_BYTES, STILL_PC_GAP_MS,
    STILL_SIDE_MAX,
};
use afklink_transport::PeerControl;
use base64::Engine as _;
use tokio::sync::mpsc;

use crate::game::{client_crop, shown_state, Crop, WindowSource};
use crate::places::{PlacesCell, SEND_WITHIN};
use crate::scale::Scaler;
use crate::types::Frame;

/// The PC answers a session's requests at least this far apart (`STILL_LIMITS.pcGapMs`).
pub const PC_GAP: Duration = Duration::from_millis(STILL_PC_GAP_MS);

/// What a still's job has to take its picture, from before it is handed to a blocking thread: one
/// that waited past it starts no capture.
pub const STILL_WITHIN: Duration = Duration::from_millis(500);

/// How long the task waits for one still's job (capture, scaling, JPEG) before it answers `no`.
pub const JOB_WITHIN: Duration = Duration::from_secs(2);

/// The JPEG's quality (the contract's `bytesMax` was measured at it).
pub const JPEG_QUALITY: u8 = 60;

/// How often the idle task looks at `stop`.
const IDLE_LOOK: Duration = Duration::from_millis(500);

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
    /// `gone` or `crop unknown` ([`picture`]), `failed` (its detail logged where it happened,
    /// without titles), `not offered`, `changed`, `too large` or `late`.
    No(&'static str),
}

/// The seam to the platform's capture: raw material only, never a finished still — [`picture`]
/// makes it, and holds every check.
///
/// Blocking: called only on a blocking thread, one call at a time per session. It remembers nothing
/// between stills. A frame is tightly packed BGRA, any size, without the cursor, other windows or
/// a border drawn on the PC: the first one of a capture of its own, which starts only while
/// [`go_on`] says so, is not tried again, and is stopped before the call returns, whatever came of
/// it. The session's capture, the background hold, the focus and the order of windows are not
/// touched. No frame is `failed`, its detail logged there.
pub trait StillSource: Send + Sync {
    /// A window reader for one session: the window table's looks, and a window's process, state and
    /// geometry around its frame.
    fn windows(&self) -> Box<dyn WindowSource>;

    /// The frame of window `hwnd` itself, as it came: title bar and borders included.
    fn window_frame(
        &self,
        hwnd: usize,
        deadline: Instant,
        stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss>;

    /// The frame of the monitor with the stable id `id`; one not in the list is `gone`, never the
    /// primary instead.
    fn monitor_frame(
        &self,
        id: &str,
        deadline: Instant,
        stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss>;

    /// Whether the PC's input is on the ordinary desktop now, else why not
    /// (`crate::secure_desktop::ordinary`, by this process's watcher).
    fn ordinary_desktop(&self) -> Result<(), &'static str> {
        crate::secure_desktop::ordinary(crate::secure_desktop::installed(), Instant::now())
    }
}

/// A session's still source.
pub type StillSourceRef = Arc<dyn StillSource>;

/// Whether a still is still to be taken at `now`: not once the session is ending, nor past its
/// `deadline`. Asked before a capture's thread starts, again on it once its device is made (which
/// can take seconds) and before the capture itself starts, and while its frame is waited for.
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

/// The input on the ordinary desktop, or `protected`.
fn unprotected(source: &dyn StillSource) -> Result<(), StillMiss> {
    source.ordinary_desktop().map_err(|why| {
        tracing::trace!("stills: a protected screen: {why}");
        StillMiss::No("protected")
    })
}

/// The ONE rule of what a still shows: `target` as a guest may see it, by `deadline`, or why not —
/// the checks in the order they stand here. A window is of the process asked for (`gone`) and on
/// screen by the rule of the session's own capture (`minimized`), its process and geometry the same
/// before and after the frame, which is cut to the client area by [`client_crop`]; any doubt about
/// the crop is `crop unknown`, never the window whole.
pub fn picture(
    source: &dyn StillSource,
    windows: &mut dyn WindowSource,
    target: &StillTarget,
    deadline: Instant,
    stop: &Arc<AtomicBool>,
) -> Result<Frame, StillMiss> {
    go_on(stop, deadline, Instant::now())?;
    unprotected(source)?;
    let (hwnd, pid) = match target {
        StillTarget::Monitor(id) => return source.monitor_frame(id, deadline, stop),
        StillTarget::Window { hwnd, pid } => (*hwnd, *pid),
    };
    let crop_unknown = |why: String| {
        tracing::trace!(hwnd = %format!("{hwnd:#x}"), "stills: no picture: {why}");
        StillMiss::No("crop unknown")
    };
    let gone = |when: &str| {
        tracing::trace!(hwnd = %format!("{hwnd:#x}"), pid, when, "stills: no picture: the window is gone or another process's");
        StillMiss::No("gone")
    };
    let info = windows
        .window_info(hwnd)
        .filter(|w| w.pid == pid)
        .ok_or_else(|| gone("before the capture"))?;
    let (state, why) = shown_state(&info);
    if state != GameWindowState::Shown {
        tracing::trace!(hwnd = %format!("{hwnd:#x}"), "stills: no picture: {why}");
        return Err(StillMiss::No("minimized"));
    }
    let before = windows
        .geometry(hwnd)
        .map_err(|e| crop_unknown(format!("the geometry before the capture: {e}")))?;
    let frame = source.window_frame(hwnd, deadline, stop)?;
    let after = windows.geometry(hwnd);
    if windows.window_info(hwnd).is_none_or(|w| w.pid != pid) {
        return Err(gone("after the capture"));
    }
    let after = after.map_err(|e| crop_unknown(format!("the geometry after the capture: {e}")))?;
    if before != after {
        return Err(crop_unknown("the window changed during the capture".into()));
    }
    let plan = client_crop(frame.width, frame.height, &after)
        .map_err(|e| crop_unknown(format!("the client area: {e}")))?;
    cut(&frame, plan.crop).ok_or(StillMiss::No("failed"))
}

/// `frame`'s part `crop`, tightly packed; `None` when the buffer does not hold it.
fn cut(frame: &Frame, crop: Crop) -> Option<Frame> {
    let line = crop.w as usize * 4;
    let mut data = Vec::with_capacity(line * crop.h as usize);
    for row in crop.y as usize..(crop.y + crop.h) as usize {
        let at = (row * frame.width as usize + crop.x as usize) * 4;
        data.extend_from_slice(frame.data.get(at..at + line)?);
    }
    Some(Frame {
        data,
        width: crop.w,
        height: crop.h,
        timestamp_ms: frame.timestamp_ms,
    })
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
    source: StillSourceRef,
    stop: Arc<AtomicBool>,
}

/// A still ready to send, and the target it was taken of.
struct Shot {
    /// Its chunks as JSON texts.
    texts: Vec<String>,
    /// The JPEG's size, width and height.
    bytes: usize,
    w: u32,
    h: u32,
    target: StillTarget,
}

impl Taker {
    /// The first job: the first look, the picture by `deadline`, `stop` again, the JPEG and its
    /// chunks.
    fn take(
        &self,
        ask: &StillAsk,
        deadline: Instant,
        windows: &mut dyn WindowSource,
    ) -> Result<Shot, StillMiss> {
        let target = self
            .cell
            .still_target(&ask.id, windows)
            .ok_or(StillMiss::No("not offered"))?;
        tracing::trace!(n = ask.n, target = ?target, "stills: taking a still");
        let frame = picture(&*self.source, windows, &target, deadline, &self.stop)?;
        if self.stop.load(Ordering::SeqCst) {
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
        })
    }

    /// The second job: `shot` only while its place still has the same target and no protected
    /// screen came since.
    fn confirm(
        &self,
        ask: &StillAsk,
        shot: Shot,
        windows: &mut dyn WindowSource,
    ) -> Result<Shot, StillMiss> {
        if self.cell.still_target(&ask.id, windows).as_ref() != Some(&shot.target) {
            return Err(StillMiss::No("changed"));
        }
        unprotected(&*self.source)?;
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
            tracing::debug!(session = %self.sid, "stills: the late still's job returned; captures go on");
            self.stuck = None;
        }
        let taker = self.taker.clone();
        let mut windows = (self.windows.take()).unwrap_or_else(|| taker.source.windows());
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

/// The session's stills: takes each request the gate hands over, in turn, and answers it — the
/// still's chunks or `no` — on the reliable `input` channel. Ends with the session (`stop`) or the
/// peer; nothing is answered after that. Started only for a session that answers stills
/// (`crate::agent`).
pub async fn stills_task(
    cell: Arc<PlacesCell>,
    gate: Arc<StillGate>,
    mut asks: mpsc::Receiver<StillAsk>,
    source: StillSourceRef,
    control_tx: mpsc::Sender<PeerControl>,
    stop: Arc<AtomicBool>,
    sid: String,
) {
    let mut jobs = Jobs {
        taker: Arc::new(Taker {
            cell,
            source,
            stop: stop.clone(),
        }),
        windows: None,
        stuck: None,
        sid: sid.clone(),
    };
    let mut last_answer: Option<Instant> = None;
    let mut send_lost_said = false;
    let (mut sent, mut bytes, mut lost) = (0u64, 0u64, 0u64);
    let mut no: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut look = tokio::time::interval(IDLE_LOOK);
    look.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tracing::debug!(session = %sid, gap_ms = PC_GAP.as_millis() as u64, "stills task: started");
    loop {
        // The gate holds the sender as long as this task holds the gate: only `stop` ends it.
        let ask = tokio::select! {
            Some(ask) = asks.recv() => ask,
            _ = look.tick() => {
                if stop.load(Ordering::SeqCst) {
                    tracing::debug!(session = %sid, "stills task: the session is ending");
                    break;
                }
                continue;
            }
        };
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
        let deadline = started + STILL_WITHIN;
        let take = move |t: &Taker, w: &mut dyn WindowSource| t.take(&asked, deadline, w);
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
                lost += 1;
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
                sent += 1;
                bytes += shot.bytes as u64;
                shot.texts
            }
            Err(why) => {
                let count = no.entry(why).or_default();
                *count += 1;
                if *count == 1 && why == "late" {
                    tracing::warn!(
                        session = %sid,
                        n = ask.n,
                        within_ms = JOB_WITHIN.as_millis() as u64,
                        "stills: a still was not taken in time; answered no, and until its job \
                         returns every sq is answered no and no other capture starts"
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
        permit.send(PeerControl::SendReliable(texts));
        last_answer = Some(Instant::now());
        gate.done();
    }
    tracing::debug!(
        session = %sid,
        sent,
        bytes,
        no = ?no,
        lost,
        dropped = gate.dropped(),
        "stills task: ended; its counts"
    );
}

#[cfg(test)]
mod tests;
