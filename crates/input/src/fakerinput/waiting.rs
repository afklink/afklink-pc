//! Keys that wait for the viewer's language with no driver open ([`super::language`]), and what must
//! not overtake them. With the driver the router's own queue holds them.
//!
//! A thread lives while something waits: it looks every few milliseconds with no lock held in between,
//! and sends what waited, in order, by the same path as everything else. `events` is held to take an
//! event or put one. `sending` is held while one is taken and sent, some milliseconds at most: who
//! drops what waits ([`Waiting::drop_all`]) waits for it, so nothing is sent once that has returned, the
//! connection closed; and drops once more, as the key that was on its way may have come back to wait
//! for another language. Locked before `events` and the follow's, after the driver's slot.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Instant;

use afklink_core::sync::lock;
use afklink_protocol::InputMessage;

use super::follow::{Arrival, Follow, Hotkey, Place};
use super::typing::{Keyboard, MAX_QUEUED_JOBS};
use super::{type_without_driver, Own, SendInputPath};
use crate::key_log;
use crate::landing::Desk;

#[derive(Default)]
pub(super) struct Waiting {
    events: Mutex<Events>,
    sending: Mutex<()>,
}

#[derive(Default)]
struct Events {
    queue: VecDeque<(InputMessage, Own)>,
    /// The window and field they are for, while anything waits or is being sent.
    place: Option<Place>,
    /// The key at the head waits for its language still.
    awaiting: bool,
    /// A thread sends it.
    sending: bool,
    /// A flood was dropped since the thread last looked.
    flooded: bool,
}

impl Events {
    /// Everything that waits goes nowhere: whether a press was among it.
    fn clear(&mut self) -> bool {
        self.awaiting = false;
        let press = |(e, _): (InputMessage, Own)| {
            matches!(
                e,
                InputMessage::Key { d: 1, .. } | InputMessage::Down { .. }
            )
        };
        // All of it is looked at, and gone.
        self.queue.drain(..).map(press).fold(false, |a, b| a | b)
    }

    /// What goes ahead of the key that waits for its language ([`lets_up`]).
    fn first_let_up(&mut self, sendinput: &dyn SendInputPath) -> Option<(InputMessage, Own)> {
        let waits = self.queue.iter().enumerate().map(|(i, (e, _))| (i, e));
        let at = lets_up(
            waits,
            |code| sendinput.holds_key(code),
            |b| sendinput.holds_button(b),
        )?;
        self.queue.remove(at)
    }
}

impl Waiting {
    /// Whether `event` waits behind what does; it is taken then. A move passes until a click waits, or
    /// a move that came behind one.
    pub(super) fn takes(&self, follow: &Mutex<Follow>, event: &InputMessage, own: &Own) -> bool {
        let mut events = lock(&self.events);
        let is_move =
            |e: &InputMessage| matches!(e, InputMessage::Move { .. } | InputMessage::Rel { .. });
        let holds_moves = |(e, _): &(InputMessage, Own)| {
            is_move(e) || matches!(e, InputMessage::Down { .. } | InputMessage::Up { .. })
        };
        if events.place.is_none() || is_move(event) && !events.queue.iter().any(holds_moves) {
            return false;
        }
        if events.queue.len() < MAX_QUEUED_JOBS {
            events.queue.push_back((event.clone(), own.clone()));
            return true;
        }
        // A flood: nothing of it goes, and the thread's next look lets go of what is held.
        let pressed = events.clear();
        events.flooded = true;
        drop(events);
        let_go(follow, pressed);
        true
    }

    /// `event` waits at the head for its language.
    pub(super) fn wait(&self, event: &InputMessage, own: &Own, place: Place) {
        let mut events = lock(&self.events);
        events.queue.push_front((event.clone(), own.clone()));
        events.place = Some(place);
        events.awaiting = true;
    }

    /// Everything that waits goes nowhere, and what is being sent has gone when this returns: the
    /// caller lets go of what is down.
    pub(super) fn drop_all(&self, follow: &Mutex<Follow>) {
        let mut events = lock(&self.events);
        if events.place.is_none() {
            return;
        }
        let pressed = events.clear();
        drop(events);
        let_go(follow, pressed);
        let _sending = lock(&self.sending);
        let pressed = lock(&self.events).clear();
        let_go(follow, pressed);
    }

    /// The thread did not start: nothing waits any more.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn abandon(&self, follow: &Mutex<Follow>) {
        self.drop_all(follow);
        let mut events = lock(&self.events);
        (events.place, events.sending) = (None, false);
    }

    #[cfg(test)]
    pub(super) fn waits(&self) -> bool {
        lock(&self.events).place.is_some()
    }

    /// Something waits and no thread sends it yet: the caller starts one.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) fn start(&self) -> bool {
        let mut events = lock(&self.events);
        events.place.is_some() && !std::mem::replace(&mut events.sending, true)
    }
}

/// Which of what waits for a language, in order, goes ahead of it: the first release of a key or a mouse
/// button that is down now, or it would repeat, or drag on, for as long as the language takes. Not of a
/// modifier, which what waits was typed with, nor of one pressed again ahead of that release. Asked at
/// every look, for the releases that wait already when a key begins to and for those that come meanwhile.
pub(super) fn lets_up<'a>(
    waits: impl Iterator<Item = (usize, &'a InputMessage)> + Clone,
    holds_key: impl Fn(&str) -> bool,
    holds_button: impl Fn(u8) -> bool,
) -> Option<usize> {
    let goes = |&(at, event): &(usize, &InputMessage)| {
        let held = match event {
            InputMessage::Key { d: 0, code, .. } => !key_log::is_modifier(code) && holds_key(code),
            InputMessage::Up { b } => holds_button(*b),
            _ => false,
        };
        let pressed = |(_, e): (usize, &InputMessage)| match (e, event) {
            (InputMessage::Key { d: 1, code, .. }, InputMessage::Key { code: up, .. }) => {
                code == up
            }
            (InputMessage::Down { b }, InputMessage::Up { b: up }) => b == up,
            _ => false,
        };
        held && !waits.clone().take_while(|(i, _)| *i < at).any(pressed)
    };
    waits.clone().find(goes).map(|(at, _)| at)
}

/// The key that waited goes nowhere; said with the window's line, which tells no moment.
fn let_go(follow: &Mutex<Follow>, pressed: bool) {
    let mut follow = lock(follow);
    follow.dropped(pressed.into());
    follow.not_awaited();
}

/// What waits goes, as far as it may now; when to look again, or `None` when nothing waits any more.
pub(super) fn step(
    waiting: &Waiting,
    follow: &Mutex<Follow>,
    kb: &mut dyn Keyboard,
    sendinput: &dyn SendInputPath,
    desk: &mut dyn Desk,
    now: Instant,
) -> Option<Instant> {
    loop {
        let _sending = lock(&waiting.sending);
        let (awaiting, place, flooded) = {
            let mut events = lock(&waiting.events);
            // `place` goes only below, with the thread.
            let flooded = std::mem::take(&mut events.flooded);
            (events.awaiting, events.place?, flooded)
        };
        if flooded {
            sendinput.release_all();
        }
        // The field is the waiting key's. Once that has gone, the viewer's own Tab behind it may lead to
        // another.
        let there = match awaiting {
            true => place.holds(kb),
            false => kb.top_level() == Some(place.window),
        };
        let first = match there && awaiting {
            true => lock(&waiting.events).first_let_up(sendinput),
            false => None,
        };
        if there && awaiting && first.is_none() {
            if let Arrival::Wait(at) = lock(follow).arrival(kb, Hotkey::NoDriver, now) {
                return Some(at);
            }
        }
        if !there {
            let pressed = lock(&waiting.events).clear();
            let_go(follow, pressed);
            sendinput.release_all();
        }
        let next = first.or_else(|| {
            let mut events = lock(&waiting.events);
            events.awaiting = false;
            let next = events.queue.pop_front();
            if next.is_none() {
                events.place = None;
                events.sending = false;
            }
            next
        });
        let (event, own) = next?;
        if type_without_driver(follow, waiting, kb, sendinput, desk, &own, &event, now).is_err() {
            // Windows' refusal has a line of its own; one here would mark the moment of a key.
            lock(follow).dropped(1);
        }
    }
}
