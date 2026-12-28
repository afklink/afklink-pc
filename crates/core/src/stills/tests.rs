//! The stills driven without Windows: the JPEG and its bound, the one-outstanding gate, the gap,
//! exactly one answer per request taken, `stop`, a place that leaves the session between the
//! capture and the send, a late capture, what keeps a capture open and what closes it — each of the
//! model's negative cases by name, against a scripted [`StillSource`].

use std::sync::{Mutex, Weak};

use afklink_protocol::{STILL_CHUNKS_MAX, STILL_CHUNK_CHARS};

use super::*;
use crate::config::LauncherBinding;
use crate::game::fakes::{binding, game_window, ScriptedSource, Windows};
use crate::game::{
    CaptureMode, CaptureModeCell, GameBinding, HelperLaunch, OtherWindow, OtherWindows, OwnRects,
    ScreenRect, WindowDpi, WindowGeometry, WindowInfo, WindowTable,
};
use crate::game_access::{GameShown, ListedGame};
use crate::places::{GamesSource, Listed, MonitorFacts, Selected};
use crate::secure_desktop::{ordinary, SecureDesktop, ANSWERS_WITHIN};

const PRIMARY: &str = "1a90f3e5aa00aa00aa00aa00aa00aa00";
const LEFT: &str = "7d31c0a2bb00bb00bb00bb00bb00bb00";

fn monitors() -> Vec<MonitorFacts> {
    let mon = |id: &str, number, x, primary| MonitorFacts {
        id: id.into(),
        id_stable: true,
        number,
        x,
        y: 0,
        w: 1920,
        h: 1080,
        primary,
    };
    vec![mon(PRIMARY, 1, 0, true), mon(LEFT, 2, -1920, false)]
}

/// A screen session with places and stills, its two monitors listed and `input` open.
fn served() -> (Arc<PlacesCell>, Arc<CaptureModeCell>) {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = PlacesCell::new("s1", true, modes.clone()).with_stills();
    cell.set_list(Ok(monitors()), Instant::now());
    cell.input_opened();
    let _ = cell.take_outbox();
    (Arc::new(cell), modes)
}

/// A frame of `w`×`h`: smooth, like a screen (a JPEG of it is small), or noise (it is not).
fn frame(w: u32, h: u32, noise: bool) -> Frame {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let px = if noise {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed.to_le_bytes()
            } else {
                [(x / 8) as u8, (y / 8) as u8, 0x60, 0, 0, 0, 0, 0]
            };
            data.extend_from_slice(&[px[0], px[1], px[2], 0xff]);
        }
    }
    Frame {
        data,
        width: w,
        height: h,
        timestamp_ms: 0,
    }
}

type Hook = Box<dyn Fn(&StillTarget) + Send + Sync>;
type Answer = Box<dyn FnMut() -> Result<Frame, StillMiss> + Send>;

/// A scripted source: the whole frame each read of a capture finds, when it was read and of what;
/// optional hooks to flip the world meanwhile, run inside a read, inside an open before its leave to
/// start is asked and after it, and as the desktop is asked about; the PC's windows and their
/// geometry; whether the desktop is the ordinary one.
struct Fake {
    me: Weak<Fake>,
    answer: Mutex<Answer>,
    calls: Mutex<Vec<(Instant, StillTarget)>>,
    captures: Mutex<Vec<Arc<FakeCapture>>>,
    hook: Mutex<Option<Hook>>,
    open_hook: Mutex<Option<Hook>>,
    start_hook: Mutex<Option<Hook>>,
    desktop_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// The frames whose pixels were read back.
    pixels: AtomicU64,
    /// The next read finds the device lost.
    lost: AtomicBool,
    /// While set, a stop does not return.
    stuck_stop: AtomicBool,
    windows: Windows,
    geometry: Arc<Mutex<Result<WindowGeometry, String>>>,
    desktop: Mutex<Result<(), &'static str>>,
}

impl Fake {
    fn new(answer: impl FnMut() -> Result<Frame, StillMiss> + Send + 'static) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            answer: Mutex::new(Box::new(answer)),
            calls: Mutex::new(Vec::new()),
            captures: Mutex::new(Vec::new()),
            hook: Mutex::new(None),
            open_hook: Mutex::new(None),
            start_hook: Mutex::new(None),
            desktop_hook: Mutex::new(None),
            pixels: AtomicU64::new(0),
            lost: AtomicBool::new(false),
            stuck_stop: AtomicBool::new(false),
            windows: Arc::new(Mutex::new(Ok(Vec::new()))),
            geometry: Arc::new(Mutex::new(Err("no window".into()))),
            desktop: Mutex::new(Ok(())),
        })
    }

    /// The frames asked for.
    fn calls(&self) -> Vec<(Instant, StillTarget)> {
        lock(&self.calls).clone()
    }

    fn pixels(&self) -> u64 {
        self.pixels.load(Ordering::SeqCst)
    }

    /// Every capture started, in order.
    fn captures(&self) -> Vec<Arc<FakeCapture>> {
        lock(&self.captures).clone()
    }
}

/// A capture of [`Fake`]'s.
struct FakeCapture {
    source: Weak<Fake>,
    target: StillTarget,
    settling: Mutex<Settling>,
    /// The last frame's, its size and crop as of the read (`Fake::answer` says the size).
    facts: Mutex<FrameFacts>,
    frames: Mutex<Frames>,
    ended: AtomicBool,
    stopped: AtomicBool,
}

impl FakeCapture {
    /// A frame came, the window's geometry read for it as it is now.
    fn frame_came(&self) {
        let source = self.source.upgrade().expect("the source");
        let read = lock(&source.geometry).clone();
        lock(&self.frames).came(Instant::now());
        *lock(&self.facts) = match self.target {
            StillTarget::Window { .. } => lock(&self.settling).frame((0, 0), read),
            StillTarget::Monitor(_) => FrameFacts::whole((0, 0)),
        };
    }

    /// Stopped by now or shortly: a close has a thread of its own.
    fn stops(&self) -> bool {
        let t = Instant::now();
        while !self.stopped.load(Ordering::SeqCst) && t.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(2));
        }
        self.stopped.load(Ordering::SeqCst)
    }
}

impl StillCapture for FakeCapture {
    fn last(
        &self,
        _deadline: Instant,
        _stop: &AtomicBool,
        wanted: &dyn Fn(&FrameFacts) -> Result<(), FrameMiss>,
    ) -> Result<Frame, FrameMiss> {
        let source = self.source.upgrade().expect("the source");
        lock(&source.calls).push((Instant::now(), self.target.clone()));
        if let Some(hook) = lock(&source.hook).as_ref() {
            hook(&self.target);
        }
        let whole = (lock(&source.answer))().map_err(FrameMiss::Wait)?;
        let mut facts = lock(&self.facts).clone();
        facts.size = (whole.width, whole.height);
        facts.crop = (facts.geometry.as_ref())
            .and_then(|g| client_crop(whole.width, whole.height, g).ok())
            .map(|plan| plan.crop);
        wanted(&facts)?;
        if source.lost.load(Ordering::SeqCst) {
            return Err(FrameMiss::Close(StillMiss::No("failed"), "test: lost"));
        }
        source.pixels.fetch_add(1, Ordering::SeqCst);
        Ok(facts.crop.map_or(whole.clone(), |crop| cut(&whole, crop)))
    }

    fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    fn frames(&self) -> Frames {
        *lock(&self.frames)
    }

    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        while (self.source.upgrade()).is_some_and(|s| s.stuck_stop.load(Ordering::SeqCst)) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// `frame`'s part `crop`, tightly packed.
fn cut(frame: &Frame, crop: Crop) -> Frame {
    let line = crop.w as usize * 4;
    let data = (crop.y as usize..(crop.y + crop.h) as usize)
        .map(|row| (row * frame.width as usize + crop.x as usize) * 4)
        .flat_map(|at| &frame.data[at..at + line])
        .copied()
        .collect();
    Frame {
        data,
        width: crop.w,
        height: crop.h,
        timestamp_ms: 0,
    }
}

impl StillSource for Fake {
    fn windows(&self) -> Box<dyn WindowSource> {
        let mut source = ScriptedSource::new(self.windows.clone());
        source.geometry = self.geometry.clone();
        Box::new(source)
    }

    fn open(
        &self,
        target: &StillTarget,
        baseline: Option<WindowGeometry>,
        go: Go,
    ) -> Result<Arc<dyn StillCapture>, StillMiss> {
        if let Some(hook) = lock(&self.open_hook).as_ref() {
            hook(target);
        }
        go()?;
        if let Some(hook) = lock(&self.start_hook).as_ref() {
            hook(target);
        }
        let capture = Arc::new(FakeCapture {
            source: self.me.clone(),
            target: target.clone(),
            settling: Mutex::new(Settling::new(baseline)),
            facts: Mutex::new(FrameFacts::whole((0, 0))),
            frames: Mutex::default(),
            ended: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        });
        capture.frame_came();
        lock(&self.captures).push(capture.clone());
        Ok(capture)
    }

    fn ordinary_desktop(&self) -> Result<(), &'static str> {
        if let Some(hook) = lock(&self.desktop_hook).as_mut() {
            hook();
        }
        *lock(&self.desktop)
    }
}

/// A session's still task over `cell` and `source`, and what it sends.
struct Run {
    gate: Arc<StillGate>,
    stop: Arc<AtomicBool>,
    sent: mpsc::Receiver<PeerControl>,
    task: tokio::task::JoinHandle<()>,
}

fn run(cell: &Arc<PlacesCell>, source: Arc<Fake>) -> Run {
    run_queue(cell, source, 64).0
}

/// [`run`] over a peer's control queue of `room`, and its sending end.
fn run_queue(
    cell: &Arc<PlacesCell>,
    source: Arc<Fake>,
    room: usize,
) -> (Run, mpsc::Sender<PeerControl>) {
    let (gate, asks) = StillGate::new("s1");
    let (tx, sent) = mpsc::channel(room);
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(stills_task(
        cell.clone(),
        gate.clone(),
        asks,
        source,
        tx.clone(),
        stop.clone(),
        "s1".into(),
    ));
    let run = Run {
        gate,
        stop,
        sent,
        task,
    };
    (run, tx)
}

impl Run {
    /// The next answer sent, as its `st` messages, within `within`.
    async fn answer(&mut self, within: Duration) -> Option<Vec<Still>> {
        let control = tokio::time::timeout(within, self.sent.recv())
            .await
            .ok()??;
        let PeerControl::SendReliable(texts) = control else {
            panic!("not a reliable send");
        };
        Some(
            texts
                .iter()
                .map(|t| match serde_json::from_str(t).unwrap() {
                    AgentDataMessage::Still(s) => s,
                    other => panic!("not an st: {other:?}"),
                })
                .collect(),
        )
    }
}

/// A whole still for request `n`: chunks `0..of` in order, its JPEG back.
fn whole(answer: &[Still], n: u32) -> Option<Vec<u8>> {
    let of = answer.first()?.of?;
    assert_eq!(answer.len(), of as usize);
    let mut jpeg = Vec::new();
    for (i, s) in (0..).zip(answer) {
        assert_eq!((s.n, s.i, s.of, s.no), (n, Some(i), Some(of), false));
        jpeg.extend(
            base64::engine::general_purpose::STANDARD
                .decode(s.d.as_deref()?)
                .ok()?,
        );
    }
    Some(jpeg)
}

fn is_no(answer: &[Still], n: u32) -> bool {
    answer == [Still::none(n)]
}

fn game_mode() -> CaptureMode {
    CaptureMode::GameWindow {
        binding: Some(GameBinding::new("C:\\Games\\game.exe", "GameWindow")),
    }
}

const WAIT: Duration = Duration::from_secs(3);

// ── The picture ─────────────────────────────────────────────────────────────────────────────────

/// A screen-sized frame becomes a JPEG at most 480 a side, cut into chunks the contract accepts
/// that join back to it.
#[test]
fn a_frame_is_scaled_to_480_encoded_and_cut_into_chunks() {
    let (jpeg, w, h) = encode(&frame(1920, 1080, false), &mut Scaler::new()).unwrap();
    assert_eq!((w, h), (480, 270));
    assert_eq!(&jpeg[..2], &[0xff, 0xd8], "a JPEG");
    assert!(jpeg.len() <= STILL_BYTES_MAX);
    let parts = chunks(7, &jpeg);
    assert_eq!(whole(&parts, 7), Some(jpeg));
    // A tall window keeps its shape; a small one is not made larger.
    let size = |f: Frame| encode(&f, &mut Scaler::new()).map(|(_, w, h)| (w, h));
    assert_eq!(size(frame(600, 1200, false)), Ok((240, 480)));
    assert_eq!(size(frame(320, 200, false)), Ok((320, 200)));
}

/// The contract's bound: the largest JPEG is `chunksMax` chunks of `chunkChars`; noise over it is
/// `no`.
#[test]
fn a_still_larger_than_bytes_max_is_no() {
    let largest = chunks(1, &vec![7u8; STILL_BYTES_MAX]);
    assert_eq!(largest.len(), STILL_CHUNKS_MAX as usize);
    assert!(largest
        .iter()
        .all(|s| s.d.as_ref().unwrap().len() == STILL_CHUNK_CHARS));
    match encode(&frame(480, 480, true), &mut Scaler::new()) {
        Err(StillMiss::No(why)) => assert_eq!(why, "too large"),
        other => panic!("noise fitted: {:?}", other.map(|(j, w, h)| (j.len(), w, h))),
    }
}

/// A frame whose buffer does not hold its pixels is refused, not read past.
#[test]
fn a_broken_frame_is_failed() {
    let mut short = frame(64, 64, false);
    short.data.truncate(100);
    assert!(matches!(
        encode(&short, &mut Scaler::new()),
        Err(StillMiss::No("failed"))
    ));
    assert!(matches!(
        encode(&frame(0, 0, false), &mut Scaler::new()),
        Err(StillMiss::No("failed"))
    ));
}

// ── The task ────────────────────────────────────────────────────────────────────────────────────

/// One request, one still: of the monitor the id names, whole chunks, a JPEG.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_answered_with_one_whole_still() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(1920, 1080, false)));
    let mut r = run(&cell, source.clone());
    assert!(r.gate.ask(1, LEFT.into()));
    let answer = r.answer(WAIT).await.expect("answered");
    let jpeg = whole(&answer, 1).expect("a whole still");
    assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    let targets: Vec<StillTarget> = source.calls().into_iter().map(|c| c.1).collect();
    assert_eq!(targets, [StillTarget::Monitor(LEFT.into())]);
    assert!(
        r.answer(Duration::from_millis(300)).await.is_none(),
        "one answer"
    );
}

/// 1000 requests in a second: one outstanding at a time, each taken answered exactly once, the
/// rest dropped and counted, the source called once per answer — never twice within the gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_thousand_requests_a_second_take_one_at_a_time() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(640, 360, false)));
    let mut r = run(&cell, source.clone());
    let started = Instant::now();
    let mut taken = Vec::new();
    for n in 1..=1000u32 {
        if r.gate.ask(n, PRIMARY.into()) {
            taken.push(n);
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let mut answered = Vec::new();
    while let Some(answer) = r.answer(Duration::from_millis(800)).await {
        let n = answer[0].n;
        assert!(
            whole(&answer, n).is_some(),
            "request {n}: not a whole still"
        );
        answered.push(n);
    }
    assert_eq!(
        answered, taken,
        "every request taken answered once, in order"
    );
    assert_eq!(r.gate.dropped(), 1000 - taken.len() as u64);
    let calls = source.calls();
    assert_eq!(calls.len(), taken.len());
    assert_eq!(source.captures().len(), 1, "one capture for them all");
    for pair in calls.windows(2) {
        assert!(
            pair[1].0 - pair[0].0 >= PC_GAP,
            "two captures within the gap"
        );
    }
    let span = started.elapsed();
    assert!(
        taken.len() as u128 <= span.as_millis() / PC_GAP.as_millis() + 1,
        "{} taken in {span:?}",
        taken.len()
    );
}

/// A request sooner than the gap after the last answer waits for it and is answered: not lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_within_the_gap_waits_and_is_answered() {
    let (cell, _modes) = served();
    let mut r = run(&cell, Fake::new(|| Ok(frame(320, 200, false))));
    assert!(r.gate.ask(1, PRIMARY.into()));
    let first = r.answer(WAIT).await.unwrap();
    let at = Instant::now();
    assert!(whole(&first, 1).is_some());
    assert!(
        r.gate.ask(2, PRIMARY.into()),
        "the first is answered: the next is taken"
    );
    let second = r.answer(WAIT).await.unwrap();
    assert!(whole(&second, 2).is_some());
    assert!(at.elapsed() >= PC_GAP - Duration::from_millis(20));
}

/// An id the session is not offered — foreign, broken past the parser, or never a place — is
/// `no`, and nothing is captured. (A malformed or too long id never reaches the gate:
/// `afklink_protocol::InputMessage::parse` refuses it.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_id_is_no_and_nothing_is_captured() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&cell, source.clone());
    for (n, id) in [
        (1, "mon-00000000"),
        (2, "gw-4b9e21c0"),
        (3, "w-0123456789abcdef"),
    ] {
        assert!(r.gate.ask(n, id.into()));
        assert!(is_no(&r.answer(WAIT).await.unwrap(), n), "{id}");
    }
    assert!(source.captures().is_empty());
}

/// Places off (a cell that serves none) and a game session offered nothing (black): `no`, nothing
/// captured.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn places_off_and_a_black_target_are_no() {
    let off = Arc::new(PlacesCell::disabled("s1"));
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&off, source.clone());
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    let modes = Arc::new(CaptureModeCell::new(game_mode()));
    let black = Arc::new(PlacesCell::new("s2", true, modes));
    black.set_list(Ok(monitors()), Instant::now());
    let mut r = run(&black, source.clone());
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    assert!(source.captures().is_empty());
}

/// The right withdrawn between the capture and the send: «Только игра» turned on for the guest
/// while its monitor was being taken — the still is not sent; `no` is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_place_withdrawn_between_capture_and_send_is_no() {
    let (cell, modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let flip = modes.clone();
    *lock(&source.hook) = Some(Box::new(move |_| {
        flip.set(game_mode(), "test: «Только игра» on during the capture");
    }));
    let mut r = run(&cell, source.clone());
    assert!(r.gate.ask(1, LEFT.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    assert_eq!(source.calls().len(), 1);
}

/// The peer's control queue full when the still is ready: the task waits for a place in it with
/// the gate shut, and looks again only then — the right withdrawn during the wait gives `no`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_place_withdrawn_while_the_queue_is_full_is_no() {
    let (cell, modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let (mut r, tx) = run_queue(&cell, source.clone(), 1);
    tx.try_send(PeerControl::SendReliable(Vec::new())).unwrap();
    assert!(r.gate.ask(1, LEFT.into()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(source.calls().len(), 1, "taken, waiting for the queue");
    assert!(
        !r.gate.ask(2, LEFT.into()),
        "the gate is shut until it goes"
    );
    modes.set(
        game_mode(),
        "test: «Только игра» on while the queue is full",
    );
    assert!(matches!(
        r.sent.recv().await,
        Some(PeerControl::SendReliable(t)) if t.is_empty()
    ));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
}

/// `stop` raised while a request waits for the gap: nothing is taken and nothing is answered — the
/// session is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_before_the_capture_takes_nothing() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&cell, source.clone());
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(whole(&r.answer(WAIT).await.unwrap(), 1).is_some());
    assert!(r.gate.ask(2, PRIMARY.into()));
    tokio::time::sleep(PC_GAP / 3).await;
    r.stop.store(true, Ordering::SeqCst);
    assert!(
        r.answer(Duration::from_secs(1)).await.is_none(),
        "no second answer"
    );
    tokio::time::timeout(WAIT, &mut r.task)
        .await
        .expect("the task ended")
        .unwrap();
    assert_eq!(source.calls().len(), 1, "one capture");
}

/// `stop` raised during the capture: nothing is sent, the task ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_during_the_capture_sends_nothing() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&cell, source.clone());
    let stop = r.stop.clone();
    *lock(&source.hook) = Some(Box::new(move |_| stop.store(true, Ordering::SeqCst)));
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(r.answer(Duration::from_secs(1)).await.is_none());
    tokio::time::timeout(WAIT, &mut r.task)
        .await
        .expect("the task ended")
        .unwrap();
    assert_eq!(source.calls().len(), 1);
}

/// What the source has no picture of (here a minimized window) is `no`, and the next request is
/// taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_picture_from_the_source_is_no() {
    let (cell, _modes) = served();
    let mut r = run(&cell, Fake::new(|| Err(StillMiss::No("minimized"))));
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    assert!(r.gate.ask(2, PRIMARY.into()));
}

/// A capture past the job's limit is `no`; until it returns every request is `no` at once and no
/// second capture starts; then captures go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_capture_is_no_and_no_second_one_starts_until_it_returns() {
    let (cell, _modes) = served();
    // Only the first capture is late.
    let mut late = true;
    let source = Fake::new(move || {
        if std::mem::take(&mut late) {
            std::thread::sleep(JOB_WITHIN + Duration::from_secs(1));
        }
        Ok(frame(320, 200, false))
    });
    let mut r = run(&cell, source.clone());
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(is_no(&r.answer(JOB_WITHIN + WAIT).await.unwrap(), 1));
    assert!(r.gate.ask(2, PRIMARY.into()));
    assert!(
        is_no(&r.answer(WAIT).await.unwrap(), 2),
        "answered no while the job runs"
    );
    assert_eq!(source.calls().len(), 1, "no second capture");
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    assert!(r.gate.ask(3, PRIMARY.into()));
    let third = r.answer(JOB_WITHIN + WAIT).await.unwrap();
    assert_eq!(source.calls().len(), 2, "captures go on once it returned");
    assert!(whole(&third, 3).is_some(), "a whole still");
}

/// Noise that makes a JPEG over the bound: `no`, the next request taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_oversized_still_is_no() {
    let (cell, _modes) = served();
    let mut r = run(&cell, Fake::new(|| Ok(frame(480, 480, true))));
    assert!(r.gate.ask(1, PRIMARY.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    assert!(r.gate.ask(2, PRIMARY.into()));
}

/// The session over: the task ends; a later `sq` is not taken.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_task_ends_with_the_session() {
    let (cell, _modes) = served();
    let mut r = run(&cell, Fake::new(|| Ok(frame(32, 32, false))));
    r.stop.store(true, Ordering::SeqCst);
    tokio::time::timeout(WAIT, &mut r.task)
        .await
        .expect("the task ended")
        .unwrap();
    assert!(!r.gate.ask(1, PRIMARY.into()));
}

// ── What a picture may be (`Captures::picture`) ───────────────────────────────────────────────────────────

const HWND: usize = 0x100;
const PID: u32 = 11;
const WINDOW: StillTarget = StillTarget::Window {
    hwnd: HWND,
    pid: PID,
};

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> ScreenRect {
    ScreenRect {
        left,
        top,
        right,
        bottom,
    }
}

/// A window drawn 104×84 at (500, 300), its 100×50 client area 2 right of and 32 below its corner.
fn geometry() -> WindowGeometry {
    WindowGeometry {
        bounds: rect(500, 300, 604, 384),
        client: rect(502, 332, 602, 382),
        dpi: WindowDpi::UNKNOWN,
        own: None,
    }
}

/// The same window `by` to the right and down.
fn moved(by: i32) -> WindowGeometry {
    let to = |r: ScreenRect| rect(r.left + by, r.top + by, r.right + by, r.bottom + by);
    WindowGeometry {
        bounds: to(geometry().bounds),
        client: to(geometry().client),
        ..geometry()
    }
}

/// A frame each of whose pixels says where it is.
fn mapped(w: u32, h: u32) -> Frame {
    Frame {
        data: (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| [x as u8, y as u8, 0, 0xff]))
            .collect(),
        width: w,
        height: h,
        timestamp_ms: 0,
    }
}

/// The window on screen, its capture giving a frame of its bounds.
fn windowed() -> Arc<Fake> {
    let source = Fake::new(|| Ok(mapped(104, 84)));
    *lock(&source.windows) = Ok(vec![game_window(HWND, PID)]);
    *lock(&source.geometry) = Ok(geometry());
    source
}

/// A picture from captures of its own.
fn shot(
    source: &Arc<Fake>,
    target: &StillTarget,
    stop: &Arc<AtomicBool>,
) -> Result<Frame, StillMiss> {
    let captures = Captures::new(source.clone(), stop.clone(), Arc::new(()), "s1".into());
    captures.picture(&mut *source.windows(), target, 0, Instant::now())
}

/// Why `target` has no picture; panics when it has one.
fn miss(source: &Arc<Fake>, target: &StillTarget) -> StillMiss {
    match shot(source, target, &Arc::new(AtomicBool::new(false))) {
        Err(why) => why,
        Ok(f) => panic!("a picture of {}x{}", f.width, f.height),
    }
}

/// During the read of the frame, `change` happens to the PC.
fn meanwhile(source: &Arc<Fake>, change: impl Fn(&Fake) + Send + Sync + 'static) {
    let weak = Arc::downgrade(source);
    *lock(&source.hook) = Some(Box::new(move |_| {
        change(&weak.upgrade().expect("the source"));
    }));
}

/// A window's picture is its client area alone: the title bar and the borders are cut off.
#[test]
fn a_window_is_cut_to_its_client_area() {
    let source = windowed();
    let f = shot(&source, &WINDOW, &Arc::new(AtomicBool::new(false))).unwrap();
    assert_eq!((f.width, f.height), (100, 50));
    assert_eq!(f.data.len(), 100 * 50 * 4);
    assert_eq!(&f.data[..2], &[2, 32], "the client area's first pixel");
    assert_eq!(&f.data[f.data.len() - 4..][..2], &[101, 81], "and its last");
}

/// A protected screen, and a watcher that is absent, has not looked, or sees a secure desktop: no
/// picture of a window or a monitor, and nothing is captured.
#[test]
fn a_protected_screen_is_never_captured() {
    let now = Instant::now();
    let silent = SecureDesktop::new(|| false);
    let locked = SecureDesktop::new(|| false);
    locked.observe(now, 0, Some(afklink_protocol::SecureDesktopKind::Lock));
    let source = windowed();
    for state in [None, Some(&silent), Some(&locked)] {
        *lock(&source.desktop) = ordinary(state, now, ANSWERS_WITHIN);
        for target in [WINDOW, StillTarget::Monitor(PRIMARY.into())] {
            assert_eq!(miss(&source, &target), StillMiss::No("protected"));
        }
    }
    assert!(source.captures().is_empty());
    locked.observe(now, 1, None);
    *lock(&source.desktop) = ordinary(Some(&locked), now, ANSWERS_WITHIN);
    assert!(shot(&source, &WINDOW, &Arc::new(AtomicBool::new(false))).is_ok());
}

/// A window that is not on screen for the session's own capture — minimized, cloaked, hidden — is
/// `minimized`; one closed or of another process is `gone`: nothing is captured.
#[test]
fn a_window_not_on_screen_or_not_the_one_asked_for_is_not_captured() {
    let source = windowed();
    let window = |change: fn(&mut WindowInfo)| {
        let mut w = game_window(HWND, PID);
        change(&mut w);
        w
    };
    for w in [
        window(|w| w.minimized = true),
        window(|w| w.cloaked = true),
        window(|w| w.visible = false),
    ] {
        *lock(&source.windows) = Ok(vec![w]);
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("minimized"));
    }
    for windows in [vec![], vec![game_window(HWND, 12)]] {
        *lock(&source.windows) = Ok(windows);
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("gone"));
    }
    assert!(source.captures().is_empty());
}

/// The window closed, or its handle another process's, by the time the frame is there: `gone`.
#[test]
fn a_window_gone_during_the_capture_is_gone() {
    for after in [vec![], vec![game_window(HWND, 12)]] {
        let source = windowed();
        meanwhile(&source, move |s| *lock(&s.windows) = Ok(after.clone()));
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("gone"));
        assert_eq!(source.calls().len(), 1);
    }
}

/// The window resized, without its title bar or unreadable between the two looks at it: `crop
/// unknown`. Only moved: its picture.
#[test]
fn a_window_changed_during_the_capture_is_crop_unknown() {
    let source = windowed();
    meanwhile(&source, |s| *lock(&s.geometry) = Ok(moved(1)));
    assert!(shot(&source, &WINDOW, &Arc::new(AtomicBool::new(false))).is_ok());
    let resized = WindowGeometry {
        bounds: rect(500, 300, 605, 384),
        client: rect(502, 332, 603, 382),
        ..geometry()
    };
    let title_bar_gone = WindowGeometry {
        client: geometry().bounds,
        ..geometry()
    };
    for after in [Ok(resized), Ok(title_bar_gone), Err("gone".to_string())] {
        let source = windowed();
        meanwhile(&source, move |s| *lock(&s.geometry) = after.clone());
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    }
    let source = windowed();
    *lock(&source.geometry) = Err("no bounds".into());
    assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    assert!(
        source.captures().is_empty(),
        "unreadable before the capture"
    );
}

/// Every refusal of `client_crop` — an empty frame, an empty window, a frame of another size than
/// the window, a client area outside the frame — is `crop unknown`, never the window whole.
#[test]
fn every_refusal_of_the_crop_is_crop_unknown() {
    let with = |bounds, client| WindowGeometry {
        bounds,
        client,
        ..geometry()
    };
    let (bounds, client) = (geometry().bounds, geometry().client);
    let nothing = rect(500, 300, 500, 300);
    for (frame, g) in [
        ((1, 1), geometry()),
        ((104, 84), with(nothing, client)),
        ((104, 84), with(bounds, nothing)),
        ((104, 200), geometry()),
        ((110, 90), geometry()),
        ((104, 84), with(bounds, rect(900, 900, 1000, 950))),
    ] {
        assert!(
            client_crop(frame.0, frame.1, &g).is_err(),
            "{frame:?} {g:?}"
        );
        let source = windowed();
        *lock(&source.geometry) = Ok(g);
        *lock(&source.answer) = Box::new(move || Ok(mapped(frame.0, frame.1)));
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    }
}

/// `stop` before the capture: nothing is captured. `stop` during it: no JPEG is made — noise that
/// would be `too large` is not looked at.
#[test]
fn stop_is_looked_at_before_the_capture_and_before_the_jpeg() {
    let source = windowed();
    let stop = Arc::new(AtomicBool::new(true));
    assert_eq!(
        shot(&source, &WINDOW, &stop).map(|_| ()),
        Err(StillMiss::Stopping)
    );
    assert!(source.captures().is_empty());

    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(480, 480, true)));
    let taker = taker(cell, &source);
    let ask = StillAsk {
        n: 1,
        id: LEFT.into(),
    };
    let take = || (taker.take(&ask, Instant::now(), &mut *source.windows())).map(|_| ());
    assert_eq!(take(), Err(StillMiss::No("too large")));
    let raised = taker.captures.stop.clone();
    meanwhile(&source, move |_| raised.store(true, Ordering::SeqCst));
    assert_eq!(take(), Err(StillMiss::Stopping));
}

/// No capture is opened once the session is ending (whatever the time), nor at or past the
/// deadline.
#[test]
fn a_capture_does_not_start_after_the_session_or_the_deadline() {
    let now = Instant::now();
    let later = now + Duration::from_millis(1);
    let ask = |stop, at| go_on(&AtomicBool::new(stop), later, at);
    assert_eq!(ask(false, now), Ok(()));
    assert_eq!(ask(false, later), Err(StillMiss::No("failed")));
    assert_eq!(ask(true, now), Err(StillMiss::Stopping));
    assert_eq!(ask(true, later), Err(StillMiss::Stopping));
}

/// A job that waited for a thread past the still's time captures nothing.
#[test]
fn a_job_delayed_past_the_deadline_captures_nothing() {
    let one_thread = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    one_thread.block_on(async {
        let (cell, _modes) = served();
        let source = Fake::new(|| Ok(frame(320, 200, false)));
        let mut r = run(&cell, source.clone());
        tokio::task::spawn_blocking(|| std::thread::sleep(STILL_WITHIN * 2));
        assert!(r.gate.ask(1, LEFT.into()));
        assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
        assert!(source.captures().is_empty());
        assert!(r.gate.ask(2, LEFT.into()));
        assert!(whole(&r.answer(WAIT).await.unwrap(), 2).is_some());
    });
}

// ── Windows through the task ────────────────────────────────────────────────────────────────────

const SLOT: &str = "slot-1";
const SLOT_2: &str = "slot-2";
const LAUNCHER: usize = 0x700;

/// The one game of the list, under the launcher rule.
fn launcher_game() -> ListedGame {
    ListedGame {
        id: String::new(),
        binding: binding(),
        slots: vec![SLOT.into(), SLOT_2.into()],
        shown: GameShown::default(),
        launcher: Some(LauncherBinding {
            exe: r"C:\Launcher\Launcher.exe".into(),
            class: "Launcher".into(),
            title: "Launcher".into(),
            program: r"C:\Launcher\Launcher.exe".into(),
        }),
    }
}

fn launcher_window() -> WindowInfo {
    WindowInfo {
        hwnd: LAUNCHER,
        pid: 70,
        class: "Launcher".into(),
        title: "Launcher".into(),
        exe_name: "Launcher.exe".into(),
        exe_path: Some(Ok(r"C:\Launcher\Launcher.exe".into())),
        ..game_window(LAUNCHER, 70)
    }
}

type Policy = Arc<Mutex<Vec<ListedGame>>>;

/// [`served`] with [`launcher_game`], in `mode` and on its start place, and the policy's list for a
/// test to change.
fn served_games(mode: CaptureMode) -> (Arc<PlacesCell>, Arc<CaptureModeCell>, Policy) {
    let modes = Arc::new(CaptureModeCell::new(mode));
    let policy: Policy = Arc::new(Mutex::new(vec![launcher_game()]));
    let now = policy.clone();
    let cell = PlacesCell::new("s1", true, modes.clone())
        .with_games(GamesSource {
            table: Arc::new(WindowTable::new()),
            policy: Arc::new(move || lock(&now).clone()),
            no_game: Arc::new(|| false),
            launch: Arc::new(HelperLaunch::new()),
        })
        .with_stills();
    let games = lock(&policy).clone();
    cell.set_list(
        Ok::<_, String>(Listed {
            monitors: Ok(monitors()),
            games,
        }),
        Instant::now(),
    );
    if cell.switching() {
        arrived(&cell, Instant::now());
    }
    (Arc::new(cell), modes, policy)
}

/// Request `n` for `id`: whether a whole still came, else `no`.
async fn still_came(r: &mut Run, n: u32, id: &str) -> bool {
    assert!(r.gate.ask(n, id.into()));
    let answer = r.answer(WAIT).await.expect("answered");
    let came = !is_no(&answer, n);
    assert!(!came || whole(&answer, n).is_some());
    came
}

/// A closed game's place shows its launcher. During the capture the game's own window comes, or the
/// launcher rule is turned off — the launcher's window still there: its still is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launchers_still_is_not_sent_once_the_place_is_not_the_launchers() {
    for game_came in [true, false] {
        let (cell, _modes, policy) = served_games(game_mode());
        let source = windowed();
        *lock(&source.windows) = Ok(vec![launcher_window()]);
        let mut r = run(&cell, source.clone());
        assert!(still_came(&mut r, 1, SLOT).await, "the launcher's still");
        meanwhile(&source, move |s| {
            if game_came {
                *lock(&s.windows) = Ok(vec![launcher_window(), game_window(HWND, PID)]);
            } else {
                lock(&policy)[0].launcher = None;
            }
        });
        assert!(!still_came(&mut r, 2, SLOT).await, "game came: {game_came}");
        assert_eq!(source.calls().len(), 2, "it was taken");
    }
}

/// The PC's other windows are `hwnds` now, all of [`PID`]; the ids the session is handed for them.
pub(crate) fn handed(cell: &PlacesCell, hwnds: &[usize], now: Instant) -> Vec<String> {
    let window = |&hwnd: &usize| OtherWindow {
        hwnd,
        pid: PID,
        title: "a".into(),
        exe_name: "notepad.exe".into(),
        w: 104,
        h: 84,
        minimized: false,
    };
    let windows = OtherWindows {
        listed: hwnds.iter().map(window).collect(),
        alive: hwnds.iter().map(|&hwnd| (hwnd, PID)).collect(),
    };
    cell.set_windows(Ok(windows), now);
    cell.window_query(1, now);
    let list = cell.take_window_lists().pop().expect("the list").list;
    list.into_iter().map(|w| w.id).collect()
}

/// The switch under way ends at `now`: the session's capture of the place left stopped, the new one
/// gave a frame, and it was encoded.
fn arrived(cell: &PlacesCell, now: Instant) {
    let gen = cell.generation();
    cell.capture_stopped(gen - 1, now);
    cell.first_frame(gen, now);
    assert!(!cell.keyframe_encoded(gen, true, now) && !cell.switching());
}

/// The viewer selects `id` and is there, all at `now`.
fn switched(cell: &PlacesCell, id: &str, now: Instant) {
    let accepted = cell.select(id, 1, now);
    assert_eq!(accepted, Selected::Accepted);
    arrived(cell, now);
}

/// «Только игра» turned on between the two looks at a picked window: its still is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picked_windows_still_is_not_sent_once_game_only_is_on() {
    let (cell, modes, _policy) = served_games(CaptureMode::Monitor);
    let token = handed(&cell, &[HWND], Instant::now()).remove(0);
    switched(&cell, &token, Instant::now());
    let source = windowed();
    let mut r = run(&cell, source.clone());
    assert!(still_came(&mut r, 1, &token).await, "the picked window's");
    meanwhile(&source, move |_| {
        modes.set(game_mode(), "test: «Только игра» on during the capture");
    });
    assert!(!still_came(&mut r, 2, &token).await);
    assert_eq!(source.calls().len(), 2, "it was taken");
}

/// The lock screen or a UAC prompt came between the capture and the send: the still is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_still_taken_before_a_protected_screen_is_not_sent_after_it() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    meanwhile(&source, |s| {
        *lock(&s.desktop) = Err("test: the lock screen")
    });
    let mut r = run(&cell, source.clone());
    assert!(r.gate.ask(1, LEFT.into()));
    assert!(is_no(&r.answer(WAIT).await.unwrap(), 1));
    assert_eq!(source.calls().len(), 1, "it was taken");
}

/// One window reader serves the session's stills, so what it has read is not read again; a late
/// job keeps it, and the next one gets a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_window_reader_comes_back_with_the_answer() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut jobs = Jobs {
        taker: Arc::new(taker(cell, &source)),
        windows: None,
        stuck: None,
        sid: "s1".into(),
    };
    let miss = || Err::<Shot, _>(StillMiss::No("failed"));
    assert!(jobs.run(move |_, _| miss()).await.is_err());
    assert!(jobs.windows.is_some(), "back, even without a still");
    let late = jobs.run(move |_, _| {
        std::thread::sleep(JOB_WITHIN + Duration::from_millis(300));
        miss()
    });
    assert_eq!(late.await.map(|_| ()), Err(StillMiss::No("late")));
    assert!(jobs.windows.is_none(), "the late job has it");
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(jobs.run(move |_, _| miss()).await.is_err());
    assert!(jobs.windows.is_some() && jobs.stuck.is_none());
}

/// An `sq` is no input: it does not end the background hold and is not discarded during a switch.
#[test]
fn an_sq_is_no_input() {
    let sq = afklink_protocol::InputMessage::StillQuery {
        n: 1,
        id: PRIMARY.into(),
    };
    assert_eq!(crate::bg_hold::Trigger::of_input(&sq), None);
    let (cell, _modes) = served();
    assert_eq!(cell.select(LEFT, 1, Instant::now()), Selected::Accepted);
    assert!(cell.switching());
    assert_ne!(cell.input_target(&sq), crate::places::InputTarget::Discard);
}

// ── What keeps a capture open ───────────────────────────────────────────────────────────────────

fn taker(cell: Arc<PlacesCell>, source: &Arc<Fake>) -> Taker {
    let stop = Arc::new(AtomicBool::new(false));
    let captures = Captures::new(source.clone(), stop, cell.clone(), "s1".into());
    Taker {
        cell,
        captures: Arc::new(captures),
    }
}

/// A session driven by hand at any time: no task, no waiting.
pub(crate) struct Hand {
    taker: Taker,
    source: Arc<Fake>,
    t0: Instant,
}

impl Hand {
    fn new(cell: Arc<PlacesCell>, source: Arc<Fake>) -> Self {
        Self {
            taker: taker(cell, &source),
            source,
            t0: Instant::now(),
        }
    }

    /// The tiles of `cell`, whose places are monitors, on a clock that starts at `t0`.
    pub(crate) fn over(cell: Arc<PlacesCell>, t0: Instant) -> Self {
        let source = Fake::new(|| Ok(frame(320, 200, false)));
        Self {
            t0,
            ..Self::new(cell, source)
        }
    }

    /// [`Self::over`] with [`WINDOW`] on screen.
    pub(crate) fn over_a_window(cell: Arc<PlacesCell>, t0: Instant) -> Self {
        Self {
            t0,
            ..Self::new(cell, windowed())
        }
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    /// An `sq` for `id`, handled at `ms`: the still taken and looked at again, or why not.
    pub(crate) fn sq(&self, id: &str, ms: u64) -> Result<(), StillMiss> {
        let ask = StillAsk {
            n: 1,
            id: id.into(),
        };
        self.taker.captures.heard(self.at(ms));
        let windows = &mut *self.source.windows();
        let shot = self.taker.take(&ask, self.at(ms), windows)?;
        self.taker.confirm(&ask, shot, windows).map(|_| ())
    }

    /// The look that comes once a second, at `ms`.
    pub(crate) fn look(&self, ms: u64) {
        let windows = &mut *self.source.windows();
        (self.taker.captures).look(&self.taker.cell, self.at(ms), windows);
    }

    /// The closes handed over have finished.
    fn closed(&self) {
        let t = Instant::now();
        while !(self.taker.captures.list().closing.iter()).all(|job| job.is_done()) {
            assert!(t.elapsed() < WAIT, "a close hangs");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(crate) fn open(&self) -> usize {
        self.taker.captures.list().open.len()
    }

    /// The captures opened so far.
    pub(crate) fn opened(&self) -> usize {
        self.source.captures().len()
    }
}

/// A screen session of two monitors.
fn screens() -> (Hand, Arc<CaptureModeCell>) {
    let (cell, modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    (Hand::new(cell, source), modes)
}

/// A game session whose first slot's window is on screen.
fn game() -> (Hand, Policy) {
    let (cell, _modes, policy) = served_games(game_mode());
    (Hand::new(cell, windowed()), policy)
}

#[test]
fn a_second_sq_uses_the_open_capture() {
    let (h, _policy) = game();
    for ms in [0, 2_000, 4_000] {
        assert_eq!(h.sq(SLOT, ms), Ok(()));
    }
    assert_eq!(h.source.captures().len(), 1);
    assert_eq!(h.source.calls().len(), 3, "a frame read for each");
}

/// Two closed windows of a game both show its launcher: one capture, open while either is asked for.
#[test]
fn two_places_of_one_target_share_a_capture() {
    let (h, _policy) = game();
    *lock(&h.source.windows) = Ok(vec![launcher_window()]);
    assert_eq!((h.sq(SLOT, 0), h.sq(SLOT_2, 1_000)), (Ok(()), Ok(())));
    assert_eq!((h.source.captures().len(), h.open()), (1, 1));
}

/// Looks, a foreign id, a place with no window, a minimized window: nothing opens.
#[test]
fn nothing_opens_without_an_sq_for_a_place_that_can_be_shown() {
    let (h, _policy) = game();
    h.look(0);
    for id in ["mon-00000000", LEFT, SLOT_2] {
        assert_eq!(h.sq(id, 0), Err(StillMiss::No("not offered")), "{id}");
    }
    let mut minimized = game_window(HWND, PID);
    minimized.minimized = true;
    *lock(&h.source.windows) = Ok(vec![minimized]);
    assert_eq!(h.sq(SLOT, 0), Err(StillMiss::No("minimized")));
    assert!(h.source.captures().is_empty());
}

#[test]
fn with_no_sq_in_the_session_for_12_s_everything_closes() {
    let (h, _modes) = screens();
    assert_eq!((h.sq(LEFT, 0), h.sq(PRIMARY, 1_000)), (Ok(()), Ok(())));
    h.look(12_999);
    assert_eq!(h.open(), 2);
    h.look(13_000);
    assert_eq!(h.open(), 0);
    assert!(h.source.captures().iter().all(|c| c.stops()));
}

/// The others still asked for, one target not: its capture alone closes.
#[test]
fn with_no_sq_for_a_target_for_30_s_its_capture_closes() {
    let (h, _modes) = screens();
    assert_eq!(h.sq(LEFT, 0), Ok(()));
    for s in 1..30 {
        assert_eq!(h.sq(PRIMARY, s * 1_000), Ok(()));
    }
    assert_eq!(h.open(), 2);
    h.look(30_000);
    assert_eq!(h.open(), 1);
    let captures = h.source.captures();
    assert!(captures[0].stops() && !captures[1].stopped.load(Ordering::SeqCst));
}

/// Nine places asked for in turn, an answer lost now and then (the viewer waits 10 s for it):
/// nothing closes.
#[test]
fn a_lost_answer_with_nine_places_closes_nothing() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let policy = vec![launcher_game()];
    let games = policy.clone();
    let cell = PlacesCell::new("s1", true, modes)
        .with_games(GamesSource {
            table: Arc::new(WindowTable::new()),
            policy: Arc::new(move || policy.clone()),
            no_game: Arc::new(|| false),
            launch: Arc::new(HelperLaunch::new()),
        })
        .with_stills();
    let monitors: Vec<MonitorFacts> = (0..8u32)
        .map(|i| MonitorFacts {
            id: format!("{i:032x}"),
            number: i + 1,
            x: 1920 * i as i32,
            primary: i == 0,
            ..monitors().remove(0)
        })
        .collect();
    let ids: Vec<String> = (monitors.iter().map(|m| m.id.clone()))
        .chain([SLOT.to_string()])
        .collect();
    let listed = Listed {
        monitors: Ok(monitors),
        games,
    };
    cell.set_list(Ok::<_, String>(listed), Instant::now());
    let source = Fake::new(|| Ok(mapped(104, 84)));
    *lock(&source.windows) = Ok(vec![launcher_window()]);
    *lock(&source.geometry) = Ok(geometry());
    let h = Hand::new(Arc::new(cell), source);
    let mut ms = 0;
    for round in 0..4 {
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(h.sq(id, ms), Ok(()), "{id}");
            // One lost in each round, never the same place's.
            let next = ms + if i == round { 11_200 } else { 1_200 };
            while ms + 1_000 < next {
                ms += 1_000;
                h.look(ms);
            }
            ms = next;
        }
    }
    assert_eq!((h.source.captures().len(), h.open()), (9, 9));
}

/// The game taken off the list, its window still there: the next look closes its capture.
#[test]
fn a_place_withdrawn_closes_its_capture() {
    let (h, policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    lock(&policy).clear();
    h.look(1_000);
    assert_eq!(h.open(), 0);
    assert!(h.source.captures()[0].stops());
}

/// The access changed and changed back between two requests: the frame kept meanwhile is not
/// shown, a new capture is opened. The same between a still and its send: it is not sent.
#[test]
fn an_access_changed_and_back_leaves_no_old_frame() {
    let (h, modes) = screens();
    let there_and_back = move || {
        modes.set(game_mode(), "test: «Только игра» on");
        modes.set(CaptureMode::Monitor, "test: and off again");
    };
    assert_eq!(h.sq(LEFT, 0), Ok(()));
    there_and_back();
    assert_eq!(h.sq(LEFT, 500), Ok(()));
    let captures = h.source.captures();
    assert_eq!((captures.len(), h.open()), (2, 1));
    assert!(captures[0].stops() && !captures[1].stopped.load(Ordering::SeqCst));
    meanwhile(&h.source, move |_| there_and_back());
    assert_eq!(h.sq(LEFT, 1_000), Err(StillMiss::No("changed")));
}

/// The handle another process's: before the still, or by the time its capture is open. The frame
/// is not even read, and the capture closes.
#[test]
fn a_window_of_another_process_closes_its_capture() {
    let source = windowed();
    let stop = Arc::new(AtomicBool::new(false));
    let captures = Captures::new(source.clone(), stop, Arc::new(()), "s1".into());
    let picture = || {
        let windows = &mut *source.windows();
        (captures.picture(windows, &WINDOW, 0, Instant::now())).map(|_| ())
    };
    assert_eq!(picture(), Ok(()));
    *lock(&source.windows) = Ok(vec![game_window(HWND, 12)]);
    assert_eq!(picture(), Err(StillMiss::No("gone")));
    assert!(captures.list().open.is_empty() && source.captures()[0].stops());

    *lock(&source.windows) = Ok(vec![game_window(HWND, PID)]);
    let windows = source.windows.clone();
    *lock(&source.open_hook) = Some(Box::new(move |_| {
        *lock(&windows) = Ok(vec![game_window(HWND, 12)]);
    }));
    assert_eq!(picture(), Err(StillMiss::No("gone")));
    assert!(captures.list().open.is_empty() && source.captures()[1].stops());
    assert_eq!(source.calls().len(), 1, "no frame of it read");
}

#[test]
fn a_capture_whose_thread_ended_is_closed_and_opened_again() {
    let (h, _policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    h.source.captures()[0].ended.store(true, Ordering::SeqCst);
    h.look(1_000);
    assert_eq!(h.open(), 0);
    assert!(h.source.captures()[0].stops());
    assert_eq!(h.sq(SLOT, 2_000), Ok(()));
    assert_eq!(h.source.captures().len(), 2);
}

/// The window with its menu gone: the client area starts higher, every size as it was.
fn no_menu() -> WindowGeometry {
    WindowGeometry {
        client: rect(502, 312, 602, 362),
        ..geometry()
    }
}

/// The menu gone from a window that sends no frame after it: the kept frame still shows the menu
/// where the client area is now. `no` with no pixel read, and the next `sq` has a fresh frame.
#[test]
fn a_frame_kept_with_another_crop_is_no_and_closes() {
    let (h, _policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    *lock(&h.source.geometry) = Ok(no_menu());
    assert_eq!(h.sq(SLOT, 2_000), Err(StillMiss::No("crop unknown")));
    assert_eq!((h.open(), h.source.pixels()), (0, 1));
    assert!(h.source.captures()[0].stops());
    assert_eq!(h.sq(SLOT, 4_000), Ok(()));
    // Two frames after another change, and the capture stays.
    *lock(&h.source.geometry) = Ok(geometry());
    h.source.captures()[1].frame_came();
    h.source.captures()[1].frame_came();
    assert_eq!(h.sq(SLOT, 6_000), Ok(()));
    assert_eq!((h.source.captures().len(), h.open()), (2, 1));
}

/// A frame drawn with the menu and handled once it is gone has the newer crop: `no`, no pixel
/// read, closed. The first frame too, against the geometry from before the capture opened.
#[test]
fn a_frame_that_came_as_the_window_changed_is_never_shown() {
    let (h, _policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    *lock(&h.source.geometry) = Ok(no_menu());
    h.source.captures()[0].frame_came();
    assert_eq!(h.sq(SLOT, 2_000), Err(StillMiss::No("crop unknown")));
    assert_eq!((h.open(), h.source.pixels()), (0, 1));
    assert_eq!(h.sq(SLOT, 4_000), Ok(()));
    assert_eq!((h.source.captures().len(), h.open()), (2, 1), "a fresh one");

    let source = windowed();
    meanwhile_opening(&source, |s| *lock(&s.geometry) = Ok(no_menu()));
    assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    assert_eq!((source.captures().len(), source.pixels()), (1, 0));
}

/// A window that moves with every frame it sends, and between a frame and the still: a picture
/// each time, from one capture.
#[test]
fn a_window_being_moved_keeps_its_capture() {
    let (h, _policy) = game();
    for i in 0..5 {
        let by = i as i32 * 10;
        assert_eq!(h.sq(SLOT, i * 2_000), Ok(()));
        for step in 1..=3 {
            *lock(&h.source.geometry) = Ok(moved(by + step));
            h.source.captures()[0].frame_came();
        }
        *lock(&h.source.geometry) = Ok(moved(by + 4));
    }
    assert_eq!((h.source.captures().len(), h.open()), (1, 1));
    assert_eq!(h.source.pixels(), 5);
}

/// What a move leaves alike, and what is no move: a size, the client area's place in the window,
/// a DPI, and each of a stretched window's own rectangles.
#[test]
fn only_a_move_leaves_a_geometry_the_same() {
    let by = |r: ScreenRect, by: i32| rect(r.left + by, r.top + by, r.right + by, r.bottom + by);
    let own = OwnRects {
        window_px: rect(493, 300, 611, 391),
        window: rect(246, 150, 305, 195),
        client: rect(251, 166, 301, 191),
    };
    let stretched = WindowGeometry {
        own: Some(own),
        ..geometry()
    };
    let away = WindowGeometry {
        own: Some(OwnRects {
            window_px: by(own.window_px, 40),
            window: by(own.window, 20),
            client: by(own.client, 20),
        }),
        ..moved(40)
    };
    assert!(geometry().same_but_moved(&moved(-700)));
    assert!(stretched.same_but_moved(&away));
    let with = |change: fn(&mut WindowGeometry, &mut OwnRects)| {
        let (mut g, mut o) = (away, away.own.expect("set above"));
        change(&mut g, &mut o);
        WindowGeometry { own: Some(o), ..g }
    };
    for other in [
        geometry(),
        with(|g, _| g.bounds.right += 1),
        with(|g, _| g.client.bottom += 1),
        with(|g, _| g.dpi.monitor += 96),
        with(|_, o| o.window_px.left -= 1),
        with(|_, o| o.window.bottom += 1),
        with(|_, o| o.client.left += 1),
        with(|_, o| (o.client.top, o.client.bottom) = (o.client.top - 1, o.client.bottom - 1)),
    ] {
        assert!(!stretched.same_but_moved(&other), "{other:?}");
    }
    // Not stretched: the client area's place is the one Windows reports.
    assert!(!geometry().same_but_moved(&no_menu()));
}

/// A window of a client area of `n` own pixels in a standard frame (8, `top`, 8 and 8 around it) at
/// own `x`,`y`, stretched by `dpi / 96`, as Windows reads it: origins and sizes times the scale,
/// each rounded half up, DWM's bounds inset by 7 own pixels but at the top.
fn stretched(dpi: u32, (x, y): (i32, i32), n: (i32, i32), top: i32) -> WindowGeometry {
    let px = |own: i32| (f64::from(own) * f64::from(dpi) / 96.0 + 0.5).floor() as i32;
    let at = |x, y, w, h| rect(x, y, x + w, y + h);
    let (w, h) = (n.0 + 16, n.1 + top + 8);
    let window_px = at(px(x), px(y), px(w), px(h));
    let side = px(7);
    WindowGeometry {
        bounds: rect(
            window_px.left + side,
            window_px.top,
            window_px.right - side,
            window_px.bottom - side,
        ),
        client: at(px(x + 8), px(y + top), px(n.0), px(n.1)),
        dpi: WindowDpi {
            awareness: crate::game::DpiAwareness::Unaware,
            window: 96,
            monitor: dpi,
        },
        own: Some(OwnRects {
            window_px,
            window: at(x, y, w, h),
            client: at(x + 8, y + top, n.0, n.1),
        }),
    }
}

/// The frame of `then` kept, settled, and the window `now`.
fn kept_of(then: &WindowGeometry, now: &WindowGeometry) -> Result<(), FrameMiss> {
    let size = (then.bounds.width() as u32, then.bounds.height() as u32);
    let facts = Settling::new(Some(*then)).frame(size, Ok(*then));
    assert!(facts.settled && facts.crop.is_some(), "{facts:?}");
    shows(&facts, now)
}

/// A stretched window moved by one of its own pixels, measured at 150 %: Windows reports the client
/// area at row 47 of the bounds, then at 46. The frame is the same, and so is the window.
#[test]
fn a_stretched_window_moved_is_the_same_window() {
    let at_200 = stretched(144, (200, 200), (400, 300), 31);
    let at_201 = stretched(144, (200, 201), (400, 300), 31);
    // As measured.
    assert_eq!(at_200.bounds, rect(311, 300, 913, 798));
    assert_eq!(at_200.client, rect(312, 347, 912, 797));
    assert_eq!(at_201.bounds, rect(311, 302, 913, 800));
    assert_eq!(at_201.client, rect(312, 348, 912, 798));
    assert!(at_200.same_but_moved(&at_201));
    assert_eq!(kept_of(&at_200, &at_201), Ok(()));
    assert_eq!(kept_of(&at_201, &at_200), Ok(()));
    let crop = |g| client_crop(602, 498, g).map(|plan| plan.crop);
    assert_eq!(crop(&at_200), crop(&at_201));

    for dpi in [120, 144, 168, 192, 216, 240] {
        for n in (400..408).map(|w| (w, w - 100)) {
            let then = stretched(dpi, (200, 200), n, 31);
            for to in (200..208).flat_map(|x| (200..208).map(move |y| (x, y))) {
                let now = stretched(dpi, to, n, 31);
                assert_eq!(kept_of(&then, &now), Ok(()), "{dpi} dpi, {n:?}, at {to:?}");
            }
        }
    }

    // At a scale of the owner's own (100 DPI) the crops themselves differ from place to place, the
    // frame does not.
    let then = stretched(100, (200, 200), (415, 318), 23);
    let now = stretched(100, (204, 204), (415, 318), 23);
    let size = (then.bounds.width() as u32, then.bounds.height() as u32);
    let crop = |g| client_crop(size.0, size.1, g).map(|plan| plan.crop.h);
    assert_eq!((crop(&then), crop(&now)), (Ok(330), Ok(328)));
    assert_eq!(kept_of(&then, &now), Ok(()));
}

/// The menu of a stretched window goes, its outer size as it was: the kept frame is not shown,
/// wherever the window is by then.
#[test]
fn a_stretched_windows_menu_gone_is_no() {
    let menu = stretched(144, (200, 200), (400, 300), 51);
    for y in 200..204 {
        let gone = stretched(144, (200, y), (400, 320), 31);
        assert_eq!(gone.bounds.height(), menu.bounds.height());
        assert!(!menu.same_but_moved(&gone));
        assert!(matches!(kept_of(&menu, &gone), Err(FrameMiss::Close(..))));
    }
    // Every size as it was, the client area alone higher.
    let mut higher = menu;
    let own = higher.own.as_mut().expect("stretched");
    (own.client.top, own.client.bottom) = (own.client.top - 20, own.client.bottom - 20);
    assert!(matches!(kept_of(&menu, &higher), Err(FrameMiss::Close(..))));
}

#[test]
fn a_frame_is_settled_at_the_second_same_reading() {
    let mut settling = Settling::new(Some(geometry()));
    let mut settled = |read| settling.frame((104, 84), read).settled;
    assert!(settled(Ok(geometry())));
    assert!(!settled(Ok(no_menu())), "the window changed");
    assert!(settled(Ok(no_menu())));
    assert!(!settled(Err("no bounds".into())), "nothing known of it");
    assert!(settled(Ok(no_menu())));
    assert!(!settled(Ok(geometry())), "changed back");
    assert!(settled(Ok(moved(300))), "only moved");
}

/// A window whose crop cannot be worked out, `sq` after `sq`: `no` each time from one capture, so
/// its border does not flash. Once the window changes, a new one.
#[test]
fn a_window_that_can_never_be_cropped_keeps_its_capture() {
    let (h, _policy) = game();
    let outside = |x| WindowGeometry {
        client: rect(x, 900, x + 100, 950),
        ..geometry()
    };
    *lock(&h.source.geometry) = Ok(outside(900));
    for ms in [0, 2_000, 4_000, 6_000] {
        assert_eq!(h.sq(SLOT, ms), Err(StillMiss::No("crop unknown")));
    }
    assert_eq!((h.source.captures().len(), h.open()), (1, 1));
    *lock(&h.source.geometry) = Ok(outside(1_000));
    assert_eq!(h.sq(SLOT, 8_000), Err(StillMiss::No("crop unknown")));
    assert_eq!(h.open(), 0);
    assert_eq!(h.source.pixels(), 0);
}

/// Minimized, then restored with no new frame: what was kept from before is not shown as fresh.
/// Nothing opens while it is minimized.
#[test]
fn a_minimized_window_closes_its_capture() {
    let (h, _policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    let mut minimized = game_window(HWND, PID);
    minimized.minimized = true;
    *lock(&h.source.windows) = Ok(vec![minimized]);
    for ms in [2_000, 4_000] {
        assert_eq!(h.sq(SLOT, ms), Err(StillMiss::No("minimized")));
        assert_eq!((h.source.captures().len(), h.open()), (1, 0));
    }
    *lock(&h.source.windows) = Ok(vec![game_window(HWND, PID)]);
    assert_eq!(h.sq(SLOT, 6_000), Ok(()));
    assert_eq!(h.source.captures().len(), 2, "a fresh one");
}

/// The lock screen or a UAC prompt, seen before the still or before its send, then gone: a new
/// capture, and nothing opens meanwhile. A monitor's and a window's alike.
#[test]
fn a_protected_screen_closes_the_capture() {
    let (window, _policy) = game();
    let (screen, _modes) = screens();
    for (h, id) in [(window, SLOT), (screen, LEFT)] {
        assert_eq!(h.sq(id, 0), Ok(()));
        *lock(&h.source.desktop) = Err("test: the lock screen");
        for ms in [2_000, 4_000] {
            assert_eq!(h.sq(id, ms), Err(StillMiss::No("protected")));
            assert_eq!((h.source.captures().len(), h.open()), (1, 0));
        }
        *lock(&h.source.desktop) = Ok(());
        assert_eq!(h.sq(id, 6_000), Ok(()));
        assert_eq!(h.source.captures().len(), 2, "a fresh one");
        h.closed();
        meanwhile(&h.source, |s| {
            *lock(&s.desktop) = Err("test: the lock screen")
        });
        assert_eq!(h.sq(id, 8_000), Err(StillMiss::No("protected")));
        assert_eq!(h.open(), 0, "seen before the send");
    }
}

// ── A switch, and the captures beside the session's own ──────────────────────────────────────────

/// A screen session with the launcher game's places, its window and [`OTHER`] on screen.
fn everything() -> (Hand, Policy) {
    let (cell, _modes, policy) = served_games(CaptureMode::Monitor);
    let h = Hand::new(cell, windowed());
    *lock(&h.source.windows) = Ok(vec![game_window(HWND, PID), other_window()]);
    (h, policy)
}

const OTHER: usize = 0x200;

/// A window of no game's.
fn other_window() -> WindowInfo {
    WindowInfo {
        class: "Notepad".into(),
        exe_name: "notepad.exe".into(),
        exe_path: Some(Ok(r"C:\Windows\notepad.exe".into())),
        ..game_window(OTHER, PID)
    }
}

/// Each kind of place left, the primary under its own name to the session: the capture opened
/// while it was on screen, and one from before, closes once the session's has stopped — not before —
/// and the next `sq` opens a new one. The other places' captures stay.
#[test]
fn a_place_left_closes_the_captures_opened_before() {
    for (left, to) in [
        (PRIMARY, LEFT),
        (LEFT, PRIMARY),
        (SLOT, LEFT),
        ("a picked window", LEFT),
    ] {
        for opened_before in [false, true] {
            let (h, _policy) = everything();
            let cell = &h.taker.cell;
            let id = match left {
                "a picked window" => handed(cell, &[OTHER], h.at(0)).remove(0),
                _ => left.to_string(),
            };
            h.look(0);
            if id != PRIMARY {
                switched(cell, &id, h.at(10));
            }
            if opened_before {
                switched(cell, SLOT_2, h.at(20));
                assert_eq!(h.sq(&id, 100), Ok(()), "{left}");
                switched(cell, &id, h.at(200));
            } else {
                assert_eq!(h.sq(&id, 300), Ok(()), "{left}");
            }
            let accepted = cell.select(to, 2, h.at(1_000));
            assert_eq!(accepted, Selected::Accepted);
            h.look(1_010);
            assert_eq!(h.open(), 1, "{left}: the session's has not stopped");
            arrived(cell, h.at(1_100));
            h.taker.captures.prune(h.at(1_110), None);
            assert_eq!(h.open(), 0, "{left}");
            assert!(h.source.captures()[0].stops());
            assert_eq!(h.sq(&id, 1_500), Ok(()), "{left}");
            h.look(2_500);
            assert_eq!((h.source.captures().len(), h.open()), (2, 1), "{left}");
        }
    }
}

/// The session stays on a place: its capture is opened, served and kept like any other — a PC the
/// viewer keeps in the background is asked for the place it is on.
#[test]
fn the_active_places_capture_is_kept() {
    let (h, _policy) = everything();
    for id in [PRIMARY, LEFT, SLOT] {
        if id != PRIMARY {
            switched(&h.taker.cell, id, h.at(0));
        }
        let before = h.source.captures().len();
        for ms in [500, 1_000, 6_000, 11_000] {
            assert_eq!(h.sq(id, ms), Ok(()), "{id}");
            h.look(ms + 100);
        }
        assert_eq!(h.source.captures().len(), before + 1, "{id}");
        h.taker
            .captures
            .close(&target(&h, id), "test: the next one");
        h.closed();
    }
}

fn target(h: &Hand, id: &str) -> StillTarget {
    (h.taker.cell.still_target(id, &mut *h.source.windows())).expect("offered")
}

/// While a switch is under way nothing opens of the place left or entered, and nothing closes: an
/// open capture still answers, and a third place opens as ever.
#[test]
fn nothing_opens_of_the_places_of_a_switch_under_way() {
    let (h, _policy) = everything();
    let cell = &h.taker.cell;
    let switching = Err(StillMiss::No("switching"));
    let tried = Arc::new(AtomicU64::new(0));
    let counted = tried.clone();
    *lock(&h.source.open_hook) = Some(Box::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    let accepted = cell.select(SLOT, 1, h.at(100));
    assert_eq!(accepted, Selected::Accepted);
    assert_eq!(h.sq(PRIMARY, 200), switching, "left");
    assert_eq!(h.sq(SLOT, 300), Ok(()), "open already");
    assert_eq!(h.sq(LEFT, 400), Ok(()), "neither");
    arrived(cell, h.at(500));
    assert_eq!(h.sq(PRIMARY, 600), Ok(()));
    let accepted = cell.select(LEFT, 2, h.at(700));
    assert_eq!(accepted, Selected::Accepted);
    h.taker.captures.close(&target(&h, LEFT), "test: none open");
    assert_eq!(h.sq(LEFT, 800), switching, "entered");
    let opened = h.source.captures().len() as u64;
    assert_eq!(tried.load(Ordering::SeqCst), opened, "no device is made");
}

/// A switch that begins while a capture is being opened: it does not start, or is closed at once.
#[test]
fn a_capture_opened_as_a_switch_begins_is_never_used() {
    for started in [false, true] {
        let (h, _policy) = everything();
        let (cell, at) = (h.taker.cell.clone(), h.at(100));
        let hook = match started {
            false => &h.source.open_hook,
            true => &h.source.start_hook,
        };
        *lock(hook) = Some(Box::new(move |_| {
            cell.select(LEFT, 1, at);
        }));
        assert_eq!(h.sq(LEFT, 0), Err(StillMiss::No("switching")));
        assert_eq!(h.open(), 0);
        let captures = h.source.captures();
        assert_eq!(captures.len(), usize::from(started));
        assert!(captures.iter().all(|c| c.stops()));
        assert!(h.source.calls().is_empty(), "no frame of it asked for");
    }
}

/// A picked window leaves the list while the session is on it. Its capture closes even where the
/// window is still there, as a game's place now.
#[test]
fn a_window_that_became_a_games_place_closes_its_capture() {
    let (h, _policy) = everything();
    let cell = &h.taker.cell;
    let token = handed(cell, &[HWND], h.at(0)).remove(0);
    switched(cell, &token, h.at(10));
    assert_eq!(h.sq(SLOT, 500), Ok(()), "the same window");
    assert_eq!(target(&h, SLOT), WINDOW);
    handed(cell, &[HWND], h.at(5_000));
    assert!(cell.switching(), "the pick left the list");
    assert_eq!(h.sq(SLOT, 5_010), Ok(()), "open already");
    arrived(cell, h.at(5_100));
    h.look(5_200);
    assert_eq!(h.open(), 0);
    assert_eq!(h.sq(SLOT, 5_500), Ok(()));
    assert_eq!(h.source.captures().len(), 2);
}

/// Another monitor becomes the primary: the session follows, and the capture of the monitor that
/// was the primary closes, not the one of the monitor that is.
#[test]
fn another_primary_closes_the_capture_of_the_old_one() {
    let (h, _modes) = screens();
    let cell = &h.taker.cell;
    assert_eq!(h.sq(PRIMARY, 0), Ok(()));
    assert_eq!(h.sq(LEFT, 500), Ok(()));
    let mut now = monitors();
    for m in &mut now {
        m.primary = !m.primary;
    }
    cell.set_list(Ok(now), h.at(1_000));
    assert!(cell.switching());
    arrived(cell, h.at(1_100));
    h.look(1_200);
    assert_eq!(h.open(), 1);
    let captures = h.source.captures();
    assert!(captures[0].stops() && !captures[1].stopped.load(Ordering::SeqCst));
}

/// The capture of the place selected did not start: only the one of the place left had stopped.
#[test]
fn a_failed_start_closes_the_capture_of_the_place_left_only() {
    let (h, _modes) = screens();
    let cell = &h.taker.cell;
    assert_eq!(h.sq(PRIMARY, 0), Ok(()));
    assert_eq!(h.sq(LEFT, 500), Ok(()));
    let accepted = cell.select(LEFT, 1, h.at(1_000));
    assert_eq!(accepted, Selected::Accepted);
    cell.capture_stopped(cell.generation() - 1, h.at(1_050));
    cell.capture_start_failed(cell.generation(), "test", h.at(1_100));
    h.look(1_200);
    assert_eq!(h.open(), 1);
    assert!(h.source.captures()[0].stops());
}

/// The capture for a monitor that is not connected ran on the primary: its stop closes the
/// primary's.
#[test]
fn a_capture_that_fell_back_closes_the_primarys() {
    let (h, _modes) = screens();
    let cell = &h.taker.cell;
    switched(cell, LEFT, h.at(10));
    cell.capture_fell_back(cell.generation(), true, h.at(100));
    assert!(cell.switching(), "to the primary");
    h.closed();
    assert_eq!(h.sq(PRIMARY, 150), Err(StillMiss::No("switching")));
    let crossed = |ms| {
        cell.capture_stopped(cell.generation() - 1, h.at(ms));
        cell.crossed().stopped
    };
    let primary = StillTarget::Monitor(PRIMARY.into());
    assert!(crossed(200).contains(&(primary, h.at(200))));
}

/// A whole switch away while a capture of the place left is being opened: an `sq` from before it
/// starts none, or none that is kept.
#[test]
fn an_sq_from_before_the_place_was_left_opens_nothing_after() {
    for started in [false, true] {
        let (h, _policy) = everything();
        let (cell, at) = (h.taker.cell.clone(), h.at(100));
        let hook = match started {
            false => &h.source.open_hook,
            true => &h.source.start_hook,
        };
        *lock(hook) = Some(Box::new(move |_| switched(&cell, LEFT, at)));
        assert_eq!(h.sq(PRIMARY, 0), Err(StillMiss::No("switching")));
        assert_eq!((h.opened(), h.open()), (usize::from(started), 0));
        assert!(h.source.captures().iter().all(|c| c.stops()));
        *lock(hook) = None;
        assert_eq!(h.sq(PRIMARY, 200), Ok(()));
    }
}

/// A PC's log, replayed on its own times: the tiles asked for all along, a game's opened while
/// another window was on screen, then the game on screen (s=4), then the monitor that is not the
/// primary (s=5). The game's tile went on with the frame it had; now it gets a capture of its own.
#[test]
fn a_games_tile_goes_on_after_the_game_was_on_screen() {
    let h = Hand::new(served().0, windowed());
    *lock(&h.source.windows) = Ok(vec![game_window(HWND, PID), other_window()]);
    let cell = &h.taker.cell;
    let tokens = handed(cell, &[OTHER, HWND], h.at(0));
    let (other, game) = (tokens[0].as_str(), tokens[1].as_str());
    let of_game = || {
        let all = h.source.captures().into_iter();
        all.filter(|c| c.target == WINDOW).collect::<Vec<_>>()
    };
    // An `sq` every two seconds, for the tiles in turn, the places looked at in between.
    let asked = |tiles: &[&str], from: u64, to: u64| {
        for (ms, id) in (from..to).step_by(2_000).zip(tiles.iter().cycle()) {
            assert_eq!(h.sq(id, ms), Ok(()), "{ms}");
            h.look(ms + 1_000);
        }
    };
    let select = |id: &str, s: u32, at: u64, stopped: u64, ended: u64| {
        assert_eq!(cell.select(id, s, h.at(at)), Selected::Accepted);
        cell.capture_stopped(cell.generation() - 1, h.at(stopped));
        cell.first_frame(cell.generation(), h.at(ended - 10));
        assert!(!cell.keyframe_encoded(cell.generation(), true, h.at(ended)));
    };
    asked(&[LEFT], 2_669, 11_000);
    select(other, 1, 12_462, 12_470, 12_540);
    asked(&[PRIMARY, LEFT], 14_488, 70_000);
    select(game, 2, 71_924, 71_931, 72_017);
    asked(&[other, LEFT, PRIMARY], 73_984, 132_000);
    select(other, 3, 133_083, 133_090, 133_194);
    asked(&[game, LEFT, PRIMARY], 135_381, 175_000);
    select(game, 4, 176_382, 176_384, 176_467);
    asked(&[other, LEFT, PRIMARY], 178_445, 198_000);
    assert_eq!(of_game().len(), 1);
    assert!(!of_game()[0].stopped.load(Ordering::SeqCst));
    select(LEFT, 5, 199_797, 199_806, 199_873);
    assert_eq!(h.sq(game, 200_500), Ok(()));
    asked(&[other, PRIMARY, game], 202_000, 216_000);
    let captures = of_game();
    assert_eq!(captures.len(), 2);
    assert!(captures[0].stops() && !captures[1].stopped.load(Ordering::SeqCst));
}

/// A tile asked for with no new frame for 5 s is said once, its next frame once, and a close says
/// how many frames there were. Nothing is closed for it.
#[test]
fn a_freeze_is_said_once_and_closes_nothing() {
    let log = crate::places::tests::logged(|| {
        let (h, _modes) = screens();
        for ms in [0, 4_000, 6_000, 8_000, 10_000] {
            assert_eq!(h.sq(LEFT, ms), Ok(()));
        }
        assert_eq!((h.source.captures().len(), h.open()), (1, 1));
        h.source.captures()[0].frame_came();
        h.look(10_500);
        h.look(10_600);
        h.taker.captures.close_all();
    });
    for said in [
        "has had no new frame",
        "gets frames again",
        "why=\"the session ended\" frames=2 last_ms_ago=Some(",
    ] {
        assert_eq!(log.matches(said).count(), 1, "{said:?}:\n{log}");
    }
}

/// While a capture is being opened, before it asks for leave to start.
fn meanwhile_opening(source: &Arc<Fake>, change: impl Fn(&Fake) + Send + Sync + 'static) {
    let weak = Arc::downgrade(source);
    *lock(&source.open_hook) = Some(Box::new(move |_| {
        change(&weak.upgrade().expect("the source"));
    }));
}

/// Between the first look and the start of the capture (its device takes seconds to make) the
/// access changes, the session ends or the time runs out: it does not start.
#[test]
fn a_capture_does_not_start_once_it_is_too_late() {
    let (h, modes) = screens();
    meanwhile_opening(&h.source, move |_| {
        modes.set(game_mode(), "test: «Только игра» on");
    });
    assert_eq!(h.sq(LEFT, 0), Err(StillMiss::No("changed")));

    let (ending, _modes) = screens();
    let stop = ending.taker.captures.stop.clone();
    meanwhile_opening(&ending.source, move |_| stop.store(true, Ordering::SeqCst));
    assert_eq!(ending.sq(LEFT, 0), Err(StillMiss::Stopping));

    let (mut late, _modes) = screens();
    // Most of the still's time is gone already.
    late.t0 = Instant::now() - (STILL_WITHIN - Duration::from_millis(100));
    let at = late.t0 + STILL_WITHIN;
    meanwhile_opening(&late.source, move |_| {
        std::thread::sleep(at.saturating_duration_since(Instant::now()));
    });
    assert_eq!(late.sq(LEFT, 0), Err(StillMiss::No("failed")));
    for h in [h, ending, late] {
        assert_eq!((h.source.captures().len(), h.open()), (0, 0));
    }
}

/// The access changed, even there and back, just as the capture started: closed at once, no frame
/// of it asked for.
#[test]
fn a_capture_started_as_the_access_changed_is_never_used() {
    let (h, modes) = screens();
    *lock(&h.source.start_hook) = Some(Box::new(move |_| {
        modes.set(game_mode(), "test: «Только игра» on");
        modes.set(CaptureMode::Monitor, "test: and off again");
    }));
    assert_eq!(h.sq(LEFT, 0), Err(StillMiss::No("changed")));
    assert_eq!(h.open(), 0);
    assert!(h.source.captures()[0].stops());
    assert!(h.source.calls().is_empty());
}

/// The access changed after the second look had compared it: the still is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_access_changed_after_the_second_look_is_no() {
    let (cell, modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut asked = 0;
    // The desktop is asked about in the first look and, last of all, in the second.
    *lock(&source.desktop_hook) = Some(Box::new(move || {
        asked += 1;
        if asked == 2 {
            modes.set(game_mode(), "test: «Только игра» on");
            modes.set(CaptureMode::Monitor, "test: and off again");
        }
    }));
    let mut r = run(&cell, source.clone());
    assert!(!still_came(&mut r, 1, LEFT).await);
    assert_eq!(source.pixels(), 1, "it was taken");
    assert!(still_came(&mut r, 2, LEFT).await);
}

/// Closes that hang: two, and no more captures open, however often the viewer asks. An open one
/// still serves. Once they finish, captures open again.
#[test]
fn hung_closes_stop_new_captures() {
    let (h, _modes) = screens();
    assert_eq!(h.sq(PRIMARY, 0), Ok(()));
    h.source.stuck_stop.store(true, Ordering::SeqCst);
    for i in 1..=10u64 {
        let expected = match i {
            1 | 2 => Ok(()),
            _ => Err(StillMiss::No("closing")),
        };
        assert_eq!(h.sq(LEFT, i * 1_000), expected, "ask {i}");
        for c in &h.source.captures()[1..] {
            c.ended.store(true, Ordering::SeqCst);
        }
        assert_eq!(h.sq(PRIMARY, i * 1_000), Ok(()), "ask {i}");
    }
    assert_eq!(h.source.captures().len(), 3);
    h.source.stuck_stop.store(false, Ordering::SeqCst);
    h.closed();
    assert_eq!(h.sq(LEFT, 11_000), Ok(()));
}

/// The device lost under a still window: its capture is closed, not asked for ever.
#[test]
fn a_frame_that_cannot_be_read_back_closes_its_capture() {
    let (h, _policy) = game();
    h.source.lost.store(true, Ordering::SeqCst);
    assert_eq!(h.sq(SLOT, 0), Err(StillMiss::No("failed")));
    assert_eq!(h.open(), 0);
    h.source.lost.store(false, Ordering::SeqCst);
    assert_eq!(h.sq(SLOT, 2_000), Ok(()));
    assert_eq!(h.source.captures().len(), 2);
}

/// The first frame not there in time: `no`, and the capture is there for the next `sq`.
#[test]
fn a_slow_first_frame_is_no_and_keeps_the_capture() {
    let (h, _policy) = game();
    let mut slow = true;
    *lock(&h.source.answer) = Box::new(move || match std::mem::take(&mut slow) {
        true => Err(StillMiss::No("failed")),
        false => Ok(mapped(104, 84)),
    });
    assert_eq!(h.sq(SLOT, 0), Err(StillMiss::No("failed")));
    assert_eq!(h.sq(SLOT, 2_000), Ok(()));
    assert_eq!((h.source.captures().len(), h.open()), (1, 1));
}

/// The session over while a capture is being opened: it is stopped, and nothing opens after.
#[test]
fn a_capture_opened_as_the_session_ends_is_stopped() {
    let (h, _modes) = screens();
    let captures = h.taker.captures.clone();
    *lock(&h.source.open_hook) = Some(Box::new(move |_| captures.close_all()));
    assert_eq!(h.sq(LEFT, 0), Err(StillMiss::Stopping));
    assert_eq!(h.open(), 0);
    assert!(h.source.captures()[0].stops());
}

/// `stop` while a job is stuck in a capture: the captures close and the task ends all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sessions_end_closes_the_captures_while_a_job_is_stuck() {
    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&cell, source.clone());
    assert!(still_came(&mut r, 1, PRIMARY).await);
    let (stuck_tx, mut stuck) = mpsc::unbounded_channel();
    let (free, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    *lock(&source.hook) = Some(Box::new(move |_| {
        let _ = stuck_tx.send(());
        let _ = lock(&held).recv();
    }));
    assert!(r.gate.ask(2, LEFT.into()));
    stuck.recv().await.expect("the job is in the capture");
    r.stop.store(true, Ordering::SeqCst);
    tokio::time::timeout(JOB_WITHIN / 2, &mut r.task)
        .await
        .expect("the task does not wait for the job")
        .unwrap();
    let captures = source.captures();
    assert_eq!(captures.len(), 2);
    assert!(captures.iter().all(|c| c.stops()));
    drop(free);
}

/// Without any `sq`, through the task's own watch: a change of access closes the captures at once,
/// a place withdrawn by the look that is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_watch_closes_what_no_sq_comes_for() {
    let (cell, modes) = served();
    let source = Fake::new(|| Ok(frame(320, 200, false)));
    let mut r = run(&cell, source.clone());
    assert!(still_came(&mut r, 1, LEFT).await);
    modes.set(game_mode(), "test: «Только игра» on");
    assert!(source.captures()[0].stops());

    let (h, policy) = game();
    assert_eq!(h.sq(SLOT, 0), Ok(()));
    lock(&policy).clear();
    h.taker.captures.list().looked = h.t0 - LOOK_EVERY;
    let (captures, cell) = (h.taker.captures.clone(), h.taker.cell.clone());
    let watch = tokio::spawn(async move { captures.watch(&cell).await });
    assert!(h.source.captures()[0].stops());
    watch.abort();
}
