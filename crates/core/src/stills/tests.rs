//! The stills driven without Windows: the JPEG and its bound, the one-outstanding gate, the gap,
//! exactly one answer per request taken, `stop`, a place that leaves the session between the
//! capture and the send, a late capture — each of the model's negative cases by name, against a
//! scripted [`StillSource`].

use std::sync::Mutex;

use afklink_protocol::{STILL_CHUNKS_MAX, STILL_CHUNK_CHARS};

use super::*;
use crate::config::LauncherBinding;
use crate::game::fakes::{binding, game_window, ScriptedSource, Windows};
use crate::game::{
    CaptureMode, CaptureModeCell, GameBinding, HelperLaunch, OtherWindow, OtherWindows, ScreenRect,
    WindowDpi, WindowGeometry, WindowInfo, WindowTable,
};
use crate::game_access::{GameShown, ListedGame};
use crate::places::{GamesSource, Listed, MonitorFacts};
use crate::secure_desktop::{ordinary, SecureDesktop};
use crate::sync::lock;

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

/// A scripted source: what each capture returns, when it was made and of what; an optional hook run
/// inside it (to flip the world meanwhile); the PC's windows and their geometry; whether the
/// desktop is the ordinary one.
struct Fake {
    answer: Mutex<Answer>,
    calls: Mutex<Vec<(Instant, StillTarget)>>,
    hook: Mutex<Option<Hook>>,
    windows: Windows,
    geometry: Arc<Mutex<Result<WindowGeometry, String>>>,
    desktop: Mutex<Result<(), &'static str>>,
}

impl Fake {
    fn new(answer: impl FnMut() -> Result<Frame, StillMiss> + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(Box::new(answer)),
            calls: Mutex::new(Vec::new()),
            hook: Mutex::new(None),
            windows: Arc::new(Mutex::new(Ok(Vec::new()))),
            geometry: Arc::new(Mutex::new(Err("no window".into()))),
            desktop: Mutex::new(Ok(())),
        })
    }

    fn calls(&self) -> Vec<(Instant, StillTarget)> {
        lock(&self.calls).clone()
    }

    fn capture(&self, target: StillTarget) -> Result<Frame, StillMiss> {
        lock(&self.calls).push((Instant::now(), target.clone()));
        if let Some(hook) = lock(&self.hook).as_ref() {
            hook(&target);
        }
        (lock(&self.answer))()
    }
}

impl StillSource for Fake {
    fn windows(&self) -> Box<dyn WindowSource> {
        let mut source = ScriptedSource::new(self.windows.clone());
        source.geometry = self.geometry.clone();
        Box::new(source)
    }

    fn window_frame(
        &self,
        hwnd: usize,
        _deadline: Instant,
        _stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss> {
        self.capture(StillTarget::Window { hwnd, pid: PID })
    }

    fn monitor_frame(
        &self,
        id: &str,
        _deadline: Instant,
        _stop: &Arc<AtomicBool>,
    ) -> Result<Frame, StillMiss> {
        self.capture(StillTarget::Monitor(id.into()))
    }

    fn ordinary_desktop(&self) -> Result<(), &'static str> {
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
    assert!(source.calls().is_empty());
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
    assert!(source.calls().is_empty());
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

// ── What a picture may be (`picture`) ───────────────────────────────────────────────────────────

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

fn shot(source: &Fake, target: &StillTarget, stop: &Arc<AtomicBool>) -> Result<Frame, StillMiss> {
    let deadline = Instant::now() + STILL_WITHIN;
    picture(source, &mut *source.windows(), target, deadline, stop)
}

/// Why `target` has no picture; panics when it has one.
fn miss(source: &Fake, target: &StillTarget) -> StillMiss {
    match shot(source, target, &Arc::new(AtomicBool::new(false))) {
        Err(why) => why,
        Ok(f) => panic!("a picture of {}x{}", f.width, f.height),
    }
}

/// During the capture, `change` happens to the PC.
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
        *lock(&source.desktop) = ordinary(state, now);
        for target in [WINDOW, StillTarget::Monitor(PRIMARY.into())] {
            assert_eq!(miss(&source, &target), StillMiss::No("protected"));
        }
    }
    assert!(source.calls().is_empty());
    locked.observe(now, 1, None);
    *lock(&source.desktop) = ordinary(Some(&locked), now);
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
    assert!(source.calls().is_empty());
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

/// The window moved, resized or unreadable between the two looks at it: `crop unknown`.
#[test]
fn a_window_changed_during_the_capture_is_crop_unknown() {
    let moved = WindowGeometry {
        bounds: rect(501, 300, 605, 384),
        client: rect(503, 332, 603, 382),
        ..geometry()
    };
    let title_bar_gone = WindowGeometry {
        client: geometry().bounds,
        ..geometry()
    };
    for after in [Ok(moved), Ok(title_bar_gone), Err("gone".to_string())] {
        let source = windowed();
        meanwhile(&source, move |s| *lock(&s.geometry) = after.clone());
        assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    }
    let source = windowed();
    *lock(&source.geometry) = Err("no bounds".into());
    assert_eq!(miss(&source, &WINDOW), StillMiss::No("crop unknown"));
    assert!(source.calls().is_empty(), "unreadable before the capture");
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
    // A buffer that does not hold the crop is refused, not read past.
    let source = windowed();
    *lock(&source.answer) = Box::new(|| {
        let mut short = mapped(104, 84);
        short.data.truncate(104 * 60 * 4);
        Ok(short)
    });
    assert_eq!(miss(&source, &WINDOW), StillMiss::No("failed"));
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
    assert!(source.calls().is_empty());

    let (cell, _modes) = served();
    let source = Fake::new(|| Ok(frame(480, 480, true)));
    let taker = Taker {
        cell,
        source: source.clone(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let ask = StillAsk {
        n: 1,
        id: LEFT.into(),
    };
    let take = || {
        let deadline = Instant::now() + STILL_WITHIN;
        (taker.take(&ask, deadline, &mut *source.windows())).map(|_| ())
    };
    assert_eq!(take(), Err(StillMiss::No("too large")));
    let raised = taker.stop.clone();
    meanwhile(&source, move |_| raised.store(true, Ordering::SeqCst));
    assert_eq!(take(), Err(StillMiss::Stopping));
}

/// The rule a capture's thread asks once its device is made: no start once the session is ending
/// (whatever the time), nor at or past the deadline.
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
        assert!(source.calls().is_empty());
        assert!(r.gate.ask(2, LEFT.into()));
        assert!(whole(&r.answer(WAIT).await.unwrap(), 2).is_some());
    });
}

// ── Windows through the task ────────────────────────────────────────────────────────────────────

const SLOT: &str = "slot-1";
const LAUNCHER: usize = 0x700;

/// The one game of the list, under the launcher rule.
fn launcher_game() -> ListedGame {
    ListedGame {
        id: String::new(),
        binding: binding(),
        slots: vec![SLOT.into()],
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

/// [`served`] with [`launcher_game`], in `mode`, and the policy's list for a test to change.
fn served_games(mode: CaptureMode) -> (Arc<PlacesCell>, Arc<CaptureModeCell>, Policy) {
    let modes = Arc::new(CaptureModeCell::new(mode));
    let policy: Policy = Arc::new(Mutex::new(vec![launcher_game()]));
    let now = policy.clone();
    let cell = PlacesCell::new("s1", true, modes.clone())
        .with_games(GamesSource {
            table: Arc::new(WindowTable::new()),
            policy: Arc::new(move || lock(&now).clone()),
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

/// «Только игра» turned on between the two looks at a picked window: its still is not sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_picked_windows_still_is_not_sent_once_game_only_is_on() {
    let (cell, modes, _policy) = served_games(CaptureMode::Monitor);
    let now = Instant::now();
    cell.set_windows(
        Ok(OtherWindows {
            listed: vec![OtherWindow {
                hwnd: HWND,
                pid: PID,
                title: "a".into(),
                exe_name: "notepad.exe".into(),
                w: 104,
                h: 84,
                minimized: false,
            }],
            alive: [(HWND, PID)].into_iter().collect(),
        }),
        now,
    );
    cell.window_query(1, now);
    let token = cell.take_window_lists().pop().expect("the list").list[0]
        .id
        .clone();
    assert_eq!(
        cell.select(&token, 1, now),
        crate::places::Selected::Accepted
    );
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
        taker: Arc::new(Taker {
            cell,
            source,
            stop: Arc::new(AtomicBool::new(false)),
        }),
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
    assert_eq!(
        cell.select(LEFT, 1, Instant::now()),
        crate::places::Selected::Accepted
    );
    assert!(cell.switching());
    assert_ne!(cell.input_target(&sq), crate::places::InputTarget::Discard);
}
