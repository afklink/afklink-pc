//! Caps Lock and Num Lock as the viewer's typing needs them ([`super::follow`]): the state by our own
//! press while it cannot show yet, else as read; and whether it is ours to change.
//!
//! A change seen during the session that nobody made through us is a person's: it is left alone for
//! [`THEIRS_FOR`], and for as long as somebody is there. The state the session finds is not: like the
//! layout, it is changed for the viewer's keys whoever is at the PC. The state the viewer chose with a
//! lock key of the viewer's own keys is left alone until pressed again (the viewer's keyboard never
//! sends its lock keys: its letters tell). A window that did not take our press is not pressed for
//! again until it loses the front.
//!
//! Threads with states of their own look here (the cursor poll, the input thread, the session's end),
//! and one may still read the old state when another has read the new. So for [`LOCK_SETTLE`] after a
//! press of ours no reading is a change, whatever was read before it.

use std::time::{Duration, Instant};

use afklink_protocol::InputMessage;

use super::follow::Person;
use super::typing::Keyboard;
use super::{Key, CAPS_LOCK};

/// How long our press is believed over a reading that does not show it (up to some 60 ms measured).
pub(crate) const LOCK_SETTLE: Duration = Duration::from_millis(200);
/// A press not shown by then is taken as refused; shown by this long after it, it is still ours.
pub(crate) const LATE_WITHIN: Duration = Duration::from_secs(1);
/// How long a change that is not ours is left alone after it, and after the person's last sign.
pub(crate) const THEIRS_FOR: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockKey {
    Caps,
    Num,
}

impl LockKey {
    pub(super) const ALL: [Self; 2] = [Self::Caps, Self::Num];

    pub(super) fn of(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|lock| lock.code() == code)
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::Caps => "CapsLock",
            Self::Num => "NumLock",
        }
    }

    pub(super) fn key(self) -> Key {
        match self {
            Self::Caps => CAPS_LOCK,
            Self::Num => Key::Usage(0x53),
        }
    }

    /// Its key going down or up, for `SendInput`.
    pub(super) fn event(self, down: bool) -> InputMessage {
        InputMessage::Key {
            d: u8::from(down),
            code: self.code().into(),
            key: None,
            mods: None,
            src: None,
        }
    }
}

/// One of them, over a session.
#[derive(Debug, Default)]
struct Lock {
    /// As last read, or as our press makes it.
    state: Option<bool>,
    /// The last press through us, and the state it makes: until [`LOCK_SETTLE`] has passed and a
    /// reading shows it, or [`LATE_WITHIN`].
    pressed: Option<(Instant, bool)>,
    /// Our first change, and the state before it.
    ours: Option<(Instant, bool)>,
    /// When a change that is not ours was seen.
    theirs_at: Option<Instant>,
    /// The viewer chose the state with a key of the viewer's own.
    chosen: bool,
    /// The window in front did not take a press.
    refused: bool,
}

impl Lock {
    /// `None`: unreadable, whatever is remembered.
    fn look(&mut self, read: Option<bool>, now: Instant) -> Option<bool> {
        let read = read?;
        if let Some((at, makes)) = self.pressed {
            let since = now.saturating_duration_since(at);
            if since < LOCK_SETTLE {
                return self.state;
            }
            self.refused = read != makes;
            if !self.refused || since >= LATE_WITHIN {
                self.pressed = None;
            }
        } else if self.state.is_some_and(|state| state != read) {
            self.theirs_at = Some(now);
            self.ours = None;
        }
        self.state = Some(read);
        self.state
    }

    fn free(&self, person: &dyn Person, now: Instant) -> bool {
        !self.refused
            && !self.chosen
            && self.theirs_at.is_none_or(|at| {
                now.saturating_duration_since(at)
                    .min(person.absent_for(now))
                    >= THEIRS_FOR
            })
    }

    fn sent(&mut self, by_viewer: bool, now: Instant) {
        if by_viewer {
            self.chosen = !self.chosen;
            self.ours = None;
        }
        let Some(before) = self.state else {
            return;
        };
        if !by_viewer {
            self.ours.get_or_insert((now, before));
        }
        self.state = Some(!before);
        self.pressed = Some((now, !before));
    }

    /// The press just booked by [`Self::sent`] was not sent whole: what it made is read, not believed.
    /// What our first change was made from stays known.
    fn not_sent(&mut self, by_viewer: bool) {
        if by_viewer {
            self.chosen = !self.chosen;
        }
        (self.state, self.pressed) = (None, None);
    }

    /// The window lost the front. A press it refused is done with: a late change is not waited for.
    fn another_window(&mut self) {
        if std::mem::take(&mut self.refused) {
            self.pressed = None;
        }
    }

    fn goes_back(
        &mut self,
        kb: &mut dyn Keyboard,
        lock: LockKey,
        person: &dyn Person,
        now: Instant,
    ) -> Result<(), &'static str> {
        let state = self.look(kb.lock_on(lock), now);
        let Some((first_at, before)) = self.ours else {
            return Err("nothing: not changed, or not by us last");
        };
        if state.is_none() {
            Err("no: the state is unreadable")
        } else if state == Some(before) {
            Err("nothing: it is back already")
        } else if kb.own_window() {
            Err("no: a window of AFKLink's own is in front")
        } else if person.absent_for(now) < now.saturating_duration_since(first_at) {
            Err("no: a person was at the PC since")
        } else {
            Ok(())
        }
    }
}

/// Both of them.
#[derive(Debug, Default)]
pub(super) struct Locks {
    caps: Lock,
    num: Lock,
}

impl Locks {
    fn lock(&mut self, lock: LockKey) -> &mut Lock {
        match lock {
            LockKey::Caps => &mut self.caps,
            LockKey::Num => &mut self.num,
        }
    }

    /// The state a key pressed now meets; `None`: not known.
    pub(super) fn look(
        &mut self,
        kb: &mut dyn Keyboard,
        lock: LockKey,
        now: Instant,
    ) -> Option<bool> {
        self.lock(lock).look(kb.lock_on(lock), now)
    }

    /// Whether the state, if known, is ours to change.
    pub(super) fn free(&mut self, lock: LockKey, person: &dyn Person, now: Instant) -> bool {
        self.lock(lock).free(person, now)
    }

    /// The lock's key goes down and up through us, just after a [`Self::look`].
    pub(super) fn sent(&mut self, lock: LockKey, by_viewer: bool, now: Instant) {
        self.lock(lock).sent(by_viewer, now);
    }

    /// The press just booked failed on its way.
    pub(super) fn not_sent(&mut self, lock: LockKey, by_viewer: bool) {
        self.lock(lock).not_sent(by_viewer);
    }

    /// Another window has the front.
    pub(super) fn another_window(&mut self) {
        self.caps.another_window();
        self.num.another_window();
    }

    /// The last session ends: whether `lock` is pressed back, or why not.
    pub(super) fn goes_back(
        &mut self,
        kb: &mut dyn Keyboard,
        lock: LockKey,
        person: &dyn Person,
        now: Instant,
    ) -> Result<(), &'static str> {
        self.lock(lock).goes_back(kb, lock, person, now)
    }
}
