//! The places cell driven without Windows: the contract's rules by name, the switch and its
//! failures, the input gate, the session's monitor unplugged, and the boundary (a session in game
//! mode never learns the PC's monitors and never moves the capture). Every test's cell is checked at
//! its end: while it has places, the heartbeat says `pl` and the active place is in the list.

use std::future::Future;

use super::*;
use crate::game::{CaptureMode, GameBinding};

const PRIMARY: &str = "1a90f3e5aa00aa00aa00aa00aa00aa00";
const LEFT: &str = "7d31c0a2bb00bb00bb00bb00bb00bb00";
const RIGHT: &str = "c0ffee00cc00cc00cc00cc00cc00cc00";
const FAR_LEFT: &str = "0fa1e2d3dd00dd00dd00dd00dd00dd00";

fn mon(id: &str, number: u32, x: i32, y: i32, primary: bool, stable: bool) -> MonitorFacts {
    MonitorFacts {
        id: id.into(),
        id_stable: stable,
        number,
        x,
        y,
        w: if primary { 3600 } else { 1920 },
        h: if primary { 2400 } else { 1080 },
        primary,
    }
}

/// The primary, and a second monitor left of it (negative origin): the contract's fixture layout.
fn two() -> Vec<MonitorFacts> {
    vec![
        mon(LEFT, 2, -1920, 312, false, true),
        mon(PRIMARY, 1, 0, 0, true, true),
    ]
}

/// The primary alone.
fn one() -> Vec<MonitorFacts> {
    vec![mon(PRIMARY, 1, 0, 0, true, true)]
}

/// [`two`], and a third monitor further left.
fn three() -> Vec<MonitorFacts> {
    let mut list = two();
    list.push(mon(FAR_LEFT, 3, -3840, 312, false, true));
    list
}

fn game() -> CaptureMode {
    CaptureMode::GameWindow {
        binding: Some(GameBinding::new("C:\\Games\\game.exe", "GameWindow")),
    }
}

struct T {
    cell: PlacesCell,
    modes: Arc<CaptureModeCell>,
    t0: Instant,
}

impl T {
    fn new(enabled: bool, mode: CaptureMode) -> Self {
        let modes = Arc::new(CaptureModeCell::new(mode));
        Self {
            cell: PlacesCell::new("s1", enabled, modes.clone()),
            modes,
            t0: Instant::now(),
        }
    }

    /// Places on, the whole monitor, `monitors` listed, `input` open, the first list taken.
    fn served_with(monitors: Vec<MonitorFacts>) -> Self {
        let t = Self::new(true, CaptureMode::Monitor);
        t.cell.set_list(Ok(monitors), t.at(0));
        t.cell.input_opened();
        let first = t.out();
        assert_eq!(first.len(), 1, "{first:?}");
        t
    }

    /// Places on, the whole monitor, two monitors listed, `input` open, the first list taken.
    fn served() -> Self {
        Self::served_with(two())
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn out(&self) -> Vec<PlaceList> {
        agreeing(self.cell.take_outbox())
    }

    fn gen(&self) -> u64 {
        self.cell.generation()
    }

    /// The switch under way goes through: its capture delivers, its keyframe is encoded.
    fn carry_out(&self, ms: u64) {
        let gen = self.gen();
        self.cell.first_frame(gen, self.at(ms));
        assert!(!self.cell.keyframe_encoded(gen, true, self.at(ms + 10)));
    }

    /// On `LEFT` by a carried-out select, its answer taken.
    fn on_left(&self) {
        assert_eq!(self.cell.select(LEFT, 1, self.at(10)), Selected::Accepted);
        self.carry_out(20);
        self.out();
        let _ = self.cell.take_release();
    }
}

/// The invariant, at the end of every test here: while the session has places, the heartbeat says
/// `pl`, the list has the primary and the active place is in it; without them, nothing is said.
impl Drop for T {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let heartbeat = self.cell.heartbeat();
        let st = lock(&self.cell.state);
        assert_eq!(heartbeat.is_some(), st.capable, "pl exactly while served");
        if st.capable {
            assert!(
                st.primary().is_some(),
                "a session with places has the primary"
            );
            assert!(PlacesCell::active_id(&st).is_some(), "an active place");
        }
    }
}

fn ids(list: &PlaceList) -> Vec<&str> {
    list.list.iter().map(Place::id).collect()
}

/// `placesSchema`'s rules that `offer` keeps by its own construction (`gamesAgree` and the kind
/// order): monitors first, then the game places game by game, each game's `n` = 1, 2, …; `games`
/// present exactly with game places, `g` = 1, 2, …, every game with at least one.
fn games_agree(l: &PlaceList) -> bool {
    let kind = |p: &Place| match p {
        Place::Monitor(_) => 0,
        Place::Game(_) => 1,
        Place::Window(_) => 2,
    };
    if l.list.windows(2).any(|w| kind(&w[0]) > kind(&w[1])) {
        return false;
    }
    let places: Vec<&GamePlace> = l
        .list
        .iter()
        .filter_map(|p| match p {
            Place::Game(g) => Some(g),
            _ => None,
        })
        .collect();
    let Some(games) = &l.games else {
        return places.is_empty();
    };
    if places.is_empty()
        || places.len() > 12
        || games.len() > 4
        || !games.iter().zip(1..).all(|(game, g)| game.g == g)
    {
        return false;
    }
    let mut at = 0;
    for game in games {
        let mut n = 0;
        while let Some(p) = places.get(at).filter(|p| p.g == game.g) {
            if p.n != n + 1 {
                return false;
            }
            n = p.n;
            at += 1;
        }
        if n == 0 {
            return false;
        }
    }
    at == places.len()
}

/// Every `pl` a test takes keeps [`games_agree`].
fn agreeing(sent: Vec<PlaceList>) -> Vec<PlaceList> {
    for l in &sent {
        assert!(games_agree(l), "a pl breaks gamesAgree: {l:?}");
    }
    sent
}

/// (re, err, active, rev) of a `pl`.
fn said(l: &PlaceList) -> (Option<u32>, Option<PlaceRefusal>, &str, u32) {
    (l.re, l.err, l.active.as_str(), l.rev)
}

const INJECTING: [&str; 8] = [
    r#"{"t":"m","x":0.5,"y":0.5}"#,
    r#"{"t":"r","dx":0.01,"dy":0.0,"s":7}"#,
    r#"{"t":"w","dx":0,"dy":1}"#,
    r#"{"t":"d","b":0}"#,
    r#"{"t":"u","b":0}"#,
    r#"{"t":"k","d":1,"code":"KeyW"}"#,
    r#"{"t":"text","text":"hi"}"#,
    r#"{"t":"combo","name":"ctrl_alt_del"}"#,
];

const NOT_INJECTING: [&str; 10] = [
    r#"{"t":"ra"}"#,
    r#"{"t":"q","q":"auto"}"#,
    r#"{"t":"vl","jbuf_ms":20,"frames":60,"jitter_ms":3}"#,
    r#"{"t":"vv"}"#,
    r#"{"t":"kf","reason":"decode_stall"}"#,
    r#"{"t":"vis","hidden":false}"#,
    r#"{"t":"cb_sync","on":true}"#,
    r#"{"t":"cb_set","id":1,"i":0,"n":1,"text":"x"}"#,
    r#"{"t":"pls","id":"abc","s":2}"#,
    r#"{"t":"plq"}"#,
];

fn msg(s: &str) -> InputMessage {
    InputMessage::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"))
}

/// What `f` logs at every level, on this thread.
pub(crate) fn logged(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let capture = Capture::default();
    let writer = capture.clone();
    let ours = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish(),
    );
    // A second live dispatcher makes tracing ask every one of them rather than cache "off" for a
    // call site another test's subscriber saw first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::dispatcher::with_default(&ours, f);
    let log = String::from_utf8(lock(&capture.0).clone()).expect("utf-8");
    log
}

// ── Rules 1 and 2: the start place and the capability ───────────────────────────────────────────

#[test]
fn rule_4_a_session_starts_on_the_primary_and_no_choice_outlives_it() {
    let t = T::served();
    assert_eq!(t.cell.capture_target().0, Target::PRIMARY);
    assert_eq!(t.cell.heartbeat(), Some(0));
    t.on_left();
    assert_eq!(
        t.cell.capture_target().0,
        Target::Monitor(MonitorChoice::Monitor(LEFT.into()))
    );
    let next = T::served();
    assert_eq!(next.cell.capture_target().0, Target::PRIMARY);
}

/// Off in this build: nothing is served, nothing is queued, a select and a query are ignored.
#[test]
fn rule_2_with_the_switch_off_nothing_is_served() {
    let t = T::new(false, CaptureMode::Monitor);
    t.cell.set_list(Ok(two()), t.at(0));
    t.cell.input_opened();
    assert_eq!(t.cell.heartbeat(), None);
    assert!(!t.cell.wants_list());
    t.cell.query(false);
    assert_eq!(t.cell.select(LEFT, 1, t.at(10)), Selected::Ignored);
    t.cell.tick(t.at(20));
    t.cell.capture_fell_back(0, true, t.at(41));
    t.cell.first_frame(0, t.at(42));
    assert!(!t.cell.keyframe_encoded(0, true, t.at(43)));
    assert!(!t.cell.capture_start_failed(0, "start", t.at(44)));
    assert!(!t.cell.switching());
    assert!(!t.cell.take_release());
    assert_eq!(t.cell.active_rect(), None);
    assert_eq!(t.cell.capture_target(), (Target::PRIMARY, 0));
    for m in INJECTING.iter().chain(NOT_INJECTING.iter()) {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Desktop, "{m}");
    }
    assert!(t.out().is_empty(), "nothing queued");
    t.cell.input_closed();
}

/// A session in game mode with no game is offered nothing: no heartbeat `pl`, no `pl` at all — its
/// `pls` and `plq` are ignored — and the capture target never moves off black. Its list is read
/// (its game places come with it).
#[test]
fn rule_1_a_game_session_offered_nothing_gets_no_places_and_no_monitor() {
    let t = T::new(true, game());
    let gen = t.gen();
    t.cell.set_list(Ok(two()), t.at(0));
    t.cell.input_opened();
    assert_eq!(t.cell.heartbeat(), None);
    assert!(
        t.cell.wants_list(),
        "its game places come with the list read"
    );
    for (i, id) in [PRIMARY, LEFT, RIGHT, "s-0"].into_iter().enumerate() {
        let s = u32::try_from(i).expect("small") + 1;
        let at = 10 * u64::from(s);
        assert_eq!(t.cell.select(id, s, t.at(at)), Selected::Ignored);
        t.cell.query(false);
        t.cell.tick(t.at(at + 5));
        t.cell.first_frame(t.gen(), t.at(at + 7));
        t.cell.keyframe_encoded(t.gen(), true, t.at(at + 8));
        assert_eq!(t.cell.heartbeat(), None);
    }
    assert!(t.out().is_empty(), "not one pl");
    assert_eq!(t.gen(), gen, "the capture target never moved");
    assert_eq!(t.cell.capture_target().0, Target::Black);
    assert!(!t.cell.switching());
    assert_eq!(t.cell.active_rect(), None);
}

#[test]
fn rule_2_the_capability_waits_for_a_monitor_list() {
    let t = T::new(true, CaptureMode::Monitor);
    t.cell.input_opened();
    assert_eq!(t.cell.heartbeat(), None, "no list read yet");
    t.cell.set_list(
        Err::<Listed, _>("display configuration unreadable".into()),
        t.at(0),
    );
    assert_eq!(t.cell.heartbeat(), None);
    // A list in the middle of a re-arrangement, with no primary: not taken.
    t.cell
        .set_list(Ok(vec![mon(LEFT, 1, -1920, 0, false, true)]), t.at(1));
    assert_eq!(t.cell.heartbeat(), None);
    t.cell.set_list(Ok(two()), t.at(2));
    assert_eq!(t.cell.heartbeat(), Some(0));
    let sent = t.out();
    assert_eq!(sent.len(), 1, "the capability appeared with input open");
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 0));
}

/// A primary outside the protocol's bounds is left out of the list, and a list without the primary
/// is no list to serve places from.
#[test]
fn rule_2_no_places_while_the_primary_is_not_offered() {
    let t = T::new(true, CaptureMode::Monitor);
    let mut huge = mon(PRIMARY, 1, 0, 0, true, true);
    huge.w = 20_000;
    t.cell.set_list(
        Ok(vec![huge.clone(), mon(LEFT, 2, -1920, 0, false, true)]),
        t.at(0),
    );
    t.cell.input_opened();
    assert_eq!(t.cell.heartbeat(), None);
    assert!(t.out().is_empty());
}

// ── Rule 3: the list and its revision ───────────────────────────────────────────────────────────

#[test]
fn rule_3_the_list_goes_when_input_opens_and_on_every_plq() {
    let t = T::new(true, CaptureMode::Monitor);
    t.cell.set_list(Ok(two()), t.at(0));
    assert!(
        t.out().is_empty(),
        "input is not open: nothing could arrive"
    );
    t.cell.input_opened();
    let sent = t.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 0));
    assert_eq!(ids(&sent[0]), vec![LEFT, PRIMARY], "in the list's order");
    let Place::Monitor(left) = &sent[0].list[0] else {
        panic!("a monitor");
    };
    assert_eq!(
        (left.n, left.w, left.h, left.x, left.y, left.primary),
        (2, 1920, 1080, -1920, 312, false)
    );
    t.cell.query(false);
    assert_eq!(t.out().len(), 1, "a plq answered");
    t.cell.input_closed();
    t.cell.input_opened();
    assert_eq!(t.out().len(), 1, "again once input reopens");
}

#[test]
fn rule_3_the_revision_rises_on_every_change_of_the_list_or_the_active_place() {
    let t = T::served();
    t.cell.set_list(Ok(two()), t.at(100));
    assert!(t.out().is_empty(), "the same list: nothing");
    t.cell.set_list(
        Ok(vec![
            mon(PRIMARY, 1, 0, 0, true, true),
            mon(LEFT, 2, 3600, 0, false, true),
        ]),
        t.at(200),
    );
    let sent = t.out();
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 1));
    assert_eq!(t.cell.heartbeat(), Some(1));
    t.cell.select(LEFT, 1, t.at(300));
    t.carry_out(310);
    assert_eq!(said(&t.out()[0]), (Some(1), None, LEFT, 2));
    assert_eq!(t.cell.heartbeat(), Some(2));
}

/// The places offered are numbered 1..k in the platform's order of numbers, with no gap for a
/// monitor left out; at most eight — the primary, then the lowest-numbered.
#[test]
fn offered_places_are_numbered_without_gaps_and_at_most_eight() {
    let t = T::served_with(vec![
        mon(LEFT, 3, -1920, 0, false, true),
        mon(PRIMARY, 1, 0, 0, true, true),
        mon("0123456789abcdef0123456789abcdef", 2, 3600, 0, false, false),
        mon(RIGHT, 5, 5520, 0, false, true),
    ]);
    t.cell.query(false);
    let sent = t.out();
    let numbers: Vec<(&str, u32)> = sent[0]
        .list
        .iter()
        .map(|p| match p {
            Place::Monitor(m) => (m.id.as_str(), m.n),
            _ => panic!("a monitor"),
        })
        .collect();
    assert_eq!(numbers, vec![(LEFT, 2), (PRIMARY, 1), (RIGHT, 3)]);

    // Ten monitors, the primary numbered last by the platform.
    let mut ten: Vec<MonitorFacts> = (1..=9)
        .map(|n| {
            let id = format!("{n:0>32}");
            mon(
                &id,
                n,
                i32::try_from(n).expect("small") * 2000,
                0,
                false,
                true,
            )
        })
        .collect();
    ten.push(mon(PRIMARY, 10, 0, 0, true, true));
    let many = T::served_with(ten);
    many.cell.query(false);
    let sent = many.out();
    assert_eq!(sent[0].list.len(), MONITORS_MAX);
    assert!(ids(&sent[0]).contains(&PRIMARY), "the primary always");
    assert!(!ids(&sent[0]).contains(&format!("{:0>32}", 8).as_str()));
    assert_eq!(sent[0].validate(), Ok(()));
}

#[test]
fn a_monitor_whose_id_is_not_stable_or_outside_the_bounds_is_never_offered() {
    let t = T::new(true, CaptureMode::Monitor);
    let mut huge = mon(LEFT, 3, -20_000, 0, false, true);
    huge.w = 20_000;
    t.cell.set_list(
        Ok(vec![
            mon(PRIMARY, 1, 0, 0, true, true),
            mon(RIGHT, 2, 3600, 0, false, false),
            huge,
        ]),
        t.at(0),
    );
    t.cell.input_opened();
    assert_eq!(ids(&t.out()[0]), vec![PRIMARY]);
    assert_eq!(
        t.cell.select(RIGHT, 1, t.at(5)),
        Selected::Refused(PlaceRefusal::Unknown)
    );
}

#[test]
fn an_unstable_primary_goes_by_a_token_of_the_session() {
    let list = || {
        Ok(vec![
            mon(PRIMARY, 1, 0, 0, true, false),
            mon(LEFT, 2, -1920, 0, false, true),
        ])
    };
    let a = T::new(true, CaptureMode::Monitor);
    let b = T::new(true, CaptureMode::Monitor);
    a.cell.set_list(list(), a.at(0));
    b.cell.set_list(list(), b.at(0));
    let pa = PlacesCell::active_id(&lock(&a.cell.state)).expect("served");
    let pb = PlacesCell::active_id(&lock(&b.cell.state)).expect("served");
    assert!(
        pa.starts_with("s-") && afklink_protocol::is_place_id(&pa),
        "{pa}"
    );
    assert_ne!(
        pa, PRIMARY,
        "the unstable id is not offered as one to remember"
    );
    assert_ne!(pa, pb, "a token per session");
    a.on_left();
    assert_eq!(a.cell.select(&pa, 2, a.at(600)), Selected::Accepted);
    assert_eq!(a.cell.capture_target().0, Target::PRIMARY);
}

// ── Rule 5: the select ──────────────────────────────────────────────────────────────────────────

#[test]
fn rule_5_a_switch_answers_once_the_new_monitors_keyframe_is_with_the_encoder() {
    let t = T::served();
    let gen = t.gen();
    assert_eq!(t.cell.select(LEFT, 1, t.at(10)), Selected::Accepted);
    assert!(t.cell.switching(), "the gate closed on acceptance");
    assert!(
        !t.cell.take_release(),
        "the event task releases held input itself on its own acceptance"
    );
    assert_eq!(
        t.cell.capture_target(),
        (
            Target::Monitor(MonitorChoice::Monitor(LEFT.into())),
            gen + 1
        ),
        "the old capture's frames stop at once"
    );
    assert_eq!(t.cell.heartbeat(), Some(0), "not before the answer");
    let gen = t.gen();
    t.cell.first_frame(gen, t.at(75));
    assert!(t.out().is_empty(), "no answer before the keyframe");
    assert!(
        t.cell.keyframe_encoded(gen, false, t.at(80)),
        "a delta first: ask for a keyframe"
    );
    assert!(t.out().is_empty());
    assert!(!t.cell.keyframe_encoded(gen, true, t.at(90)));
    let sent = t.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(said(&sent[0]), (Some(1), None, LEFT, 1));
    assert!(!t.cell.switching(), "the gate opens with the answer");
    assert_eq!(t.cell.active_rect(), Some((-1920, 312, 1920, 1080)));
}

/// An id the session is not offered is refused `unknown` at once, the picture never changes, and
/// the id a viewer sent is never in the log, at any level.
#[test]
fn rule_5a_an_id_not_offered_is_unknown_at_once_and_never_logged() {
    const MARKER: &str = "zz-marker-5f0c1d2e3a4b";
    let t = T::served();
    let gen = t.gen();
    let log = logged(|| {
        for (id, s) in [(MARKER, 1), (RIGHT, 2)] {
            assert_eq!(
                t.cell.select(id, s, t.at(10)),
                Selected::Refused(PlaceRefusal::Unknown)
            );
            assert_eq!(
                said(&t.out()[0]),
                (Some(s), Some(PlaceRefusal::Unknown), PRIMARY, 0)
            );
        }
    });
    assert_eq!(t.gen(), gen, "the picture never changed");
    assert!(!t.cell.switching(), "nothing was discarded");
    assert!(!log.is_empty(), "the capture works");
    assert!(!log.contains(MARKER), "a viewer's id in the log: {log}");
}

/// The input gate: between a switch's start and its end the messages that inject are discarded,
/// those that inject nothing pass, and each discard is counted for the switch's line.
#[test]
fn rule_5b_input_that_injects_is_discarded_during_a_switch_and_only_then() {
    let t = T::served();
    for m in INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Desktop, "{m}");
    }
    t.cell.select(LEFT, 1, t.at(10));
    for m in INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    for m in NOT_INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Desktop, "{m}");
    }
    assert_eq!(
        t.cell.discarded.load(Ordering::Relaxed),
        8,
        "each one counted"
    );
    t.carry_out(20);
    assert_eq!(
        t.cell.discarded.load(Ordering::Relaxed),
        0,
        "said with the switch"
    );
    for m in INJECTING {
        assert_ne!(
            t.cell.input_target(&msg(m)),
            InputTarget::Discard,
            "after: {m}"
        );
    }
}

/// No first frame by the deadline: the switch fails — back on the place it came from, answered
/// `failed` at once, the gate open — and a newer capture target is in force (its capture starts
/// with a forced keyframe at the encode thread's next look).
#[test]
fn rule_5d_no_first_frame_by_the_deadline_fails_at_once_back_on_the_previous_place() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    let gen = t.gen();
    t.cell
        .tick(t.at(10) + SWITCH_WITHIN - Duration::from_millis(1));
    assert!(t.cell.switching(), "within the deadline");
    t.cell.tick(t.at(10) + SWITCH_WITHIN);
    assert_eq!(
        t.cell.capture_target(),
        (Target::PRIMARY, gen + 1),
        "back to the previous monitor"
    );
    assert_eq!(
        said(&t.out()[0]),
        (Some(1), Some(PlaceRefusal::Failed), PRIMARY, 0)
    );
    assert!(!t.cell.switching());
    // The return's own frames answer nothing more.
    t.carry_out(2_600);
    assert!(t.out().is_empty());
}

/// A first frame came but no keyframe reached the encoder by the deadline (drain mode, encode
/// errors): the switch ends without it, answered as done.
#[test]
fn rule_5c_a_framed_switch_ends_at_the_deadline_without_its_keyframe() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    t.cell.first_frame(t.gen(), t.at(60));
    t.cell.tick(t.at(10) + SWITCH_WITHIN);
    assert_eq!(said(&t.out()[0]), (Some(1), None, LEFT, 1));
    assert!(!t.cell.switching());
}

#[test]
fn rule_5d_a_start_that_fails_answers_failed_at_once() {
    let t = T::served_with(three());
    t.on_left();
    t.cell.select(FAR_LEFT, 2, t.at(600));
    let gen = t.gen();
    assert!(
        t.cell
            .capture_start_failed(gen, "start: no such monitor", t.at(650)),
        "the place it came from is the target now"
    );
    assert_eq!(
        t.cell.capture_target(),
        (
            Target::Monitor(MonitorChoice::Monitor(LEFT.into())),
            gen + 1
        )
    );
    assert_eq!(
        said(&t.out()[0]),
        (Some(2), Some(PlaceRefusal::Failed), LEFT, 1)
    );
    assert!(!t.cell.switching());
    // A stale report of the failed generation changes nothing; neither does the return's failure.
    assert!(!t.cell.capture_start_failed(gen, "again", t.at(651)));
    assert!(!t.cell.capture_start_failed(gen + 1, "again", t.at(652)));
    assert!(t.out().is_empty());
}

/// A `pls` while a switch is under way is refused `failed` at once with the state; the switch goes
/// on and is answered on its own keyframe.
#[test]
fn rule_5e_a_select_during_a_switch_is_refused_failed_at_once() {
    let t = T::served();
    assert_eq!(t.cell.select(LEFT, 1, t.at(10)), Selected::Accepted);
    let gen = t.gen();
    assert_eq!(
        t.cell.select(PRIMARY, 2, t.at(11)),
        Selected::Refused(PlaceRefusal::Failed)
    );
    assert_eq!(
        said(&t.out()[0]),
        (Some(2), Some(PlaceRefusal::Failed), PRIMARY, 0)
    );
    assert_eq!(t.gen(), gen, "the switch goes on");
    assert!(t.cell.switching());
    t.carry_out(20);
    assert_eq!(said(&t.out()[0]), (Some(1), None, LEFT, 1));
}

#[test]
fn rule_5e_a_select_of_the_active_place_is_answered_at_once_and_replaces_nothing() {
    let t = T::served();
    let gen = t.gen();
    assert_eq!(t.cell.select(PRIMARY, 1, t.at(10)), Selected::Answered);
    assert_eq!(t.gen(), gen, "the capture is not replaced");
    assert!(!t.cell.switching(), "nothing gated");
    assert_eq!(said(&t.out()[0]), (Some(1), None, PRIMARY, 0));
}

/// A viewer who is not the owner moving to a monitor other than the primary is said at info, by
/// role and monitor number only; the owner's move is not.
#[test]
fn a_viewer_other_than_the_owner_moving_to_another_monitor_is_said() {
    use crate::game_access::{RoleCell, ViewerRole};
    let switch_as = |role: ViewerRole| {
        let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
        let cell = PlacesCell::new("s1", true, modes).with_role(Arc::new(RoleCell::fixed(role)));
        let t0 = Instant::now();
        cell.set_list(Ok(two()), t0);
        logged(|| {
            assert_eq!(cell.select(LEFT, 1, t0), Selected::Accepted);
            let gen = cell.generation();
            cell.first_frame(gen, t0);
            cell.keyframe_encoded(gen, true, t0);
        })
    };
    let guest = switch_as(ViewerRole::Guest);
    let line = guest
        .lines()
        .find(|l| l.contains("not this PC's owner"))
        .unwrap_or_else(|| panic!("no line: {guest}"));
    assert!(line.contains("INFO"), "{line}");
    assert!(
        line.contains("role=Guest") && line.contains("monitor=Some(2)"),
        "{line}"
    );
    assert!(!line.contains(LEFT), "{line}");
    let owner = switch_as(ViewerRole::Owner);
    assert!(!owner.contains("not this PC's owner"), "{owner}");
}

// ── The outbox and the input channel ────────────────────────────────────────────────────────────

/// Past its cap the outbox drops the oldest `pl`: each one carries the whole state.
#[test]
fn the_outbox_keeps_the_latest_and_drops_the_oldest() {
    let t = T::served();
    for s in 1..=u32::try_from(OUTBOX_MAX).expect("small") + 3 {
        assert_eq!(t.cell.select(PRIMARY, s, t.at(10)), Selected::Answered);
    }
    let answered: Vec<u32> = t.out().iter().filter_map(|l| l.re).collect();
    let last = u32::try_from(OUTBOX_MAX).expect("small") + 3;
    assert_eq!(answered, (4..=last).collect::<Vec<u32>>());
}

/// An answer due while `input` is closed is dropped — it could not arrive — and the state goes once
/// it opens again.
#[test]
fn an_answer_due_while_input_is_closed_is_dropped_and_the_state_goes_on_open() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    t.cell.input_closed();
    t.carry_out(20);
    assert!(t.out().is_empty(), "nothing goes to a closed channel");
    t.cell.input_opened();
    let sent = t.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(said(&sent[0]), (None, None, LEFT, 1));
}

// ── Withdrawal and the boundary ─────────────────────────────────────────────────────────────────

#[test]
fn rule_2_withdrawal_mid_switch_drops_everything_and_says_nothing() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    t.modes.set(game(), "test: «Только игра» on for this guest");
    assert_eq!(t.cell.heartbeat(), None, "the very next heartbeat drops pl");
    assert!(!t.cell.switching(), "no stuck gate");
    assert_eq!(t.cell.capture_target().0, Target::Black);
    let gen = t.gen();
    t.cell.first_frame(gen, t.at(30));
    t.cell.keyframe_encoded(gen, true, t.at(40));
    t.cell.tick(t.at(10_000));
    t.cell.query(false);
    assert!(t.out().is_empty(), "no pl after the withdrawal");
    t.modes.set(CaptureMode::Monitor, "test: off again");
    assert_eq!(t.cell.heartbeat(), Some(0));
    assert_eq!(said(&t.out()[0]), (None, None, PRIMARY, 0));
}

#[test]
fn rule_2_withdrawal_after_a_switch_puts_the_session_back_on_the_primary() {
    let t = T::served();
    t.on_left();
    assert_eq!(t.cell.heartbeat(), Some(1));
    let gen = t.gen();
    t.modes.set(game(), "test: on");
    t.cell.tick(t.at(100));
    assert_eq!(t.cell.capture_target(), (Target::Black, gen + 1));
    assert_eq!(t.cell.active_rect(), None);
    assert!(!t.cell.switching(), "game-only has its own release");
    t.modes.set(CaptureMode::Monitor, "test: off");
    assert_eq!(t.cell.heartbeat(), Some(2), "the active place changed back");
}

/// Game mode, before the cell has looked again: the rectangle is never given, whatever the cell
/// last decided — input and cursor reports in game scope are never moved by places.
#[test]
fn a_stale_capability_gives_no_rectangle_nor_monitor_in_game_mode() {
    let t = T::served();
    t.on_left();
    assert_eq!(t.cell.active_rect(), Some((-1920, 312, 1920, 1080)));
    t.modes.set(game(), "test: on");
    assert!(lock(&t.cell.state).capable, "not looked at again yet");
    assert_eq!(t.cell.active_rect(), None);
    for m in INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Desktop, "{m}");
    }
}

#[test]
fn a_guest_racing_a_policy_change_cannot_keep_a_monitor() {
    let t = T::served();
    assert_eq!(t.cell.select(LEFT, 1, t.at(10)), Selected::Accepted);
    t.modes.set(game(), "test: «Только игра» on for guests");
    t.cell.tick(t.at(11));
    assert_eq!(t.cell.capture_target().0, Target::Black);
    assert!(!t.cell.switching());
    assert_eq!(t.cell.select(LEFT, 2, t.at(12)), Selected::Ignored);
    assert!(t.out().is_empty());
    assert_eq!(t.cell.heartbeat(), None);
}

/// Two sessions, two cells: a guest's switch moves nothing of the owner's session.
#[test]
fn a_guests_switch_changes_nothing_in_another_session() {
    let owner = T::served();
    let guest = T::served();
    let owner_target = owner.cell.capture_target();
    assert_eq!(guest.cell.select(LEFT, 1, guest.at(10)), Selected::Accepted);
    assert!(guest.cell.switching());
    assert_eq!(owner.cell.capture_target(), owner_target);
    assert!(!owner.cell.switching());
    for m in INJECTING {
        assert_eq!(
            owner.cell.input_target(&msg(m)),
            InputTarget::Desktop,
            "{m}"
        );
    }
    guest.carry_out(20);
    assert_eq!(owner.cell.capture_target(), owner_target);
    assert!(owner.out().is_empty());
}

/// Places go off for a reason other than game-only (the primary left out of the list) while another
/// monitor is active: an implicit switch — held input released, input discarded until the
/// primary's keyframe or the deadline — and no `pl`.
#[test]
fn places_off_with_another_monitor_active_gate_until_the_primarys_keyframe() {
    let mut huge = mon(PRIMARY, 1, 0, 0, true, true);
    huge.w = 20_000;
    for keyframe_comes in [true, false] {
        let t = T::served();
        t.on_left();
        t.cell.set_list(
            Ok(vec![huge.clone(), mon(LEFT, 2, -1920, 0, false, true)]),
            t.at(100),
        );
        assert_eq!(t.cell.heartbeat(), None);
        assert!(t.cell.take_release(), "held input is released");
        assert_eq!(
            t.cell.input_target(&msg(INJECTING[0])),
            InputTarget::Discard
        );
        if keyframe_comes {
            t.carry_out(150);
        } else {
            t.cell.tick(t.at(100) + SWITCH_WITHIN);
        }
        assert_eq!(
            t.cell.input_target(&msg(INJECTING[0])),
            InputTarget::Desktop
        );
        assert!(t.out().is_empty(), "nothing said without places");
    }
}

// ── The active place changing without a select ──────────────────────────────────────────────────

/// The active monitor leaves the list: an implicit switch to the primary — held input released, the
/// gate closed until the primary's keyframe — then one `pl`.
#[test]
fn the_active_monitor_leaving_the_list_is_an_implicit_switch() {
    let t = T::served();
    t.on_left();
    let gen = t.gen();
    t.cell.set_list(Ok(one()), t.at(3_000));
    assert_eq!(t.cell.capture_target(), (Target::PRIMARY, gen + 1));
    assert!(t.cell.take_release(), "everything held is released");
    for m in INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    assert!(t.out().is_empty(), "the pl goes once the primary is shown");
    assert_eq!(t.cell.heartbeat(), Some(2));
    t.carry_out(3_100);
    let sent = t.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 2));
    assert_eq!(ids(&sent[0]), vec![PRIMARY]);
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Desktop
    );
}

#[test]
fn another_monitor_becoming_the_primary_is_an_implicit_switch() {
    let t = T::served();
    let gen = t.gen();
    t.cell.set_list(
        Ok(vec![
            mon(LEFT, 1, 0, 0, true, true),
            mon(PRIMARY, 2, 1920, 0, false, true),
        ]),
        t.at(100),
    );
    assert_eq!(t.cell.capture_target(), (Target::PRIMARY, gen + 1));
    assert!(t.cell.switching());
    assert!(t.cell.take_release());
    t.carry_out(200);
    assert_eq!(
        t.out()[0].active,
        LEFT,
        "the new primary is the active place"
    );
}

/// An implicit switch whose capture never comes: the gate opens and the `pl` goes at the deadline;
/// the capture is left to the pipeline's restarts.
#[test]
fn an_implicit_switch_whose_capture_never_comes_opens_the_gate_by_the_deadline() {
    let t = T::served();
    t.on_left();
    t.cell.set_list(Ok(one()), t.at(1_000));
    let gen = t.gen();
    assert!(
        !t.cell.capture_start_failed(gen, "start", t.at(1_050)),
        "no newer target"
    );
    assert!(!t.cell.switching());
    assert_eq!(said(&t.out()[0]), (None, None, PRIMARY, 2));
}

/// A list read during a switch is taken when it ends: the switch goes on undisturbed, and the
/// changed list follows its answer.
#[test]
fn a_list_read_during_a_switch_is_taken_when_it_ends() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    let gen = t.gen();
    let mut more = two();
    more.push(mon(RIGHT, 3, 3600, 0, false, true));
    t.cell.set_list(Ok(more), t.at(60));
    assert_eq!(t.gen(), gen, "the switch goes on");
    assert!(t.out().is_empty());
    t.carry_out(70);
    let sent = t.out();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(said(&sent[0]), (Some(1), None, LEFT, 1));
    assert_eq!(
        (said(&sent[1]), sent[1].list.len()),
        ((None, None, LEFT, 2), 3)
    );
}

// ── The session's monitor unplugged: the capture fell back ──────────────────────────────────────

/// The capture of the active monitor fell back (it was unplugged and the capture restarted): the
/// monitor leaves the list there and then, an implicit switch to the primary releases held input
/// and gates it, and once the primary's keyframe is encoded ONE `pl` carries both the shorter list
/// and the primary as active. The next read of the same list says nothing more.
#[test]
fn the_sessions_monitor_unplugged_is_one_pl_without_it() {
    let t = T::served_with(three());
    t.on_left();
    let gen = t.gen();
    t.cell.capture_fell_back(gen, true, t.at(500));
    assert_eq!(t.cell.capture_target(), (Target::PRIMARY, gen + 1));
    assert!(t.cell.switching());
    assert!(t.cell.take_release(), "held input released");
    assert!(t.out().is_empty(), "not before the primary is shown");
    t.carry_out(600);
    let sent = t.out();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 2));
    assert_eq!(ids(&sent[0]), vec![PRIMARY, FAR_LEFT]);
    let mut after = three();
    after.retain(|m| m.id != LEFT);
    t.cell.set_list(Ok(after), t.at(700));
    assert!(t.out().is_empty(), "the same list: nothing more");
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Desktop
    );
}

/// A read that began before the drop still lists the monitor gone: ignored. A later one that has it
/// again (a flap) brings it back in one `pl`.
#[test]
fn a_read_from_before_the_drop_is_ignored_and_a_flap_is_one_pl() {
    let t = T::served();
    t.on_left();
    t.cell.capture_fell_back(t.gen(), true, t.at(500));
    t.carry_out(600);
    assert_eq!(ids(&t.out()[0]), vec![PRIMARY]);
    t.cell.set_list(Ok(two()), t.at(499));
    assert!(t.out().is_empty(), "a read from before the drop");
    t.cell.set_list(Ok(two()), t.at(3_000));
    let sent = t.out();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 3));
    assert_eq!(ids(&sent[0]), vec![LEFT, PRIMARY]);
}

/// A select of a monitor that turns out to be gone (its capture fell back): `failed` at once, with
/// the list without it, back on the place it came from.
#[test]
fn a_select_of_a_monitor_just_gone_fails_with_the_shorter_list() {
    let t = T::served();
    t.cell.select(LEFT, 1, t.at(10));
    let gen = t.gen();
    t.cell.capture_fell_back(gen, true, t.at(50));
    assert_eq!(t.cell.capture_target(), (Target::PRIMARY, gen + 1));
    let sent = t.out();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        said(&sent[0]),
        (Some(1), Some(PlaceRefusal::Failed), PRIMARY, 1)
    );
    assert_eq!(ids(&sent[0]), vec![PRIMARY]);
    assert!(!t.cell.switching());
}

/// A fall-back whose capture could not read the monitor list proves nothing about the list: the
/// session moves to the primary, and the monitor stays until a read drops it.
#[test]
fn a_fall_back_without_a_list_moves_the_session_but_keeps_the_monitor() {
    let t = T::served();
    t.on_left();
    t.cell.capture_fell_back(t.gen(), false, t.at(500));
    t.carry_out(600);
    let sent = t.out();
    assert_eq!(said(&sent[0]), (None, None, PRIMARY, 2));
    assert_eq!(ids(&sent[0]), vec![LEFT, PRIMARY]);
    // A fall-back of an earlier generation changes nothing.
    t.cell.capture_fell_back(t.gen() - 1, true, t.at(700));
    assert!(t.out().is_empty());
}

#[test]
fn the_heartbeat_is_woken_by_a_change_of_places() {
    let t = T::new(true, CaptureMode::Monitor);
    let beat = t.cell.beat().notified();
    tokio::pin!(beat);
    beat.as_mut().enable();
    t.cell.set_list(Ok(two()), t.at(0));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(
        beat.as_mut().poll(&mut cx).is_ready(),
        "the capability appearing wakes the heartbeat"
    );
}

// ── The input's one accessor: the gate and the active monitor's rectangle, read together ────────

fn left_target() -> InputTarget {
    InputTarget::Monitor(MonitorTarget {
        number: 2,
        rect: ScreenRect {
            left: -1920,
            top: 312,
            right: 0,
            bottom: 1392,
        },
    })
}

/// The whole life of a switch: the primary's mapping before, the gate during (nothing mapped with
/// either rectangle, the first frame alone does not open it), the new monitor's only once it ended.
#[test]
fn input_target_follows_the_gate_and_never_maps_with_a_stale_rectangle() {
    let t = T::served();
    assert_eq!(t.cell.select(LEFT, 1, t.at(10)), Selected::Accepted);
    let gen = t.gen();
    t.cell.first_frame(gen, t.at(75));
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Discard
    );
    assert!(!t.cell.keyframe_encoded(gen, true, t.at(90)));
    for m in INJECTING {
        assert_eq!(t.cell.input_target(&msg(m)), left_target(), "after: {m}");
    }
    assert_eq!(t.cell.select(PRIMARY, 2, t.at(700)), Selected::Accepted);
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Discard
    );
    t.carry_out(710);
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Desktop
    );
}

/// A re-arrangement that keeps the active monitor moves its rectangle: the next message is mapped
/// with the new one.
#[test]
fn input_target_follows_a_rearranged_monitor() {
    let t = T::served();
    t.on_left();
    t.cell.set_list(
        Ok(vec![
            mon(LEFT, 2, 3600, 0, false, true),
            mon(PRIMARY, 1, 0, 0, true, true),
        ]),
        t.at(3_000),
    );
    assert_eq!(
        t.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Monitor(MonitorTarget {
            number: 2,
            rect: ScreenRect {
                left: 3600,
                top: 0,
                right: 5520,
                bottom: 1080,
            },
        })
    );
}

/// The rectangle's far edges are computed without overflow at the protocol's bounds, and a rectangle
/// that would not fit is never a target.
#[test]
fn the_monitor_target_is_exact_at_the_bounds_and_refuses_what_does_not_fit() {
    let max = MONITOR_PIXELS_MAX;
    assert_eq!(
        monitor_target(3, ORIGIN_MAX, -ORIGIN_MAX, max, max),
        Some(MonitorTarget {
            number: 3,
            rect: ScreenRect {
                left: ORIGIN_MAX,
                top: -ORIGIN_MAX,
                right: ORIGIN_MAX + 16_384,
                bottom: -ORIGIN_MAX + 16_384,
            },
        })
    );
    assert_eq!(monitor_target(2, i32::MAX, 0, 2, 2), None, "overflow");
    assert_eq!(monitor_target(2, 0, 0, 0, 1080), None, "empty");
    assert_eq!(monitor_target(2, 0, 0, 1920, 0), None, "empty");
}

// ── The places task ─────────────────────────────────────────────────────────────────────────────

/// The task reads the list off the runtime, and sends what the cell queues, in order, on the
/// reliable channel.
#[tokio::test]
async fn the_places_task_reads_the_list_and_sends_the_pl() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = Arc::new(PlacesCell::new("s1", true, modes));
    cell.input_opened();
    let lister: PlacesLister = Arc::new(|| Ok(two().into()));
    let (control_tx, mut control_rx) = mpsc::channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(places_task(
        cell.clone(),
        Some(lister),
        None,
        control_tx,
        stop.clone(),
        "s1".into(),
    ));
    let got = tokio::time::timeout(Duration::from_secs(5), control_rx.recv())
        .await
        .expect("a pl in time")
        .expect("the channel is open");
    let PeerControl::SendReliable(texts) = got else {
        panic!("not a reliable send");
    };
    match serde_json::from_str::<AgentDataMessage>(&texts[0]) {
        Ok(AgentDataMessage::Places(l)) => assert_eq!(ids(&l), vec![LEFT, PRIMARY]),
        other => panic!("not a pl: {other:?}"),
    }
    stop.store(true, Ordering::SeqCst);
    cell.outbox_ready().notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

// ── Game places ─────────────────────────────────────────────────────────────────────────────────

use crate::config::GameMarkKind;
use crate::game::fakes::{binding, game_window, ScriptedSource, Windows};
use crate::game::{GameStatus, SessionCapture, WindowInfo};
use crate::game_access::{GameAccess, GameEnd, GameOutcome, GamePolicy, GameShown, HelperFront};

const A1: &str = "a1-slot-0000aaaa";
const A2: &str = "a2-slot-0000bbbb";
const B1: &str = "b1-slot-0000cccc";

/// The list: game 1 (the fakes' game, «launch», with the owner's names) with `A1`, `A2`; game 2
/// another program with `B1`, no name.
fn listed() -> Vec<ListedGame> {
    vec![
        ListedGame {
            id: String::new(),
            binding: binding(),
            slots: vec![A1.into(), A2.into()],
            shown: GameShown {
                name: Some("Lineage II".into()),
                launch: true,
                slot_names: vec![Some("Основа".into()), Some("Бафер".into())],
            },
            launcher: None,
        },
        ListedGame {
            id: String::new(),
            binding: GameBinding::new(r"C:\Games\Other\other.exe", "OtherWindow"),
            slots: vec![B1.into()],
            shown: GameShown::default(),
            launcher: None,
        },
    ]
}

/// The list without `A2`.
fn without_a2() -> Vec<ListedGame> {
    let mut games = listed();
    games[0].slots.pop();
    games[0].shown.slot_names.pop();
    games
}

/// A session's cell with game places over a window table the test scripts.
struct G {
    cell: Arc<PlacesCell>,
    modes: Arc<CaptureModeCell>,
    table: Arc<WindowTable>,
    windows: Windows,
    /// What the desktop app says of each game's helper: the PC can launch every game, unless a
    /// test says otherwise.
    launch: Arc<HelperLaunch>,
    /// The game list as the policy has it now: [`listed`], unless a test changes it.
    policy: Arc<Mutex<Vec<ListedGame>>>,
    t0: Instant,
}

impl G {
    fn on(mode: CaptureMode, table: Arc<WindowTable>, windows: Windows, sid: &str) -> Self {
        let modes = Arc::new(CaptureModeCell::new(mode));
        let launch = Arc::new(HelperLaunch::new());
        for position in 0..crate::config::GAMES_MAX {
            launch.set_launchable(position, true, "test");
        }
        let policy = Arc::new(Mutex::new(listed()));
        let games = GamesSource {
            table: table.clone(),
            policy: {
                let policy = policy.clone();
                Arc::new(move || lock(&policy).clone())
            },
            no_game: Arc::new(|| false),
            launch: launch.clone(),
        };
        Self {
            cell: Arc::new(PlacesCell::new(sid, true, modes.clone()).with_games(games)),
            modes,
            table,
            windows,
            launch,
            policy,
            t0: Instant::now(),
        }
    }

    /// The PC showing `windows`, the table looked once; nothing read by the cell yet.
    fn new(mode: CaptureMode, windows: Vec<WindowInfo>) -> Self {
        let g = Self::on(
            mode,
            Arc::new(WindowTable::new()),
            Arc::new(Mutex::new(Ok(Vec::new()))),
            "s1",
        );
        g.show(windows);
        g
    }

    /// The monitors and `games` read, as the places task hands them over.
    fn games(&self, games: Vec<ListedGame>) {
        self.cell.set_list(
            Ok(Listed {
                monitors: Ok(two()),
                games,
            }),
            self.at(0),
        );
    }

    /// The lists read, the start place's switch carried out, `input` open, the first `pl` taken.
    fn serve(self) -> Self {
        self.games(listed());
        self.carry_out(0);
        self.cell.input_opened();
        assert_eq!(self.out().len(), 1);
        self
    }

    fn served(mode: CaptureMode, windows: Vec<WindowInfo>) -> Self {
        Self::new(mode, windows).serve()
    }

    /// Another session on the same PC.
    fn beside(&self, mode: CaptureMode) -> Self {
        Self::on(mode, self.table.clone(), self.windows.clone(), "s2").serve()
    }

    /// The PC shows `windows` now (their processes with them), and the table looked.
    fn show(&self, windows: Vec<WindowInfo>) {
        *lock(&self.windows) = Ok(windows);
        self.table
            .refresh(listed, &mut ScriptedSource::new(self.windows.clone()));
    }

    fn at(&self, ms: u64) -> Instant {
        self.t0 + Duration::from_millis(ms)
    }

    fn out(&self) -> Vec<PlaceList> {
        agreeing(self.cell.take_outbox())
    }

    fn gen(&self) -> u64 {
        self.cell.generation()
    }

    /// The switch under way goes through: its capture delivers (a black frame counts), its keyframe
    /// is encoded.
    fn carry_out(&self, ms: u64) {
        let gen = self.gen();
        self.cell.first_frame(gen, self.at(ms));
        assert!(!self.cell.keyframe_encoded(gen, true, self.at(ms + 10)));
    }

    fn target(&self) -> Target {
        self.cell.capture_target().0
    }
}

fn slot(id: &str) -> Target {
    Target::Slot(id.into())
}

fn minimized(hwnd: usize, pid: u32) -> WindowInfo {
    WindowInfo {
        minimized: true,
        ..game_window(hwnd, pid)
    }
}

#[test]
fn rule_1_a_game_session_is_offered_its_game_places_and_nothing_else() {
    let g = G::new(game(), vec![game_window(0x100, 11)]);
    g.games(listed());
    g.carry_out(0);
    g.cell.input_opened();
    let sent = g.out();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let pl = &sent[0];
    assert_eq!(ids(pl), vec![A1, A2, B1]);
    assert!(
        pl.list.iter().all(|p| matches!(p, Place::Game(_))),
        "no monitor"
    );
    assert_eq!(said(pl), (None, None, A1, 0));
    let Place::Game(first) = &pl.list[0] else {
        panic!("a game place");
    };
    assert_eq!(
        (first.g, first.n, first.name.as_deref()),
        (1, 1, Some("Основа"))
    );
    let Place::Game(third) = &pl.list[2] else {
        panic!("a game place");
    };
    assert_eq!((third.g, third.n, third.name.as_deref()), (2, 1, None));
    assert_eq!(
        pl.games,
        Some(vec![
            PlaceGame {
                g: 1,
                name: Some("Lineage II".into()),
                rule: GameRule::Launch,
            },
            PlaceGame {
                g: 2,
                name: None,
                rule: GameRule::None,
            },
        ])
    );
    assert_eq!(pl.validate(), Ok(()));
    assert_eq!(g.cell.heartbeat(), Some(0));
    assert_eq!(g.target(), slot(A1));
    for (s, id) in [(1, PRIMARY), (2, LEFT)] {
        assert_eq!(
            g.cell.select(id, s, g.at(10)),
            Selected::Refused(PlaceRefusal::Unknown),
            "a monitor is never a game session's place"
        );
    }
}

/// A name the contract's text rule refuses is left out; the place stays.
#[test]
fn a_name_the_text_rule_refuses_is_left_out() {
    let g = G::served(game(), vec![]);
    let mut odd = listed();
    odd[0].shown.name = Some(" Lineage".into());
    odd[0].shown.slot_names[1] = Some("Ба\u{202e}фер".into());
    g.games(odd);
    let pl = g.out().pop().expect("the renamed list goes");
    assert_eq!(pl.validate(), Ok(()));
    let Place::Game(second) = &pl.list[1] else {
        panic!("a game place");
    };
    assert_eq!(second.name, None);
    assert_eq!(pl.games.expect("games")[0].name, None);
}

#[test]
fn rule_4_a_game_session_starts_on_its_first_open_slot_else_its_first_else_black() {
    let g = G::new(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    g.show(vec![game_window(0x200, 12)]);
    g.games(listed());
    assert_eq!(g.target(), slot(A2), "A1's window is gone, A2's is open");
    let none_open = G::new(game(), vec![minimized(0x100, 11)]);
    none_open.games(listed());
    assert_eq!(none_open.target(), slot(A1));
    let no_game = G::new(game(), vec![game_window(0x100, 11)]);
    no_game.games(Vec::new());
    assert_eq!(no_game.target(), Target::Black);
    let screen = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    assert_eq!(screen.target(), Target::PRIMARY);
}

/// A screen session is offered its monitors, then every slot; on a slot its input goes in its
/// scope, which the place makes the slot's window's (never the desktop's: the input tests below).
#[test]
fn rule_1_a_screen_session_is_offered_its_monitors_then_every_slot() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    g.cell.query(false);
    let pl = g.out().pop().expect("the plq's answer");
    assert_eq!(ids(&pl), vec![LEFT, PRIMARY, A1, A2, B1]);
    assert_eq!(pl.validate(), Ok(()));
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(said(&g.out()[0]), (Some(1), None, B1, 1));
    assert_eq!(g.target(), slot(B1));
    assert_eq!(g.cell.active_rect(), None);
    assert_eq!(g.cell.window_place(), Some(true));
    for m in INJECTING {
        assert_eq!(g.cell.input_target(&msg(m)), InputTarget::Window, "{m}");
    }
}

#[test]
fn an_unreadable_list_offers_a_game_session_nothing_and_a_screen_session_its_monitors() {
    let g = G::new(game(), vec![game_window(0x100, 11)]);
    g.games(Vec::new());
    g.cell.input_opened();
    assert_eq!(g.cell.heartbeat(), None);
    assert!(g.out().is_empty(), "no pl");
    assert_eq!(g.target(), Target::Black);
    assert_eq!(
        g.cell.states(&[]),
        Some(SlotStates {
            ps: PlaceStates::new(),
            launching: false,
            gave_up: None
        })
    );
    let later = Instant::now() + START_RULE_GRACE * 2;
    assert_eq!(g.cell.armed_slot(later), None, "no launch");
    let screen = G::new(CaptureMode::Monitor, vec![]);
    screen.games(Vec::new());
    screen.cell.input_opened();
    let pl = screen.out().pop().expect("its monitors");
    assert_eq!((ids(&pl), pl.games.as_ref()), (vec![LEFT, PRIMARY], None));
}

/// Frame by frame: once the kind is game, no frame of the monitor's capture passes, and the
/// session's capture is its slot's; offered nothing, black frames — never a monitor capture.
#[test]
fn zero_monitor_frames_after_a_change_to_game_and_never_a_monitor_capture() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let capture = Arc::new(Mutex::new(CaptureWorld::default()));
    let backends = fake_backends(&capture, &Arc::new(Mutex::new(EncoderWorld::default())));
    let made = |c: &Arc<Mutex<CaptureWorld>>| {
        let w = lock(c);
        (w.created, w.game_created)
    };
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let mut source = SessionCapture::new(
        backends,
        g.modes.clone(),
        Arc::new(GameStatus::new()),
        g.cell.clone(),
    );
    let _monitor = source.make().expect("the primary's capture");
    assert_eq!(made(&capture), (1, 0));
    assert!(source.admits_frames());
    g.modes.set(game(), "test: «Только игра» on for this guest");
    for _ in 0..3 {
        assert!(!source.admits_frames(), "not one frame of the monitor");
    }
    assert!(source.take_change().is_some());
    assert_eq!(source.place(), &slot(A1));
    let _slot = source.make().expect("the slot's capture");
    assert_eq!(made(&capture), (1, 1), "no monitor capture");
    assert!(source.admits_frames());
    g.carry_out(100);
    g.games(Vec::new());
    assert!(!source.admits_frames(), "the slot's frames stop");
    let change = source.take_place_change().expect("the place changed");
    assert_eq!((change.from, change.to), (slot(A1), Target::Black));
    let _black = source.make().expect("black frames");
    assert_eq!(made(&capture), (1, 2), "black frames, never a monitor");
    assert!(source.admits_frames());
}

/// Between two slots of one game, no frame of the old one passes once the switch began.
#[test]
fn rule_5b_no_frame_of_the_old_slot_between_two_slots() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let capture = Arc::new(Mutex::new(CaptureWorld::default()));
    let backends = fake_backends(&capture, &Arc::new(Mutex::new(EncoderWorld::default())));
    let g = G::served(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    let mut source = SessionCapture::new(
        backends,
        g.modes.clone(),
        Arc::new(GameStatus::new()),
        g.cell.clone(),
    );
    let _a1 = source.make().expect("A1's capture");
    assert!(source.admits_frames());
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    assert!(
        !source.admits_frames(),
        "no frame of A1 once the switch began"
    );
    let change = source
        .take_place_change()
        .expect("a place change, in game mode too");
    assert_eq!((change.from, change.to), (slot(A1), slot(A2)));
    let _a2 = source.make().expect("A2's capture");
    assert!(source.admits_frames());
    g.carry_out(30);
    assert_eq!(said(&g.out()[0]), (Some(1), None, A2, 1));
}

#[test]
fn rule_5a_a_pls_is_looked_up_in_the_list_when_it_is_carried_out() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    g.games(without_a2());
    g.out();
    assert_eq!(
        g.cell.select(A2, 1, g.at(10)),
        Selected::Refused(PlaceRefusal::Unknown),
        "gone from the list now"
    );
    assert_eq!(
        said(&g.out()[0]),
        (Some(1), Some(PlaceRefusal::Unknown), A1, 1)
    );
    assert_eq!(g.cell.select(B1, 2, g.at(20)), Selected::Accepted);
}

#[test]
fn rule_5e_a_pls_during_a_switch_to_a_slot_is_refused_failed() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    assert_eq!(
        g.cell.select(B1, 2, g.at(20)),
        Selected::Refused(PlaceRefusal::Failed)
    );
    assert_eq!(
        said(&g.out()[0]),
        (Some(2), Some(PlaceRefusal::Failed), A1, 0)
    );
}

/// A switch to a closed slot ends on its black frame: the place is selected.
#[test]
fn rule_5c_a_switch_to_a_closed_slot_ends_on_a_black_frame() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(30);
    assert_eq!(said(&g.out()[0]), (Some(1), None, B1, 1));
    let SlotStates { ps, .. } = g.cell.states(&[]).expect("served");
    assert_eq!(ps.get(B1), Some(&PlaceState::Closed));
}

#[test]
fn rule_5d_a_failed_switch_in_a_game_session_never_lands_on_a_monitor() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.cell.tick(g.at(10) + SWITCH_WITHIN);
    assert_eq!(
        said(&g.out()[0]),
        (Some(1), Some(PlaceRefusal::Failed), A1, 0)
    );
    assert_eq!(g.target(), slot(A1));
    assert_eq!(g.cell.select(B1, 2, g.at(5_000)), Selected::Accepted);
    assert!(g.cell.capture_start_failed(g.gen(), "start", g.at(5_010)));
    assert_eq!(
        said(&g.out()[0]),
        (Some(2), Some(PlaceRefusal::Failed), A1, 0)
    );
    assert_eq!(g.target(), slot(A1));
}

/// A change of kind ends a switch under way: its select is answered `failed`, and the session goes
/// to the new kind's start place, gated until its keyframe.
#[test]
fn rule_4_a_kind_change_mid_switch_answers_failed_and_goes_to_the_start_place() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    assert_eq!(g.cell.select(LEFT, 1, g.at(10)), Selected::Accepted);
    let _ = g.cell.take_release();
    g.modes.set(game(), "test: «Только игра» on for this guest");
    g.cell.tick(g.at(20));
    let sent = g.out();
    assert_eq!(said(&sent[0]), (Some(1), Some(PlaceRefusal::Failed), A1, 1));
    assert!(sent[0].list.iter().all(|p| matches!(p, Place::Game(_))));
    assert!(g.cell.switching(), "gated until the start place's keyframe");
    assert!(g.cell.take_release(), "held input released");
    assert_eq!(g.target(), slot(A1));
    g.carry_out(40);
    assert_eq!(said(&g.out()[0]), (None, None, A1, 1));
    assert_eq!(g.cell.select(A2, 2, g.at(400)), Selected::Accepted);
    g.modes.set(CaptureMode::Monitor, "test: off");
    g.cell.tick(g.at(410));
    assert_eq!(
        said(&g.out()[0]),
        (Some(2), Some(PlaceRefusal::Failed), PRIMARY, 2)
    );
    assert_eq!(g.target(), Target::PRIMARY);
}

/// The list edited: the offer is made again; an active place left out of it moves the session
/// to its start place.
#[test]
fn rule_4_the_list_edited_moves_an_active_place_gone_to_the_start_place() {
    let g = G::served(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    g.out();
    g.games(without_a2());
    assert!(g.cell.switching());
    g.carry_out(60);
    let pl = g.out().pop().expect("the new list");
    assert_eq!((ids(&pl), said(&pl)), (vec![A1, B1], (None, None, A1, 2)));
    let screen = G::served(CaptureMode::Monitor, vec![]);
    assert_eq!(screen.cell.select(A2, 1, screen.at(10)), Selected::Accepted);
    screen.carry_out(20);
    screen.games(without_a2());
    screen.carry_out(60);
    assert_eq!(screen.target(), Target::PRIMARY);
}

/// The revision rises exactly when the `pl` would differ: a name or a rule, not a window's state.
#[test]
fn rule_3_the_revision_rises_exactly_on_a_change_of_the_pl() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    g.show(vec![]);
    g.games(listed());
    assert_eq!(g.cell.heartbeat(), Some(0));
    assert!(
        g.out().is_empty(),
        "a window closing is a state, not the list"
    );
    let mut edited = listed();
    edited[0].shown.name = Some("Lineage".into());
    g.games(edited.clone());
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(1), 1));
    edited[1].shown.launch = true;
    g.games(edited.clone());
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(2), 1));
    g.games(edited.clone());
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(2), 0));
    // A name the text rule drops is not on the wire: another such name raises nothing.
    edited[0].shown.slot_names[0] = Some(" one".into());
    g.games(edited.clone());
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(3), 1));
    edited[0].shown.slot_names[0] = Some("two ".into());
    g.games(edited);
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(3), 0));
}

/// `ps`: the table's state of each offered slot that is not open, and nothing of a place the
/// session is not offered — `A2`, minimized in the table, left out of the cell's list.
#[test]
fn rule_6_ps_names_only_offered_slots() {
    let windows = vec![game_window(0x100, 11), minimized(0x200, 12)];
    for mode in [game(), CaptureMode::Monitor] {
        let g = G::served(mode, windows.clone());
        g.games(without_a2());
        assert_eq!(g.table.state(A2, &[]), Some(SlotState::Minimized));
        g.cell.query(false);
        let pl = g.out().pop().expect("the list");
        let SlotStates { ps, launching, .. } = g.cell.states(&[GameLaunch::None]).expect("served");
        assert_eq!(
            ps,
            PlaceStates::from([(B1.to_string(), PlaceState::Closed)])
        );
        assert!(ps.keys().all(|id| ids(&pl).contains(&id.as_str())));
        assert!(!launching);
    }
}

fn order_slots(g: &G, slots: &[&str]) {
    g.table.orders(
        slots.iter().map(|slot| ("test", *slot, None)),
        |_, _| Ok(0),
        &[],
        Instant::now(),
    );
    for slot in slots {
        assert_eq!(
            g.table.state(slot, &[GameLaunch::Pending; GAMES_MAX]),
            Some(SlotState::Launching)
        );
    }
}

/// The contract's `legacyGameState` (rule 10): the heartbeat's legacy `game` of a game place's `ps`
/// entry (`None`: open) and whether `input_held` is set. A place showing its launcher reads as an
/// open window.
fn legacy_game_state(
    state: Option<PlaceState>,
    held: bool,
) -> (afklink_protocol::GameWindowState, bool) {
    use afklink_protocol::GameWindowState as W;
    match state {
        None | Some(PlaceState::Launcher) if held => (W::Unfocused, false),
        None | Some(PlaceState::Launcher) => (W::Shown, false),
        Some(PlaceState::Minimized) => (W::Minimized, false),
        Some(PlaceState::Starting) => (W::Starting, false),
        Some(PlaceState::Launching) => (W::Absent, true),
        Some(PlaceState::Closed | PlaceState::Failed) => (W::Absent, false),
    }
}

/// Rule 10: what the slot's capture tells the session's status, and the heartbeat's `game` made
/// from it as today, are the contract's `legacyGameState` of the slot's `ps` entry, for every state.
#[test]
fn rule_10_the_legacy_game_matches_legacy_game_state_for_every_state() {
    // The contract's table, of the slot's `ps` entry and whether `input_held` is set.
    let legacy = legacy_game_state;
    let open = game_window(0x100, 11);
    let hidden = WindowInfo {
        visible: false,
        ..open.clone()
    };
    // Each case: the windows, the launch, an order, whether the window has the front; the `ps` entry.
    for (windows, launch, ordered, front, want) in [
        (vec![open.clone()], GameLaunch::None, false, true, None),
        (vec![open.clone()], GameLaunch::None, false, false, None),
        (
            vec![minimized(0x100, 11)],
            GameLaunch::None,
            false,
            false,
            Some(PlaceState::Minimized),
        ),
        (
            vec![hidden],
            GameLaunch::Pending,
            false,
            true,
            Some(PlaceState::Starting),
        ),
        (
            vec![],
            GameLaunch::Pending,
            true,
            true,
            Some(PlaceState::Launching),
        ),
        (
            vec![],
            GameLaunch::Pending,
            false,
            true,
            Some(PlaceState::Closed),
        ),
        (
            vec![],
            GameLaunch::Failed(PlaceGaveUp::Starts),
            false,
            true,
            Some(PlaceState::Failed),
        ),
        (
            vec![],
            GameLaunch::None,
            false,
            true,
            Some(PlaceState::Closed),
        ),
    ] {
        let g = G::served(game(), windows);
        if ordered {
            order_slots(&g, &[A1]);
        }
        let SlotStates { ps, launching, .. } = g.cell.states(&[launch]).expect("served");
        assert_eq!(ps.get(A1).copied(), want);
        let status = GameStatus::new();
        status.set_active(true);
        status.set_state(g.table.verdict(A1).state);
        status.set_focus(front);
        let hb = status
            .heartbeat()
            .expect("a game session")
            .with_launching(launching);
        // The heartbeat's `input_held`, by the computation the heartbeat task makes.
        let held = g.cell.input_held(Some(&hb), &status);
        assert_eq!(
            held.is_some(),
            want.is_none() && !front,
            "behind only while shown and not in front"
        );
        assert_eq!(
            (hb.state, hb.launching),
            legacy(want, held.is_some()),
            "{want:?}, in front {front}"
        );
    }
}

/// `ps` by each game's own launch, as the heartbeat reads them all (`HelperLaunch::launches`):
/// the second game's slot launches while its own helper state says so and the first game's does
/// not; `failed` only for the game given up; the legacy `launching` follows the active slot's game.
/// Positions are the list's: reordered, the table follows the list in force.
#[test]
fn each_slot_says_its_own_games_launch() {
    let g = G::served(game(), vec![]);
    order_slots(&g, &[A1, B1]);
    let ps = |g: &G| g.cell.states(&g.launch.launches()).expect("served");
    g.launch
        .set_at(1, GameLaunch::Pending, "test: game 2 launching");
    let SlotStates {
        ps: states,
        launching,
        ..
    } = ps(&g);
    assert_eq!(states.get(B1), Some(&PlaceState::Launching));
    assert_eq!(states.get(A1), Some(&PlaceState::Closed));
    assert!(
        !launching,
        "the session is on A1, whose game launches nothing"
    );
    g.launch.set_at(
        0,
        GameLaunch::Failed(PlaceGaveUp::Starts),
        "test: game 1 given up",
    );
    let SlotStates { ps: states, .. } = ps(&g);
    assert_eq!(
        (states.get(A1), states.get(A2), states.get(B1)),
        (
            Some(&PlaceState::Failed),
            Some(&PlaceState::Failed),
            Some(&PlaceState::Launching)
        )
    );
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert!(ps(&g).launching, "on B1 the legacy `launching` is game 2's");
    // The list reordered: game 2 is the first now, and position 0's launch is its own.
    let mut swapped = listed();
    swapped.swap(0, 1);
    g.table
        .refresh(|| swapped, &mut ScriptedSource::new(g.windows.clone()));
    order_slots(&g, &[B1]);
    let at_b1 = |launches: &[GameLaunch]| g.table.state(B1, launches);
    assert_eq!(
        at_b1(&[GameLaunch::Pending, GameLaunch::Failed(PlaceGaveUp::Starts)]),
        Some(SlotState::Launching)
    );
    assert_eq!(
        g.table.state(
            A1,
            &[GameLaunch::Pending, GameLaunch::Failed(PlaceGaveUp::Starts)]
        ),
        Some(SlotState::Failed(Some(PlaceGaveUp::Starts)))
    );
}

/// `pl.games[].rule` is `launch` only while the setting says so and the PC can launch the game
/// (the desktop app's word); a change raises the revision and sends the list at the heartbeat.
#[test]
fn rule_7_a_games_rule_is_launch_only_while_the_pc_can_launch_it() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let rules = |pl: &PlaceList| {
        pl.games
            .as_ref()
            .map(|games| games.iter().map(|game| game.rule).collect::<Vec<_>>())
    };
    g.cell.query(false);
    let first = g.out().pop().expect("the list");
    assert_eq!(rules(&first), Some(vec![GameRule::Launch, GameRule::None]));
    assert_eq!(g.cell.heartbeat(), Some(0));
    g.launch
        .set_launchable(0, false, "test: the helper needs the setup");
    assert_eq!(g.cell.heartbeat(), Some(1));
    let sent = g.out();
    assert_eq!(sent.len(), 1);
    assert_eq!(rules(&sent[0]), Some(vec![GameRule::None, GameRule::None]));
    // Game 2's setting is «none»: the PC's word alone changes nothing on the wire.
    g.launch.set_launchable(1, false, "test");
    assert_eq!((g.cell.heartbeat(), g.out().len()), (Some(1), 0));
    g.launch.set_launchable(0, true, "test: set up");
    assert_eq!(g.cell.heartbeat(), Some(2));
    assert_eq!(
        rules(&g.out().pop().expect("the list")),
        Some(vec![GameRule::Launch, GameRule::None])
    );
}

/// The PC's word changing during a switch: every `pl` sent during it — a `plq`'s answer, a refused
/// `pls` — carries the old rules with the old revision; after it, the new rules with a new one.
#[test]
fn rule_3_a_rule_changed_during_a_switch_waits_for_its_end() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let rules = |pl: &PlaceList| pl.games.as_ref().map(|gs| gs[0].rule);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    let rev = g.cell.heartbeat().expect("served");
    g.out();
    g.launch
        .set_launchable(0, false, "test: the helper needs the setup");
    assert_eq!(g.cell.heartbeat(), Some(rev), "nothing during the switch");
    g.cell.query(false);
    assert_eq!(
        g.cell.select(B1, 2, g.at(15)),
        Selected::Refused(PlaceRefusal::Failed)
    );
    let during = g.out();
    assert_eq!(during.len(), 2, "{during:?}");
    for pl in &during {
        assert_eq!((pl.rev, rules(pl)), (rev, Some(GameRule::Launch)));
    }
    g.carry_out(20);
    let ended = g.out().pop().expect("the switch's answer");
    assert_eq!(
        rules(&ended),
        Some(GameRule::Launch),
        "its revision's rules"
    );
    let after = g.cell.heartbeat().expect("served");
    assert!(after > ended.rev, "{after} after {}", ended.rev);
    let sent = g.out().pop().expect("the list");
    assert_eq!((sent.rev, rules(&sent)), (after, Some(GameRule::None)));
}

#[test]
fn a_slots_name_never_reaches_a_log_line() {
    let log = logged(|| {
        let g = G::served(game(), vec![game_window(0x100, 11)]);
        assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
        g.carry_out(20);
        g.cell.heartbeat();
        let _ = g.cell.states(&[GameLaunch::Pending]);
        let mut renamed = listed();
        renamed[0].shown.slot_names[0] = Some("Новое".into());
        g.games(renamed);
        g.modes.set(CaptureMode::Monitor, "test: off");
        g.cell.tick(g.at(100));
        g.carry_out(120);
    });
    assert!(log.contains("places:"), "the cell said what it did");
    for name in ["Основа", "Бафер", "Lineage", "Новое"] {
        assert!(!log.contains(name), "{name} in:\n{log}");
    }
}

// ── The closed-window rule's core half: who the helper acts for ─────────────────────────────────

/// The game access over the test list, game-only off.
fn helper() -> GameAccess {
    GameAccess::new(GamePolicy {
        no_game: false,
        game_only: false,
        for_guests: false,
        whole_screen: Default::default(),
        games: listed(),
    })
}

/// `id`'s session of `g` — a viewer who is not the PC's owner — connected, served places.
fn joined(access: &GameAccess, id: &str, g: &G) {
    joined_as(access, id, g, 7, &[]);
}

/// `id`'s session of `g` by the PC's owner.
fn joined_by_owner(access: &GameAccess, id: &str, g: &G) {
    let owner = afklink_transport::BindingInfo {
        telegram_user_id: 1,
        username: None,
        first_name: None,
        role: Some(afklink_protocol::BindingRole::Owner),
        via: None,
        parties: Vec::new(),
    };
    joined_as(access, id, g, 1, &[owner]);
}

fn joined_as(
    access: &GameAccess,
    id: &str,
    g: &G,
    user: i64,
    bindings: &[afklink_transport::BindingInfo],
) {
    let _ = access.open(id, user, bindings);
    assert!(access.connected(id));
    access.set_places(id, g.cell.clone());
}

/// Armed: an accepted select, or 5 s since `input` opened. A closed start slot asks for nothing
/// before.
#[test]
fn rule_7_a_closed_start_slot_asks_for_a_launch_only_once_armed() {
    let g = G::served(game(), vec![]);
    g.cell.query(false);
    let offered = g.out().pop().expect("the current list");
    assert!(offered.choose);
    let access = helper();
    joined(&access, "s1", &g);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Closed)
    );
    let grace = Instant::now() + START_RULE_GRACE + Duration::from_millis(10);
    g.cell.tick(grace);
    assert!(g.out().is_empty(), "arming alone does not send a list");
    assert!(g
        .cell
        .armed_slot(grace)
        .is_some_and(|a| a.closed && a.slot == A1));
    g.cell.query(true);
    let late = g.out().pop().expect("the current list after grace");
    assert_eq!(
        late,
        PlaceList {
            choose: false,
            ..offered
        }
    );
    assert!(
        g.cell.armed_slot(grace).is_some(),
        "a late reply cannot disarm"
    );
    assert_eq!(g.cell.select(A1, 1, Instant::now()), Selected::Answered);
    let seen = access.helper_sessions();
    assert_eq!(
        (seen.launch, seen.game_only),
        (vec![0], vec!["s1".to_string()])
    );
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Launching),
        "ordered for the launch"
    );
}

#[test]
fn rule_7_choosing_waits_for_an_accepted_select_even_after_input_reopens() {
    let g = G::new(game(), vec![]);
    g.games(listed());
    g.carry_out(0);
    g.cell.input_opened();
    let offered = g.out().pop().expect("the first list");
    assert!(offered.choose);

    g.cell.query(true);
    assert_eq!(g.out(), std::slice::from_ref(&offered));
    g.cell.input_closed();
    g.cell.input_opened();
    assert_eq!(g.out(), std::slice::from_ref(&offered));
    let later = Instant::now() + START_RULE_GRACE + Duration::from_millis(10);
    g.cell.tick(later);
    assert!(g.out().is_empty());
    assert!(g.cell.armed_slot(later).is_none());
    g.cell.query(false);
    assert_eq!(g.out(), std::slice::from_ref(&offered));
    assert_eq!(
        g.cell.select("not-a-place", 1, later),
        Selected::Refused(PlaceRefusal::Unknown)
    );
    assert!(g.out()[0].choose);
    assert!(g.cell.armed_slot(later).is_none());

    assert_eq!(g.cell.select(A1, 2, later), Selected::Answered);
    assert_eq!(
        g.out(),
        [PlaceList {
            choose: false,
            re: Some(2),
            ..offered
        }]
    );
    assert!(g
        .cell
        .armed_slot(later)
        .is_some_and(|a| a.closed && a.slot == A1));
}

#[test]
fn rule_7_a_list_cut_to_one_place_leaves_nothing_to_choose_and_the_grace_arms() {
    let g = G::served(game(), vec![]);
    g.cell.query(true);
    let later = || Instant::now() + START_RULE_GRACE + Duration::from_millis(10);
    assert!(
        g.cell.armed_slot(later()).is_none(),
        "two places: only a pls arms"
    );
    let mut one = without_a2();
    one.truncate(1);
    g.games(one);
    assert!(!g.out().pop().expect("one place now").choose);
    // The first look sees it and starts the grace; nothing is armed at once.
    assert!(g.cell.armed_slot(Instant::now()).is_none());
    assert!(g.cell.armed_slot(later()).is_some());
}

/// A place the session left waits only for a game the PC launches: «закрыто» without «запустить»
/// pressed and left asks for nothing when the owner turns the launching on later.
#[test]
fn rule_7_a_place_left_waits_only_for_a_game_the_pc_launches() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    g.launch
        .set_launchable(0, false, "test: «Ничего не делать»");
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    access.helper_sessions();
    assert_eq!(g.cell.select(PRIMARY, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    assert!(access.helper_sessions().launch.is_empty());
    g.launch.set_launchable(0, true, "test: «Запускать игру»");
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
}

/// The PC's only game with one window: its order ends as the session leaves it, so the helper, which
/// then raises that window whoever asked, does not bring it up over the desktop.
#[test]
fn rule_7_the_only_window_is_asked_for_only_while_the_session_is_on_it() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let mut one = without_a2();
    one.truncate(1);
    g.games(one.clone());
    let access = GameAccess::new(GamePolicy {
        no_game: false,
        game_only: false,
        for_guests: false,
        whole_screen: Default::default(),
        games: one,
    });
    joined_by_owner(&access, "s-owner", &g);
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    assert_eq!(g.cell.select(PRIMARY, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
}

#[test]
fn rule_7_a_single_place_keeps_grace_and_a_screen_never_offers_choice() {
    let single = G::new(game(), vec![]);
    let mut one = without_a2();
    one.truncate(1);
    single.games(one);
    single.carry_out(0);
    single.cell.input_opened();
    assert!(!single.out()[0].choose);
    let later = Instant::now() + START_RULE_GRACE + Duration::from_millis(10);
    assert!(single.cell.armed_slot(later).is_some());

    let screen = G::served(CaptureMode::Monitor, vec![]);
    screen.cell.query(true);
    assert!(!screen.out()[0].choose);
    screen.modes.set(game(), "test: changed to game mode");
    screen
        .cell
        .tick(Instant::now() + START_RULE_GRACE + Duration::from_millis(10));
    assert!(screen.cell.armed_slot(Instant::now()).is_some());
}

/// Leaving a slot preserves its order, while `front` follows the selected slot's own window.
#[test]
fn rule_7_launch_stays_queued_but_front_follows_the_session() {
    let g = G::served(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    g.show(vec![game_window(0x200, 12)]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A1, 1, Instant::now()), Selected::Answered);
    let seen = access.helper_sessions();
    assert_eq!((seen.launch.as_slice(), seen.front), (&[0][..], None));
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    assert_eq!(g.cell.select(A2, 2, Instant::now()), Selected::Accepted);
    g.carry_out(20);
    let seen = access.helper_sessions();
    assert_eq!(seen.launch, vec![0]);
    assert_eq!(
        seen.front,
        Some(HelperFront {
            hwnd: 0x200,
            pid: 12
        })
    );
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Launching),
        "the order outlives a move to a different place"
    );
    assert_eq!(
        g.cell
            .select(B1, 3, Instant::now() + Duration::from_millis(300)),
        Selected::Accepted
    );
    g.carry_out(40);
    let seen = access.helper_sessions();
    assert_eq!((seen.launch.as_slice(), seen.front), (&[0, 1][..], None));
    assert_eq!(
        g.table.state(B1, &[GameLaunch::None, GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    access.close("s1");
    assert_eq!(
        g.table.state(B1, &[GameLaunch::None, GameLaunch::Pending]),
        Some(SlotState::Closed),
        "the last session served places takes its orders with it"
    );
}

/// Two sessions on one closed slot ask once. An owner returning to the desktop keeps its order.
#[test]
fn rule_7_two_sessions_on_one_closed_slot_ask_once() {
    let guest = G::served(game(), vec![]);
    let owner = guest.beside(CaptureMode::Monitor);
    let access = helper();
    joined(&access, "s-guest", &guest);
    joined_by_owner(&access, "s-owner", &owner);
    assert_eq!(guest.cell.select(A1, 1, Instant::now()), Selected::Answered);
    assert_eq!(owner.cell.select(A1, 1, Instant::now()), Selected::Accepted);
    owner.carry_out(20);
    let seen = access.helper_sessions();
    assert_eq!(seen.launch, vec![0]);
    assert_eq!(seen.game_only, ["s-guest", "s-owner"]);
    assert_eq!(
        owner
            .cell
            .select(PRIMARY, 2, Instant::now() + Duration::from_millis(300)),
        Selected::Accepted
    );
    owner.carry_out(40);
    let seen = access.helper_sessions();
    assert_eq!(
        (seen.launch, seen.game_only),
        (vec![0], vec!["s-guest".to_string(), "s-owner".to_string()])
    );
    assert!(seen.front.is_none());
    access.close("s-guest");
    assert_eq!(access.helper_sessions().launch, vec![0]);
    access.close("s-owner");
    assert_eq!(
        guest.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Closed)
    );
}

#[test]
fn rule_7_owner_can_order_a_second_place_while_the_first_launches() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let access = helper();
    joined_by_owner(&access, "owner", &g);
    for (id, seq, at) in [(A1, 1, 10), (A2, 2, 40)] {
        assert_eq!(g.cell.select(id, seq, g.at(at)), Selected::Accepted);
        g.carry_out(at + 10);
        let seen = access.helper_sessions();
        assert_eq!(seen.game_only, ["owner"]);
        assert_eq!(seen.launch, vec![0]);
    }
    g.show(vec![game_window(0x100, 11)]);
    assert_eq!(g.table.window(A1), Some((0x100, 11)));
    let seen = access.helper_sessions();
    assert_eq!(seen.launch, vec![0]);
    assert_eq!(seen.front, None);
    g.show(vec![game_window(0x100, 11), game_window(0x200, 12)]);
    assert_eq!(g.table.window(A2), Some((0x200, 12)));
    let seen = access.helper_sessions();
    assert!(seen.launch.is_empty());
    assert_eq!(
        seen.front,
        Some(HelperFront {
            hwnd: 0x200,
            pid: 12
        })
    );
}

#[test]
fn rule_7_rapid_selections_enqueue_both_places_before_the_first_helper_look() {
    let g = G::served(game(), vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(g.cell.select(A1, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    let SlotStates { ps, launching, .. } = g.cell.states(&[GameLaunch::Pending]).unwrap();
    assert_eq!(
        (ps.get(A1), ps.get(A2), launching),
        (
            Some(&PlaceState::Launching),
            Some(&PlaceState::Launching),
            true,
        )
    );
    g.show(vec![game_window(0x200, 12)]);
    assert_eq!(g.table.window(A2), Some((0x200, 12)));
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    assert_eq!(
        access.helper_sessions().front,
        None,
        "the queued place is not the active place"
    );
    g.show(vec![game_window(0x200, 12), game_window(0x100, 11)]);
    assert_eq!(g.table.window(A1), Some((0x100, 11)));
    assert!(access.helper_sessions().launch.is_empty());
}

#[test]
fn rule_7_a_buffered_order_expires_when_the_slot_fills_before_the_helper_look() {
    for stays_open in [true, false] {
        let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
        let access = helper();
        joined(&access, "s1", &g);
        assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
        g.carry_out(20);
        assert_eq!(g.cell.select(PRIMARY, 2, g.at(40)), Selected::Accepted);
        g.carry_out(50);
        g.show(vec![game_window(0x100, 11), game_window(0x200, 12)]);
        if !stays_open {
            g.show(vec![game_window(0x100, 11)]);
        }
        let seen = access.helper_sessions();
        assert!(
            seen.launch.is_empty() && seen.game_only.is_empty(),
            "{seen:?}"
        );
    }
}

#[test]
fn rule_7_failed_launch_discards_other_orders_and_keeps_the_active_level_request() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(g.cell.select(A1, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    g.launch
        .set_at(0, GameLaunch::Failed(PlaceGaveUp::Starts), "test");
    assert_eq!(
        access.helper_sessions().launch,
        vec![0],
        "the current place still asks"
    );
    assert_eq!(
        g.table
            .state(A2, &[GameLaunch::Failed(PlaceGaveUp::Starts)]),
        Some(SlotState::Failed(Some(PlaceGaveUp::Starts)))
    );
    assert_eq!(
        g.table.state(A2, &[GameLaunch::Pending]),
        Some(SlotState::Closed)
    );
    assert_eq!(g.cell.select(A2, 3, g.at(70)), Selected::Accepted);
    g.carry_out(80);
    assert_eq!(
        access.helper_sessions().launch,
        vec![0],
        "the new current place still asks"
    );
    assert_eq!(
        g.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Closed)
    );
    assert_eq!(g.cell.select(PRIMARY, 4, g.at(100)), Selected::Accepted);
    g.carry_out(110);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
}

#[test]
fn rule_7_replacing_a_session_under_the_same_id_drops_its_orders() {
    let old = G::served(CaptureMode::Monitor, vec![]);
    let replacement = old.beside(CaptureMode::Monitor);
    let access = helper();
    joined(&access, "s1", &old);
    assert_eq!(old.cell.select(A1, 1, old.at(10)), Selected::Accepted);
    old.carry_out(20);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    assert_eq!(old.cell.select(A2, 2, old.at(40)), Selected::Accepted);
    old.carry_out(50);
    joined(&access, "s1", &replacement);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
}

/// A session not connected yet — its viewer receives nothing — orders nothing, armed on a closed
/// slot or with selections waiting: the helper neither launches nor acts for it.
#[test]
fn rule_7_a_session_not_connected_orders_no_launch() {
    let g = G::served(game(), vec![]);
    let access = helper();
    let _ = access.open("s1", 7, &[]);
    access.set_places("s1", g.cell.clone());
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Answered);
    assert_eq!(g.cell.select(A2, 2, g.at(20)), Selected::Accepted);
    g.carry_out(30);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
    for id in [A1, A2] {
        assert_eq!(
            g.table.state(id, &[GameLaunch::Pending]),
            Some(SlotState::Closed)
        );
    }
}

/// A session that ended takes its selections the helper has not looked at yet with it, and one its
/// cell accepts after the end orders nothing: the other session's look launches nothing.
#[test]
fn rule_7_an_ended_session_orders_no_launch() {
    let gone = G::served(game(), vec![]);
    let other = gone.beside(CaptureMode::Monitor);
    let access = helper();
    joined(&access, "s1", &gone);
    joined(&access, "s2", &other);
    assert_eq!(gone.cell.select(A2, 1, gone.at(10)), Selected::Accepted);
    gone.carry_out(20);
    access.close("s1");
    assert_eq!(gone.cell.select(B1, 2, gone.at(40)), Selected::Accepted);
    gone.carry_out(50);
    let seen = access.helper_sessions();
    assert!(
        seen.launch.is_empty() && seen.game_only.is_empty(),
        "{seen:?}"
    );
    for id in [A2, B1] {
        assert_eq!(
            gone.table.state(id, &[GameLaunch::Pending; 2]),
            Some(SlotState::Closed)
        );
    }
}

/// The check every test's `pl` passes through refuses what `gamesAgree` refuses.
#[test]
fn games_agree_refuses_what_the_contract_refuses() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.cell.query(false);
    let base = g.out().pop().expect("the list: monitors, then A1, A2, B1");
    assert!(games_agree(&base));
    let game = |g: u32| PlaceGame {
        g,
        name: None,
        rule: GameRule::None,
    };
    let mut broken = Vec::new();
    for games in [
        None,
        Some(vec![game(1)]),
        Some(vec![game(2), game(1)]),
        Some(vec![game(1), game(2), game(3)]),
    ] {
        broken.push(PlaceList {
            games,
            ..base.clone()
        });
    }
    let mut gap = base.clone();
    if let Place::Game(p) = &mut gap.list[3] {
        p.n = 3;
    }
    broken.push(gap);
    let mut order = base.clone();
    order.list.swap(1, 2);
    broken.push(order);
    let mut none = base.clone();
    none.list.truncate(2);
    broken.push(none);
    for l in broken {
        assert!(!games_agree(&l), "{l:?}");
    }
}

/// Armed only by an accepted select or the grace: a `pls` refused — an unknown id, or one during
/// the session's first switch — arms nothing, so a closed start slot asks for nothing before the
/// grace.
#[test]
fn rule_7_a_refused_pls_arms_nothing() {
    let g = G::served(game(), vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(
        g.cell.select("not-a-place", 1, g.at(10)),
        Selected::Refused(PlaceRefusal::Unknown)
    );
    assert_eq!(g.cell.armed_slot(Instant::now()), None);
    assert!(access.helper_sessions().launch.is_empty());

    let first = G::new(game(), vec![]);
    first.games(listed());
    first.cell.input_opened();
    assert!(first.cell.switching(), "the first place's switch");
    assert_eq!(
        first.cell.select(A2, 1, first.at(10)),
        Selected::Refused(PlaceRefusal::Failed)
    );
    assert_eq!(
        first.cell.armed_slot(Instant::now()),
        None,
        "a select refused for the switch under way arms nothing"
    );
    let access = helper();
    joined(&access, "s2", &first);
    assert!(access.helper_sessions().launch.is_empty(), "under way");
    first.carry_out(20);
    assert!(
        access.helper_sessions().launch.is_empty(),
        "nothing asked for the closed start slot before the grace"
    );
    let grace = Instant::now() + START_RULE_GRACE + Duration::from_millis(10);
    assert_eq!(
        first.cell.armed_slot(grace).map(|a| a.slot),
        Some(A1.into())
    );
}

/// While a select's switch is under way, the armed place is the one it goes to, never the one it
/// is leaving.
#[test]
fn rule_7_the_armed_place_is_where_a_switch_goes() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    assert!(g.cell.switching());
    let armed = g
        .cell
        .armed_slot(Instant::now())
        .expect("armed by the select");
    assert_eq!((armed.slot.as_str(), armed.closed), (A2, true));
}

/// A game session does not depend on the monitors' read: unreadable, or with no primary, its
/// games are taken; a screen session keeps its rule (no primary, no places).
#[test]
fn a_game_session_takes_its_games_whatever_became_of_the_monitors() {
    let no_primary: Vec<MonitorFacts> = two()
        .into_iter()
        .map(|m| MonitorFacts {
            primary: false,
            ..m
        })
        .collect();
    for monitors in [
        Err("display configuration unreadable".to_string()),
        Ok(Vec::new()),
        Ok(no_primary),
    ] {
        let read = |monitors| {
            Ok::<_, String>(Listed {
                monitors,
                games: listed(),
            })
        };
        let g = G::new(game(), vec![game_window(0x100, 11)]);
        g.cell.set_list(read(monitors.clone()), g.at(0));
        g.carry_out(0);
        g.cell.input_opened();
        let pl = g.out().pop().expect("its game places");
        assert_eq!(ids(&pl), vec![A1, A2, B1], "{monitors:?}");
        assert_eq!(g.target(), slot(A1));
        let screen = G::new(CaptureMode::Monitor, vec![]);
        screen.cell.set_list(read(monitors), screen.at(0));
        screen.cell.input_opened();
        assert_eq!(screen.cell.heartbeat(), None);
    }
}

/// `launch` names a game by its position in the list in force when the helper looks: after the
/// owner reorders the list it follows the slot; a slot left out of the list asks for nothing.
#[test]
fn rule_7_launch_names_the_game_by_the_list_in_force() {
    let g = G::served(game(), vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(access.helper_sessions().launch, vec![1]);
    let policy = |games| GamePolicy {
        no_game: false,
        game_only: false,
        for_guests: false,
        whole_screen: Default::default(),
        games,
    };
    let mut reordered = listed();
    reordered.reverse();
    access.set_policy(policy(reordered), "test: the list reordered");
    assert_eq!(
        access.helper_sessions().launch,
        vec![0],
        "B1's game is the first now, though the cell has not read the list again"
    );
    access.set_policy(policy(listed()[..1].to_vec()), "test: B1's game removed");
    assert!(access.helper_sessions().launch.is_empty());
}

/// A place waiting in the queue removed from the settings: at the helper's next look its order goes
/// and its game is asked for no launch, even before the table looks again; the other game's order
/// keeps its place through both looks.
#[test]
fn rule_7_a_queued_place_removed_from_the_settings_launches_nothing() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    for (id, s, at) in [(A2, 1, 10), (B1, 2, 40), (PRIMARY, 3, 70)] {
        assert_eq!(g.cell.select(id, s, g.at(at)), Selected::Accepted);
        g.carry_out(at + 10);
    }
    assert_eq!(access.helper_sessions().launch, vec![0, 1]);
    let pending = [GameLaunch::Pending; 2];
    let mut policy = access.policy();
    policy.games = without_a2();
    access.set_policy(policy, "test: A2 removed");
    let seen = access.helper_sessions();
    assert_eq!(
        (seen.launch, seen.game_only),
        (vec![1], vec!["s1".to_string()])
    );
    assert_eq!(g.table.state(A2, &pending), Some(SlotState::Closed));
    assert_eq!(g.table.state(B1, &pending), Some(SlotState::Launching));
    g.table
        .refresh(without_a2, &mut ScriptedSource::new(g.windows.clone()));
    g.games(without_a2());
    assert_eq!(access.helper_sessions().launch, vec![1]);
    assert_eq!(g.table.state(B1, &pending), Some(SlotState::Launching));
}

/// The list emptied mid-session (the only game removed) under a game session: from the policy's
/// change on the helper is asked for no launch, and at the cell's next read the session has no
/// places — black frames, no `pl`, and the launch it had buffered is gone.
#[test]
fn the_list_emptied_mid_session_leaves_a_game_session_black_with_nothing_to_launch() {
    let g = G::served(game(), vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(access.helper_sessions().launch, vec![1]);
    let mut policy = access.policy();
    policy.games = Vec::new();
    access.set_policy(policy, "test: the only game removed");
    assert!(access.helper_sessions().launch.is_empty());
    // A select before the cell reads the list again: its launch is buffered, then dropped.
    assert_eq!(g.cell.select(A2, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    g.out();
    *lock(&g.policy) = Vec::new();
    g.games(Vec::new());
    assert!(g.out().is_empty(), "no pl");
    assert_eq!(g.cell.heartbeat(), None);
    assert_eq!(g.target(), Target::Black);
    let later = Instant::now() + START_RULE_GRACE * 2;
    let (capable, armed, requests) = g.cell.helper_places(later);
    assert!(!capable, "not capable");
    assert!(armed.is_none(), "{armed:?}");
    assert!(requests.is_empty(), "{requests:?}");
    assert!(access.helper_sessions().launch.is_empty());
    g.cell.query(false);
    assert!(g.out().is_empty(), "no pl on a plq either");
}

#[test]
fn rule_7_a_shifted_game_keeps_orders_in_a_formerly_failed_position() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let access = helper();
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(g.cell.select(PRIMARY, 2, g.at(40)), Selected::Accepted);
    g.carry_out(50);
    g.launch.set_at(
        0,
        GameLaunch::Failed(PlaceGaveUp::Starts),
        "test: game A failed",
    );
    assert_eq!(access.helper_sessions().launch, vec![1]);

    let mut policy = access.policy();
    policy.games.remove(0);
    // Two windows still: an only one is asked for while the session is on it alone.
    policy.games[0].slots.push("gw-00000b02".into());
    access.set_policy(policy, "test: removed game A");
    assert_eq!(g.launch.at(0), GameLaunch::None);
    assert_eq!(access.helper_sessions().launch, vec![0]);
}

/// `front`: the owner's own session's window, whoever is first by id; then the first by id.
#[test]
fn rule_7_front_is_the_owners_session_first() {
    let guest = G::served(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    let owner = guest.beside(game());
    assert_eq!(guest.cell.select(A1, 1, guest.at(10)), Selected::Answered);
    assert_eq!(owner.cell.select(A2, 1, owner.at(10)), Selected::Accepted);
    owner.carry_out(20);
    let access = helper();
    joined(&access, "a-guest", &guest);
    joined_by_owner(&access, "b-owner", &owner);
    let window = |hwnd, pid| Some(HelperFront { hwnd, pid });
    let seen = access.helper_sessions();
    assert_eq!(seen.front, window(0x200, 12));
    assert!(seen.front_is_game && !seen.elsewhere, "{seen:?}");
    let first = seen.live_since.expect("two live");
    access.close("b-owner");
    let seen = access.helper_sessions();
    assert_eq!(
        (seen.front, seen.live_since),
        (window(0x100, 11), Some(first)),
        "the guest's began first"
    );
}

/// `elsewhere`: one session on a game slot does not hide another on a monitor, nor its own launch
/// still queued after it went to one.
#[test]
fn a_session_off_the_game_slots_is_told_beside_the_one_on_them() {
    let game_viewer = G::served(game(), vec![game_window(0x100, 11)]);
    let desktop = game_viewer.beside(CaptureMode::Monitor);
    assert_eq!(
        game_viewer.cell.select(A1, 1, game_viewer.at(10)),
        Selected::Answered
    );
    let access = helper();
    joined(&access, "a-game", &game_viewer);
    assert!(!access.helper_sessions().elsewhere);
    joined_by_owner(&access, "b-desktop", &desktop);
    let seen = access.helper_sessions();
    assert!(seen.elsewhere && seen.front.is_some(), "{seen:?}");
    access.close("a-game");

    // The launch it asked for is still queued: the helper acts for it, and it is on the monitor.
    assert_eq!(
        desktop.cell.select(B1, 1, desktop.at(10)),
        Selected::Accepted
    );
    desktop.carry_out(20);
    assert_eq!(
        desktop.cell.select(PRIMARY, 2, desktop.at(40)),
        Selected::Accepted
    );
    desktop.carry_out(50);
    let seen = access.helper_sessions();
    assert_eq!(seen.game_only, ["b-desktop"]);
    assert!(seen.elsewhere && seen.front.is_none(), "{seen:?}");
}

/// A game session's first place is reached through a gated switch: input is discarded until the
/// slot's keyframe; with no frame, the switch ends at its cap and the gate opens.
#[test]
fn rule_4_a_game_sessions_first_place_is_gated_until_its_keyframe() {
    let g = G::new(game(), vec![game_window(0x100, 11)]);
    g.games(listed());
    g.cell.input_opened();
    assert!(g.cell.switching());
    for m in INJECTING {
        assert_eq!(g.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    g.carry_out(10);
    assert!(!g.cell.switching());
    assert_ne!(
        g.cell.input_target(&msg(INJECTING[0])),
        InputTarget::Discard
    );

    let capped = G::new(game(), vec![]);
    capped.games(listed());
    capped.cell.input_opened();
    capped
        .cell
        .tick(capped.at(0) + SWITCH_WITHIN - Duration::from_millis(1));
    assert!(capped.cell.switching());
    capped.cell.tick(capped.at(0) + SWITCH_WITHIN);
    assert!(!capped.cell.switching(), "the gate opens at the cap");
    assert_eq!(capped.target(), slot(A1));
}

/// A game mode with a monitor place makes no capture at all: never the monitor's.
#[test]
fn a_game_mode_with_a_monitor_place_makes_no_monitor_capture() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let capture = Arc::new(Mutex::new(CaptureWorld::default()));
    let backends = fake_backends(&capture, &Arc::new(Mutex::new(EncoderWorld::default())));
    // The cell decides on a screen session's mode; the capture holds a game mode.
    let g = G::served(CaptureMode::Monitor, vec![]);
    let source = SessionCapture::new(
        backends,
        Arc::new(CaptureModeCell::new(game())),
        Arc::new(GameStatus::new()),
        g.cell.clone(),
    );
    assert_eq!(source.place(), &Target::PRIMARY);
    assert!(source.make().is_err());
    let w = lock(&capture);
    assert_eq!((w.created, w.game_created), (0, 0));
}

/// Closing one of two sessions removes its order immediately and keeps the other's.
#[test]
fn rule_7_closing_one_of_two_sessions_keeps_the_others_order() {
    let guest = G::served(game(), vec![]);
    let other = guest.beside(game());
    let access = helper();
    joined(&access, "s1", &guest);
    joined(&access, "s2", &other);
    assert_eq!(guest.cell.select(A1, 1, guest.at(10)), Selected::Answered);
    assert_eq!(other.cell.select(A2, 1, other.at(10)), Selected::Accepted);
    other.carry_out(20);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    assert_eq!(
        guest.table.state(A2, &[GameLaunch::Pending]),
        Some(SlotState::Launching)
    );
    access.close("s2");
    assert_eq!(
        guest.table.state(A2, &[GameLaunch::Pending]),
        Some(SlotState::Closed)
    );
    assert_eq!(
        guest.table.state(A1, &[GameLaunch::Pending]),
        Some(SlotState::Launching),
        "still ordered"
    );
}

// ── Input into a window place ───────────────────────────────────────────────────────────────────

use crate::cursor_report::on_active_place;
use crate::game::CaptureGeometry;
use crate::game_input::{to_scope, InputScopeSource};
use crate::input_session::InputSession;
use crate::traits::{CursorSample, GameInputWindow, GameScope, InputInjector, InputScope};

/// The slot window's client area on screen in these tests.
const CLIENT: ScreenRect = ScreenRect {
    left: 100,
    top: 50,
    right: 1700,
    bottom: 950,
};

/// An injector that keeps each event with the scope it was handed over in.
#[derive(Default)]
struct Scopes(Mutex<Vec<(InputMessage, InputScope)>>);

impl InputInjector for Scopes {
    fn inject(&self, _: &InputMessage) -> anyhow::Result<()> {
        Ok(())
    }
    fn inject_scoped(&self, event: &InputMessage, scope: &InputScope) -> anyhow::Result<()> {
        lock(&self.0).push((event.clone(), *scope));
        Ok(())
    }
    fn release_all(&self) {}
}

/// What a slot's capture tells the session's status: window `hwnd` of `pid` shown, its picture at
/// [`CLIENT`].
fn captured(status: &GameStatus, hwnd: usize, pid: u32) {
    status.set_state(GameWindowState::Shown);
    assert!(status.show_window(hwnd, pid, crate::game::WindowOf::Slot));
    status.set_geometry(CaptureGeometry {
        hwnd,
        client: CLIENT,
        source: (1600, 900),
    });
}

/// A session's scope source over `g`'s places, with its own game status.
fn scope_of(g: &G) -> (Arc<InputScopeSource>, Arc<GameStatus>) {
    let status = Arc::new(GameStatus::new());
    let source = InputScopeSource::new(g.modes.clone(), status.clone(), g.cell.clone());
    (Arc::new(source), status)
}

/// A screen session on a slot: every event goes in the game scope with the window the capture
/// shows — its process for the press rule, its client area for the mapping — and never in the
/// desktop's; with no window, a scope that passes nothing but releases.
#[test]
fn a_screen_session_on_a_slot_puts_its_input_into_the_slots_window_never_the_desktop() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    let injector = Arc::new(Scopes::default());
    let session = InputSession::with_scope(injector.clone(), source);
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    captured(&status, 0x100, 11);
    g.carry_out(20);
    for m in INJECTING {
        let event = msg(m);
        assert_eq!(g.cell.input_target(&event), InputTarget::Window, "{m}");
        assert!(session
            .inject_to(&event, g.cell.input_target(&event))
            .unwrap());
    }
    let window = InputScope::Game(GameScope {
        state: GameWindowState::Shown,
        window: Some(GameInputWindow {
            hwnd: 0x100,
            pid: 11,
            client: CLIENT,
            launcher: false,
        }),
    });
    let handed = std::mem::take(&mut *lock(&injector.0));
    assert_eq!(handed.len(), INJECTING.len());
    assert!(
        handed.iter().all(|(_, scope)| *scope == window),
        "{handed:?}"
    );

    // The window gone (the slot's capture shows black): nothing but releases, never the desktop.
    status.set_state(GameWindowState::Absent);
    assert!(session
        .inject_to(&msg(INJECTING[0]), InputTarget::Window)
        .unwrap());
    assert_eq!(
        lock(&injector.0).pop().map(|(_, scope)| scope),
        Some(InputScope::Game(GameScope {
            state: GameWindowState::Absent,
            window: None
        }))
    );
}

/// Monitor → slot → monitor: each select is accepted (its caller releases what was held), input
/// is discarded until the place's keyframe and the scope passes nothing but releases meanwhile,
/// and the scope changes with the place each way.
#[test]
fn a_switch_between_a_monitor_and_a_slot_changes_the_scope_each_way() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    captured(&status, 0x100, 11);
    assert_eq!(source.scope(), InputScope::Desktop, "on the primary");
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    let held = InputScope::Game(GameScope {
        window: None,
        ..status.game_scope()
    });
    for m in INJECTING {
        assert_eq!(g.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    assert_eq!(source.scope(), held, "until the slot's keyframe");
    g.carry_out(20);
    assert_eq!(source.scope(), InputScope::Game(status.game_scope()));
    assert!(source.scope().game_window().is_some());
    assert_eq!(g.cell.select(PRIMARY, 2, g.at(400)), Selected::Accepted);
    assert_eq!(source.scope(), held, "leaving the slot: releases only");
    g.carry_out(420);
    assert_eq!(source.scope(), InputScope::Desktop);
}

/// The cursor report of a screen session follows its place: the window's client area on a slot,
/// the desktop on the primary.
#[test]
fn the_cursor_report_of_a_screen_session_is_in_its_places_space() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    captured(&status, 0x100, 11);
    let sample = CursorSample {
        x: 900,
        y: 500,
        width: 3840,
        height: 2160,
        visible: true,
        shape: 0x10003,
        unshown: None,
    };
    let reported = || {
        let space = source.scope();
        let s = on_active_place(to_scope(sample, &space), &space, Some(&g.cell));
        (s.x, s.y, s.width, s.height)
    };
    assert_eq!(reported(), (900, 500, 3840, 2160));
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(reported(), (800, 450, 1600, 900));
}

/// The scope with places off is today's for every session; a game session's comes from its mode
/// first with places on too, a switch under way or not.
#[test]
fn the_scope_is_todays_with_places_off_and_a_game_sessions_with_them_on() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let status = Arc::new(GameStatus::new());
    captured(&status, 0x100, 11);
    let off = Arc::new(PlacesCell::new("s1", false, modes.clone()));
    let source = InputScopeSource::new(modes.clone(), status.clone(), off.clone());
    assert_eq!(off.window_place(), None);
    assert_eq!(source.scope(), InputScope::Desktop);
    modes.set(game(), "test: «Только игра» on");
    assert_eq!(source.scope(), InputScope::Game(status.game_scope()));

    let g = G::served(game(), vec![game_window(0x100, 11), game_window(0x200, 12)]);
    let (source, status) = scope_of(&g);
    status.set_active(true);
    captured(&status, 0x100, 11);
    assert_eq!(source.scope(), InputScope::Game(status.game_scope()));
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    assert_eq!(source.scope(), InputScope::Game(status.game_scope()));
}

/// An implicit switch out of a game window — its game removed from the list, or the kind changing
/// to full access — asks for a release, passes nothing but releases while it lasts, and gives the
/// desktop only after its keyframe.
#[test]
fn an_implicit_switch_out_of_a_game_window_holds_input_until_its_keyframe() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    captured(&status, 0x100, 11);
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    let _ = g.cell.take_release();
    g.games(listed()[1..].to_vec());
    assert!(g.cell.take_release(), "a release asked for");
    let held = InputScope::Game(GameScope {
        window: None,
        ..status.game_scope()
    });
    assert_eq!(source.scope(), held);
    for m in INJECTING {
        assert_eq!(g.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    g.carry_out(60);
    assert_eq!(source.scope(), InputScope::Desktop);

    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    captured(&status, 0x100, 11);
    let _ = g.cell.take_release();
    g.modes.set(CaptureMode::Monitor, "test: «Только игра» off");
    g.cell.tick(g.at(100));
    assert!(g.cell.take_release(), "a release asked for");
    assert_eq!(source.scope(), held);
    g.carry_out(120);
    assert_eq!(source.scope(), InputScope::Desktop);
}

/// An event admitted for a game's window whose place moves to the primary — the switch begun and
/// ended — before its scope is read is not handed over in the desktop scope: releases only.
#[test]
fn an_event_admitted_for_a_window_is_never_injected_in_the_desktop_scope() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    captured(&status, 0x100, 11);
    let injector = Arc::new(Scopes::default());
    let session = InputSession::with_scope(injector.clone(), source.clone());
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    let event = msg(INJECTING[0]);
    let admitted = g.cell.input_target(&event);
    assert_eq!(admitted, InputTarget::Window);
    g.games(listed()[1..].to_vec());
    g.carry_out(60);
    assert_eq!(source.scope(), InputScope::Desktop, "the place moved");
    assert!(session.inject_to(&event, admitted).unwrap());
    assert_eq!(
        lock(&injector.0).pop().map(|(_, scope)| scope),
        Some(InputScope::Game(GameScope {
            state: GameWindowState::Absent,
            window: None
        }))
    );
}

// ── Other windows («Ещё окна», rule 8) ──────────────────────────────────────────────────────────

/// A window of the PC as the picker's filter lists it: 800×600, a program's exe.
fn other(hwnd: usize, pid: u32, title: &str) -> OtherWindow {
    OtherWindow {
        hwnd,
        pid,
        title: title.into(),
        exe_name: "notepad.exe".into(),
        w: 800,
        h: 600,
        minimized: false,
    }
}

impl G {
    /// An enumeration of the other windows made at `ms` returned.
    fn listed_windows(&self, windows: Vec<OtherWindow>, ms: u64) {
        self.cell.set_windows(Ok(alive(windows)), self.at(ms));
    }

    /// The session's `wlq` `s` at `ms`, answered from the last enumeration.
    fn ask(&self, s: u32, ms: u64) -> WindowList {
        self.cell.window_query(s, self.at(ms));
        self.cell
            .take_window_lists()
            .pop()
            .expect("answered at once")
    }

    /// The token `wl` hands for window `hwnd`.
    fn token(&self, hwnd: usize, ms: u64) -> String {
        let wl = self.ask(99, ms);
        let i = (self.cell.st().windows.handed.iter()).position(|p| p.hwnd == hwnd);
        wl.list[i.expect("listed")].id.clone()
    }

    /// Pick `token` by select `s` at `ms`, the switch carried out.
    fn pick(&self, token: &str, s: u32, ms: u64) {
        assert_eq!(self.cell.select(token, s, self.at(ms)), Selected::Accepted);
        self.carry_out(ms + 5);
    }
}

/// An enumeration that lists `windows`, each of them alive, and nothing else alive.
fn alive(windows: Vec<OtherWindow>) -> OtherWindows {
    OtherWindows {
        alive: windows.iter().map(|w| (w.hwnd, w.pid)).collect(),
        listed: windows,
    }
}

fn windows_of(pl: &PlaceList) -> Vec<&str> {
    pl.list
        .iter()
        .filter_map(|p| match p {
            Place::Window(w) => Some(w.id.as_str()),
            _ => None,
        })
        .collect()
}

/// `wl` only in a screen session's `pl`; a game session's never says it.
#[test]
fn wl_is_only_in_a_screen_sessions_pl() {
    let screen = G::served(CaptureMode::Monitor, vec![]);
    screen.cell.query(false);
    assert!(screen.out().pop().expect("its pl").wl);
    let game = G::served(game(), vec![game_window(0x100, 11)]);
    game.cell.query(false);
    assert!(!game.out().pop().expect("its pl").wl);
}

/// Every `wlq` gets its own answer: those waiting for an enumeration when it returns, the next at
/// once from it while it is under a second old, then one waits again.
#[test]
fn every_wlq_is_answered_with_its_own_re() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    assert!(
        !g.cell.windows_due(g.at(0)),
        "nothing asked, nothing picked"
    );
    g.cell.window_query(1, g.at(10));
    g.cell.window_query(2, g.at(20));
    assert!(g.cell.take_window_lists().is_empty());
    assert!(g.cell.windows_due(g.at(20)));
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 30);
    let answers = g.cell.take_window_lists();
    assert_eq!(answers.iter().map(|l| l.re).collect::<Vec<_>>(), [1, 2]);
    assert!(answers.iter().all(|l| l.list.len() == 1 && l.err.is_none()));
    assert_eq!(g.ask(3, 900).re, 3, "at once, under a second old");
    g.cell.window_query(4, g.at(1_100));
    assert!(
        g.cell.take_window_lists().is_empty(),
        "waits for the next one"
    );
    assert!(g.cell.windows_due(g.at(1_100)));
}

/// The `re` of the next `count` `wl` the places task sends.
async fn wl_answers(rx: &mut mpsc::Receiver<PeerControl>, count: usize) -> Vec<u32> {
    let mut got = Vec::new();
    while got.len() < count {
        let sent = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("in time")
            .expect("open");
        let PeerControl::SendReliable(texts) = sent else {
            continue;
        };
        for t in texts {
            if let Ok(AgentDataMessage::WindowList(l)) = serde_json::from_str(&t) {
                got.push(l.re);
            }
        }
    }
    got
}

/// A burst of `wlq`: the latest [`OUTBOX_MAX`] answered, each with its own `re`, all from one
/// enumeration; the next one a second later at the soonest.
#[tokio::test]
async fn a_burst_of_wlq_is_answered_from_one_enumeration_a_second() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = Arc::new(PlacesCell::new("s1", true, modes));
    cell.input_opened();
    cell.set_list(Ok(two()), Instant::now());
    let made = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = made.clone();
    let windows: WindowsLister = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(alive(vec![other(0x500, 50, "Блокнот")]))
    });
    let (control_tx, mut control_rx) = mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(places_task(
        cell.clone(),
        None,
        Some(windows),
        control_tx,
        stop.clone(),
        "s1".into(),
    ));
    for s in 1..=20 {
        cell.window_query(s, Instant::now());
    }
    assert_eq!(
        wl_answers(&mut control_rx, OUTBOX_MAX).await,
        (5..=20).collect::<Vec<_>>()
    );
    assert_eq!(
        made.load(Ordering::SeqCst),
        1,
        "one enumeration for the burst"
    );
    tokio::time::sleep(WINDOWS_EVERY + Duration::from_millis(100)).await;
    cell.window_query(21, Instant::now());
    assert_eq!(wl_answers(&mut control_rx, 1).await, [21]);
    assert_eq!(made.load(Ordering::SeqCst), 2);
    stop.store(true, Ordering::SeqCst);
    cell.outbox_ready().notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// The entries: the text rule on titles (shortened by whole code points, trimmed, left out when
/// refused), the program's name without its extension, sizes in bounds, a minimized window with
/// `min` and its restored size; a window filling a game place is not another window.
#[test]
fn wl_entries_keep_the_contracts_rules() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let long = "Я".repeat(70);
    let sized = |hwnd, w, h, minimized| OtherWindow {
        w,
        h,
        minimized,
        ..other(hwnd, 60, "Окно")
    };
    g.listed_windows(
        vec![
            other(0x100, 11, "the game's own window"),
            other(0x501, 51, "  Пробел вокруг "),
            other(0x502, 52, "Злой\u{202e}текст"),
            other(0x503, 53, &long),
            OtherWindow {
                exe_name: "chrome.exe".into(),
                ..other(0x504, 54, "")
            },
            sized(0x505, 0, 600, false),
            sized(0x506, 800, 20_000, false),
            sized(0x507, 1280, 720, true),
        ],
        0,
    );
    let wl = g.ask(1, 10);
    let titles: Vec<Option<&str>> = wl.list.iter().map(|e| e.title.as_deref()).collect();
    assert_eq!(
        titles,
        [
            Some("Пробел вокруг"),
            Some("Злойтекст"),
            Some("Я".repeat(64).as_str()),
            None,
            Some("Окно")
        ]
    );
    assert_eq!(wl.list[3].app.as_deref(), Some("chrome"));
    assert_eq!(wl.list[0].app.as_deref(), Some("notepad"));
    let min = &wl.list[4];
    assert_eq!((min.min, min.w, min.h), (true, 1280, 720));
    assert!(!wl.cut, "left out by the rules, not cut");
    assert!(wl.list.iter().all(|e| e.id.len() == 16));
}

/// At most 48 entries, and cut to one message — Cyrillic titles bite — with `cut: true`.
#[test]
fn wl_is_bounded_and_cut_to_one_message() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(
        (0..60)
            .map(|i| other(0x1000 + i, 70, &format!("w{i}")))
            .collect(),
        0,
    );
    let wl = g.ask(1, 10);
    assert_eq!((wl.list.len(), wl.cut), (WINDOW_LIST_MAX, true));
    let title = "Жёлтое окно ".repeat(5);
    g.listed_windows(
        (0..48).map(|i| other(0x2000 + i, 71, &title)).collect(),
        2_000,
    );
    let wl = g.ask(2, 2_010);
    assert!(wl.cut && wl.list.len() < 48, "{} entries", wl.list.len());
    let json = AgentDataMessage::WindowList(wl).to_json().expect("json");
    assert!(json.len() <= PLACES_MESSAGE_BYTES, "{} bytes", json.len());
}

/// No title and no program name in any log line, through a list, a pick and its switch.
#[test]
fn no_title_of_another_window_reaches_a_log_line() {
    let log = logged(|| {
        let g = G::served(CaptureMode::Monitor, vec![]);
        g.cell.window_query(1, g.at(0));
        g.listed_windows(vec![other(0x500, 50, "Секретное письмо")], 10);
        let token = g.token(0x500, 20);
        g.pick(&token, 1, 30);
        g.listed_windows(Vec::new(), 2_000);
        g.carry_out(2_100);
    });
    assert!(log.contains("places:"), "the cell said what it did");
    for secret in ["Секретное", "notepad"] {
        assert!(!log.contains(secret), "{secret} in:\n{log}");
    }
}

/// A token this session was not handed — another session's, a made-up one, or one of a window gone
/// from the last enumeration — is `unknown`.
#[test]
fn a_token_not_handed_to_this_session_or_of_a_gone_window_is_unknown() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let other_session = g.beside(CaptureMode::Monitor);
    other_session.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let theirs = other_session.token(0x500, 10);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let ours = g.token(0x500, 10);
    assert_ne!(theirs, ours);
    let unknown = Selected::Refused(PlaceRefusal::Unknown);
    assert_eq!(g.cell.select(&theirs, 1, g.at(20)), unknown);
    assert_eq!(g.cell.select("00000000deadbeef", 2, g.at(30)), unknown);
    g.listed_windows(Vec::new(), 2_000);
    assert_eq!(g.cell.select(&ours, 3, g.at(2_010)), unknown, "gone since");
}

/// A pick: the window becomes a `window` place in the next `pl` — its token, its size — active,
/// the revision rising once.
#[test]
fn a_pick_is_a_window_place_in_the_next_pl_and_the_revision_rises_once() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g.token(0x500, 10);
    assert_eq!(g.cell.heartbeat(), Some(0));
    g.pick(&token, 1, 20);
    let pl = g.out().pop().expect("the answer");
    assert_eq!(said(&pl), (Some(1), None, token.as_str(), 1));
    assert!(pl.list.contains(&Place::Window(WindowPlace {
        id: token.clone(),
        w: 800,
        h: 600
    })));
    assert_eq!(g.target(), Target::Picked(token));
}

/// One pick past four drops the oldest that is not active.
#[test]
fn a_fifth_pick_drops_the_oldest_that_is_not_active() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows((0..5).map(|i| other(0x500 + i, 50, "w")).collect(), 0);
    let tokens: Vec<String> = (0..5).map(|i| g.token(0x500 + i, 10)).collect();
    for (i, t) in tokens.iter().take(4).enumerate() {
        g.pick(t, 1 + i as u32, 100 * (i as u64 + 1));
    }
    g.pick(&tokens[4], 5, 600);
    let pl = g.out().pop().expect("the answer");
    let t = |i: usize| tokens[i].as_str();
    assert_eq!(
        windows_of(&pl),
        [t(1), t(2), t(3), t(4)],
        "the oldest, not active, left"
    );
    g.pick(&tokens[1], 6, 700);
    g.pick(&tokens[0], 7, 800);
    let pl = g.out().pop().expect("the answer");
    assert_eq!(
        windows_of(&pl),
        [t(1), t(3), t(4), t(0)],
        "the oldest was active: the next oldest left"
    );
}

/// The picked window closes: the place leaves the list at the next enumeration, and the session,
/// active on it, goes to its start place.
#[test]
fn a_picked_window_closing_leaves_the_list_and_the_session_goes_to_its_start_place() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    g.out();
    assert!(g.cell.windows_due(g.at(2_000)), "a pick is looked after");
    g.listed_windows(Vec::new(), 2_000);
    assert!(g.cell.switching(), "gated to the start place");
    g.carry_out(2_100);
    assert_eq!(g.target(), Target::PRIMARY);
    let pl = g.out().pop().expect("the new list");
    assert!(windows_of(&pl).is_empty());
    assert_eq!(said(&pl).2, PRIMARY);
}

/// A picked window that starts filling a game place leaves the picks: it is a slot's window now.
#[test]
fn a_pick_whose_window_fills_a_slot_leaves_the_picks() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x100, 11, "the game")], 0);
    let token = g.token(0x100, 10);
    g.pick(&token, 1, 20);
    g.out();
    g.show(vec![game_window(0x100, 11)]);
    g.listed_windows(vec![other(0x100, 11, "the game")], 2_000);
    g.carry_out(2_100);
    let pl = g.out().pop().expect("the new list");
    assert!(windows_of(&pl).is_empty());
    assert_eq!(g.cell.picked(&token), None);
}

/// A game session: no `wl`, a `wlq` answered `denied` with an empty list and nothing enumerated,
/// any token `unknown`.
#[test]
fn a_game_session_gets_no_window_list_and_picks_nothing() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    g.cell.window_query(1, g.at(10));
    let wl = g.cell.take_window_lists().pop().expect("answered at once");
    assert_eq!(
        (wl.re, wl.list.len(), wl.cut, wl.err),
        (1, 0, false, Some(WindowListRefusal::Denied))
    );
    assert!(!g.cell.windows_due(g.at(5_000)), "no enumeration for it");
    assert_eq!(
        g.cell.select("00000000deadbeef", 1, g.at(20)),
        Selected::Refused(PlaceRefusal::Unknown)
    );
}

/// A change of kind to game while a picked window is active: not one frame of the picked window's
/// capture passes, the session goes to its game place, and a game mode never makes a picked
/// window's capture.
#[test]
fn zero_picked_window_frames_after_a_change_to_game() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let capture = Arc::new(Mutex::new(CaptureWorld::default()));
    let backends = fake_backends(&capture, &Arc::new(Mutex::new(EncoderWorld::default())));
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    let mut source = SessionCapture::new(
        backends.clone(),
        g.modes.clone(),
        Arc::new(GameStatus::new()),
        g.cell.clone(),
    );
    assert_eq!(source.place(), &Target::Picked(token.clone()));
    let _picked = source.make().expect("the picked window's capture");
    assert!(source.admits_frames());
    g.modes.set(game(), "test: «Только игра» on for this guest");
    for _ in 0..3 {
        assert!(
            !source.admits_frames(),
            "not one frame of the picked window"
        );
    }
    assert!(source.take_change().is_some());
    assert_eq!(source.place(), &slot(A1));
    let g2 = G::served(CaptureMode::Monitor, vec![]);
    g2.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g2.token(0x500, 10);
    g2.pick(&token, 1, 20);
    let game_mode = SessionCapture::new(
        backends,
        Arc::new(CaptureModeCell::new(game())),
        Arc::new(GameStatus::new()),
        g2.cell.clone(),
    );
    assert_eq!(game_mode.place(), &Target::Picked(token));
    assert!(
        game_mode.make().is_err(),
        "a game mode never captures a picked window"
    );
}

/// Input on a picked place: releases only while its switch is under way, then the game scope with
/// the window the capture shows.
#[test]
fn input_on_a_picked_place_goes_only_into_that_windows_scope() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    let (source, status) = scope_of(&g);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g.token(0x500, 10);
    assert_eq!(g.cell.select(&token, 1, g.at(20)), Selected::Accepted);
    assert_eq!(g.cell.window_place(), Some(false));
    for m in INJECTING {
        assert_eq!(g.cell.input_target(&msg(m)), InputTarget::Discard, "{m}");
    }
    assert_eq!(source.scope().game_window(), None, "releases only");
    captured(&status, 0x500, 50);
    g.carry_out(30);
    assert_eq!(g.cell.window_place(), Some(true));
    assert_eq!(g.cell.input_target(&msg(INJECTING[0])), InputTarget::Window);
    assert_eq!(source.scope(), InputScope::Game(status.game_scope()));
    assert_eq!(source.scope().game_window().map(|w| w.pid), Some(50));
}

/// The same window keeps its token across enumerations: a tap on an entry of the last list is still
/// accepted after the next one came.
#[test]
fn a_window_keeps_its_token_across_enumerations() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "Блокнот")], 0);
    let token = g.token(0x500, 10);
    g.listed_windows(
        vec![other(0x600, 60, "Новое"), other(0x500, 50, "Блокнот")],
        2_000,
    );
    assert_eq!(g.token(0x500, 2_010), token);
    g.pick(&token, 1, 2_020);
    assert_eq!(g.target(), Target::Picked(token));
}

/// With places off a `wlq` is ignored with its trace line: no answer, nothing enumerated.
#[test]
fn with_places_off_a_wlq_is_ignored() {
    let cell = PlacesCell::disabled("s1");
    let log = logged(|| cell.window_query(1, Instant::now()));
    assert!(log.contains("wlq ignored"), "{log}");
    assert!(cell.take_window_lists().is_empty());
    assert!(!cell.windows_due(Instant::now()));
}

/// A token handed in a screen session, the kind turned to game: `unknown`, picked or not. Back to
/// a screen session the pick is offered again, and leaves when its window is gone.
#[test]
fn a_token_is_unknown_in_a_game_session_and_a_pick_comes_back_with_the_screen_kind() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    g.listed_windows(vec![other(0x500, 50, "a"), other(0x600, 60, "b")], 0);
    let picked = g.token(0x500, 10);
    let handed = g.token(0x600, 10);
    g.pick(&picked, 1, 20);
    g.modes.set(game(), "test: «Только игра» on");
    g.cell.query(false);
    g.carry_out(30);
    let unknown = Selected::Refused(PlaceRefusal::Unknown);
    assert_eq!(g.cell.select(&handed, 2, g.at(40)), unknown);
    assert_eq!(g.cell.select(&picked, 3, g.at(50)), unknown);
    g.modes.set(CaptureMode::Monitor, "test: «Только игра» off");
    g.cell.query(false);
    g.carry_out(60);
    let pl = g.out().pop().expect("its list");
    assert_eq!(windows_of(&pl), [picked.as_str()]);
    g.listed_windows(Vec::new(), 2_000);
    let pl = g.out().pop().expect("the new list");
    assert!(windows_of(&pl).is_empty());
}

/// A window handle the OS gave to another process: a new token, the old one `unknown`; a pick of
/// the old window leaves.
#[test]
fn a_recycled_window_handle_is_another_window() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a"), other(0x600, 60, "b")], 0);
    let old = g.token(0x500, 10);
    let picked = g.token(0x600, 10);
    g.pick(&picked, 1, 20);
    g.listed_windows(vec![other(0x500, 51, "a"), other(0x600, 61, "b")], 2_000);
    g.carry_out(2_005);
    let new = g.token(0x500, 2_010);
    assert_ne!(old, new);
    assert_eq!(
        g.cell.select(&old, 2, g.at(2_020)),
        Selected::Refused(PlaceRefusal::Unknown)
    );
    assert_eq!(g.cell.picked(&picked), None, "the pick's process is gone");
}

/// The kind turns to game on a picked place: the scope has no window before the cell looks, while
/// the pipeline holds (its switch failed, the gate open again) and once the capture takes the kind.
#[test]
fn a_change_to_game_on_a_picked_place_leaves_the_scope_without_its_window() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let (source, status) = scope_of(&g);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    captured(&status, 0x500, 50);
    assert_eq!(source.scope().game_window().map(|w| w.pid), Some(50));
    g.modes.set(game(), "test: «Только игра» on");
    assert_eq!(source.scope().game_window(), None, "before the cell looks");
    g.cell.tick(g.at(30));
    g.cell
        .tick(g.at(30) + SWITCH_WITHIN + Duration::from_millis(10));
    assert_eq!(source.scope().game_window(), None, "held, the switch over");
    status.set_active(true);
    assert_eq!(source.scope().game_window(), None, "the game kind's status");
}

/// A `wl` answered in a screen session, the kind turned to game before it is taken: only `denied`
/// goes, with its `re`; a `wlq` waiting at the change, an enumeration in flight or not, is
/// answered `denied` at once, and the enumeration's return answers nothing more.
#[test]
fn after_a_change_to_game_only_denied_goes_out() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    g.cell.window_query(1, g.at(10));
    g.cell.window_query(2, g.at(1_500));
    assert!(g.cell.windows_due(g.at(1_500)), "an enumeration starts");
    g.modes.set(game(), "test: «Только игра» on");
    let sent = g.cell.take_window_lists();
    let said: Vec<_> = sent.iter().map(|l| (l.re, l.list.len(), l.err)).collect();
    let denied = Some(WindowListRefusal::Denied);
    assert_eq!(said, [(1, 0, denied), (2, 0, denied)]);
    g.listed_windows(vec![other(0x500, 50, "a")], 1_600);
    assert!(g.cell.take_window_lists().is_empty());
}

/// A picked window hidden to the tray or on another desktop (alive, not listed) stays a place;
/// one resized takes its size in the next `pl`, the revision rising once.
#[test]
fn a_hidden_pick_stays_and_a_resized_one_takes_its_size() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    g.out();
    let rev = g.cell.heartbeat();
    let hidden = OtherWindows {
        listed: Vec::new(),
        alive: vec![(0x500, 50)],
    };
    g.cell.set_windows(Ok(hidden), g.at(2_000));
    assert!(g.out().is_empty(), "nothing changed");
    assert_eq!(g.target(), Target::Picked(token.clone()));
    let resized = OtherWindow {
        w: 1024,
        h: 700,
        ..other(0x500, 50, "a")
    };
    g.listed_windows(vec![resized], 4_000);
    let pl = g.out();
    assert_eq!(pl.len(), 1);
    assert!(pl[0].list.contains(&Place::Window(WindowPlace {
        id: token,
        w: 1024,
        h: 700
    })));
    assert_eq!(g.cell.heartbeat(), rev.map(|r| r + 1));
}

/// A failed enumeration is an attempt: the `wlq` waiting answered from the last list, the next
/// one a second later; through the places task a read that did not finish does the same.
#[test]
fn a_failed_enumeration_answers_what_waits_and_counts_as_an_attempt() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    g.cell.window_query(2, g.at(1_500));
    g.cell.set_windows(Err("no walk".into()), g.at(1_500));
    let sent = g.cell.take_window_lists();
    assert_eq!(
        sent.iter()
            .map(|l| (l.re, l.list.len()))
            .collect::<Vec<_>>(),
        [(2, 1)]
    );
    assert!(!g.cell.windows_due(g.at(2_400)), "not before a second");
    assert!(g.cell.windows_due(g.at(2_500)));
    assert_eq!(g.target(), Target::Picked(token), "the pick stands");
}

#[tokio::test]
async fn a_read_that_did_not_finish_answers_what_waits_once_a_second() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = Arc::new(PlacesCell::new("s1", true, modes));
    cell.input_opened();
    cell.set_list(Ok(two()), Instant::now());
    let made = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = made.clone();
    let windows: WindowsLister = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        panic!("a walk that did not finish");
    });
    let (control_tx, mut control_rx) = mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(places_task(
        cell.clone(),
        None,
        Some(windows),
        control_tx,
        stop.clone(),
        "s1".into(),
    ));
    cell.window_query(1, Instant::now());
    assert_eq!(wl_answers(&mut control_rx, 1).await, [1]);
    cell.window_query(2, Instant::now());
    assert_eq!(
        wl_answers(&mut control_rx, 1).await,
        [2],
        "from the last list"
    );
    assert_eq!(
        made.load(Ordering::SeqCst),
        1,
        "no second attempt within the second"
    );
    tokio::time::sleep(WINDOWS_EVERY + Duration::from_millis(100)).await;
    cell.window_query(3, Instant::now());
    assert_eq!(wl_answers(&mut control_rx, 1).await, [3]);
    assert_eq!(made.load(Ordering::SeqCst), 2);
    stop.store(true, Ordering::SeqCst);
    cell.outbox_ready().notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// An enumeration that has not returned in [`LIST_WITHIN`]: the `wlq` waiting are answered from
/// the last list, and those after it at once, the one read still the only one.
#[tokio::test]
async fn an_overdue_enumeration_answers_what_waits() {
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = Arc::new(PlacesCell::new("s1", true, modes));
    cell.input_opened();
    cell.set_list(Ok(two()), Instant::now());
    let made = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counted = made.clone();
    let (release, hung) = std::sync::mpsc::channel::<()>();
    let hung = Mutex::new(hung);
    let windows: WindowsLister = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        let _ = lock(&hung).recv();
        Ok(OtherWindows::default())
    });
    let (control_tx, mut control_rx) = mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(places_task(
        cell.clone(),
        None,
        Some(windows),
        control_tx,
        stop.clone(),
        "s1".into(),
    ));
    cell.window_query(1, Instant::now());
    assert_eq!(
        wl_answers(&mut control_rx, 1).await,
        [1],
        "at the overdue point"
    );
    cell.window_query(2, Instant::now());
    assert_eq!(
        wl_answers(&mut control_rx, 1).await,
        [2],
        "after it, at once"
    );
    assert_eq!(made.load(Ordering::SeqCst), 1, "the one read in flight");
    let _ = release.send(());
    stop.store(true, Ordering::SeqCst);
    cell.outbox_ready().notify_one();
    let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
}

/// An enumeration returning during a switch onto a pick changes no offer: the pick gone stays until
/// the switch ends. The switch failing goes back where it came from, the pick still offered; the
/// next enumeration takes it away.
#[test]
fn an_enumeration_during_a_switch_onto_a_pick_waits_for_it() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    assert_eq!(g.cell.select(&token, 1, g.at(20)), Selected::Accepted);
    g.out();
    g.listed_windows(Vec::new(), 1_000);
    assert!(g.out().is_empty(), "the offer unchanged");
    assert_eq!(g.cell.picked(&token), Some((0x500, 50)));
    g.cell.tick(g.at(20) + SWITCH_WITHIN);
    assert_eq!(g.target(), Target::PRIMARY, "back where it came from");
    let pl = g.out().pop().expect("the failed answer");
    assert_eq!(pl.err, Some(PlaceRefusal::Failed));
    assert_eq!(windows_of(&pl), [token.as_str()], "the pick stays");
    g.listed_windows(Vec::new(), 3_000);
    let pl = g.out().pop().expect("the new list");
    assert!(windows_of(&pl).is_empty());
}

/// A flood of `wlq`: at most [`OUTBOX_MAX`] wait and at most as many answers, the latest kept.
#[test]
fn a_flood_of_wlq_keeps_both_queues_bounded() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    for s in 1..=100 {
        g.cell.window_query(s, g.at(0));
    }
    assert_eq!(g.cell.st().wl_queries.len(), OUTBOX_MAX);
    g.listed_windows(vec![other(0x500, 50, "a")], 10);
    for s in 101..=200 {
        g.cell.window_query(s, g.at(20));
    }
    let sent = g.cell.take_window_lists();
    assert_eq!(sent.len(), OUTBOX_MAX);
    assert_eq!(sent.last().map(|l| l.re), Some(200));
}

/// With places off a `pls` of a window's token is ignored like any other.
#[test]
fn with_places_off_a_pls_of_a_token_is_ignored() {
    let cell = PlacesCell::disabled("s1");
    assert_eq!(
        cell.select("00000000deadbeef", 1, Instant::now()),
        Selected::Ignored
    );
}

/// The text rule for a title or a program's name: white space the contract trims (the byte order
/// mark too) never costs the limit, direction and control characters go, and nothing visible left
/// is no field.
#[test]
fn wire_text_cleans_before_it_cuts() {
    let padded = format!("{}\u{feff}Окно", " ".repeat(70));
    assert_eq!(wire_text(&padded, 64).as_deref(), Some("Окно"));
    assert_eq!(
        wire_text("Злой\u{202e}текст\u{2066}", 64).as_deref(),
        Some("Злойтекст")
    );
    assert_eq!(wire_text("a\tb", 64).as_deref(), Some("ab"));
    assert_eq!(wire_text("\u{0007}\t\u{202e}", 64), None);
    assert_eq!(wire_text("ab cd", 3).as_deref(), Some("ab"));
}

/// The denied answer to a game session is said once per change of kind, not per `wlq`.
#[test]
fn a_denied_wlq_is_said_once_per_change_of_kind() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let log = logged(|| {
        for s in 1..=3 {
            g.cell.window_query(s, g.at(10));
        }
    });
    assert_eq!(log.matches("wlq answered denied").count(), 1, "{log}");
}

/// A capture made for a pick carries its window to the factory.
#[test]
fn a_picks_capture_carries_its_window() {
    use crate::pipeline::fakes::{fake_backends, CaptureWorld, EncoderWorld};
    let inner = fake_backends(
        &Arc::new(Mutex::new(CaptureWorld::default())),
        &Arc::new(Mutex::new(EncoderWorld::default())),
    );
    use crate::agent::Backends;
    type Seen = Vec<Option<(usize, u32)>>;
    let picked: Arc<Mutex<Seen>> = Arc::default();
    let seen = picked.clone();
    let (monitor, game, encoder) = (inner.clone(), inner.clone(), inner.clone());
    let backends = Arc::new(Backends {
        make_capturer: Box::new(move |choice| (monitor.make_capturer)(choice)),
        list_monitors: None,
        make_game_capturer: Box::new(move |request| {
            lock(&seen).push(request.picked);
            (game.make_game_capturer)(request)
        }),
        make_encoder: Box::new(move || (encoder.make_encoder)()),
        injector: inner.injector.clone(),
        still_source: None,
    });
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    let capture = SessionCapture::new(
        backends,
        g.modes.clone(),
        Arc::new(GameStatus::new()),
        g.cell.clone(),
    );
    assert!(capture.make().is_ok());
    assert_eq!(*lock(&picked), [Some((0x500, 50))]);
}

/// `input` closing drops the `wl` waiting to be sent and the `wlq` waiting for an enumeration, as
/// it drops the `pl`.
#[test]
fn input_closing_drops_the_wl_waiting() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    g.cell.window_query(1, g.at(10));
    g.cell.window_query(2, g.at(2_000));
    g.cell.input_closed();
    assert!(g.cell.take_window_lists().is_empty());
    g.listed_windows(vec![other(0x500, 50, "a")], 2_100);
    assert!(g.cell.take_window_lists().is_empty());
}

/// A screen session on a window place hears `behind` from its status while the window is shown
/// and another has the front, and nothing once it has the front; on a monitor, never.
#[test]
fn a_screen_session_on_a_window_place_hears_behind() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let status = GameStatus::new();
    let behind = Some(PlaceInputHold::Behind);
    captured(&status, 0x100, 11);
    status.set_focus(false);
    assert_eq!(
        g.cell.input_held(None, &status),
        None,
        "on the primary monitor"
    );
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(g.cell.input_held(None, &status), behind, "on a slot");
    status.set_focus(true);
    assert_eq!(g.cell.input_held(None, &status), None, "the slot in front");
    g.listed_windows(vec![other(0x500, 50, "a")], 30);
    let token = g.token(0x500, 40);
    g.pick(&token, 2, 50);
    captured(&status, 0x500, 50);
    status.set_focus(false);
    assert_eq!(g.cell.input_held(None, &status), behind, "on a pick");
    status.set_focus(true);
    assert_eq!(g.cell.input_held(None, &status), None, "the pick in front");
}

/// A switch from a slot behind another window to a pick: the first heartbeat on the pick, before
/// the focus watch looks again, does not say the slot's `behind`.
#[test]
fn a_new_window_does_not_inherit_the_old_ones_behind() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let status = GameStatus::new();
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    captured(&status, 0x100, 11);
    g.carry_out(20);
    status.set_focus(false);
    assert_eq!(
        g.cell.input_held(None, &status),
        Some(PlaceInputHold::Behind)
    );
    g.listed_windows(vec![other(0x500, 50, "a")], 30);
    let token = g.token(0x500, 40);
    assert_eq!(g.cell.select(&token, 2, g.at(50)), Selected::Accepted);
    captured(&status, 0x500, 50);
    g.carry_out(60);
    assert_eq!(g.cell.input_held(None, &status), None, "slot → pick");

    // Slot → slot.
    let g = G::served(
        CaptureMode::Monitor,
        vec![game_window(0x100, 11), game_window(0x200, 12)],
    );
    let status = GameStatus::new();
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Accepted);
    captured(&status, 0x100, 11);
    g.carry_out(20);
    status.set_focus(false);
    assert_eq!(
        g.cell.input_held(None, &status),
        Some(PlaceInputHold::Behind)
    );
    assert_eq!(g.cell.select(A2, 2, g.at(30)), Selected::Accepted);
    captured(&status, 0x200, 12);
    g.carry_out(40);
    assert_eq!(g.cell.input_held(None, &status), None, "slot → slot");
}

/// The kind turned game on a picked place whose window was behind: the game session hears nothing
/// from that status (it has no legacy `game` until its capture takes the kind).
#[test]
fn a_game_session_never_hears_a_picks_behind() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    let status = GameStatus::new();
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    g.pick(&token, 1, 20);
    captured(&status, 0x500, 50);
    status.set_focus(false);
    assert_eq!(
        g.cell.input_held(None, &status),
        Some(PlaceInputHold::Behind)
    );
    g.modes.set(game(), "test: «Только игра» on");
    assert!(g.cell.heartbeat().is_some(), "still served");
    assert_eq!(
        g.cell.input_held(status.heartbeat().as_ref(), &status),
        None
    );
}

// ── Stills (rule 11): what a still may be taken of ───────────────────────────────────────────────

impl G {
    /// The still task's look at `id`, the windows as the PC shows them.
    fn still(&self, id: &str) -> Option<crate::stills::StillTarget> {
        self.cell
            .still_target(id, &mut ScriptedSource::new(self.windows.clone()))
    }
}

fn window(hwnd: usize, pid: u32) -> Option<crate::stills::StillTarget> {
    Some(crate::stills::StillTarget::Window { hwnd, pid })
}

/// A screen session may have a still of each of its places — a monitor whole, a game place's
/// window by the table — and of nothing else: a foreign id, a game place with no window.
#[test]
fn a_still_is_of_a_place_the_session_is_offered() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    assert_eq!(
        g.still(LEFT),
        Some(crate::stills::StillTarget::Monitor(LEFT.into()))
    );
    assert!(matches!(
        g.still(PRIMARY),
        Some(crate::stills::StillTarget::Monitor(_))
    ));
    assert_eq!(g.still(A1), window(0x100, 11));
    assert_eq!(g.still(A2), None, "a game place with no window");
    for foreign in ["mon-00000000", "a1-slot-0000ffff", "w-0123456789abcdef", ""] {
        assert_eq!(g.still(foreign), None, "{foreign}");
    }
    // Asking changes nothing: no switch, no list, no capture moved.
    let gen = g.gen();
    assert!(g.out().is_empty());
    assert_eq!(g.gen(), gen);
    assert!(!g.cell.switching());
}

/// The old place after «Только игра» turned on: a monitor the session could have a still of a
/// moment ago is not its place any more; its game places still are.
#[test]
fn a_still_of_the_old_place_after_game_only_turned_on_is_none() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    assert!(g.still(LEFT).is_some());
    g.modes.set(game(), "test: «Только игра» on for this guest");
    assert_eq!(g.still(LEFT), None);
    assert_eq!(g.still(PRIMARY), None);
    assert_eq!(g.still(A1), window(0x100, 11));
    g.carry_out(50);
}

/// A game session is offered its game places only: never a still of a monitor or a picked window,
/// and none at all while it is offered nothing (black).
#[test]
fn a_game_session_has_stills_of_its_game_places_only() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    assert_eq!(g.still(A1), window(0x100, 11));
    assert_eq!(g.still(LEFT), None);
    assert_eq!(g.still(PRIMARY), None);
    let black = G::new(game(), vec![game_window(0x100, 11)]);
    black.games(Vec::new());
    assert_eq!(black.target(), Target::Black);
    assert_eq!(black.still(A1), None);
}

/// Places off (the cell serves none): no still at all.
#[test]
fn no_still_with_places_off() {
    let off = T::new(false, CaptureMode::Monitor);
    off.cell.set_list(Ok(two()), off.at(0));
    let mut windows = ScriptedSource::new(Arc::new(Mutex::new(Ok(Vec::new()))));
    assert_eq!(off.cell.still_target(PRIMARY, &mut windows), None);
}

/// The window found as the session's own capture finds it: closed — none; a window of another
/// process filling the place now — that one, so the two asks of one still disagree.
#[test]
fn a_still_follows_the_window_table() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let before = g.still(A1);
    assert_eq!(before, window(0x100, 11));
    g.show(vec![]);
    assert_eq!(g.still(A1), None, "closed");
    g.show(vec![game_window(0x100, 12)]);
    let after = g.still(A1);
    assert!(after.is_some() && after != before, "{after:?}");
}

/// A game the owner just took off the list: the cell's list offers it until its next read and the
/// table still holds its window, but the session's slot capture refuses it — so does a still,
/// between its two looks.
#[test]
fn a_still_of_a_game_taken_off_the_list_is_none() {
    let g = G::served(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    assert_eq!(g.still(A1), window(0x100, 11), "the first look");
    *lock(&g.policy) = listed()[1..].to_vec();
    assert_eq!(g.table.window(A1), Some((0x100, 11)), "the table holds it");
    assert_eq!(g.still(A1), None, "the second look");
    assert!(g.still(LEFT).is_some(), "the monitors stand");
}

/// While the window list fails the slots keep their windows, and the slot capture shows black:
/// no still either, until the list reads again.
#[test]
fn a_still_while_the_window_list_fails_is_none() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    *lock(&g.windows) = Err("no walk".into());
    g.table
        .refresh(listed, &mut ScriptedSource::new(g.windows.clone()));
    assert_eq!(g.table.window(A1), Some((0x100, 11)), "the slot keeps it");
    assert_eq!(g.still(A1), None);
    g.show(vec![game_window(0x100, 11)]);
    assert_eq!(g.still(A1), window(0x100, 11));
}

/// A screen session whose monitor read failed is served no places, though its game slots are
/// listed: no still of them.
#[test]
fn a_screen_session_without_its_monitors_has_no_still() {
    let g = G::new(CaptureMode::Monitor, vec![game_window(0x100, 11)]);
    g.cell.set_list(
        Ok::<_, String>(Listed {
            monitors: Err("display configuration unreadable".into()),
            games: listed(),
        }),
        g.at(0),
    );
    assert_eq!(g.still(A1), None);
    g.games(listed());
    assert_eq!(g.still(A1), window(0x100, 11), "served once they read");
}

/// A picked window: its handle and the process it was picked with, until it leaves the list.
#[test]
fn a_still_of_a_picked_window_until_it_is_gone() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    g.listed_windows(vec![other(0x500, 50, "a")], 0);
    let token = g.token(0x500, 10);
    assert_eq!(g.still(&token), None, "listed, not picked: not a place");
    g.pick(&token, 1, 20);
    assert_eq!(g.still(&token), window(0x500, 50));
    g.listed_windows(vec![], 2_000);
    assert_eq!(g.still(&token), None);
}

/// `pl.st` exactly where the session answers stills: set by `with_stills`, never otherwise.
#[test]
fn pl_says_st_only_with_stills() {
    let t = T::served();
    t.cell.query(false);
    assert!(t.out().iter().all(|pl| !pl.st));
    let modes = Arc::new(CaptureModeCell::new(CaptureMode::Monitor));
    let cell = PlacesCell::new("s2", true, modes).with_stills();
    cell.set_list(Ok(two()), Instant::now());
    cell.input_opened();
    let out = cell.take_outbox();
    assert!(!out.is_empty() && out.iter().all(|pl| pl.st && pl.validate().is_ok()));
}

/* ── The launcher rule (game-only-list §6, contract rules 6, 7) ── */

const L_EXE: &str = r"C:\Games\Scryde\Launcher\Scryde.exe";
const L_TITLE: &str = "Scryde — Akkaunt-Aleksei";
const L: usize = 0x700;
const L_PID: u32 = 70;

/// [`listed`] with game 1 under the launcher rule (its setting is «launcher», not «launch»).
fn launcher_listed() -> Vec<ListedGame> {
    let mut games = listed();
    games[0].shown.launch = false;
    games[0].launcher = Some(crate::config::LauncherBinding {
        exe: L_EXE.into(),
        class: "Tauri Window".into(),
        title: L_TITLE.into(),
        program: L_EXE.into(),
    });
    games
}

fn launcher_window(title: &str) -> WindowInfo {
    WindowInfo {
        hwnd: L,
        pid: L_PID,
        class: "Tauri Window".into(),
        title: title.into(),
        exe_name: "Scryde.exe".into(),
        exe_path: Some(Ok(L_EXE.into())),
        visible: true,
        area: 1280 * 720,
        ..WindowInfo::default()
    }
}

impl G {
    /// The PC shows `windows`, the table looked with the launcher list.
    fn show_launcher(&self, windows: Vec<WindowInfo>) {
        *lock(&self.windows) = Ok(windows);
        self.table.refresh(
            launcher_listed,
            &mut ScriptedSource::new(self.windows.clone()),
        );
    }
}

/// The rule `launcher` goes to the session only while it takes effect — the setting, a usable
/// launcher, and the PC able to open it now — else `none`; the place showing the launcher says
/// `launcher` in `ps`, and the heartbeat's legacy `game` is that of an open window. No title, no
/// path is on the wire.
#[test]
fn rule_7_the_launcher_rule_and_state_are_sent_only_as_they_take_effect() {
    let g = G::served(game(), vec![]);
    g.games(launcher_listed());
    g.show_launcher(vec![launcher_window(L_TITLE)]);
    g.cell.query(false);
    let pl = g.out().pop().expect("the list");
    let rules: Vec<GameRule> = pl.games.as_ref().unwrap().iter().map(|x| x.rule).collect();
    assert_eq!(rules, [GameRule::Launcher, GameRule::None]);
    let wire = serde_json::to_string(&pl).unwrap();
    assert!(
        !wire.contains("Akkaunt") && !wire.contains("Scryde.exe"),
        "{wire}"
    );
    let SlotStates { ps, launching, .. } = g.cell.states(&[]).expect("served");
    assert_eq!(ps.get(A1), Some(&PlaceState::Launcher));
    assert_eq!(ps.get(A2), Some(&PlaceState::Launcher));
    assert!(!launching);
    assert!(!serde_json::to_string(&ps).unwrap().contains("Akkaunt"));
    // The legacy `game` of a status showing the launcher's window: an open window, as the contract
    // reads `launcher`.
    let status = GameStatus::new();
    status.set_active(true);
    assert!(status.show_window(L, L_PID, crate::game::WindowOf::Launcher));
    let hb = status.heartbeat().expect("game");
    assert_eq!(
        (hb.state, hb.launching),
        legacy_game_state(Some(PlaceState::Launcher), false)
    );

    g.launch
        .set_launchable(0, false, "test: the helper cannot open the launcher");
    assert!(g.cell.heartbeat().is_some());
    let pl = g.out().pop().expect("the list again");
    assert_eq!(pl.games.unwrap()[0].rule, GameRule::None);

    // Without a usable launcher (none in the list) the setting alone is `none`.
    g.launch.set_launchable(0, true, "test");
    let mut no_launcher = launcher_listed();
    no_launcher[0].launcher = None;
    g.games(no_launcher);
    g.cell.query(false);
    let pl = g.out().pop().expect("the list");
    assert_eq!(pl.games.unwrap()[0].rule, GameRule::None);
}

/// A still of a closed place under the launcher rule is what the place shows: the launcher's one
/// window with the title picked — none with a second one or another title, and the game's own window
/// once it is there.
#[test]
fn a_still_of_a_closed_place_is_its_launchers_one_window() {
    let g = G::served(game(), vec![]);
    *lock(&g.policy) = launcher_listed();
    g.games(launcher_listed());
    let looks = |windows| {
        g.show_launcher(windows);
        g.still(A1)
    };
    assert_eq!(looks(vec![launcher_window(L_TITLE)]), window(L, L_PID));
    let mut friends = launcher_window("Friends");
    friends.hwnd = 0x701;
    assert_eq!(looks(vec![launcher_window(L_TITLE), friends.clone()]), None);
    assert_eq!(looks(vec![friends]), None);
    let both = vec![launcher_window(L_TITLE), game_window(0x100, 11)];
    assert_eq!(looks(both), window(0x100, 11));
}

/// The launcher's window is named to the helper, and is not told as the game's own; nor is the window
/// a place keeps while the window list cannot be read, though the helper is told of it all the same.
#[test]
fn a_launchers_window_in_front_is_not_the_games_own() {
    let g = G::served(game(), vec![]);
    g.games(launcher_listed());
    g.show_launcher(vec![launcher_window(L_TITLE)]);
    assert_eq!(g.cell.select(A1, 1, g.at(10)), Selected::Answered);
    let access = helper();
    joined(&access, "s1", &g);
    let seen = access.helper_sessions();
    assert_eq!(seen.front.map(|f| f.pid), Some(L_PID));
    assert!(!seen.front_is_game, "{seen:?}");
    g.show_launcher(vec![launcher_window(L_TITLE), game_window(0x100, 11)]);
    let seen = access.helper_sessions();
    assert_eq!(seen.front.map(|f| f.pid), Some(11));
    assert!(seen.front_is_game, "{seen:?}");
    let read = std::mem::replace(&mut *lock(&g.windows), Err("no walk".into()));
    for (windows, own) in [(Err("no walk".into()), false), (read, true)] {
        *lock(&g.windows) = windows;
        g.table
            .refresh(launcher_listed, &mut ScriptedSource::new(g.windows.clone()));
        let seen = access.helper_sessions();
        assert_eq!(seen.front.map(|f| f.pid), Some(11));
        assert_eq!(seen.front_is_game, own, "{seen:?}");
    }
}

/// The launcher rule turned off, or another launcher picked, while the table still holds the old
/// one's window: the next look for a still reads the policy as it is now, and the old launcher's
/// window is not taken. A game closed since the last look is not either.
#[test]
fn a_still_looks_at_the_windows_by_the_policy_as_it_is_now() {
    let mut off = launcher_listed();
    off[0].launcher = None;
    let mut another = launcher_listed();
    another[0].launcher.as_mut().unwrap().exe = r"C:\Games\Other\Other.exe".into();
    for policy in [off, another] {
        let g = G::served(game(), vec![]);
        *lock(&g.policy) = launcher_listed();
        g.games(launcher_listed());
        g.show_launcher(vec![launcher_window(L_TITLE)]);
        assert_eq!(g.still(A1), window(L, L_PID));
        *lock(&g.policy) = policy;
        assert_eq!(
            g.table.shown_window(A1),
            Some((L, L_PID)),
            "the table holds it"
        );
        assert_eq!(g.still(A1), None);
    }
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    *lock(&g.windows) = Ok(vec![]);
    assert_eq!(g.table.window(A1), Some((0x100, 11)), "the table holds it");
    assert_eq!(g.still(A1), None, "closed since");
}

/// The primary is asked for by its own id, so another monitor made the primary since the list was
/// read is not taken for it; a primary with no stable id is a place without a still.
#[test]
fn a_still_of_the_primary_is_of_that_monitor() {
    let g = G::served(CaptureMode::Monitor, vec![]);
    assert_eq!(
        g.still(PRIMARY),
        Some(crate::stills::StillTarget::Monitor(PRIMARY.into()))
    );
    let mut unstable = two();
    let at = unstable.iter().position(|m| m.primary).unwrap();
    unstable[at].id_stable = false;
    g.cell.set_list(Ok(unstable), g.at(10));
    assert_eq!(g.still(PRIMARY), None);
    g.cell.query(false);
    let place = g.out().pop().expect("the list").active;
    assert_eq!(g.target(), Target::PRIMARY, "the place itself is served");
    assert_eq!(g.still(&place), None);
}

/// Opening the launcher through the helper's queue: an armed session on a closed place of a game
/// under the rule asks for it (`launch`), the place says `launching`; the launcher's window there,
/// nothing is asked, the place says `launcher`, and `front` is the launcher's window. A session
/// with no places, or a place out of the list, asks nothing.
#[test]
fn rule_7_an_armed_session_opens_the_launcher_and_brings_it_forward() {
    let g = G::served(game(), vec![]);
    g.games(launcher_listed());
    g.show_launcher(vec![]);
    let access = GameAccess::new(GamePolicy {
        no_game: false,
        game_only: true,
        for_guests: false,
        whole_screen: Default::default(),
        games: launcher_listed(),
    });
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A1, 1, Instant::now()), Selected::Answered);
    let seen = access.helper_sessions();
    assert_eq!((seen.launch.as_slice(), seen.front), (&[0][..], None));
    assert_eq!(
        g.cell.states(&[]).expect("served").ps.get(A1),
        Some(&PlaceState::Launching)
    );
    g.show_launcher(vec![launcher_window(L_TITLE)]);
    let seen = access.helper_sessions();
    assert!(seen.launch.is_empty(), "{seen:?}");
    assert_eq!(
        seen.front,
        Some(HelperFront {
            hwnd: L as isize,
            pid: L_PID
        })
    );
    assert_eq!(
        g.cell.states(&[]).expect("served").ps.get(A1),
        Some(&PlaceState::Launcher)
    );

    // A second window of the launcher's program and class: closed, black, nothing asked, nothing
    // brought forward.
    let mut friends = launcher_window("Friends");
    friends.hwnd = 0x701;
    g.show_launcher(vec![launcher_window(L_TITLE), friends]);
    let seen = access.helper_sessions();
    assert!(seen.launch.is_empty() && seen.front.is_none(), "{seen:?}");
    assert_eq!(
        g.cell.states(&[]).expect("served").ps.get(A1),
        Some(&PlaceState::Closed)
    );

    // An order for a slot out of the list, or by a session that is not served places, does
    // nothing.
    let (launch, sessions) = g.table.orders(
        [("s1", "no-such-slot", None), ("s9", A2, None)],
        |session, slot| match (session, slot) {
            ("s1", A1 | A2) => Ok(0),
            _ => Err("test: not allowed"),
        },
        &[true],
        Instant::now(),
    );
    assert!(launch.is_empty());
    assert!(!sessions.contains(&"s9".to_string()), "{sessions:?}");
}

/// Under the launcher rule only the armed session's active place opens the launcher: a place the
/// session has left is no longer asked for, and stops saying `launching`.
#[test]
fn rule_7_a_place_left_does_not_open_the_launcher() {
    let g = G::served(game(), vec![]);
    g.games(launcher_listed());
    g.show_launcher(vec![]);
    let access = GameAccess::new(GamePolicy {
        no_game: false,
        game_only: true,
        for_guests: false,
        whole_screen: Default::default(),
        games: launcher_listed(),
    });
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A1, 1, Instant::now()), Selected::Answered);
    assert_eq!(access.helper_sessions().launch, vec![0]);
    assert_eq!(g.cell.select(B1, 2, Instant::now()), Selected::Accepted);
    g.carry_out(20);
    let seen = access.helper_sessions();
    assert!(!seen.launch.contains(&0), "{seen:?}");
    assert_eq!(
        g.cell.states(&[]).expect("served").ps.get(A1),
        Some(&PlaceState::Closed)
    );
}

// ── What an ended session says of its game ──────────────────────────────────────────────────────

/// The access over `games`, its games with ids `a`, `b`.
fn access_over(mut games: Vec<ListedGame>) -> GameAccess {
    for (game, id) in games.iter_mut().zip(["a", "b"]) {
        game.id = id.into();
    }
    GameAccess::new(GamePolicy {
        no_game: false,
        game_only: true,
        for_guests: false,
        whole_screen: Default::default(),
        games,
    })
}

fn end_of(game: &str, outcome: GameOutcome) -> Option<GameEnd> {
    Some(GameEnd {
        game: game.into(),
        outcome,
    })
}

/// The end of a connected session on a game's place: its window there (minimized too) — good; the
/// rule «launch» and the PC gave up — failed; closed all along with the rule `none` — closed. The
/// setting decides, not whether the PC can launch it now.
#[test]
fn a_session_that_ends_says_how_its_places_game_was_left() {
    let failed = GameOutcome::Marked(GameMarkKind::Failed);
    let closed = GameOutcome::Marked(GameMarkKind::Closed);
    let ended = |g: &G, launches: bool| {
        let mut games = listed();
        games[0].shown.launch = launches;
        let access = access_over(games);
        joined(&access, "s1", g);
        access.close("s1")
    };
    for window in [game_window(0x100, 11), minimized(0x100, 11)] {
        let g = G::served(game(), vec![window]);
        assert_eq!(ended(&g, true), end_of("a", GameOutcome::Good));
        assert_eq!(ended(&g, false), end_of("a", GameOutcome::Good));
    }
    let g = G::served(game(), vec![]);
    assert_eq!(ended(&g, false), end_of("a", closed));
    assert_eq!(ended(&g, true), None, "the PC has not given up");
    g.launch.set_launchable(0, false, "test: no permission");
    assert_eq!(ended(&g, true), None, "the setting is «launch»");
    g.launch
        .set_at(0, GameLaunch::Failed(PlaceGaveUp::Stuck), "test");
    assert_eq!(ended(&g, true), end_of("a", failed));
    assert_eq!(ended(&g, false), end_of("a", closed));
}

/// A player of two windows who leaves from the empty second place: the game is there.
#[test]
fn a_window_on_another_place_of_the_game_is_the_game() {
    let g = G::served(game(), vec![game_window(0x100, 11)]);
    let mut games = listed();
    games[0].shown.launch = false;
    let access = access_over(games);
    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(access.close("s1"), end_of("a", GameOutcome::Good));
}

/// Nothing is said by a session that never connected, one on a monitor, or one that is not there.
/// During a select the place left is still the one the session is on.
#[test]
fn only_a_connected_session_on_a_games_place_says_anything() {
    let closed = GameOutcome::Marked(GameMarkKind::Closed);
    let g = G::served(game(), vec![]);
    let mut games = listed();
    games[0].shown.launch = false;
    let access = access_over(games);
    assert_eq!(access.close("s1"), None);
    let _ = access.open("s1", 7, &[]);
    access.set_places("s1", g.cell.clone());
    assert_eq!(access.close("s1"), None, "never connected");

    let screen = G::served(CaptureMode::Monitor, vec![]);
    joined(&access, "s1", &screen);
    assert_eq!(access.close("s1"), None, "on a monitor");

    joined(&access, "s1", &g);
    assert_eq!(g.cell.select(B1, 1, g.at(10)), Selected::Accepted);
    assert_eq!(access.close("s1"), end_of("a", closed), "not on game b yet");
    g.carry_out(20);
    joined(&access, "s1", &g);
    assert_eq!(access.close("s1"), end_of("b", closed));
}

/// Places off: no revision to send a reason with, and none read.
#[test]
fn a_cell_without_places_has_no_revision_and_no_reason() {
    let off = PlacesCell::new("s1", false, Arc::new(CaptureModeCell::new(game())));
    assert_eq!((off.placed(), off.states(&[])), (None, None));
}

/// Why the PC gave up goes with the active place only, and only while it is `failed`.
#[test]
fn the_reason_of_giving_up_is_the_active_places() {
    let g = G::served(game(), vec![]);
    let read = |g: &G| g.cell.states(&g.launch.launches()).expect("served").gave_up;
    let why = |g: &G| read(g).map(|(_, why)| why);
    assert_eq!(why(&g), None);
    g.launch
        .set_at(1, GameLaunch::Failed(PlaceGaveUp::Starts), "test");
    assert_eq!(why(&g), None, "game 2's, and the session is on game 1");
    g.launch
        .set_at(0, GameLaunch::Failed(PlaceGaveUp::Stuck), "test");
    assert_eq!(why(&g), Some(PlaceGaveUp::Stuck));

    // Sent only with a revision that is still on that place.
    let sent = |g: &G, read| {
        let (_, active) = g.cell.placed().expect("served");
        super::gave_up_of(read, active.as_deref())
    };
    let before = read(&g);
    assert_eq!(sent(&g, before.clone()), Some(PlaceGaveUp::Stuck));
    assert_eq!(g.cell.select(A2, 1, g.at(10)), Selected::Accepted);
    g.carry_out(20);
    assert_eq!(
        sent(&g, before.clone()),
        None,
        "a switch between the two reads"
    );
    assert_eq!(super::gave_up_of(before, None), None, "no places");
    assert_eq!(g.cell.select(A1, 2, g.at(30)), Selected::Accepted);
    g.carry_out(40);
    g.show(vec![game_window(0x100, 11)]);
    assert_eq!(why(&g), None, "its window came");
}
