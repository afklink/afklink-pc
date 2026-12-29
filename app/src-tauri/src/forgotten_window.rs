//! AFKLink's own main window, forgotten in front of a minimised game.
//!
//! The game helper never takes the front from a window of ours, so a main window left open in front
//! keeps the game minimised for as long as nobody is at the PC, and the viewer has no way out. Here
//! the app takes its window out of the front once nobody has been at the PC for a while. First it
//! yields the front to the desktop: the window stays open where it is, the helper sees another
//! program in front and brings the game back over it. Only if our window still has the front at the
//! next look is it minimised; whatever says no in between ends that, and the wait starts anew with a
//! yield at its end. Never hidden or closed; no other window is touched, and the game is
//! the helper's.
//!
//! One decision, [`decide`], over [`Facts`]. It is made at two looks in a row on the game helper's
//! thread ([`Forgotten::look`], every half a second), and once more on the main thread right before
//! each of the two steps ([`Shared::put_away`]). Whatever is not known leaves the window alone.
//!
//! How long without a hand is enough: [`LONG`] for a window that a person opened during a session, its
//! viewer connected or not yet (the host may be reading who is connected), and for one with the
//! pairing panel or a dialog open; [`SHORT`] for any other: in front since before the session, or
//! given the front by Windows as the game minimised itself or ended. What waits for a person's answer or key
//! ([`Desk::question`]) holds the window for as long as it lasts; each of those ends by itself.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use afklink_core::game_access::{HelperFront, HelperSessions};
use afklink_core::lock;

/// Without a hand at the PC this long, a window in front is forgotten.
const SHORT: Duration = Duration::from_secs(60);
/// … and one that a person opened during a session, or that shows the pairing panel or a dialog.
const LONG: Duration = Duration::from_secs(5 * 60);
/// A window that came to the front at most this long after a hand was opened by a person.
const OPENED_WITHIN: Duration = Duration::from_secs(10);
/// … or that a hand is seen at this soon after it came: a viewer's moves hide the hand that opens it
/// over a game he plays, until our window has the front.
const HAND_SHOWS: Duration = Duration::from_secs(2);
/// The person is watched for this long after the last session, so a viewer who connects again does
/// not start the wait anew.
const WATCH_AFTER: Duration = Duration::from_secs(10 * 60);
/// What the page said of its dialogs holds this long.
const PAGE_HOLDS: Duration = Duration::from_secs(3);
/// A page that has not answered in this long is asked again.
const PAGE_LOST: Duration = Duration::from_secs(30);
/// Windows is given this long to change the front window before a yield counts as refused: less than
/// the time between two looks.
const SETTLE: Duration = Duration::from_millis(250);
/// What is in front is said this long after a step.
const AFTER: Duration = Duration::from_secs(1);

/// The front window, as far as the main window goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Front {
    /// The main window, visible and not minimised, nothing going on in it.
    Main,
    /// The main window with a menu open, being moved or resized — or that could not be read.
    MainBusy,
    /// Anything else, nothing and not known included.
    Else,
}

/// Whose the front window is, a moment after a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    Game,
    MainWindow,
    /// Another window of this process.
    Ours,
    Other,
    Nothing,
}

/// The PC and the app as the decision needs them, behind a trait: [`App`] in the app, stand-ins in
/// the tests. Called with no lock of this module held, and none of these waits on another thread.
pub(crate) trait Desk: Send + Sync {
    fn now(&self) -> Instant;
    fn front(&self) -> Front;
    /// `game` is still that process's window, and minimised.
    fn minimised(&self, game: HelperFront) -> bool;
    /// The window the helper is told to bring forward, by a signal that is really set.
    fn signalled(&self) -> Option<HelperFront>;
    /// What waits for a person here and so holds the window, if anything does.
    fn question(&self) -> Option<&'static str>;
    fn panel_open(&self) -> bool;
    /// How long nobody has been at the PC; zero when it is not known.
    fn absent(&self) -> Duration;
    /// Have the person watched for until the answer is dropped.
    fn watch_person(&self) -> Box<dyn Send>;
    /// Ask the page whether it shows a dialog; `answer` gets it later, on the main thread.
    fn ask_page(&self, answer: Box<dyn Fn(Option<bool>) + Send>);
    /// Post `errand` to the main thread; not waited for.
    fn post(&self, errand: Box<dyn FnOnce() + Send>) -> Result<(), String>;
    /// Give the front to the desktop. Main thread.
    fn yield_front(&self) -> Result<(), String>;
    /// Minimise the main window. Main thread.
    fn minimise(&self) -> Result<(), String>;
    fn in_front(&self, game: HelperFront) -> Owner;
}

/// All that [`decide`] looks at.
#[derive(Debug, Clone, Copy)]
struct Facts {
    front: Front,
    /// How long the main window has been in front.
    in_front: Duration,
    /// A person opened it while a session was live, connected or not yet.
    opened_in_session: bool,
    /// The game's own window a session is on (`HelperSessions::front`); a launcher's is none.
    game: Option<HelperFront>,
    game_minimised: bool,
    signalled: Option<HelperFront>,
    /// A connected session is on something else than a game's place.
    elsewhere: bool,
    question: Option<&'static str>,
    panel_open: bool,
    /// Whether the page shows a dialog, if it said so lately.
    dialog: Option<bool>,
    absent: Duration,
    /// Both steps were made since the window came to the front.
    tried: bool,
}

/// Why the window is left alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    NotInFront,
    Busy,
    Tried,
    /// The sessions were not read at this look.
    NotRead,
    NoGame,
    GameNotMinimised,
    NotSignalled,
    Elsewhere,
    /// The front was yielded for a game that the sessions are not on.
    OtherGame,
    Question(&'static str),
    Person,
    JustOpened,
    /// Long enough for the page as it is, but it has a dialog open or has not said.
    Page,
    /// The sessions were ended or access paused ([`stopped`]).
    Stopped,
}

impl Why {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotInFront => "it is not in front",
            Self::Busy => "a menu is open in it, or it is being moved",
            Self::Tried => "it was put away once since it came to the front",
            Self::NotRead => "the sessions were not read",
            Self::NoGame => "no session is on a game's own window",
            Self::GameNotMinimised => "the game is not minimised",
            Self::NotSignalled => "the helper is not told to bring that game forward",
            Self::Elsewhere => "a session is not on a game",
            Self::OtherGame => "the front was yielded for another game",
            Self::Question(what) => what,
            Self::Person => "a person is at the PC",
            Self::JustOpened => "it came to the front not long ago",
            Self::Page => "the page has a dialog open, or did not say",
            Self::Stopped => "the sessions were ended, or access was paused",
        }
    }
}

/// Whether the main window is forgotten: `Ok` with the wait it outlasted, or why it stays.
fn decide(f: &Facts) -> Result<Duration, Why> {
    match f.front {
        Front::Main => {}
        Front::MainBusy => return Err(Why::Busy),
        Front::Else => return Err(Why::NotInFront),
    }
    if f.tried {
        return Err(Why::Tried);
    }
    let game = f.game.ok_or(Why::NoGame)?;
    if f.elsewhere {
        return Err(Why::Elsewhere);
    }
    if !f.game_minimised {
        return Err(Why::GameNotMinimised);
    }
    if f.signalled != Some(game) {
        return Err(Why::NotSignalled);
    }
    if let Some(what) = f.question {
        return Err(Why::Question(what));
    }
    let known_long = f.opened_in_session || f.panel_open;
    let quiet = f.absent.min(f.in_front);
    if quiet >= LONG {
        return Ok(LONG);
    }
    if known_long || quiet < SHORT {
        return Err(if f.absent < f.in_front {
            Why::Person
        } else {
            Why::JustOpened
        });
    }
    // The page's own dialogs matter only between the two waits.
    if f.dialog == Some(false) {
        Ok(SHORT)
    } else {
        Err(Why::Page)
    }
}

/// The main window in front without a break, and with nothing that parted the two steps
/// ([`Forgotten::part`]).
#[derive(Debug, Clone, Copy)]
struct Stay {
    /// Counted from 1.
    id: u64,
    since: Instant,
    /// A session was live as it began.
    during_session: bool,
    /// … and a hand had just been at the PC ([`OPENED_WITHIN`]) or showed at once ([`HAND_SHOWS`]),
    /// or that was not known.
    by_hand: bool,
}

/// What a look takes from the helper's own snapshot of the sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    game: Option<HelperFront>,
    elsewhere: bool,
}

impl Seen {
    fn of(s: &HelperSessions) -> Self {
        Self {
            game: s.front.filter(|_| s.front_is_game),
            elsewhere: s.elsewhere,
        }
    }
}

/// The two steps, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    Yielded,
    Minimised,
}

/// The last step made, whether Windows did it or not.
#[derive(Debug, Clone, Copy)]
struct Done {
    stay: u64,
    game: HelperFront,
    at: Instant,
    way: Way,
    /// The game has been out of the taskbar since.
    game_came: bool,
    /// What is in front afterwards was said.
    said: bool,
    /// Why the main thread did not make the minimise after this yield; the next look parts the two.
    refused: Option<Why>,
}

#[derive(Debug, Default)]
struct Page {
    asked: Option<Instant>,
    /// When it answered, and whether it shows a dialog (`None`: an answer that says neither).
    answer: Option<(Instant, Option<bool>)>,
}

/// What the helper's thread and the main thread share. Each lock is held for one read or write.
struct Shared {
    desk: Box<dyn Desk>,
    /// Moves when a person ends the sessions or pauses access ([`stopped`]).
    stops: Arc<AtomicU64>,
    /// Moves at every look that does not say yes for the same sessions as the one before it: an
    /// errand posted earlier is called off.
    changes: AtomicU64,
    /// An errand is posted and has not ended.
    waiting: AtomicBool,
    done: Mutex<Option<Done>>,
    page: Mutex<Page>,
}

fn stops() -> &'static Arc<AtomicU64> {
    static STOPS: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    STOPS.get_or_init(Arc::default)
}

/// A person ended the sessions or paused access, by the window, the tray or a hotkey: an errand
/// already on its way is called off. Waits on nothing.
pub(crate) fn stopped() {
    stops().fetch_add(1, Ordering::SeqCst);
}

impl Shared {
    /// The last step made in this stay.
    fn step_of(&self, stay: u64) -> Option<Done> {
        lock(&self.done).filter(|d| d.stay == stay)
    }

    /// … when that is the yield, with no minimise after it.
    fn yielded(&self, stay: u64) -> Option<Done> {
        self.step_of(stay).filter(|d| d.way == Way::Yielded)
    }

    /// Keep `why` with the yield of this stay, if one was made.
    fn refuse(&self, stay: u64, why: Why) {
        if let Some(d) = lock(&self.done)
            .as_mut()
            .filter(|d| d.stay == stay && d.way == Way::Yielded)
        {
            d.refused = Some(why);
        }
    }

    fn facts(&self, stay: &Stay, seen: Seen) -> Facts {
        let now = self.desk.now();
        let tried = self
            .step_of(stay.id)
            .is_some_and(|d| d.way == Way::Minimised);
        let said = lock(&self.page).answer;
        Facts {
            front: self.desk.front(),
            in_front: now.saturating_duration_since(stay.since),
            opened_in_session: stay.during_session && stay.by_hand,
            game: seen.game,
            game_minimised: seen.game.is_some_and(|g| self.desk.minimised(g)),
            signalled: self.desk.signalled(),
            elsewhere: seen.elsewhere,
            question: self.desk.question(),
            panel_open: self.desk.panel_open(),
            dialog: said
                .filter(|(at, _)| now.saturating_duration_since(*at) <= PAGE_HOLDS)
                .and_then(|(_, dialog)| dialog),
            absent: self.desk.absent(),
            tried,
        }
    }

    /// Ask the page about its dialogs, one question at a time.
    fn ask_page(self: &Arc<Self>) {
        let now = self.desk.now();
        {
            let mut page = lock(&self.page);
            if let Some(asked) = page.asked {
                if now.saturating_duration_since(asked) < PAGE_LOST {
                    return;
                }
                tracing::debug!("forgotten window: the page did not answer; asked again");
            }
            page.asked = Some(now);
        }
        let shared = Arc::clone(self);
        self.desk.ask_page(Box::new(move |dialog| {
            tracing::trace!(?dialog, "forgotten window: the page answered");
            *lock(&shared.page) = Page {
                asked: None,
                answer: Some((shared.desk.now(), dialog)),
            };
        }));
    }

    /// The errand, on the main thread: everything is read and decided again and, if nothing changed,
    /// the next step made. `changes`: as the look that decided left it, `stops`: as it was before
    /// that look. The sessions themselves are the looks' to read.
    fn put_away(&self, stay: Stay, seen: Seen, changes: u64, stops: u64) {
        let stopped = self.stops.load(Ordering::SeqCst) != stops;
        if stopped || self.changes.load(Ordering::SeqCst) != changes {
            tracing::debug!(
                stopped,
                "forgotten window: left: called off before the main thread came to it"
            );
            if stopped {
                self.refuse(stay.id, Why::Stopped);
            }
            return;
        }
        let facts = self.facts(&stay, seen);
        let (limit, game) = match (decide(&facts), seen.game) {
            (Ok(limit), Some(game)) => (limit, game),
            (Err(why), _) => {
                self.refuse(stay.id, why);
                let why = why.as_str();
                tracing::debug!(why, "forgotten window: left: changed on the main thread");
                return;
            }
            // `decide` never says so without a game.
            (Ok(_), None) => return,
        };
        let way = match self.step_of(stay.id) {
            None => Way::Yielded,
            Some(d) if d.refused.is_none() => Way::Minimised,
            Some(_) => {
                tracing::debug!("forgotten window: left: the minimise was refused before");
                return;
            }
        };
        *lock(&self.done) = Some(Done {
            stay: stay.id,
            game,
            at: self.desk.now(),
            way,
            game_came: false,
            said: false,
            refused: None,
        });
        let away_ms = facts.absent.as_millis();
        let in_front_ms = facts.in_front.as_millis();
        let limit_ms = limit.as_millis();
        let made = match way {
            Way::Yielded => self.desk.yield_front(),
            Way::Minimised => self.desk.minimise(),
        };
        match (made, way) {
            (Ok(()), _) => tracing::info!(
                ?way,
                away_ms,
                in_front_ms,
                limit_ms,
                "forgotten window: the main window left the front, for the helper to bring the \
                 game back"
            ),
            (Err(e), Way::Yielded) => tracing::info!(
                away_ms,
                in_front_ms,
                limit_ms,
                "forgotten window: the desktop did not take the front ({e}); minimised at the next \
                 look if it still has not"
            ),
            (Err(e), Way::Minimised) => tracing::warn!(
                away_ms,
                in_front_ms,
                limit_ms,
                "forgotten window: the main window not minimised: {e}"
            ),
        }
    }
}

/// The looks of the game helper's thread.
pub(crate) struct Forgotten {
    shared: Arc<Shared>,
    stay: Option<Stay>,
    /// The stay before, while the window is not in front.
    last: Option<Stay>,
    stays: u64,
    /// When a session was last live.
    live_at: Option<Instant>,
    /// This module's own share of the watch for a person.
    person: Option<Box<dyn Send>>,
    /// The last look said yes, for this and with no stop since.
    agreed: Option<(Seen, u64)>,
    /// Why the window was left, as last said in this stay.
    said: Option<Why>,
}

impl Forgotten {
    pub(crate) fn new(desk: Box<dyn Desk>) -> Self {
        Self::with_stops(desk, Arc::clone(stops()))
    }

    fn with_stops(desk: Box<dyn Desk>, stops: Arc<AtomicU64>) -> Self {
        Self {
            shared: Arc::new(Shared {
                desk,
                stops,
                changes: AtomicU64::new(0),
                waiting: AtomicBool::new(false),
                done: Mutex::default(),
                page: Mutex::default(),
            }),
            stay: None,
            last: None,
            stays: 0,
            live_at: None,
            person: None,
            agreed: None,
            said: None,
        }
    }

    /// One look, right after the helper's signal was decided; `seen`: the sessions it was decided
    /// from (`None`: that look decided nothing).
    pub(crate) fn look(&mut self, seen: Option<&HelperSessions>) {
        // Before anything is read: a stop from here on calls off what is decided below.
        let stops = self.shared.stops.load(Ordering::SeqCst);
        let now = self.shared.desk.now();
        self.after(now);
        if seen.is_some_and(|s| s.live > 0) {
            self.live_at = Some(now);
        }
        if self.shared.desk.front() == Front::Else {
            self.not_in_front();
            self.changed_meanwhile(seen);
            return;
        }
        self.watch_person(now);
        let live_since = seen.and_then(|s| s.live_since);
        let given_back = self.stay.or_else(|| self.given_back(now));
        let mut stay = given_back.unwrap_or_else(|| {
            self.stays += 1;
            Stay {
                id: self.stays,
                since: now,
                during_session: false,
                // Not known reads as a person here now.
                by_hand: self.shared.desk.absent() <= OPENED_WITHIN,
            }
        });
        // Kept once true: a viewer who connects again does not make it a window from before.
        stay.during_session |= live_since.is_some_and(|at| at <= stay.since);
        stay.by_hand |= now.saturating_duration_since(stay.since) <= HAND_SHOWS
            && self.shared.desk.absent() <= OPENED_WITHIN;
        self.stay = Some(stay);

        // Read first: a yield made while this look reads is not parted by it.
        let yielded = self.shared.yielded(stay.id);
        let decided = match (yielded.and_then(|y| y.refused), seen.map(Seen::of)) {
            (Some(why), _) => Err(why),
            (None, None) => Err(Why::NotRead),
            (None, Some(seen)) => match decide(&self.shared.facts(&stay, seen)) {
                Err(why) => Err(why),
                Ok(_) if yielded.is_some_and(|y| seen.game != Some(y.game)) => Err(Why::OtherGame),
                Ok(_) => Ok(seen),
            },
        };
        match decided {
            Err(why) => {
                self.agreed = None;
                self.call_off();
                if self.said != Some(why) {
                    self.said = Some(why);
                    tracing::debug!(
                        why = why.as_str(),
                        during_session = stay.during_session,
                        by_hand = stay.by_hand,
                        absent_ms = self.shared.desk.absent().as_millis(),
                        in_front_ms = now.saturating_duration_since(stay.since).as_millis(),
                        "forgotten window: the main window is in front and stays"
                    );
                }
                if yielded.is_some() {
                    self.part(why);
                }
                if why == Why::Page {
                    self.shared.ask_page();
                }
            }
            // The step just made has not settled: the next look tells.
            Ok(_)
                if self
                    .shared
                    .step_of(stay.id)
                    .is_some_and(|d| now.saturating_duration_since(d.at) < SETTLE) => {}
            Ok(seen) => {
                if self.agreed.replace((seen, stops)) == Some((seen, stops)) {
                    self.post(stay, seen, stops);
                } else {
                    self.call_off();
                }
            }
        }
    }

    /// An errand posted before this look finds nothing to do.
    fn call_off(&self) {
        self.shared.changes.fetch_add(1, Ordering::SeqCst);
    }

    fn not_in_front(&mut self) {
        if let Some(stay) = self.stay.take() {
            self.last = Some(stay);
            tracing::trace!("forgotten window: the main window is not in front any more");
        }
        self.call_off();
        self.person = None;
        self.agreed = None;
        self.said = None;
    }

    /// Something said no after the yield: no minimise follows it. What comes now is a stay of its
    /// own, as if the window had just come to the front.
    fn part(&mut self, why: Why) {
        self.stay = None;
        self.last = None;
        tracing::debug!(
            why = why.as_str(),
            "forgotten window: no minimise after the yield; the wait starts anew"
        );
    }

    /// The window yielded the front and has not got it back: a question, or a session that is not
    /// on that game any more, parts the steps too. A hand is seen as it comes back
    /// ([`Self::given_back`]).
    fn changed_meanwhile(&mut self, seen: Option<&HelperSessions>) {
        let Some(step) = self.last.and_then(|last| self.shared.yielded(last.id)) else {
            return;
        };
        let why = match (self.shared.desk.question(), seen.map(Seen::of)) {
            (Some(what), _) => Why::Question(what),
            (None, Some(now)) if now.elsewhere => Why::Elsewhere,
            (None, Some(now)) if now.game != Some(step.game) => Why::NoGame,
            _ => return,
        };
        self.part(why);
    }

    /// The stay before, when the window has only been given the front back after it yielded it:
    /// the game never came, and no hand has been at the PC since. Then nobody opened it.
    fn given_back(&self, now: Instant) -> Option<Stay> {
        let last = self.last?;
        let step = self.shared.yielded(last.id)?;
        let nobody = self.shared.desk.absent() >= now.saturating_duration_since(step.at);
        let back = !step.game_came && nobody;
        if back {
            tracing::debug!("forgotten window: the main window was given the front back by itself");
        }
        back.then_some(last)
    }

    /// Hold the share while a session is live, or was not long ago.
    fn watch_person(&mut self, now: Instant) {
        let wanted = self
            .live_at
            .is_some_and(|at| now.saturating_duration_since(at) < WATCH_AFTER);
        if !wanted {
            self.person = None;
        } else if self.person.is_none() {
            self.person = Some(self.shared.desk.watch_person());
        }
    }

    fn post(&self, stay: Stay, seen: Seen, stops: u64) {
        if self.shared.waiting.swap(true, Ordering::SeqCst) {
            tracing::trace!("forgotten window: an errand waits for the main thread already");
            return;
        }
        let shared = Arc::clone(&self.shared);
        let changes = shared.changes.load(Ordering::SeqCst);
        let posted = self.shared.desk.post(Box::new(move || {
            shared.put_away(stay, seen, changes, stops);
            // Only now: an errand posted while this one runs would not wait for the yield to work.
            shared.waiting.store(false, Ordering::SeqCst);
        }));
        if let Err(e) = posted {
            self.shared.waiting.store(false, Ordering::SeqCst);
            tracing::warn!("forgotten window: the main thread was not asked: {e}");
        }
    }

    /// After a step: whether the game came, and a second later what is in front, once.
    fn after(&self, now: Instant) {
        let Some(step) = *lock(&self.shared.done) else {
            return;
        };
        let came = step.game_came || !self.shared.desk.minimised(step.game);
        let say = !step.said && now.saturating_duration_since(step.at) >= AFTER;
        if let Some(d) = lock(&self.shared.done)
            .as_mut()
            // The errand may have made the next step meanwhile.
            .filter(|d| (d.stay, d.way) == (step.stay, step.way))
        {
            d.game_came = came;
            d.said |= say;
        }
        if !say {
            return;
        }
        let way = step.way;
        match self.shared.desk.in_front(step.game) {
            Owner::Ours => tracing::warn!(
                ?way,
                "forgotten window: another window of ours is in front; nothing more is done"
            ),
            Owner::MainWindow if way == Way::Minimised => tracing::warn!(
                "forgotten window: the main window is still in front; nothing more is done"
            ),
            front => tracing::info!(?way, ?front, came, "forgotten window: in front now"),
        }
    }
}

/* ── The app ──────────────────────────────────────────────────────────────────────────────── */

/// The real [`Desk`].
pub(crate) struct App {
    pub(crate) app: tauri::AppHandle,
    pub(crate) control: afklink_core::AgentControl,
    pub(crate) helper: crate::game_helper::GameHelper,
}

/// Whether the page shows a dialog: every one is drawn by the kit's `Dialog`, with this role.
const DIALOG_OPEN: &str =
    r#"document.querySelector('[role="dialog"],[role="alertdialog"]') !== null"#;

/// [`DIALOG_OPEN`]'s answer as the web view hands it over, in JSON.
fn dialog_answer(json: &str) -> Option<bool> {
    match json {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// [`Desk::question`] over the agent's state; `capturing`: a hotkey is being recorded in Settings.
fn question(control: &afklink_core::AgentControl, capturing: bool) -> Option<&'static str> {
    // From the state, so one whose window is not shown yet counts too.
    let (pairing, resetting) = {
        let s = lock(&control.state);
        let busy = s.access_reset == Some(afklink_core::AccessReset::Busy);
        (s.pending_pair.is_some(), busy)
    };
    if pairing {
        return Some("a pairing request waits for an answer");
    }
    if control.trust_windows().question_is_open() {
        return Some("the access reset's question is open");
    }
    if resetting {
        return Some("the access reset is going on");
    }
    capturing.then_some("a hotkey is being recorded")
}

impl Desk for App {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn front(&self) -> Front {
        platform::front(self.control.trust_windows().main())
    }

    fn minimised(&self, game: HelperFront) -> bool {
        platform::minimised(game)
    }

    fn signalled(&self) -> Option<HelperFront> {
        self.helper.signalled()
    }

    fn question(&self) -> Option<&'static str> {
        use tauri::Manager;
        let hotkeys = self.app.try_state::<crate::hotkeys::Hotkeys>();
        question(&self.control, hotkeys.is_some_and(|h| h.capturing()))
    }

    fn panel_open(&self) -> bool {
        self.control.trust_windows().panel_is_open()
    }

    fn absent(&self) -> Duration {
        afklink_core::person_at_pc::process().absent_for(Instant::now())
    }

    fn watch_person(&self) -> Box<dyn Send> {
        Box::new(afklink_core::person_at_pc::process().share())
    }

    /// From another thread this only posts to the main one, where the answer comes too.
    fn ask_page(&self, answer: Box<dyn Fn(Option<bool>) + Send>) {
        use tauri::Manager;
        let Some(w) = self.app.get_webview_window("main") else {
            tracing::debug!("forgotten window: no main window to ask about its dialogs");
            return;
        };
        if let Err(e) = w.eval_with_callback(DIALOG_OPEN, move |json| answer(dialog_answer(&json)))
        {
            tracing::debug!("forgotten window: the page was not asked: {e}");
        }
    }

    fn post(&self, errand: Box<dyn FnOnce() + Send>) -> Result<(), String> {
        self.app
            .run_on_main_thread(errand)
            .map_err(|e| e.to_string())
    }

    fn yield_front(&self) -> Result<(), String> {
        platform::yield_front()?;
        self.control.trust_windows().note_yielded();
        Ok(())
    }

    fn minimise(&self) -> Result<(), String> {
        use tauri::Manager;
        let w = self
            .app
            .get_webview_window("main")
            .ok_or("no main window")?;
        w.minimize().map_err(|e| e.to_string())?;
        self.control.trust_windows().note_minimised();
        Ok(())
    }

    fn in_front(&self, game: HelperFront) -> Owner {
        platform::in_front(self.control.trust_windows().main(), game)
    }
}

/// The front window. The reads send no message to a window and do not wait.
#[cfg(windows)]
mod platform {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetGUIThreadInfo, GetShellWindow, GetWindowThreadProcessId, IsIconic,
        IsWindowVisible, SetForegroundWindow, GUITHREADINFO, GUI_INMENUMODE, GUI_INMOVESIZE,
        GUI_POPUPMENUMODE, GUI_SYSTEMMENUMODE,
    };

    use super::{Front, HelperFront, Owner};

    /// The window's thread and process; 0 for a window that is gone.
    fn thread_and_pid(hwnd: HWND) -> (u32, u32) {
        let mut pid = 0;
        // SAFETY: any handle is allowed; the id goes into our own variable.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (thread, pid)
    }

    pub(super) fn front(main: usize) -> Front {
        // SAFETY: no arguments.
        let front = unsafe { GetForegroundWindow() };
        if main == 0 || front.0 as usize != main {
            return Front::Else;
        }
        // SAFETY: any handle is allowed.
        if unsafe { !IsWindowVisible(front).as_bool() || IsIconic(front).as_bool() } {
            return Front::Else;
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a sized structure for the call to fill.
        if let Err(e) = unsafe { GetGUIThreadInfo(thread_and_pid(front).0, &mut info) } {
            tracing::trace!("forgotten window: the main window's thread was not read: {e}");
            return Front::MainBusy;
        }
        let busy = GUI_INMENUMODE | GUI_INMOVESIZE | GUI_POPUPMENUMODE | GUI_SYSTEMMENUMODE;
        if info.flags.0 & busy.0 != 0 {
            Front::MainBusy
        } else {
            Front::Main
        }
    }

    pub(super) fn minimised(game: HelperFront) -> bool {
        let hwnd = HWND(game.hwnd as *mut core::ffi::c_void);
        // SAFETY: any handle is allowed.
        thread_and_pid(hwnd).1 == game.pid && unsafe { IsIconic(hwnd) }.as_bool()
    }

    /// The desktop's own window takes the front: allowed while the front is this process's.
    pub(super) fn yield_front() -> Result<(), String> {
        // SAFETY: no arguments.
        let shell = unsafe { GetShellWindow() };
        if shell.0.is_null() {
            return Err("no shell window".into());
        }
        // SAFETY: a window handle, not kept.
        if unsafe { SetForegroundWindow(shell) }.as_bool() {
            Ok(())
        } else {
            Err("Windows refused".into())
        }
    }

    pub(super) fn in_front(main: usize, game: HelperFront) -> Owner {
        // SAFETY: no arguments.
        let front = unsafe { GetForegroundWindow() };
        let hwnd = front.0 as usize;
        if hwnd == 0 {
            Owner::Nothing
        } else if hwnd == main {
            Owner::MainWindow
        } else if hwnd == game.hwnd as usize {
            Owner::Game
        } else if thread_and_pid(front).1 == std::process::id() {
            Owner::Ours
        } else {
            Owner::Other
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{Front, HelperFront, Owner};

    pub(super) fn front(_: usize) -> Front {
        Front::Else
    }

    pub(super) fn minimised(_: HelperFront) -> bool {
        false
    }

    pub(super) fn yield_front() -> Result<(), String> {
        Err("needs Windows".into())
    }

    pub(super) fn in_front(_: usize, _: HelperFront) -> Owner {
        Owner::Nothing
    }
}

#[cfg(test)]
mod tests;
