use std::sync::mpsc;

use super::*;

const GAME: HelperFront = HelperFront { hwnd: 7, pid: 70 };
/// Another game, minimised whenever [`GAME`] is.
const OTHER: HelperFront = HelperFront { hwnd: 8, pid: 80 };
const S: Duration = Duration::from_secs(1);
const HOUR: Duration = Duration::from_secs(3600);
/// The helper thread's step.
const STEP: Duration = Duration::from_millis(500);

/* ── The decision ── */

/// A window forgotten since before the session: everything says yes at the short wait.
fn forgotten() -> Facts {
    Facts {
        front: Front::Main,
        in_front: SHORT,
        opened_in_session: false,
        game: Some(GAME),
        game_minimised: true,
        signalled: Some(GAME),
        elsewhere: false,
        question: None,
        panel_open: false,
        dialog: Some(false),
        absent: SHORT,
        tried: false,
    }
}

#[test]
fn a_window_from_before_the_session_goes_after_a_minute_without_a_hand() {
    assert_eq!(decide(&forgotten()), Ok(SHORT));
    let short_of = SHORT - Duration::from_millis(1);
    let person = Facts {
        absent: short_of,
        in_front: HOUR,
        ..forgotten()
    };
    assert_eq!(decide(&person), Err(Why::Person));
    // Away for an hour as Windows says, but the window has only come up: it was opened by somebody.
    let opened = Facts {
        absent: HOUR,
        in_front: short_of,
        ..forgotten()
    };
    assert_eq!(decide(&opened), Err(Why::JustOpened));
}

#[test]
fn a_window_opened_during_a_session_or_with_a_dialog_waits_five_minutes_and_no_longer() {
    let long = |f: Facts| {
        let at = |t| Facts {
            absent: t,
            in_front: t,
            ..f
        };
        assert!(decide(&at(SHORT)).is_err(), "{f:?}");
        assert!(decide(&at(LONG - S)).is_err(), "{f:?}");
        assert_eq!(decide(&at(LONG)), Ok(LONG), "{f:?}");
    };
    long(Facts {
        opened_in_session: true,
        ..forgotten()
    });
    long(Facts {
        panel_open: true,
        ..forgotten()
    });
    for dialog in [Some(true), None] {
        long(Facts {
            dialog,
            ..forgotten()
        });
    }
}

/// Each of these alone leaves the window, however long nobody has been there.
#[test]
fn anything_missing_or_unknown_leaves_the_window() {
    let base = Facts {
        absent: HOUR,
        in_front: HOUR,
        ..forgotten()
    };
    assert!(decide(&base).is_ok());
    let other = Some(HelperFront { hwnd: 8, pid: 70 });
    let question = Some("a question");
    #[rustfmt::skip]
    let left = [
        (Facts { front: Front::Else, ..base }, Why::NotInFront),
        (Facts { front: Front::MainBusy, ..base }, Why::Busy),
        (Facts { tried: true, ..base }, Why::Tried),
        (Facts { game: None, ..base }, Why::NoGame),
        (Facts { game_minimised: false, ..base }, Why::GameNotMinimised),
        (Facts { signalled: None, ..base }, Why::NotSignalled),
        (Facts { signalled: other, ..base }, Why::NotSignalled),
        (Facts { elsewhere: true, ..base }, Why::Elsewhere),
        (Facts { question, ..base }, Why::Question("a question")),
        (Facts { absent: Duration::ZERO, ..base }, Why::Person),
    ];
    for (facts, why) in left {
        assert_eq!(decide(&facts), Err(why));
    }
}

#[test]
fn only_a_plain_no_means_the_page_has_no_dialog() {
    assert_eq!(dialog_answer("true"), Some(true));
    assert_eq!(dialog_answer("false"), Some(false));
    for odd in ["null", "", "\"false\"", "{}"] {
        assert_eq!(dialog_answer(odd), None, "{odd}");
    }
    let kit = include_str!("../../../ui/src/components/ui/dialog.tsx");
    assert!(kit.contains("role=\"dialog\""), "what the page is asked");
}

/// Each of the four that hold the window, alone in the app's real state, and gone as it ends.
#[test]
fn each_question_holds_the_window_by_itself_and_only_while_it_lasts() {
    use crate::hotkeys::Hotkeys;
    use afklink_core::agent::PendingPair;
    use afklink_core::owner_hotkeys::{HotkeyGuard, KeyboardProbe};
    use afklink_core::pairing::PairLink;
    use afklink_core::{AccessReset, Agent, Backends, Config, Identity};

    struct NoKeyboard;
    impl KeyboardProbe for NoKeyboard {
        fn modifiers(&self) -> u8 {
            0
        }
        fn vk(&self, _: &str) -> Option<u16> {
            None
        }
    }
    let base = std::env::temp_dir().join(format!("afklink-forgotten-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();
    let config = Config::load_or_create_at(base.join("config.json")).unwrap();
    let hotkeys = Hotkeys::new(
        Arc::new(HotkeyGuard::new(Box::new(NoKeyboard))),
        &config.hotkeys,
    );
    let identity = Identity::load_or_create_at(base.join("identity.json")).unwrap();
    let backends = Backends {
        make_capturer: Box::new(|_| Err(std::io::Error::other("none in a test").into())),
        list_monitors: None,
        make_game_capturer: Box::new(|_| Err(std::io::Error::other("none in a test").into())),
        make_encoder: Box::new(|| Err(std::io::Error::other("none in a test").into())),
        injector: Arc::new(afklink_input::SendInputInjector::default()),
        still_source: None,
    };
    let (_agent, control) = Agent::new(config, Arc::new(identity), backends);
    let asked = || question(&control, hotkeys.capturing());
    assert_eq!(asked(), None);

    // Only the state says so: no request window was shown.
    lock(&control.state).pending_pair = Some(PendingPair {
        request_id: "r1".into(),
        telegram_user_id: 1,
        username: None,
        first_name: None,
        expires_at: i64::MAX,
        has_owner: Some(true),
        link: PairLink::Live,
    });
    assert_eq!(asked(), Some("a pairing request waits for an answer"));
    lock(&control.state).pending_pair = None;
    assert_eq!(asked(), None);

    control.trust_windows().open_question();
    assert_eq!(asked(), Some("the access reset's question is open"));
    assert!(control.close_reset_question());
    assert_eq!(asked(), None);

    lock(&control.state).access_reset = Some(AccessReset::Busy);
    assert_eq!(asked(), Some("the access reset is going on"));
    for over in [None, Some(AccessReset::Failed), Some(AccessReset::Half)] {
        lock(&control.state).access_reset = over;
        assert_eq!(asked(), None, "{over:?}");
    }

    hotkeys.capture(true);
    assert_eq!(asked(), Some("a hotkey is being recorded"));
    hotkeys.capture(false);
    assert_eq!(asked(), None);
    hotkeys.capture(true);
    hotkeys.window_hidden();
    assert_eq!(asked(), None, "nobody can finish it in a hidden window");
    let _ = std::fs::remove_dir_all(&base);
}

/* ── The looks and the errand ── */

struct State {
    now: Instant,
    front: Front,
    /// When a hand was last at the PC, as Windows has it.
    hand: Instant,
    /// The watch does not know when that was.
    unknown: bool,
    minimised: bool,
    signalled: Option<HelperFront>,
    question: Option<&'static str>,
    panel: bool,
    /// What the page answers at once; `None`: it never does.
    page: Option<Option<bool>>,
    pages_asked: u32,
    /// The main thread is stuck: errands stay here.
    stuck: bool,
    queue: Vec<Box<dyn FnOnce() + Send>>,
    /// The desktop takes the front when the window yields it.
    yields_work: bool,
    yields: u32,
    minimises: u32,
    in_front: Owner,
    /// The next reading of the facts says so here and waits for the other end.
    held_reading: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

/// Something that happens on the PC.
type Change = fn(&mut State);

struct Fake {
    state: Mutex<State>,
    shares: AtomicU64,
}

struct Share(Arc<Fake>);

impl Drop for Share {
    fn drop(&mut self) {
        self.0.shares.fetch_sub(1, Ordering::SeqCst);
    }
}

struct OnFake(Arc<Fake>);

impl Desk for OnFake {
    fn now(&self) -> Instant {
        lock(&self.0.state).now
    }
    fn front(&self) -> Front {
        lock(&self.0.state).front
    }
    fn minimised(&self, game: HelperFront) -> bool {
        [GAME, OTHER].contains(&game) && lock(&self.0.state).minimised
    }
    fn signalled(&self) -> Option<HelperFront> {
        lock(&self.0.state).signalled
    }
    fn question(&self) -> Option<&'static str> {
        lock(&self.0.state).question
    }
    fn panel_open(&self) -> bool {
        let held = lock(&self.0.state).held_reading.take();
        if let Some((inside, go_on)) = held {
            inside.send(()).unwrap();
            go_on.recv_timeout(10 * S).unwrap();
        }
        lock(&self.0.state).panel
    }
    /// As the real watch: nobody watching or not known, a person is there.
    fn absent(&self) -> Duration {
        let s = lock(&self.0.state);
        if s.unknown || self.0.shares.load(Ordering::SeqCst) == 0 {
            Duration::ZERO
        } else {
            s.now.saturating_duration_since(s.hand)
        }
    }
    fn watch_person(&self) -> Box<dyn Send> {
        self.0.shares.fetch_add(1, Ordering::SeqCst);
        Box::new(Share(Arc::clone(&self.0)))
    }
    fn ask_page(&self, answer: Box<dyn Fn(Option<bool>) + Send>) {
        let says = {
            let mut s = lock(&self.0.state);
            s.pages_asked += 1;
            s.page
        };
        if let Some(says) = says {
            answer(says);
        }
    }
    fn post(&self, errand: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        lock(&self.0.state).queue.push(errand);
        Ok(())
    }
    fn yield_front(&self) -> Result<(), String> {
        let mut s = lock(&self.0.state);
        s.yields += 1;
        if !s.yields_work {
            return Err("refused".into());
        }
        s.front = Front::Else;
        Ok(())
    }
    fn minimise(&self) -> Result<(), String> {
        let mut s = lock(&self.0.state);
        s.minimises += 1;
        s.front = Front::Else;
        Ok(())
    }
    fn in_front(&self, _: HelperFront) -> Owner {
        lock(&self.0.state).in_front
    }
}

struct Rig {
    pc: Arc<Fake>,
    window: Forgotten,
    stops: Arc<AtomicU64>,
    seen: Option<HelperSessions>,
}

impl Rig {
    /// The main window in front, nobody at the PC for an hour, the game minimised; no session yet.
    fn new() -> Self {
        keep_lines_on();
        let now = Instant::now() + 2 * HOUR;
        let pc = Arc::new(Fake {
            state: Mutex::new(State {
                now,
                front: Front::Main,
                hand: now - HOUR,
                unknown: false,
                minimised: true,
                signalled: Some(GAME),
                question: None,
                panel: false,
                page: Some(Some(false)),
                pages_asked: 0,
                stuck: false,
                queue: Vec::new(),
                yields_work: true,
                yields: 0,
                minimises: 0,
                in_front: Owner::Game,
                held_reading: None,
            }),
            shares: AtomicU64::new(0),
        });
        let stops = Arc::new(AtomicU64::new(0));
        Self {
            window: Forgotten::with_stops(Box::new(OnFake(pc.clone())), stops.clone()),
            pc,
            stops,
            seen: Some(HelperSessions::default()),
        }
    }

    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut lock(&self.pc.state));
    }

    /// A viewer's session begins a moment after the last look: not connected yet, or its capture
    /// not up.
    fn begin(&mut self) {
        self.seen = Some(HelperSessions {
            live: 1,
            live_since: Some(lock(&self.pc.state).now + Duration::from_millis(1)),
            ..HelperSessions::default()
        });
    }

    /// A viewer connects onto the game, its session begun before or a moment after the last look.
    fn connect(&mut self) {
        if self.seen.as_ref().is_none_or(|s| s.live == 0) {
            self.begin();
        }
        let live_since = self.seen.as_ref().and_then(|s| s.live_since);
        self.seen = Some(HelperSessions {
            live: 1,
            connected: 1,
            game_only: vec!["s1".into()],
            front: Some(GAME),
            front_is_game: true,
            live_since,
            ..HelperSessions::default()
        });
    }

    fn disconnect(&mut self) {
        self.seen = Some(HelperSessions::default());
    }

    /// A step of the helper's thread, then whatever the main thread was given.
    fn step(&mut self) {
        self.set(|s| s.now += STEP);
        self.window.look(self.seen.as_ref());
        self.main_thread();
    }

    fn main_thread(&self) {
        let queue = {
            let mut s = lock(&self.pc.state);
            if s.stuck {
                return;
            }
            std::mem::take(&mut s.queue)
        };
        for errand in queue {
            errand();
        }
    }

    fn pass(&mut self, time: Duration) {
        for _ in 0..time.as_millis() / STEP.as_millis() {
            self.step();
        }
    }

    /// A person opens the main window.
    fn open(&self) {
        self.touch();
        self.set(|s| s.front = Front::Main);
    }

    fn touch(&self) {
        self.set(|s| s.hand = s.now);
    }

    fn yields(&self) -> u32 {
        lock(&self.pc.state).yields
    }

    /// The two steps made so far: yielded, minimised.
    fn steps(&self) -> (u32, u32) {
        let s = lock(&self.pc.state);
        (s.yields, s.minimises)
    }

    /// The window forgotten long since, a viewer connected, and the front yielded.
    fn yielded(works: bool) -> Self {
        let mut rig = Self::new();
        rig.pass(LONG);
        rig.connect();
        rig.set(|s| s.yields_work = works);
        rig.pass(S);
        assert_eq!(rig.steps(), (1, 0));
        rig
    }

    fn shares(&self) -> u64 {
        self.pc.shares.load(Ordering::SeqCst)
    }
}

/// Left in front long before the viewer came: it goes at the second look that says so.
#[test]
fn a_long_forgotten_window_goes_at_the_second_look_after_a_connect() {
    let mut rig = Rig::new();
    rig.pass(HOUR);
    assert_eq!(rig.yields(), 0, "no session, no reason");
    assert_eq!(rig.shares(), 0, "and nobody is watched for");
    rig.connect();
    rig.step();
    assert_eq!(rig.yields(), 0, "one look is not enough");
    rig.step();
    assert_eq!(rig.yields(), 1);
    rig.pass(HOUR);
    assert_eq!(rig.steps(), (1, 0), "the window stays open");
    assert_eq!(rig.shares(), 0, "given back as the window left the front");
}

/// Not before the short wait is over, and one question at a time; a dialog buys five minutes, and so
/// does a page that does not answer.
#[test]
fn the_page_is_asked_only_when_its_dialogs_decide() {
    for (page, after) in [
        (Some(Some(false)), SHORT),
        (Some(Some(true)), LONG),
        (Some(None), LONG),
        (None, LONG),
    ] {
        let mut rig = Rig::new();
        rig.set(|s| s.page = page);
        rig.step();
        rig.connect();
        rig.pass(after - 2 * S);
        assert_eq!(rig.yields(), 0, "{page:?}");
        if after == SHORT {
            assert_eq!(lock(&rig.pc.state).pages_asked, 0, "not needed yet");
        }
        rig.pass(5 * S);
        assert_eq!(rig.yields(), 1, "{page:?}");
        if page.is_none() {
            let asked = lock(&rig.pc.state).pages_asked;
            assert!(asked <= 9, "one question at a time, {asked} asked");
        }
    }
}

/// Every opening by a person gets its time, and a hand starts it anew.
#[test]
fn a_window_opened_during_a_session_has_five_minutes_from_the_last_hand() {
    let mut rig = Rig::new();
    rig.set(|s| s.front = Front::Else);
    rig.connect();
    rig.pass(10 * S);
    rig.open();
    rig.pass(LONG - 10 * S);
    assert_eq!(rig.yields(), 0);
    rig.touch();
    rig.pass(LONG - 2 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 1);
    // The game came; then the window is opened again: five minutes once more.
    rig.set(|s| s.minimised = false);
    rig.step();
    rig.set(|s| s.minimised = true);
    rig.open();
    rig.pass(LONG - 2 * S);
    assert_eq!(rig.yields(), 1);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 2);
}

/// The game minimised itself or ended during a session and Windows handed the front to our window:
/// no hand opened it, so it waits a minute. A hand not longer ago than ten seconds opened it, and so
/// did one the watch cannot tell of.
#[test]
fn a_window_no_hand_opened_during_a_session_has_a_minute() {
    // How long after the last hand the window comes to the front, and whether that is known.
    let came_up = |hand_before: Duration, unknown: bool| {
        let mut rig = Rig::new();
        rig.set(|s| s.front = Front::Else);
        rig.connect();
        rig.pass(20 * S);
        // The look that sees it comes half a second later.
        rig.set(|s| {
            s.hand = s.now + STEP - hand_before;
            s.unknown = unknown;
            s.front = Front::Main;
        });
        rig.step();
        rig.set(|s| s.unknown = false);
        rig
    };
    let ms = Duration::from_millis(1);
    for (hand_before, unknown, wait) in [
        (HOUR, false, SHORT),
        (10 * S + ms, false, SHORT),
        (10 * S, false, LONG),
        (HOUR, true, LONG),
    ] {
        let what = (hand_before, unknown);
        let mut rig = came_up(hand_before, unknown);
        rig.pass(wait - 2 * S);
        assert_eq!(rig.yields(), 0, "{what:?}");
        rig.pass(4 * S);
        assert_eq!(rig.yields(), 1, "{what:?}");
    }
    // The hand that opened it shows at the second look: the viewer's moves hid it at the first.
    let mut rig = came_up(HOUR, false);
    rig.step();
    rig.touch();
    rig.pass(LONG - 2 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 1);
    // A hand later on does not make it opened by one: a minute from that hand.
    let mut rig = came_up(HOUR, false);
    rig.pass(30 * S);
    rig.touch();
    rig.pass(SHORT - 2 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 1);
    // The pairing panel and a dialog of the page keep their five minutes.
    let shows: [Change; 2] = [|s| s.panel = true, |s| s.page = Some(Some(true))];
    for show in shows {
        let mut rig = came_up(HOUR, false);
        rig.set(show);
        rig.pass(LONG - 2 * S);
        assert_eq!(rig.yields(), 0);
        rig.pass(4 * S);
        assert_eq!(rig.yields(), 1);
    }
}

/// The host is told of a viewer before the capture is up: a window opened from that notification was
/// opened during the session. One left in front since before it was not, however long that takes.
#[test]
fn a_session_counts_from_its_beginning_not_from_its_capture() {
    let mut rig = Rig::new();
    rig.set(|s| s.front = Front::Else);
    rig.step();
    rig.begin();
    rig.pass(2 * S);
    rig.touch();
    rig.set(|s| s.front = Front::Main);
    rig.pass(25 * S);
    rig.connect();
    rig.pass(LONG - 27 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 1);

    let mut rig = Rig::new();
    rig.step();
    rig.begin();
    rig.pass(25 * S);
    rig.connect();
    rig.pass(SHORT - 27 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 1);
}

/// A person who touches the PC now and then keeps the window for good.
#[test]
fn a_hand_every_fifty_seconds_keeps_the_window() {
    let mut rig = Rig::new();
    rig.step();
    rig.connect();
    for _ in 0..30 {
        rig.touch();
        rig.pass(50 * S);
    }
    assert_eq!(rig.yields(), 0);
}

/// The absence is kept over a reconnect, but a window opened in the first session keeps its five
/// minutes; ten minutes after the last session nobody is watched for any more.
#[test]
fn a_reconnect_does_not_start_the_wait_anew() {
    let mut rig = Rig::new();
    rig.step();
    rig.connect();
    rig.touch();
    rig.pass(40 * S);
    rig.disconnect();
    rig.pass(15 * S);
    assert_eq!(rig.shares(), 1, "still watched");
    rig.connect();
    rig.pass(4 * S);
    assert_eq!(rig.yields(), 0);
    rig.pass(4 * S);
    assert_eq!(
        rig.yields(),
        1,
        "a minute from the hand, not from the reconnect"
    );

    let mut rig = Rig::new();
    rig.set(|s| s.front = Front::Else);
    rig.connect();
    rig.step();
    rig.open();
    rig.pass(30 * S);
    rig.disconnect();
    rig.pass(10 * S);
    rig.connect();
    rig.pass(3 * 60 * S);
    assert_eq!(rig.yields(), 0, "the host opened it during a session");
    rig.disconnect();
    rig.pass(WATCH_AFTER - S);
    assert_eq!(rig.shares(), 1);
    rig.pass(2 * S);
    assert_eq!(rig.shares(), 0);
}

/// What changed between the look and the main thread leaves the window, and is no try.
#[test]
fn the_errand_reads_everything_again() {
    let changes: [(&str, Change); 7] = [
        ("a pairing request", |s| s.question = Some("a request")),
        ("a hand", |s| s.hand = s.now),
        ("another window", |s| s.front = Front::Else),
        ("a menu", |s| s.front = Front::MainBusy),
        ("the signal off", |s| s.signalled = None),
        ("the game is back", |s| s.minimised = false),
        ("the window minimised by hand", |s| s.front = Front::Else),
    ];
    for (what, change) in changes {
        let mut rig = Rig::new();
        rig.pass(2 * SHORT);
        rig.pass(LONG);
        rig.connect();
        rig.set(|s| s.stuck = true);
        rig.pass(2 * S);
        rig.set(|s| {
            assert_eq!(s.queue.len(), 1, "one errand in flight: {what}");
            change(s);
            s.stuck = false;
        });
        rig.main_thread();
        assert_eq!(rig.yields(), 0, "{what}");
        assert!(lock(&rig.window.shared.done).is_none(), "{what}");
    }
}

/// The sessions are the looks' to read, so a look that says no while the main thread is held calls
/// the errand off, whatever the looks after it say.
#[test]
fn a_no_after_the_post_calls_the_errand_off() {
    fn seen(rig: &mut Rig) -> &mut HelperSessions {
        rig.seen.as_mut().unwrap()
    }
    type OnRig = fn(&mut Rig);
    let changes: [(&str, OnRig); 5] = [
        ("a session elsewhere", |rig| seen(rig).elsewhere = true),
        ("another game's window", |rig| seen(rig).front = Some(OTHER)),
        ("a launcher's window", |rig| seen(rig).front_is_game = false),
        ("no session", Rig::disconnect),
        ("not read", |rig| rig.seen = None),
    ];
    for (what, change) in changes {
        for back_again in [false, true] {
            let mut rig = Rig::new();
            rig.pass(LONG);
            rig.connect();
            rig.set(|s| s.stuck = true);
            rig.pass(2 * S);
            let before = rig.seen.clone();
            change(&mut rig);
            rig.step();
            if back_again {
                rig.seen = before;
                rig.pass(2 * S);
            }
            rig.set(|s| {
                assert_eq!(s.queue.len(), 1, "one errand in flight: {what}");
                s.stuck = false;
            });
            rig.main_thread();
            assert_eq!(rig.yields(), 0, "{what}, back again: {back_again}");
            rig.pass(S);
            assert_eq!(rig.yields(), u32::from(back_again), "{what}: posted anew");
        }
    }
}

/// Ending the sessions or pausing calls off the errand on its way; so does the end of the stay,
/// even when the window is in front again by then.
#[test]
fn a_stop_or_the_end_of_the_stay_calls_the_errand_off() {
    let waiting = || {
        let mut rig = Rig::new();
        rig.pass(LONG);
        rig.connect();
        rig.set(|s| s.stuck = true);
        rig.pass(S);
        assert_eq!(lock(&rig.pc.state).queue.len(), 1);
        rig
    };
    let rig = waiting();
    rig.stops.fetch_add(1, Ordering::SeqCst);
    rig.set(|s| s.stuck = false);
    rig.main_thread();
    assert_eq!(rig.yields(), 0, "stopped");

    let mut rig = waiting();
    rig.set(|s| s.front = Front::Else);
    rig.step();
    rig.set(|s| s.front = Front::Main);
    rig.step();
    rig.set(|s| s.stuck = false);
    rig.main_thread();
    assert_eq!(rig.yields(), 0, "another stay");
}

/// The process's own count is what the window's, the tray's and the hotkeys' commands move.
#[test]
fn a_stop_moves_the_count_the_app_looks_at() {
    let before = stops().load(Ordering::SeqCst);
    stopped();
    assert!(stops().load(Ordering::SeqCst) > before);
    let lib = include_str!("../lib.rs");
    let send = lib.split("fn send_command(").nth(1).expect("it is there");
    let send = send.split("\n}\n").next().expect("its body");
    let (called_off, sent) = (
        send.find("forgotten_window::stopped()").expect("called"),
        send.find("commands.send(").expect("sent"),
    );
    assert!(called_off < sent);
}

/// A question holds the window to its end, a pairing request not shown yet included.
#[test]
fn a_question_holds_the_window_until_it_ends() {
    let mut rig = Rig::new();
    rig.step();
    rig.connect();
    rig.set(|s| s.question = Some("a request"));
    rig.pass(HOUR);
    assert_eq!(rig.yields(), 0);
    rig.set(|s| s.question = None);
    rig.pass(S);
    assert_eq!(rig.yields(), 1);
}

/// The desktop did not take the front: minimised at the next look, once, and nothing after it.
#[test]
fn a_refused_yield_is_followed_by_one_minimise() {
    let mut rig = Rig::yielded(false);
    // A look right after the step does not judge it yet.
    rig.window.look(rig.seen.as_ref());
    rig.main_thread();
    assert_eq!(rig.steps(), (1, 0));
    rig.step();
    assert_eq!(rig.steps(), (1, 1));
    rig.pass(HOUR);
    assert_eq!(rig.steps(), (1, 1));

    // Nor is it tried again while it stays in front all the same.
    let mut rig = Rig::yielded(false);
    rig.step();
    rig.set(|s| {
        s.front = Front::Main;
        s.in_front = Owner::MainWindow;
    });
    let log = logged(|| rig.pass(HOUR));
    assert_eq!(rig.steps(), (1, 1));
    assert_eq!(log.matches("WARN").count(), 1, "{log}");
}

/// A hand, a question, a stop or the game itself between the two steps: no minimise, not later
/// either. A window forgotten again after that goes as any other, a yield first.
#[test]
fn what_comes_between_the_two_steps_calls_the_second_off() {
    // … and how long the new wait is: five minutes only from a hand.
    let changes: [(&str, Change, Duration); 4] = [
        ("a hand", |s| s.hand = s.now + STEP, LONG),
        ("a question", |s| s.question = Some("a request"), SHORT),
        ("a menu", |s| s.front = Front::MainBusy, SHORT),
        ("the game", |s| s.minimised = false, SHORT),
    ];
    for (what, change, wait) in changes {
        let mut rig = Rig::yielded(false);
        rig.set(change);
        rig.pass(10 * S);
        assert_eq!(rig.steps(), (1, 0), "{what}");
        // It is over, and nobody comes back.
        rig.set(|s| {
            s.question = None;
            s.front = Front::Main;
            s.minimised = true;
            s.yields_work = true;
        });
        rig.pass(wait - 12 * S);
        assert_eq!(rig.steps(), (1, 0), "{what}");
        rig.pass(4 * S);
        assert_eq!(rig.steps(), (2, 0), "{what}");
        rig.pass(HOUR);
        assert_eq!(rig.steps(), (2, 0), "{what}");
    }
    let mut rig = Rig::yielded(false);
    rig.stops.fetch_add(1, Ordering::SeqCst);
    rig.step();
    assert_eq!(rig.steps(), (1, 0), "a stop, its sessions not ended yet");
    rig.disconnect();
    rig.pass(HOUR);
    assert_eq!(rig.steps(), (1, 0));
}

/// A viewer goes over to another minimised game after the yield, or a session is elsewhere for one
/// look: no minimise for what was not yielded for. That game gets a wait and a yield of its own.
#[test]
fn another_game_or_other_sessions_after_the_yield_part_the_steps() {
    let to_other = |rig: &mut Rig| {
        rig.seen.as_mut().unwrap().front = Some(OTHER);
        rig.set(|s| s.signalled = Some(OTHER));
    };
    let elsewhere_once = |rig: &mut Rig| {
        rig.seen.as_mut().unwrap().elsewhere = true;
        rig.step();
        rig.seen.as_mut().unwrap().elsewhere = false;
    };
    let changes: [fn(&mut Rig); 2] = [to_other, elsewhere_once];
    for (i, change) in changes.into_iter().enumerate() {
        // Whether the desktop took the front, to lose it as the sessions change.
        for taken in [false, true] {
            let mut rig = Rig::yielded(taken);
            change(&mut rig);
            rig.set(|s| {
                s.front = Front::Main;
                s.yields_work = true;
            });
            rig.pass(SHORT - 2 * S);
            assert_eq!(rig.steps(), (1, 0), "{i}, {taken}");
            rig.pass(4 * S);
            assert_eq!(rig.steps(), (2, 0), "{i}, {taken}");
        }
    }
}

/// A no that only the main thread saw, as it came to the minimise, ends the pair as one that a look
/// saw: a new wait, and a yield at its end.
#[test]
fn a_no_only_the_main_thread_saw_parts_the_steps() {
    type OnRig = fn(&Rig);
    let changes: [(&str, OnRig); 3] = [
        ("a question", |rig| {
            rig.set(|s| s.question = Some("a request"));
        }),
        ("a menu", |rig| rig.set(|s| s.front = Front::MainBusy)),
        ("a stop", |rig| {
            rig.stops.fetch_add(1, Ordering::SeqCst);
        }),
    ];
    for (what, change) in changes {
        let mut rig = Rig::yielded(false);
        rig.set(|s| s.stuck = true);
        rig.step();
        assert_eq!(lock(&rig.pc.state).queue.len(), 1, "{what}");
        change(&rig);
        rig.set(|s| s.stuck = false);
        rig.main_thread();
        rig.set(|s| {
            s.question = None;
            s.front = Front::Main;
            s.yields_work = true;
        });
        // An errand of a look that had not seen the refusal yet.
        let shared = &rig.window.shared;
        shared.put_away(
            rig.window.stay.unwrap(),
            Seen::of(rig.seen.as_ref().unwrap()),
            shared.changes.load(Ordering::SeqCst),
            rig.stops.load(Ordering::SeqCst),
        );
        rig.pass(SHORT - 2 * S);
        assert_eq!(rig.steps(), (1, 0), "{what}");
        rig.pass(4 * S);
        assert_eq!(rig.steps(), (2, 0), "{what}");
    }
}

/// A look while the main thread is still at the yield posts nothing: its errand would come to the
/// minimise with no time for the yield to work.
#[test]
fn no_second_errand_while_the_first_one_runs() {
    let mut rig = Rig::new();
    rig.pass(LONG);
    rig.connect();
    rig.set(|s| {
        s.stuck = true;
        s.yields_work = false;
    });
    rig.pass(S);
    let (inside, is_inside) = mpsc::channel();
    let (go_on, waits) = mpsc::channel();
    let errand = {
        let mut s = lock(&rig.pc.state);
        s.held_reading = Some((inside, waits));
        s.queue.pop().unwrap()
    };
    let main = std::thread::spawn(errand);
    is_inside.recv_timeout(10 * S).unwrap();
    rig.step();
    assert_eq!(lock(&rig.pc.state).queue.len(), 0);
    go_on.send(()).unwrap();
    main.join().unwrap();
    rig.set(|s| s.stuck = false);
    rig.main_thread();
    assert_eq!(rig.steps(), (1, 0));
    rig.step();
    assert_eq!(rig.steps(), (1, 1));
}

/// Another window of ours took the front: one warning, and it is left alone.
#[test]
fn another_window_of_ours_in_front_is_one_warning() {
    let mut rig = Rig::yielded(true);
    rig.set(|s| s.in_front = Owner::Ours);
    let log = logged(|| rig.pass(HOUR));
    assert_eq!(log.matches("WARN").count(), 1, "{log}");
    assert_eq!(rig.steps(), (1, 0));
}

/// The desktop had the front and Windows gave it back to the window, the game never seen: nobody
/// opened it, so there is no new wait, only the second step. A hand, or the game seen in between,
/// makes it a stay of its own, five minutes long only from a hand.
#[test]
fn a_front_given_back_without_the_game_is_no_new_opening() {
    let back = |between: Change| {
        let mut rig = Rig::yielded(true);
        rig.pass(5 * S);
        rig.set(between);
        rig.step();
        rig.set(|s| {
            s.minimised = true;
            s.front = Front::Main;
        });
        rig.pass(2 * S);
        rig
    };
    assert_eq!(back(|_| {}).steps(), (1, 1));
    let anew: [(Change, Duration); 2] =
        [(|s| s.hand = s.now, LONG), (|s| s.minimised = false, SHORT)];
    for (between, wait) in anew {
        let mut rig = back(between);
        assert_eq!(rig.steps(), (1, 0));
        rig.pass(wait - 4 * S);
        assert_eq!(rig.steps(), (1, 0));
        rig.pass(4 * S);
        assert_eq!(rig.steps(), (2, 0), "a stay of its own");
    }
}

/// The same while the desktop has the front: after a question, or with the viewer gone, a window
/// given the front back is not minimised.
#[test]
fn what_comes_while_the_desktop_has_the_front_parts_the_steps_too() {
    let question = |rig: &mut Rig| rig.set(|s| s.question = Some("a request"));
    let viewer_gone = |rig: &mut Rig| rig.disconnect();
    let elsewhere = |rig: &mut Rig| rig.seen.as_mut().unwrap().elsewhere = true;
    let changes: [fn(&mut Rig); 3] = [question, viewer_gone, elsewhere];
    for change in changes {
        let mut rig = Rig::yielded(true);
        rig.pass(S);
        change(&mut rig);
        rig.pass(S);
        rig.set(|s| {
            s.question = None;
            s.front = Front::Main;
        });
        rig.disconnect();
        rig.connect();
        rig.pass(LONG - 2 * S);
        assert_eq!(rig.steps().1, 0);
        rig.pass(HOUR);
        assert_eq!(rig.steps(), (2, 0));
    }
}

/// One line for each reason while it holds, however many looks.
#[test]
fn a_reason_is_said_once_until_it_changes() {
    let mut rig = Rig::new();
    let log = logged(|| {
        rig.pass(60 * S);
        rig.connect();
        rig.set(|s| s.question = Some("a request"));
        rig.pass(60 * S);
        rig.set(|s| s.question = None);
        rig.pass(3 * S);
    });
    // No session, the question, and the page asked before it goes.
    assert_eq!(log.matches("DEBUG").count(), 3, "{log}");
    assert_eq!(
        log.matches("INFO").count(),
        2,
        "yielded, then what is in front: {log}"
    );
}

/// No session read, a queued launch only, a launcher's window, a session elsewhere: nothing.
#[test]
fn what_the_sessions_do_not_say_plainly_leaves_the_window() {
    let changes: [fn(&mut HelperSessions); 3] = [
        |s| s.front = None,
        |s| s.front_is_game = false,
        |s| s.elsewhere = true,
    ];
    for change in changes {
        let mut rig = Rig::new();
        rig.pass(LONG);
        rig.connect();
        change(rig.seen.as_mut().unwrap());
        rig.pass(HOUR);
        assert_eq!(rig.yields(), 0, "{:?}", rig.seen);
    }
    let mut rig = Rig::new();
    rig.pass(LONG);
    rig.connect();
    rig.step();
    rig.seen = None;
    rig.pass(S);
    rig.connect();
    rig.step();
    assert_eq!(rig.yields(), 0, "the two looks are to be in a row");
    rig.step();
    assert_eq!(rig.yields(), 1);
}

/// With fewer than two subscribers alive, a line first met by a test's thread that has none is switched
/// off for all: two, kept from before any test here meets a line, prevent that.
fn keep_lines_on() {
    static QUIET: OnceLock<[tracing::Dispatch; 2]> = OnceLock::new();
    QUIET.get_or_init(|| {
        [(), ()].map(|()| {
            let quiet = tracing_subscriber::fmt().with_writer(std::io::sink);
            tracing::Dispatch::new(quiet.with_max_level(tracing::Level::DEBUG).finish())
        })
    });
}

fn logged(f: impl FnOnce()) -> String {
    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let buf = Buf::default();
    let writer = buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8_lossy(&lock(&buf.0)).into_owned();
    text
}
