//! The last look before a viewer's input goes to Windows: whether it may still land, now that it is
//! about to. Two rules, asked of one look at the desktop: AFKLink's own windows take nothing of it
//! (`afklink_core::own_windows`; the rule is the core's, the windows are read here); and in game-only
//! mode a press lands on the game's window or nowhere (`crate::game_guard`, whose rule it is: what it
//! let in on arrival is judged there by the planner's prediction, and may have waited since).
//!
//! One question ([`may_land`]) for every way out: an event the router sends, at once or from its
//! queue; each step of a typed text; a queue sent at once; an activation click; the path without the
//! driver; the emulated repeat of a held key.
//!
//! **Where** a press lands is where the cursor is, read once it has shown our last motion. It is never
//! worked out from what we sent: the motion is the viewer's to choose, and what the planner expects of
//! it he can lead astray (a hidden cursor, a pointer's word that is not the hand's motion). So whatever
//! presses at the cursor — a button, a key under Mouse Keys — goes no sooner than a settling time after
//! that motion ([`settles_in`]): the router lets it wait at the head of its queue, the path without
//! the driver sleeps it out, the repeat skips a turn, and a queue sent at once drops it. Only for a
//! session something is kept from, and only right behind a motion: ours, or one Windows makes itself
//! of a key under Mouse Keys ([`moved_by_key`]). What this cannot see: a report Windows takes longer
//! than that to apply, the step Mouse Keys may make between the look and the press while such a key is
//! held, and, in a session nothing is kept from, a relative move that overtakes the left press before it
//! when that went in the driver's absolute report; and in any session an absolute move that overtakes the
//! press before it in the relative report. Where something is kept from the session, a move right
//! behind such a press waits a settling time too (`fakerinput::HidRuntime::waits_for_left`).
//!
//! **The wheel** waits for nothing — the camera and the wheel must not hold each other up, and in our
//! windows it can only scroll. It is judged at once by the cursor as it shows and by the planner's
//! prediction, either being ours keeping it back: best effort, which a viewer can get round.
//!
//! **The game's rule** is asked of what presses at the cursor, of an activation click at its own
//! pixel, and of the wheel into a launcher's window; moves, releases, the other keys, text and a
//! game's wheel are not its concern. What cannot be read there is not the game's. It is the window of
//! the scope the event came in ([`Own::game`]), and in the router also that of the scope now, when it
//! is another (`HidRuntime::may_land`): a scope that ended lets nothing more land. A session nothing
//! is kept from (a confirmed owner's) is judged on arrival alone.
//!
//! Locks: the router asks under its own (session slot, then router), the repeat worker under the
//! repeat's. The core's guard, the cursor planner and the last motion's time are locked after those,
//! one at a time and for a moment, and none is held by anyone who then takes the slot or the router.
//! So nothing here may ask
//! [`InputInjector::window_owner`](afklink_core::traits::InputInjector::window_owner), which takes
//! both.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::sync::lock;
use afklink_core::traits::{
    GameInputWindow, LandingWindows, OwnWindows, WindowOwner, WindowTarget,
};
use afklink_protocol::InputMessage;

use crate::game_guard::{lands_in, WindowAt};
use crate::line_gate::LineGate;

/// Where an event may land, taken along by whatever of it waits.
#[derive(Clone, Default)]
pub(crate) struct Own {
    /// What keeps its session from AFKLink's own windows; `None`: nothing does.
    pub(crate) guard: Option<Arc<dyn OwnWindows>>,
    /// Game-only mode: the window it was let into.
    pub(crate) game: Option<GameInputWindow>,
}

impl Own {
    /// Whether anything is kept from the session: only then is it judged here, and waits.
    pub(crate) fn applies(&self) -> bool {
        self.guard.as_ref().is_some_and(|guard| guard.applies())
    }
}

/// Which rule kept an event back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    FromOurs,
    OnGame,
}

/// The game's rule said per press, as the game guard's lines are: a flood is counted. A leaf.
static LINES: Mutex<LineGate> = Mutex::new(LineGate::new());

/// How long after a HID motion report (relative, absolute, a placement's step) the cursor is taken to
/// show it. The probe saw 1.6–1.8 ms; this is several of those, the longest a button waits for an
/// absolute report too (`fakerinput::ORDER_WAIT_MAX`), and half a frame of the viewer's.
pub(crate) const HID_SETTLES: Duration = Duration::from_millis(8);
/// The same after a move by `SendInput`, which the calling thread puts through itself: 0.3 ms
/// measured. Short, because the path without the driver sleeps it out.
pub(crate) const SENDINPUT_SETTLES: Duration = Duration::from_millis(2);

/// When the cursor will have shown the last motion of ours, by either path. Shared by both, and by
/// the repeat worker, which runs beside them.
#[derive(Clone, Default)]
pub(crate) struct Motion(Arc<Mutex<Option<Instant>>>);

impl Motion {
    /// `send` a motion, noting it on both sides by the clock `now`: when within it Windows took the
    /// report is not known, nor whether a refused one was taken.
    pub(crate) fn around<C: ?Sized, T>(
        &self,
        settles: Duration,
        cx: &mut C,
        now: impl Fn(&mut C) -> Instant,
        send: impl FnOnce(&mut C) -> T,
    ) -> T {
        self.sent(now(cx), settles);
        let sent = send(cx);
        self.sent(now(cx), settles);
        sent
    }

    /// A motion went at `at`.
    pub(crate) fn sent(&self, at: Instant, settles: Duration) {
        let mut settled = lock(&self.0);
        *settled = (*settled).max(Some(at + settles));
    }

    pub(crate) fn settled_at(&self) -> Option<Instant> {
        *lock(&self.0)
    }
}

/// The desktop at this instant.
pub(crate) trait Desk {
    /// The foreground window's owner.
    fn owner_in_front(&mut self) -> Option<WindowOwner>;
    /// The window at a pixel, and its top-level one.
    fn window_at(&mut self, pixel: (i32, i32)) -> Option<WindowAt>;
    /// Whether a top-level window never takes the front (`WS_EX_NOACTIVATE`).
    fn never_activates(&mut self, hwnd: usize) -> bool;
    /// The cursor as it shows.
    fn cursor(&mut self) -> Option<(i32, i32)>;
    /// The pixel an absolute move just named (`CursorSync::sent_onto`).
    fn sent_onto(&mut self) -> Option<(i32, i32)>;
    /// Where a move of ours on its way is expected to take it, else where it is
    /// (`CursorSync::press_target`).
    fn headed_to(&mut self) -> Option<(i32, i32)>;
    /// The book of our motions.
    fn motion(&mut self) -> Motion;
    fn now(&mut self) -> Instant;
    /// Wait, on the calling thread.
    fn pause(&mut self, duration: Duration);
    fn mouse_keys_on(&mut self) -> Option<bool>;
    /// Whether Windows has mouse button `b` down, whoever pressed it; false when it does not say.
    fn button_down(&mut self, b: u8) -> bool;
}

/// The owner of the top-level window at a pixel.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn owner_at(desk: &mut dyn Desk, pixel: (i32, i32)) -> Option<WindowOwner> {
    let at = desk.window_at(pixel)?;
    owner(desk, &at)
}

fn owner(desk: &mut dyn Desk, at: &WindowAt) -> Option<WindowOwner> {
    // The top-level window's process: WebView2 draws our windows' content in a child window of its own
    // process, and that child is ours.
    let (pid, hwnd) = if at.root_pid != 0 {
        (at.root_pid, at.root)
    } else {
        (at.pid, at.hwnd)
    };
    (pid != 0).then(|| WindowOwner {
        pid,
        no_activate: desk.never_activates(hwnd),
        hwnd,
    })
}

/// A pixel, and the window there, if it can be read.
type Spot = ((i32, i32), Option<WindowAt>);

struct Look<'a> {
    desk: &'a mut dyn Desk,
    /// A click that carries its own pixel.
    at: Option<(i32, i32)>,
    /// The wheel, which did not wait for the cursor to settle.
    wheel: bool,
    /// [`Self::spots`], read once for both rules.
    spots: Option<[Option<Spot>; 2]>,
}

impl Look<'_> {
    /// Where the event lands: under the cursor as it shows (`None`: unreadable), and at the second
    /// pixel, when there is one.
    fn spots(&mut self) -> [Option<Spot>; 2] {
        if let Some(spots) = self.spots {
            return spots;
        }
        // The pixel a move named is no prediction, and one of ours under it is where the viewer
        // pointed: a click held back for it was meant for our window. It counts when the cursor
        // does not show it, late or stopped short. For the wheel, which went at once, the second is
        // the prediction.
        let (shown, named) = match self.at {
            Some(pixel) => (Some(pixel), None),
            None if self.wheel => (self.desk.cursor(), self.desk.headed_to()),
            None => (self.desk.cursor(), self.desk.sent_onto()),
        };
        let spots = [shown, named.filter(|_| named != shown)]
            .map(|pixel| pixel.map(|p| (p, self.desk.window_at(p))));
        *self.spots.insert(spots)
    }

    /// The game's rule: whether `event` is kept from landing off `game`, saying so.
    fn off_game(&mut self, event: &InputMessage, game: &GameInputWindow) -> bool {
        let what = match event {
            InputMessage::Down { .. } => "press",
            InputMessage::Wheel { .. } if game.launcher => "wheel",
            InputMessage::Key { d: 1.., .. } if self.desk.mouse_keys_on() == Some(true) => {
                "Mouse Keys' click"
            }
            _ => return false,
        };
        let on = |spot: &Option<Spot>| {
            spot.and_then(|(_, at)| at)
                .is_some_and(|at| lands_in(&at, game))
        };
        let [shown, named] = self.spots();
        let (off, which) = if !on(&shown) {
            let own = "the click's own";
            (
                shown,
                if self.at.is_some() {
                    own
                } else {
                    "the cursor shows"
                },
            )
        } else if named.is_some() && !on(&named) {
            let foretold = "a move is expected to take it";
            (
                named,
                if self.wheel {
                    foretold
                } else {
                    "the last move named"
                },
            )
        } else {
            return false;
        };
        let now = self.desk.now();
        if lock(&LINES).admit(now, "press dropped at the last instant") {
            let (pixel, at) = off.map_or((None, None), |(pixel, at)| (Some(pixel), at));
            tracing::debug!(
                what,
                pixel = ?pixel,
                which,
                top_level = %at.map_or("unreadable".to_owned(), |at| format!("{:#x}", at.root)),
                pid = at.map_or(0, |at| at.root_pid),
                game = %format!("{:#x}", game.hwnd),
                game_pid = game.pid,
                launcher = game.launcher,
                "game input: press dropped at the last instant: no window of the game's is at that \
                 pixel (`which`: where it is from)"
            );
        } else {
            tracing::trace!(what, "game input: press dropped at the last instant");
        }
        true
    }
}

impl LandingWindows for Look<'_> {
    fn owners(&mut self, target: WindowTarget) -> [Option<WindowOwner>; 2] {
        if target == WindowTarget::Foreground {
            return [self.desk.owner_in_front(), None];
        }
        self.spots()
            .map(|spot| owner(self.desk, &spot.and_then(|(_, at)| at)?))
    }

    fn mouse_keys_on(&mut self) -> Option<bool> {
        self.desk.mouse_keys_on()
    }
}

/// Whether `event` presses where the cursor is, and that matters for its session.
pub(crate) fn by_cursor(own: &Own, event: &InputMessage, desk: &mut dyn Desk) -> bool {
    own.applies()
        && match event {
            InputMessage::Down { .. } => true,
            InputMessage::Key { d: 1.., .. } => desk.mouse_keys_on() == Some(true),
            _ => false,
        }
}

/// How long `event` must still wait for the cursor to show our last motion; `None`: it need not.
pub(crate) fn settles_in(own: &Own, event: &InputMessage, desk: &mut dyn Desk) -> Option<Duration> {
    let left = desk
        .motion()
        .settled_at()?
        .checked_duration_since(desk.now())?;
    (!left.is_zero() && by_cursor(own, event, desk)).then_some(left)
}

/// The book to note `event` in on both sides of its send, when it is a key that Mouse Keys may move
/// the cursor by: Windows starts at the press and stops only once it sees the release. Any key while
/// they are on, in a session something is kept from; for anything else, a book nobody reads.
pub(crate) fn moved_by_key(own: &Own, event: &InputMessage, desk: &mut dyn Desk) -> Motion {
    let may = matches!(event, InputMessage::Key { .. })
        && own.applies()
        && desk.mouse_keys_on() == Some(true);
    if may {
        desk.motion()
    } else {
        Motion::default()
    }
}

/// Whether `event`, about to go to Windows and settled ([`settles_in`]), may land. `at`: the pixel of
/// a click that carries its own; else the cursor's.
pub(crate) fn may_land(
    own: &Own,
    event: &InputMessage,
    desk: &mut dyn Desk,
    at: Option<(i32, i32)>,
) -> Result<(), Kept> {
    let Some(guard) = &own.guard else {
        return Ok(());
    };
    let mut look = Look {
        desk,
        at,
        wheel: matches!(event, InputMessage::Wheel { .. }),
        spots: None,
    };
    if !guard.may_land(event, &mut look) {
        return Err(Kept::FromOurs);
    }
    match own.game.filter(|_| guard.applies()) {
        Some(game) if look.off_game(event, &game) => Err(Kept::OnGame),
        _ => Ok(()),
    }
}

/// The emulated repeat of a held key: any key's press.
pub(crate) fn a_key() -> InputMessage {
    InputMessage::Key {
        d: 1,
        code: String::new(),
        key: None,
        mods: None,
        src: None,
    }
}

/// Text typed or sent by Unicode, whatever it says.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn a_text() -> InputMessage {
    InputMessage::Text {
        text: String::new(),
        game: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A send that takes longer than the settling time leaves the deadline counted from its end; and
    /// while it is under way the motion is noted already.
    #[test]
    fn a_motion_settles_after_the_end_of_its_send() {
        let motion = Motion::default();
        let start = Instant::now();
        let long = HID_SETTLES * 5;
        let mut clock = start;
        let sent = motion.around(
            HID_SETTLES,
            &mut clock,
            |clock| *clock,
            |clock| {
                assert_eq!(motion.settled_at(), Some(start + HID_SETTLES));
                *clock += long;
                "sent"
            },
        );
        assert_eq!(sent, "sent");
        assert_eq!(motion.settled_at(), Some(start + long + HID_SETTLES));
    }
}
