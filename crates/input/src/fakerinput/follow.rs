//! The PC follows the language the person types in: letters that come as keys (`k`) are chosen by the
//! PC's layout, and the viewer's own may be another.
//!
//! One decision ([`Follow::before_press`]), taken when a fresh press of a printable key is executed on
//! either path: does this physical key, with Shift as it is held, make the viewer's character
//! (`k.key`) on the front window's layout? If not, and an installed layout makes it on this same key,
//! the window is asked for that layout (`WM_INPUTLANGCHANGEREQUEST`) and the key goes at once: Windows
//! hands the window the request before the key. A window that refuses the request (the game, one run as
//! administrator) or did not take it gets the person's language hotkey through the driver instead,
//! pressed and confirmed by `super::typing` with the key waiting in its queue.
//!
//! Where a switch does not take, or the window leaves our layout twice within [`LEFT_WITHIN`], nothing
//! more is switched until it loses the front, and its keys go as they are. When the last session ends
//! the layout is put back, unless somebody was at the PC since our first change.
//!
//! AFKLink's own windows are never asked for a layout, whoever types there, and the hotkey is not
//! pressed in them: it could not be put back ([`Follow::put_back`]). Whether the key may go there at
//! all is the core's to say (`afklink_core::own_windows`).
//!
//! Its lock is a leaf (session slot, then router, then this) held over plain user32 queries and a
//! posted message, never over a wait or a write to the driver.
//!
//! Logs: one line per window when it loses the front, one for the session, and nothing at the moment of
//! a switch or a key, at any level: where a line switches shows where a password has its symbols.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use afklink_core::person_at_pc;
use afklink_core::sync::lock;
use afklink_protocol::metrics::LayoutFollowCounts;
use afklink_protocol::InputMessage;

use super::typing::{
    lang, pick_layout, scan_to_usage, Hkl, KeyState, Keyboard, Produced, Recent, Typist, SHIFTS,
    SHORTCUT_MODIFIERS, SWITCH_CONFIRM,
};
use super::{key, Key, SendInputPath};
use crate::keymap::{code_to_vk, vk_to_scan};

/// How long after the request the window's layout may still read as the old one (10 ms measured; a
/// busy window takes longer, and the hotkey would then switch it back). Until then the key is judged
/// on the layout asked for: that is the one it will meet.
pub(crate) const REQUEST_SETTLE: Duration = SWITCH_CONFIRM;
/// A window that leaves the layout we set twice within this is left alone.
pub(crate) const LEFT_WITHIN: Duration = Duration::from_secs(10);

/// Whether a person was at the PC, as `person_at_pc` answers: only while watched.
pub(crate) trait Person: Send {
    fn watch(&mut self);
    fn absent_for(&self, now: Instant) -> Duration;
    fn let_go(&mut self);
}

/// The process's watch, by a share of our own: the sessions' are given back before the last one's
/// input ends.
#[derive(Default)]
struct ProcessWatch(Option<person_at_pc::Share>);

impl Person for ProcessWatch {
    fn watch(&mut self) {
        self.0
            .get_or_insert_with(|| person_at_pc::process().share());
    }

    fn absent_for(&self, now: Instant) -> Duration {
        person_at_pc::process().absent_for(now)
    }

    fn let_go(&mut self) {
        self.0 = None;
    }
}

/// Why the language hotkey did not give a window its layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotTaken {
    /// None is set, or one we never press.
    NoHotkey,
    /// It chooses languages, not the layouts of one: other languages are still in its reach.
    SameLanguage,
    Unchanged,
    Other,
}

/// Whether the language hotkey may be pressed for this key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hotkey {
    Ready,
    /// Something besides Shift is held through us: it would not be pressed alone.
    KeysHeld,
    NoDriver,
}

/// What the decision came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Press {
    /// The key goes now.
    Go,
    /// The key waits for the language hotkey.
    Switch(LayoutSwitch),
}

/// A switch by the language hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LayoutSwitch {
    pub(super) from: Hkl,
    pub(super) to: Hkl,
    /// The top-level window it is for.
    pub(super) window: usize,
}

/// Counts for the log. From `no_layout` to `others_held`: keys that went on a wrong layout, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub(crate) by_request: u32,
    /// Requests the window did not take, of `by_request`.
    pub(crate) requests_ignored: u32,
    pub(crate) by_hotkey: u32,
    pub(crate) no_layout: u32,
    pub(crate) no_driver: u32,
    pub(crate) no_hotkey: u32,
    pub(crate) same_language: u32,
    pub(crate) unchanged: u32,
    pub(crate) failed_otherwise: u32,
    pub(crate) window_left: u32,
    pub(crate) others_held: u32,
    /// Presses dropped while they waited for a switch.
    pub(crate) dropped: u32,
    /// The viewer's keyboard's taps held to the minimum by the driver's path.
    pub(crate) short_taps: u32,
}

impl Totals {
    fn add(&mut self, o: Self) {
        self.by_request += o.by_request;
        self.requests_ignored += o.requests_ignored;
        self.by_hotkey += o.by_hotkey;
        self.no_layout += o.no_layout;
        self.no_driver += o.no_driver;
        self.no_hotkey += o.no_hotkey;
        self.same_language += o.same_language;
        self.unchanged += o.unchanged;
        self.failed_otherwise += o.failed_otherwise;
        self.window_left += o.window_left;
        self.others_held += o.others_held;
        self.dropped += o.dropped;
        self.short_taps += o.short_taps;
    }

    /// The key goes as it is, for this reason.
    fn stopped(&mut self, why: Stopped) {
        let slot = match why {
            Stopped::Left => &mut self.window_left,
            Stopped::Hotkey(NotTaken::NoHotkey) => &mut self.no_hotkey,
            Stopped::Hotkey(NotTaken::SameLanguage) => &mut self.same_language,
            Stopped::Hotkey(NotTaken::Unchanged) => &mut self.unchanged,
            Stopped::Hotkey(NotTaken::Other) => &mut self.failed_otherwise,
        };
        *slot += 1;
    }

    fn for_server(&self) -> LayoutFollowCounts {
        let not_switched = [
            self.requests_ignored,
            self.no_driver,
            self.no_hotkey,
            self.same_language,
            self.unchanged,
            self.failed_otherwise,
            self.window_left,
            self.others_held,
        ];
        LayoutFollowCounts {
            by_request: self.by_request.saturating_sub(self.requests_ignored).into(),
            by_hotkey: self.by_hotkey.into(),
            no_layout: self.no_layout.into(),
            not_switched: not_switched.into_iter().map(u64::from).sum(),
            dropped: self.dropped.into(),
        }
    }
}

/// Why nothing more is switched in a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stopped {
    Hotkey(NotTaken),
    Left,
}

/// The window in front, until it loses the front.
#[derive(Debug, Default)]
struct Window {
    id: usize,
    /// The request not seen to work yet: from, to, when.
    asked: Option<(Hkl, Hkl, Instant)>,
    /// The layout we set last.
    set: Option<Hkl>,
    /// It refused or ignored the request: the hotkey only.
    hotkey_only: bool,
    ignored: bool,
    left_at: Option<Instant>,
    /// The viewer pressed Shift with Ctrl, Alt or Win: a change of layout seen next is theirs.
    chord: bool,
    stopped: Option<Stopped>,
    /// Layouts the hotkey cannot choose here (another of the same language).
    out_of_reach: Vec<Hkl>,
    /// The first switch, for the line: from, to, the way.
    first: Option<(Hkl, Hkl, &'static str)>,
}

impl Window {
    /// The layout a key pressed now will meet, `read` being the window's as it answers. A request past
    /// its time that changed nothing is counted in `t` as ignored.
    fn meets(&mut self, read: Hkl, now: Instant, t: &mut Totals) -> Hkl {
        let Some((from, to, at)) = self.asked else {
            return read;
        };
        if read != to && !self.chord && now.saturating_duration_since(at) < REQUEST_SETTLE {
            return to;
        }
        self.asked = None;
        if read == from && !self.chord {
            self.set = None;
            self.hotkey_only = true;
            self.ignored = true;
            t.requests_ignored += 1;
        }
        read
    }
}

/// What we changed, for putting it back.
#[derive(Debug)]
struct Ours {
    first_at: Instant,
    back_to: Hkl,
    /// The layout we set last, and the one we set it from.
    last: Hkl,
    before: Hkl,
}

/// A press the decision is about: its key's scan code, Shift, and the character it made.
#[derive(Clone, Copy)]
struct Typed {
    scan: u16,
    shift: bool,
    ch: char,
}

impl Typed {
    fn of(event: &InputMessage, modifiers: u8) -> Option<Self> {
        let InputMessage::Key {
            code,
            key: Some(name),
            mods,
            src: None,
            ..
        } = event
        else {
            return None;
        };
        if modifiers & SHORTCUT_MODIFIERS != 0
            || mods.is_some_and(|m| m.ctrl || m.alt || m.meta)
            || code.starts_with("Numpad")
        {
            return None;
        }
        let mut chars = name.chars();
        let (Some(ch), None) = (chars.next(), chars.next()) else {
            return None;
        };
        let scan = code_to_vk(code).and_then(|(vk, _)| vk_to_scan(vk))?;
        scan_to_usage(scan)?;
        Some(Self {
            scan,
            shift: modifiers & SHIFTS != 0,
            ch,
        })
    }

    /// Whether the key makes the character on `hkl`. Letter case is ignored: Caps Lock is not ours.
    fn made_on(self, kb: &mut dyn Keyboard, hkl: Hkl) -> bool {
        let vk = kb.vk_for_scan(self.scan, hkl);
        let state = KeyState {
            shift: self.shift,
            altgr: false,
            caps: false,
        };
        match kb.produces(vk, self.scan, state, hkl) {
            Produced::Char(unit) => char::from_u32(u32::from(unit))
                .is_some_and(|c| c == self.ch || c.to_lowercase().eq(self.ch.to_lowercase())),
            Produced::Dead | Produced::Other => false,
        }
    }
}

pub(crate) struct Follow {
    person: Box<dyn Person>,
    recent: Recent,
    window: Option<Window>,
    ours: Option<Ours>,
    /// Since the last line, and before it in this session.
    burst: Totals,
    session: Totals,
    /// A printable key was judged in this session.
    typed: bool,
}

impl Default for Follow {
    fn default() -> Self {
        Self::with(Box::new(ProcessWatch::default()))
    }
}

impl Follow {
    pub(crate) fn with(person: Box<dyn Person>) -> Self {
        Self {
            person,
            recent: Recent::default(),
            window: None,
            ours: None,
            burst: Totals::default(),
            session: Totals::default(),
            typed: false,
        }
    }

    /// The first session begins: a person at the PC is watched for from here, and the language hotkey
    /// is said, for the whole session: a line at its later reads would mark a switch.
    pub(super) fn begin(&mut self, kb: &mut dyn Keyboard) {
        self.person.watch();
        match kb.language_hotkey() {
            Ok(hotkey) => tracing::debug!(
                target: crate::KEY_NAMES_TARGET,
                hotkey = hotkey.name(),
                "the PC's language hotkey"
            ),
            // not-a-key-name: Win32 registry status code.
            Err(code) => tracing::debug!(
                code,
                "reading the PC's language hotkey failed; taken as Windows' default"
            ),
        }
    }

    /// The one decision, before a fresh press goes to either path. `modifiers`: held through us
    /// before it (HID bits).
    pub(super) fn before_press(
        &mut self,
        kb: &mut dyn Keyboard,
        event: &InputMessage,
        modifiers: u8,
        hotkey: Hotkey,
        now: Instant,
    ) -> Press {
        if let InputMessage::Key { code, .. } = event {
            if matches!(key(code), Some(Key::Modifier(_))) {
                if let Some(w) = self.window.as_mut() {
                    w.chord |= Typist::language_chord(code, modifiers);
                }
                return Press::Go;
            }
        }
        let Some(typed) = Typed::of(event, modifiers) else {
            return Press::Go;
        };
        if kb.own_window() {
            return Press::Go;
        }
        self.typed = true;
        let (Some(id), Some(read)) = (kb.top_level(), kb.focused_layout()) else {
            return Press::Go;
        };
        if self.window.as_ref().is_none_or(|w| w.id != id) {
            self.lost_the_front();
            self.window = Some(Window {
                id,
                ..Window::default()
            });
        }
        let Some(w) = self.window.as_mut() else {
            return Press::Go;
        };
        let current = w.meets(read, now, &mut self.burst);
        let by_viewer = std::mem::take(&mut w.chord);
        if w.set.is_some_and(|set| set != current) {
            w.set = None;
            if !by_viewer {
                let before = w.left_at.replace(now);
                if before.is_some_and(|at| now.saturating_duration_since(at) <= LEFT_WITHIN) {
                    w.stopped = Some(Stopped::Left);
                }
            }
        }
        self.recent.touch(current);
        if typed.made_on(kb, current) {
            return Press::Go;
        }
        let installed = kb.installed_layouts();
        let found = pick_layout(&installed, current, &w.out_of_reach, &self.recent, |h| {
            typed.made_on(kb, h)
        });
        let Some(to) = found else {
            if w.out_of_reach.iter().any(|&h| typed.made_on(kb, h)) {
                self.burst.same_language += 1;
            } else {
                self.burst.no_layout += 1;
            }
            return Press::Go;
        };
        if let Some(why) = w.stopped {
            self.burst.stopped(why);
            return Press::Go;
        }
        if !w.hotkey_only {
            if kb.request_layout(to).is_ok() {
                w.asked = Some((current, to, now));
                self.burst.by_request += 1;
                self.changed(current, to, "request", now);
                return Press::Go;
            }
            w.hotkey_only = true;
        }
        match hotkey {
            Hotkey::Ready => {
                return Press::Switch(LayoutSwitch {
                    from: current,
                    to,
                    window: id,
                })
            }
            Hotkey::KeysHeld => self.burst.others_held += 1,
            Hotkey::NoDriver if w.ignored => {
                let why = Stopped::Hotkey(NotTaken::Unchanged);
                w.stopped = Some(why);
                self.burst.stopped(why);
            }
            Hotkey::NoDriver => self.burst.no_driver += 1,
        }
        Press::Go
    }

    /// The language hotkey was tried for `switch`: whether the window has its layout now.
    pub(super) fn hotkey_tried(
        &mut self,
        kb: &mut dyn Keyboard,
        switch: LayoutSwitch,
        taken: Result<(), NotTaken>,
        now: Instant,
    ) {
        let LayoutSwitch { from, to, window } = switch;
        let Err(why) = taken else {
            self.burst.by_hotkey += 1;
            self.changed(from, to, "hotkey", now);
            return;
        };
        if let Some(w) = self.window.as_mut().filter(|w| w.id == window) {
            if why == NotTaken::SameLanguage {
                w.out_of_reach.push(to);
            } else {
                w.stopped = Some(Stopped::Hotkey(why));
            }
        }
        // It may have gone to a third layout: that is ours to put back too.
        if let Some(read) = kb.focused_layout().filter(|&read| read != from) {
            self.note_ours(from, read, now);
        }
    }

    /// The hotkey for `switch` went down and what came of it is not known: the queue was dropped.
    pub(super) fn hotkey_dropped(&mut self, switch: LayoutSwitch, at: Instant) {
        self.note_ours(switch.from, switch.to, at);
    }

    fn changed(&mut self, from: Hkl, to: Hkl, way: &'static str, now: Instant) {
        self.recent.touch(to);
        self.note_ours(from, to, now);
        if let Some(w) = self.window.as_mut() {
            w.set = Some(to);
            w.first.get_or_insert((from, to, way));
        }
    }

    fn note_ours(&mut self, from: Hkl, to: Hkl, now: Instant) {
        match self.ours.as_mut() {
            Some(ours) => {
                // Read as `before`, our last switch did not take.
                if from != ours.last && from != ours.before {
                    // Somebody else chose `from` meanwhile.
                    ours.back_to = from;
                }
                ours.last = to;
                ours.before = from;
            }
            None => {
                self.ours = Some(Ours {
                    first_at: now,
                    back_to: from,
                    last: to,
                    before: from,
                });
            }
        }
    }

    /// Presses that waited for a switch were dropped.
    pub(super) fn dropped(&mut self, presses: u32) {
        self.burst.dropped += presses;
    }

    /// A tap of the viewer's keyboard was held to the minimum.
    pub(super) fn short_tap(&mut self) {
        self.burst.short_taps += 1;
    }

    /// The session's counts so far; `None` when nothing was typed as keys.
    pub(super) fn counts(&self) -> Option<LayoutFollowCounts> {
        self.typed.then(|| self.totals().for_server())
    }

    /// Some thirty times a second: forget a window that lost the front, and see what came of the
    /// request (the window may leave that layout before the next key).
    pub(super) fn tick(&mut self, kb: &mut dyn Keyboard, now: Instant) {
        let Some(w) = self.window.as_mut() else {
            return;
        };
        if kb.top_level() != Some(w.id) {
            self.lost_the_front();
        } else if let Some((_, _, at)) = w.asked {
            match kb.focused_layout() {
                Some(read) => {
                    w.meets(read, now, &mut self.burst);
                }
                None if now.saturating_duration_since(at) >= REQUEST_SETTLE => w.asked = None,
                None => {}
            }
        }
    }

    /// The window is done with: its line.
    fn lost_the_front(&mut self) {
        let first = self.window.take().and_then(|w| w.first);
        let t = std::mem::take(&mut self.burst);
        self.session.add(t);
        if t == Totals::default() {
            return;
        }
        let (from, to, way) = first.map_or((None, None, "-"), |(from, to, way)| {
            (Some(lang(from)), Some(lang(to)), way)
        });
        tracing::debug!(
            from = from.map(tracing::field::display),
            to = to.map(tracing::field::display),
            way,
            totals = ?t,
            "the PC's layout and the viewer's typing in a window that lost the front, or the \
             session's last (from, to and way: its first switch)"
        );
    }

    /// The last session ended: put the layout back if it is still ours to, and say the totals.
    pub(super) fn end(&mut self, kb: &mut dyn Keyboard, now: Instant) {
        let put_back = self.put_back(kb, now);
        // Only after the decision: without a share the watch answers that a person is here.
        self.person.let_go();
        self.lost_the_front();
        let t = self.session;
        if t != Totals::default() {
            tracing::info!(totals = ?t, put_back, "the PC's layout and the viewer's typing: the session");
        } else {
            tracing::debug!("the PC's layout and the viewer's typing: nothing to switch");
        }
        self.ours = None;
        self.session = Totals::default();
        self.typed = false;
    }

    /// One request, no wait; what came of it, for the log.
    fn put_back(&self, kb: &mut dyn Keyboard, now: Instant) -> &'static str {
        let Some(ours) = &self.ours else {
            return "nothing: not changed";
        };
        // By what the window shows: our last switch may not have landed.
        let Some(read) = kb.focused_layout() else {
            return "no: the layout is unreadable";
        };
        if read == ours.back_to {
            return if ours.last == ours.back_to {
                "nothing: it is back already"
            } else {
                "nothing: the layout from before ours, or our switch is still on its way"
            };
        }
        if read != ours.last && read != ours.before {
            return "no: another layout by now";
        }
        if kb.own_window() {
            return "no: a window of AFKLink's own is in front";
        }
        if self.person.absent_for(now) < now.saturating_duration_since(ours.first_at) {
            return "no: a person was at the PC since";
        }
        match kb.request_layout(ours.back_to) {
            Ok(()) => "yes",
            Err(_) => "no: the window refused",
        }
    }

    pub(crate) fn totals(&self) -> Totals {
        let mut t = self.session;
        t.add(self.burst);
        t
    }
}

/// The decision for a key that goes by `SendInput` with no driver open.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn without_driver(
    follow: &Mutex<Follow>,
    kb: &mut dyn Keyboard,
    sendinput: &dyn SendInputPath,
    event: &InputMessage,
    now: Instant,
) {
    if !matches!(event, InputMessage::Key { d: 1, code, .. } if !sendinput.holds_key(code)) {
        return;
    }
    let modifiers = sendinput.held_modifiers();
    // Without the driver it is always `Go`.
    lock(follow).before_press(kb, event, modifiers, Hotkey::NoDriver, now);
}

#[cfg(test)]
mod tests;
