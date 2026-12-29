//! The PC follows the language the person types in: letters that come as keys (`k`) are chosen by the
//! PC's layout, and the viewer's own may be another.
//!
//! One decision ([`Follow::before_press`]), taken when a fresh press of a printable key is executed on
//! either path: does this physical key, with Shift as it is held, make the viewer's character
//! (`k.key`), its case too, with the front window's layout and Caps Lock as they are? If not, the
//! first of these that makes it is set: the other Caps Lock; another installed layout; that and the
//! other Caps Lock. The key itself is always the same: a game may be walking by it.
//!
//! For a layout the window is asked (`WM_INPUTLANGCHANGEREQUEST`) and the key goes at once: Windows
//! hands the window the request before the key. A window that refuses the request (the game, one run as
//! administrator) or did not take it gets the person's language hotkey through the driver instead,
//! pressed and confirmed by `super::typing` with the key waiting in its queue. No layout is changed
//! under a held key whose virtual key would change with it: it would go up as another one.
//!
//! Caps Lock is pressed by the router right before the key ([`Press::After`]), when its state is known
//! and ours to change (`super::locks`); otherwise case is let go. Shift with Caps Lock makes a capital
//! on a Mac and a small letter on Windows: once the letters without Shift have shown the viewer's Caps
//! Lock on, a capital with Shift does not turn the PC's off. What they have shown is forgotten with
//! anything that may mean another line is begun: any other key but Shift, a click, another window,
//! [`CAPS_KNOWN_FOR`] without a letter. Case is judged only while Shift on the PC is what the viewer's
//! keyboard has: not under a Shift of the viewer's own keys, which the keyboard's letters do not know of,
//! nor when `k.mods` says otherwise. A keypad digit wants Num Lock on, and no layout; it is not turned
//! on under a held keypad key, which would go up as another one.
//!
//! A character no installed layout has on its key: Windows is given its language for the connection
//! (`super::language`), and the key waits for it, and for the window to take it, in its queue
//! ([`Press::Await`], [`Follow::arrival`]); it goes as it is when the time is up, or no language may be
//! put. The window in front is brought back from that language at the end whoever is at the PC, if we moved
//! it there: it was in the person's, and ours is about to go. To the layout it had before our first change
//! of it, whatever of ours it had since.
//!
//! Where a switch does not take, or the window leaves our layout twice within [`LEFT_WITHIN`], nothing
//! more is switched until it loses the front, and its keys go as they are. When the last session ends
//! the layout and the locks are put back, unless somebody was at the PC since our first change.
//!
//! AFKLink's own windows are never asked for a layout, whoever types there, and the hotkey is not
//! pressed in them: it could not be put back ([`Follow::put_back`]). Whether the key may go there at
//! all is the core's to say (`afklink_core::own_windows`).
//!
//! Its lock is a leaf (session slot, then router, then this) held over plain user32 queries and a
//! posted message, never over a wait or a write to the driver: what it decides, the router sends
//! after it.
//!
//! Logs: one line per window when it loses the front, one for the session, and nothing at the moment of
//! a switch or a key, at any level: where a line switches shows where a password has its symbols. The
//! window's line says of each thing only whether it was ([`Marks`]), and the session's and the server's
//! counts are of windows: a count of keys would be a password's length.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use afklink_core::person_at_pc;
use afklink_core::sync::lock;
use afklink_protocol::metrics::LayoutFollowCounts;
use afklink_protocol::InputMessage;

use super::language::table::{same_letter, LayoutId, NoChoice, Seen, Typed as Character};
use super::language::{self, Asker, Languages, NotPut, Results, PUT_LIMIT, PUT_POLL};
use super::locks::{LockKey, Locks};
use super::typing::{
    pick_layout, scan_to_usage, Hkl, KeyState, Keyboard, LanguageHotkey, Produced, Recent, Typist,
    KEYPAD, SHIFTS, SHORTCUT_MODIFIERS, SWITCH_CONFIRM,
};
use super::{key, Key, SendInputPath};
use crate::keymap::{code_to_vk, vk_to_scan};

/// How long after the request the window's layout may still read as the old one (10 ms measured; a
/// busy window takes longer, and the hotkey would then switch it back). Until then the key is judged
/// on the layout asked for: that is the one it will meet.
pub(crate) const REQUEST_SETTLE: Duration = SWITCH_CONFIRM;
/// A window that leaves the layout we set twice within this is left alone.
pub(crate) const LEFT_WITHIN: Duration = Duration::from_secs(10);

/// How long the last letter tells the viewer's Caps Lock.
pub(crate) const CAPS_KNOWN_FOR: Duration = Duration::from_secs(3);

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
    /// Not in the time the key may wait.
    Late,
    /// Nor did the window learn of the layout just put, pressed on for all that time.
    NotLearnt,
    /// Something is held: it would not be pressed alone.
    KeysHeld,
    /// It went round without reaching the layout.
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
    /// The key goes now, this lock's key right before it ([`Follow::lock_sent`]).
    After(LockKey),
    /// The key waits for the language hotkey.
    Switch(LayoutSwitch),
    /// The key needs a language the PC lacks: the caller sees that it may land at all, orders the
    /// language ([`Follow::order`]) and has the key wait for it ([`Follow::arrival`]).
    Await(Wanted),
}

/// A language for a key, not ordered yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Wanted {
    layout: LayoutId,
    /// Where the key waits.
    pub(super) place: Place,
}

/// The top-level window and the one with the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) window: usize,
    pub(super) focus: Option<usize>,
}

impl Place {
    /// Whether it still has the front.
    pub(super) fn holds(self, kb: &mut dyn Keyboard) -> bool {
        kb.top_level() == Some(self.window) && kb.focus() == self.focus
    }
}

/// What a key that waits for its language does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arrival {
    /// Look again then.
    Wait(Instant),
    Go,
    /// The language hotkey first.
    Switch(LayoutSwitch),
}

/// What a press is made among.
#[derive(Clone, Debug)]
pub(super) struct Around {
    /// Held through us before it (HID bits).
    pub(super) modifiers: u8,
    /// The scan codes of the typing keys and the keypad's digits held through us.
    pub(super) keys: Vec<u16>,
    pub(super) hotkey: Hotkey,
    pub(super) asker: Asker,
}

/// A switch by the language hotkey.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct LayoutSwitch {
    pub(super) from: Hkl,
    pub(super) to: Hkl,
    /// The top-level window it is for.
    pub(super) window: usize,
    /// The key waits until then at most.
    pub(super) by: Option<Instant>,
    /// The window may not have learnt yet of `to`, the connection's language: pressed on until `by`.
    pub(super) new: bool,
}

/// The way of a window back from the connection's language, when the input ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WayBack {
    pub(super) switch: LayoutSwitch,
    /// The window was asked; if it does not take it, the hotkey is left.
    pub(super) asked: bool,
}

/// A key's language, ordered.
#[derive(Clone, Copy, Debug)]
struct Awaited {
    order: u64,
    window: usize,
    until: Instant,
    /// The window was asked for the layout then.
    asked: Option<(Hkl, Instant)>,
}

/// What was seen of the viewer's typing: in one window (`bool`), or in how many windows (`u32`). Never in
/// how many keys: that would be the length of what was typed.
///
/// From `no_layout` to `others_held`: a key went on a wrong layout, by reason.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Marks<T> {
    /// The window took a layout asked for, or has not answered yet.
    pub(crate) by_request: T,
    /// It did not take one.
    pub(crate) requests_ignored: T,
    pub(crate) by_hotkey: T,
    pub(crate) no_layout: T,
    pub(crate) no_driver: T,
    pub(crate) no_hotkey: T,
    pub(crate) same_language: T,
    pub(crate) unchanged: T,
    pub(crate) failed_otherwise: T,
    pub(crate) window_left: T,
    /// A held key would have gone up as another one, or kept the hotkey from being pressed alone.
    pub(crate) others_held: T,
    /// Any of the reasons a layout an installed one could give was not set ([`Self::summed`]).
    pub(crate) not_switched: T,
    /// Caps Lock and Num Lock pressed for a key.
    pub(crate) caps_set: T,
    pub(crate) num_set: T,
    /// A key met the wrong one: not known, not ours to change, not taken before, Shift under a Mac's
    /// Caps Lock, or a digit with another keypad key held.
    pub(crate) lock_left: T,
    /// Presses were dropped while they waited for a switch.
    pub(crate) dropped: T,
    /// A tap of the viewer's keyboard was held to the minimum by the driver's path.
    pub(crate) short_taps: T,
    /// A character of a language the PC lacks, and none was put for it.
    pub(crate) lang_not_put: T,
    /// Of those: every layout that makes it moves the letters' keys.
    pub(crate) letters_move: T,
    /// The key went as it was: its language, or the window's move to it, took too long.
    pub(crate) lang_late: T,
    /// Ours stands and does not have the character either, or the window did not learn of it.
    pub(crate) lang_wrong: T,
}

impl Marks<bool> {
    /// The key goes as it is, for this reason.
    fn stopped(&mut self, why: Stopped) {
        let slot = match why {
            Stopped::Left => &mut self.window_left,
            Stopped::Hotkey(NotTaken::NoHotkey) => &mut self.no_hotkey,
            Stopped::Hotkey(NotTaken::SameLanguage) => &mut self.same_language,
            Stopped::Hotkey(NotTaken::Unchanged) => &mut self.unchanged,
            Stopped::Hotkey(
                NotTaken::Late | NotTaken::NotLearnt | NotTaken::KeysHeld | NotTaken::Other,
            ) => &mut self.failed_otherwise,
        };
        *slot = true;
    }

    /// With `not_switched` as the reasons have it.
    fn summed(mut self) -> Self {
        self.not_switched = self.requests_ignored
            || self.no_driver
            || self.no_hotkey
            || self.same_language
            || self.unchanged
            || self.failed_otherwise
            || self.window_left
            || self.others_held;
        self
    }
}

impl Marks<u32> {
    /// One window more.
    fn add(&mut self, window: Marks<bool>) {
        let w = window.summed();
        for (n, seen) in [
            (&mut self.by_request, w.by_request),
            (&mut self.requests_ignored, w.requests_ignored),
            (&mut self.by_hotkey, w.by_hotkey),
            (&mut self.no_layout, w.no_layout),
            (&mut self.no_driver, w.no_driver),
            (&mut self.no_hotkey, w.no_hotkey),
            (&mut self.same_language, w.same_language),
            (&mut self.unchanged, w.unchanged),
            (&mut self.failed_otherwise, w.failed_otherwise),
            (&mut self.window_left, w.window_left),
            (&mut self.others_held, w.others_held),
            (&mut self.not_switched, w.not_switched),
            (&mut self.caps_set, w.caps_set),
            (&mut self.num_set, w.num_set),
            (&mut self.lock_left, w.lock_left),
            (&mut self.dropped, w.dropped),
            (&mut self.short_taps, w.short_taps),
            (&mut self.lang_not_put, w.lang_not_put),
            (&mut self.letters_move, w.letters_move),
            (&mut self.lang_late, w.lang_late),
            (&mut self.lang_wrong, w.lang_wrong),
        ] {
            *n += u32::from(seen);
        }
    }

    fn for_server(&self) -> LayoutFollowCounts {
        LayoutFollowCounts {
            by_request: self.by_request.into(),
            by_hotkey: self.by_hotkey.into(),
            no_layout: self.no_layout.into(),
            not_switched: self.not_switched.into(),
            dropped: self.dropped.into(),
            caps_set: self.caps_set.into(),
            num_set: self.num_set.into(),
            lang_not_put: self.lang_not_put.into(),
            letters_move: self.letters_move.into(),
            lang_late: self.lang_late.into(),
            lang_wrong: self.lang_wrong.into(),
            ..LayoutFollowCounts::default()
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
    /// A request before that one was taken.
    taken_before: bool,
    /// The layout we set last.
    set: Option<Hkl>,
    /// It refused or ignored the request: the hotkey only.
    hotkey_only: bool,
    ignored: bool,
    left_at: Option<Instant>,
    /// The viewer pressed Shift with Ctrl, Alt or Win: a change of layout seen next is theirs.
    chord: bool,
    stopped: Option<Stopped>,
    /// The connection's language, missed by the hotkey once: the window may not have learnt of it yet.
    /// One more switch, for a letter that no other layout has.
    missed: Option<Hkl>,
    /// Layouts the hotkey cannot choose here (another of the same language, or the connection's, missed
    /// twice).
    out_of_reach: Vec<Hkl>,
    /// The way of the first switch, for the line.
    way: Option<&'static str>,
}

impl Window {
    /// The layout a key pressed now will meet, `read` being the window's as it answers. A request past
    /// its time that changed nothing is marked in `t` as ignored.
    fn meets(&mut self, read: Hkl, now: Instant, t: &mut Marks<bool>) -> Hkl {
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
            t.requests_ignored = true;
            t.by_request = self.taken_before;
        }
        read
    }
}

/// What we changed, for putting it back.
#[derive(Debug)]
struct Ours {
    first_at: Instant,
    /// As of one window.
    whole: Moved,
}

/// A press the decision is about: its key's scan code, Shift, and the character it made.
#[derive(Clone, Copy)]
struct Typed {
    scan: u16,
    shift: bool,
    ch: char,
    /// `k.mods` has Shift as the PC has it, or is absent.
    mods_agree: bool,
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
            mods_agree: mods.is_none_or(|m| m.shift == (modifiers & SHIFTS != 0)),
        })
    }

    /// Whether the key makes the character with `state`; `any_case`: or its other case.
    fn made_by(self, kb: &mut dyn Keyboard, state: State, any_case: bool) -> bool {
        let State { hkl, caps } = state;
        let vk = kb.vk_for_scan(self.scan, hkl);
        let state = KeyState {
            shift: self.shift,
            altgr: false,
            caps,
        };
        match kb.produces(vk, self.scan, state, hkl) {
            Produced::Char(unit) => char::from_u32(u32::from(unit)).is_some_and(|c| {
                c == self.ch || (any_case && c.to_lowercase().eq(self.ch.to_lowercase()))
            }),
            Produced::Dead | Produced::Other => false,
        }
    }

    /// Whether a layout has the character on this key, whatever the case and Caps Lock; `None`: its key
    /// waits for another there, or its answer says nothing.
    fn is_on(self, kb: &mut dyn Keyboard, hkl: Hkl) -> Option<bool> {
        let vk = kb.vk_for_scan(self.scan, hkl);
        let mut found = false;
        for caps in [false, true] {
            let state = KeyState {
                shift: self.shift,
                altgr: false,
                caps,
            };
            let Produced::Char(unit) = kb.produces(vk, self.scan, state, hkl) else {
                return None;
            };
            let made = char::from_u32(u32::from(unit))?;
            found |= same_letter(made, self.ch);
        }
        Some(found)
    }

    fn character(self) -> Character {
        Character {
            scan: self.scan,
            shift: self.shift,
            ch: self.ch,
        }
    }

    /// Whether it has a case.
    fn is_letter(self) -> bool {
        self.ch.is_uppercase() != self.ch.is_lowercase()
    }

    /// The viewer's Caps Lock, as a letter without Shift tells it.
    fn viewers_caps(self) -> Option<bool> {
        (!self.shift && self.is_letter()).then(|| self.ch.is_uppercase())
    }
}

/// What of the PC's state chooses a key's character.
#[derive(Clone, Copy)]
struct State {
    hkl: Hkl,
    caps: bool,
}

/// Whether the event presses a keypad key for its digit or decimal point. With Num Lock off the
/// viewer sends the navigation key instead.
fn keypad_digit(event: &InputMessage, modifiers: u8) -> bool {
    let InputMessage::Key {
        code,
        key: Some(name),
        mods,
        src: None,
        ..
    } = event
    else {
        return false;
    };
    let digit = code.strip_prefix("Numpad").is_some_and(|rest| {
        rest == "Decimal" && matches!(name.as_str(), "." | ",")
            || rest.len() == 1 && rest == name && rest.as_bytes()[0].is_ascii_digit()
    });
    digit && modifiers == 0 && !mods.is_some_and(|m| m.ctrl || m.alt || m.meta || m.shift)
}

pub(crate) struct Follow {
    person: Box<dyn Person>,
    recent: Recent,
    window: Option<Window>,
    ours: Option<Ours>,
    locks: Locks,
    /// The viewer's Caps Lock, by the last letter typed without Shift, and when the last letter was.
    viewers_caps: Option<(bool, Instant)>,
    /// The Shift keys (HID bits) last pressed with the viewer's own keys, not with the keyboard.
    panel_shifts: u8,
    /// What came of putting Caps Lock and Num Lock back, for the session's line.
    locks_back: [&'static str; 2],
    /// Since the last line.
    burst: Marks<bool>,
    /// Before it in this session.
    session: Marks<u32>,
    /// A printable key was judged in this session.
    typed: bool,
    pub(super) languages: Arc<Languages>,
    language: OurLanguage,
}

/// The connection's language, as the typing has it.
#[derive(Default)]
struct OurLanguage {
    seen: Seen,
    awaited: Option<Awaited>,
    /// The key that waited goes as it is.
    let_through: bool,
    /// The press judged last had that mark.
    was_let_through: bool,
    /// Why others were not, for the session's line.
    not_put: BTreeSet<NotPut>,
    /// The windows whose layout we changed, or asked to.
    windows: Vec<Moved>,
    /// The languages that came in this connection, one replaced too.
    layouts: Vec<Hkl>,
    /// The windows pressed on to the language by the hotkey: presses, milliseconds, what came of it. The
    /// first [`Self::WINDOWS`].
    learnt: Vec<(u32, u64, &'static str)>,
    /// What came of taking earlier ones away, said with this connection's counts.
    results: Results,
}

impl OurLanguage {
    /// Windows remembered at most: the last ones, as only the one in front is brought back.
    const WINDOWS: usize = 16;

    /// `window` goes from one layout to another by us, or is asked to. `standing`: the language there is;
    /// `persons`: what the PC had before our first change, for a window met on a language of ours.
    fn moved(
        &mut self,
        window: usize,
        (from, to): (Hkl, Hkl),
        standing: Option<Hkl>,
        persons: Hkl,
    ) {
        let ours = self.layouts.contains(&from);
        if let Some(m) = self.windows.iter_mut().find(|m| m.window == window) {
            m.back = m.changed(
                from,
                ours || self.layouts.contains(&m.last) && standing != Some(m.last),
            );
            (m.last, m.before) = (to, from);
            return;
        }
        if self.windows.len() == Self::WINDOWS {
            self.windows.remove(0);
        }
        self.windows.push(Moved {
            window,
            back: if ours { persons } else { from },
            last: to,
            before: from,
        });
    }
}

/// A window whose layout we changed.
#[derive(Clone, Copy, Debug)]
struct Moved {
    window: usize,
    /// The person's: what it goes back to.
    back: Hkl,
    /// The layout we set last, and the one we set it from.
    last: Hkl,
    before: Hkl,
}

impl Moved {
    /// The person's layout, `from` being read before another change of ours. `windows`: Windows took the
    /// window from a language of ours, or gave it one.
    fn changed(&self, from: Hkl, windows: bool) -> Hkl {
        // Read as `before`, our last switch did not take; else somebody chose it meanwhile.
        if from == self.last || from == self.before || windows {
            self.back
        } else {
            from
        }
    }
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
            locks: Locks::default(),
            viewers_caps: None,
            panel_shifts: 0,
            locks_back: ["-"; 2],
            burst: Marks::default(),
            session: Marks::default(),
            typed: false,
            languages: language::unkept(),
            language: OurLanguage::default(),
        }
    }

    pub(crate) fn with_languages(mut self, languages: Arc<Languages>) -> Self {
        self.languages = languages;
        self
    }

    /// The first session begins: a person at the PC is watched for from here, and the language hotkey
    /// is said, for the whole session: a line at its later reads would mark a switch.
    pub(super) fn begin(&mut self, kb: &mut dyn Keyboard, now: Instant) {
        self.person.watch();
        self.languages.begin();
        self.language.results = self.languages.take_results();
        self.look_at_locks(kb, now);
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

    fn look_at_locks(&mut self, kb: &mut dyn Keyboard, now: Instant) {
        for lock in LockKey::ALL {
            self.locks.look(kb, lock, now);
        }
    }

    /// The one decision, before a fresh press goes to either path.
    pub(super) fn before_press(
        &mut self,
        kb: &mut dyn Keyboard,
        event: &InputMessage,
        around: &Around,
        now: Instant,
    ) -> Press {
        let let_through = std::mem::take(&mut self.language.let_through);
        self.language.was_let_through = let_through;
        let modifiers = around.modifiers;
        let digit = keypad_digit(event, modifiers);
        let typed = Typed::of(event, modifiers);
        if let InputMessage::Key { code, src, .. } = event {
            let modifier = match key(code) {
                Some(Key::Modifier(bit)) => Some(bit),
                _ => None,
            };
            let shift = modifier.map_or(0, |bit| bit & SHIFTS);
            if src.is_some() {
                self.panel_shifts |= shift;
            } else {
                self.panel_shifts &= !shift;
            }
            if shift == 0 && !typed.is_some_and(Typed::is_letter) {
                self.viewers_caps = None;
            }
            if modifier.is_some() {
                if let Some(w) = self.window.as_mut() {
                    w.chord |= Typist::language_chord(code, modifiers);
                }
                return Press::Go;
            }
            if let Some(lock) = LockKey::of(code) {
                // What the viewer's press will turn round.
                self.locks.look(kb, lock, now);
                return Press::Go;
            }
        }
        if !digit && typed.is_none() || kb.own_window() {
            return Press::Go;
        }
        self.typed = true;
        let Some(id) = kb.top_level() else {
            return Press::Go;
        };
        if self.window.as_ref().is_none_or(|w| w.id != id) {
            self.lost_the_front();
            self.window = Some(Window {
                id,
                ..Window::default()
            });
        }
        let Some(typed) = typed else {
            return self.before_digit(kb, around, now);
        };
        let Some(read) = kb.focused_layout() else {
            return Press::Go;
        };
        let caps = self.locks.look(kb, LockKey::Caps, now);
        // Whether the character has the viewer's keyboard's case with the PC's Shift.
        let cased = typed.mods_agree && modifiers & self.panel_shifts == 0;
        let free = cased && caps.is_some() && self.locks.free(LockKey::Caps, &*self.person, now);
        let caps = caps.unwrap_or(false);
        let mut macs = false;
        if cased {
            let lasts = |at| now.saturating_duration_since(at) < CAPS_KNOWN_FOR;
            let known = self.viewers_caps.filter(|&(_, at)| lasts(at));
            let known = known.map(|(on, _)| on);
            // Shift with Caps Lock on a Mac.
            macs = typed.shift && typed.ch.is_uppercase() && known == Some(true);
            self.viewers_caps = typed.viewers_caps().or(known).map(|on| (on, now));
            if around.asker.may_put() {
                self.note_character(kb, typed);
            }
        }
        let any_case = !free || macs;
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
        if let_through {
            return Press::Go;
        }
        self.recent.touch(current);
        let here = State { hkl: current, caps };
        if typed.made_by(kb, here, any_case) {
            self.burst.lock_left |= cased && !typed.made_by(kb, here, false);
            return Press::Go;
        }
        let turned = State {
            hkl: current,
            caps: !caps,
        };
        if free && typed.made_by(kb, turned, any_case) {
            return Press::After(LockKey::Caps);
        }
        let states: &[bool] = if free { &[caps, !caps] } else { &[caps] };
        let installed = kb.installed_layouts();
        let mut find = |out: &[Hkl]| {
            states.iter().find_map(|&caps| {
                let fits = |hkl| typed.made_by(kb, State { hkl, caps }, any_case);
                pick_layout(&installed, current, out, &self.recent, fits).map(|to| (to, caps))
            })
        };
        // A language missed here once is for the letters that need it.
        let sure: Vec<Hkl> = w.out_of_reach.iter().copied().chain(w.missed).collect();
        let found = find(&sure).or_else(|| w.missed.and_then(|_| find(&w.out_of_reach)));
        let Some((to, wanted)) = found else {
            let mut made = |&hkl: &Hkl| {
                let mut states = states.iter();
                states.any(|&caps| typed.made_by(kb, State { hkl, caps }, any_case))
            };
            if let Some(&out) = w.out_of_reach.iter().find(|&hkl| made(hkl)) {
                let ours = self.languages.standing().map(|s| s.hkl) == Some(out);
                self.burst.lang_wrong |= ours;
                self.burst.same_language |= !ours;
                return Press::Go;
            }
            if cased && self.languages.looked_at() {
                if let Some(wanted) = self.wants_language(kb, typed, current, around) {
                    return Press::Await(wanted);
                }
            }
            self.burst.no_layout = true;
            return Press::Go;
        };
        let go = if wanted == caps {
            Press::Go
        } else {
            Press::After(LockKey::Caps)
        };
        if let Some(why) = w.stopped {
            self.burst.stopped(why);
            return Press::Go;
        }
        let mut moves = |&scan: &u16| kb.vk_for_scan(scan, current) != kb.vk_for_scan(scan, to);
        if around.keys.iter().any(&mut moves) {
            self.burst.others_held = true;
            return Press::Go;
        }
        if !w.hotkey_only {
            if kb.request_layout(to).is_ok() {
                w.asked = Some((current, to, now));
                w.taken_before = std::mem::replace(&mut self.burst.by_request, true);
                self.changed(current, to, "request", now);
                return go;
            }
            w.hotkey_only = true;
        }
        match around.hotkey {
            Hotkey::Ready => {
                // The letter before may have been typed just now: the window has its time to learn again.
                let again = w.missed == Some(to);
                return Press::Switch(LayoutSwitch {
                    from: current,
                    to,
                    window: id,
                    by: again.then(|| now + PUT_LIMIT),
                    new: again,
                });
            }
            Hotkey::KeysHeld => self.burst.others_held = true,
            Hotkey::NoDriver if w.ignored => {
                let why = Stopped::Hotkey(NotTaken::Unchanged);
                w.stopped = Some(why);
                self.burst.stopped(why);
            }
            Hotkey::NoDriver => self.burst.no_driver = true,
        }
        Press::Go
    }

    /// A character of the viewer's, for choosing a language by.
    fn note_character(&mut self, kb: &mut dyn Keyboard, typed: Typed) {
        if !self.languages.looked_at() || typed.ch.is_whitespace() {
            return;
        }
        let ours = self.languages.standing().map(|s| s.hkl);
        self.language.seen.add(typed.character(), || {
            let installed = kb.installed_layouts().into_iter();
            let mut persons = installed.filter(|&hkl| Some(hkl) != ours);
            persons.all(|hkl| typed.is_on(kb, hkl) == Some(false))
        });
    }

    /// No installed layout has the character: a language for it, if one may be put. `None`: the key goes
    /// as it is.
    fn wants_language(
        &mut self,
        kb: &mut dyn Keyboard,
        typed: Typed,
        current: Hkl,
        around: &Around,
    ) -> Option<Wanted> {
        let installed = kb.installed_layouts();
        let lacks = installed.contains(&current)
            && installed.iter().all(|&h| typed.is_on(kb, h) == Some(false));
        let window = self.window.as_ref()?.id;
        if !lacks || around.asker == Asker::Nobody {
            return None;
        }
        let ours = self.languages.standing();
        match self.choose_language(kb, typed, current, &installed, around) {
            Ok(layout) => {
                let focus = kb.focus();
                let place = Place { window, focus };
                Some(Wanted { layout, place })
            }
            Err(why) => {
                self.burst.letters_move |= why == NotPut::LettersMove;
                if ours.is_some() {
                    self.burst.lang_wrong = true;
                } else {
                    self.not_put(why);
                }
                None
            }
        }
    }

    /// The key may land: its language is ordered. False: not any more, and the key goes as it is.
    pub(super) fn order(&mut self, wanted: Wanted, asker: Asker, now: Instant) -> bool {
        let Some(order) = self.languages.order(wanted.layout, asker) else {
            self.not_put(NotPut::Ended);
            self.burst.no_layout = true;
            return false;
        };
        self.language.awaited = Some(Awaited {
            order,
            window: wanted.place.window,
            until: now + PUT_LIMIT,
            asked: None,
        });
        true
    }

    fn not_put(&mut self, why: NotPut) {
        self.burst.lang_not_put = true;
        self.language.not_put.insert(why);
    }

    /// Which language, or why none.
    fn choose_language(
        &mut self,
        kb: &mut dyn Keyboard,
        typed: Typed,
        current: Hkl,
        installed: &[Hkl],
        around: &Around,
    ) -> Result<LayoutId, NotPut> {
        if !around.asker.may_put() {
            return Err(NotPut::Guest);
        }
        self.languages.may_order()?;
        let ours = self.languages.standing();
        let persons = installed
            .iter()
            .filter(|&&h| ours.map(|s| s.hkl) != Some(h));
        let had: BTreeSet<u16> = persons.map(|h| h.lang()).collect();
        if had.len() < 2 && !language::WITH_ONE_LANGUAGE {
            return Err(NotPut::OneLanguage);
        }
        let had: Vec<u16> = had.into_iter().collect();
        let layout = self.language.seen.choose(
            typed.character(),
            &had,
            |scan| kb.vk_for_scan(scan, current),
            ours.is_some(),
        );
        let layout = layout.map_err(|why| match why {
            NoChoice::Waits => NotPut::Waits,
            NoChoice::LettersMove => NotPut::LettersMove,
            NoChoice::None => NotPut::NoLayout,
        })?;
        let stays = |&scan: &u16| {
            let vk = layout.vk(scan);
            vk.is_none_or(|vk| vk == kb.vk_for_scan(scan, current))
        };
        if !around.keys.iter().all(stays) {
            return Err(NotPut::KeysHeld);
        }
        // The window must take it in the end: asked for the layout it has, it tells whether it is one
        // to ask at all, and nothing changes.
        let w = self.window.as_ref().ok_or(NotPut::Window)?;
        if w.stopped.is_some() {
            return Err(NotPut::Window);
        }
        if w.hotkey_only || kb.request_layout(current).is_err() {
            let hotkey = kb.language_hotkey().unwrap_or(LanguageHotkey::AltShift);
            let pressed = matches!(hotkey, LanguageHotkey::AltShift | LanguageHotkey::CtrlShift);
            match around.hotkey {
                Hotkey::Ready if pressed => {}
                Hotkey::KeysHeld => return Err(NotPut::KeysHeld),
                _ => return Err(NotPut::Window),
            }
        }
        Ok(layout.id)
    }

    /// The key at the head waits for its language: whether it goes now. Asked every [`PUT_POLL`]; the
    /// window and the field are the caller's to watch.
    pub(super) fn arrival(
        &mut self,
        kb: &mut dyn Keyboard,
        hotkey: Hotkey,
        now: Instant,
    ) -> Arrival {
        let Some(mut awaited) = self.language.awaited else {
            return Arrival::Go;
        };
        let wait = Arrival::Wait(awaited.until.min(now + PUT_POLL));
        let answer = self.languages.answer(awaited.order);
        let to = match answer {
            None if now < awaited.until => return wait,
            None => return self.as_it_is(true),
            Some(Err(why)) => {
                self.not_put(why);
                self.burst.no_layout = true;
                return self.as_it_is(false);
            }
            Some(Ok(standing)) => standing.hkl,
        };
        let read = kb.focused_layout();
        if read == Some(to) {
            if let Some((from, _)) = awaited.asked {
                self.burst.by_request = true;
                self.changed(from, to, "request", now);
            }
            self.language.awaited = None;
            return Arrival::Go;
        }
        if now >= awaited.until {
            return self.as_it_is(true);
        }
        let Some(from) = read else {
            return wait;
        };
        let Some(w) = self.window.as_mut().filter(|w| w.id == awaited.window) else {
            return self.as_it_is(false);
        };
        if !w.hotkey_only {
            match awaited.asked {
                Some((_, at)) if now.saturating_duration_since(at) < REQUEST_SETTLE => return wait,
                Some(_) => {
                    w.ignored = true;
                    self.burst.requests_ignored = true;
                }
                None if kb.request_layout(to).is_ok() => {
                    // It may take it after the key has gone: it is brought back all the same.
                    self.note_window(awaited.window, from, to, now);
                    awaited.asked = Some((from, now));
                    self.language.awaited = Some(awaited);
                    return wait;
                }
                None => {}
            }
            w.hotkey_only = true;
        }
        match hotkey {
            Hotkey::Ready => {
                self.language.awaited = None;
                self.note_window(awaited.window, from, to, now);
                return Arrival::Switch(LayoutSwitch {
                    from,
                    to,
                    window: awaited.window,
                    by: Some(awaited.until),
                    new: true,
                });
            }
            Hotkey::KeysHeld => self.burst.others_held = true,
            Hotkey::NoDriver => self.burst.no_driver = true,
        }
        self.as_it_is(false)
    }

    /// The key that waited goes with nothing set for it.
    fn as_it_is(&mut self, late: bool) -> Arrival {
        self.burst.lang_late |= late;
        self.language.awaited = None;
        self.language.let_through = true;
        Arrival::Go
    }

    /// The press judged last goes back to wait for some milliseconds: it is judged again, as it was.
    pub(super) fn judged_again(&mut self) {
        self.language.let_through = self.language.was_let_through;
    }

    /// The key that waited for its language goes nowhere: the queue was dropped.
    pub(super) fn not_awaited(&mut self) {
        self.language.awaited = None;
        self.language.let_through = false;
    }

    fn before_digit(&mut self, kb: &mut dyn Keyboard, around: &Around, now: Instant) -> Press {
        match self.locks.look(kb, LockKey::Num, now) {
            Some(true) => {}
            Some(false)
                if !around.keys.iter().any(|scan| KEYPAD.contains(scan))
                    && self.locks.free(LockKey::Num, &*self.person, now) =>
            {
                return Press::After(LockKey::Num);
            }
            _ => self.burst.lock_left = true,
        }
        Press::Go
    }

    /// A mouse button or a system combination goes: the next letters may be another field's.
    pub(super) fn clicked(&mut self) {
        self.viewers_caps = None;
    }

    /// A lock's key goes down and up now, on either path: before a key ([`Press::After`]), or pressed
    /// by the viewer.
    pub(super) fn lock_sent(&mut self, lock: LockKey, by_viewer: bool, now: Instant) {
        self.locks.sent(lock, by_viewer, now);
        if !by_viewer {
            match lock {
                LockKey::Caps => self.burst.caps_set = true,
                LockKey::Num => self.burst.num_set = true,
            }
        }
    }

    /// The press booked last by [`Self::lock_sent`] failed on its way.
    pub(super) fn lock_not_sent(&mut self, lock: LockKey, by_viewer: bool) {
        self.locks.not_sent(lock, by_viewer);
    }

    /// The last session ends, the driver still open: the locks to press back. Before [`Self::end`],
    /// which lets the watch for a person go.
    pub(super) fn locks_to_put_back(
        &mut self,
        kb: &mut dyn Keyboard,
        now: Instant,
    ) -> Vec<LockKey> {
        let back = LockKey::ALL.map(|lock| self.locks.goes_back(kb, lock, &*self.person, now));
        self.locks_back = back.map(|word| word.err().unwrap_or("yes"));
        let all = LockKey::ALL.into_iter().zip(back);
        all.filter_map(|(lock, back)| back.is_ok().then_some(lock))
            .collect()
    }

    /// The language hotkey was tried for `switch`: whether the window has its layout now.
    pub(super) fn hotkey_tried(
        &mut self,
        kb: &mut dyn Keyboard,
        switch: LayoutSwitch,
        taken: Result<(), NotTaken>,
        pressed: (u32, u64),
        now: Instant,
    ) {
        let LayoutSwitch {
            from,
            to,
            window,
            by,
            new,
        } = switch;
        if new {
            let came = match taken {
                Ok(()) => "the language",
                Err(_) if kb.focused_layout() == Some(from) => "not in time: on the layout it had",
                Err(_) => "not in time: on another layout",
            };
            self.note_learnt(pressed, came);
        }
        let Err(why) = taken else {
            self.burst.by_hotkey = true;
            self.changed(from, to, "hotkey", now);
            if let Some(w) = self.window.as_mut().filter(|w| w.missed == Some(to)) {
                w.missed = None;
            }
            return;
        };
        // The window may only not have learnt of the connection's language yet.
        let missed = self.standing() == Some(to)
            && !matches!(
                why,
                NotTaken::NoHotkey | NotTaken::SameLanguage | NotTaken::KeysHeld
            );
        // It waited once; and the second switch is the next letter's.
        self.language.let_through = by.is_some() || missed;
        self.burst.lang_late |= matches!(why, NotTaken::Late | NotTaken::NotLearnt);
        // `Late`: nothing was pressed.
        self.burst.lang_wrong |= missed && why != NotTaken::Late;
        if let Some(w) = self.window.as_mut().filter(|w| w.id == window) {
            if missed {
                if w.missed.replace(to) == Some(to) {
                    w.missed = None;
                    w.out_of_reach.push(to);
                }
            } else {
                match why {
                    NotTaken::SameLanguage | NotTaken::NotLearnt => w.out_of_reach.push(to),
                    // Under way: the next key tries again.
                    NotTaken::Late => {}
                    _ => w.stopped = Some(Stopped::Hotkey(why)),
                }
            }
        }
        // It may have gone to a third layout: that is ours to put back too.
        if let Some(read) = kb.focused_layout().filter(|&read| read != from) {
            self.note_window(window, from, read, now);
        }
    }

    /// The hotkey for `switch` went down and what came of it is not known: the queue was dropped.
    pub(super) fn hotkey_dropped(
        &mut self,
        switch: LayoutSwitch,
        pressed: (u32, u64),
        at: Instant,
    ) {
        if switch.new {
            self.note_learnt(pressed, "dropped");
        }
        self.note_window(switch.window, switch.from, switch.to, at);
    }

    /// Said when the connection ends: a line now would mark a moment among the keys.
    fn note_learnt(&mut self, (presses, ms): (u32, u64), came: &'static str) {
        if self.language.learnt.len() < OurLanguage::WINDOWS {
            self.language.learnt.push((presses, ms, came));
        }
    }

    fn changed(&mut self, from: Hkl, to: Hkl, way: &'static str, now: Instant) {
        self.recent.touch(to);
        let Some(w) = self.window.as_mut() else {
            self.note_ours(from, to, now);
            return;
        };
        w.set = Some(to);
        w.way.get_or_insert(way);
        let id = w.id;
        self.note_window(id, from, to, now);
    }

    /// The language that stands is one of this connection's: known from here on, gone or not.
    fn standing(&mut self) -> Option<Hkl> {
        let standing = self.languages.standing()?.hkl;
        if !self.language.layouts.contains(&standing) {
            self.language.layouts.push(standing);
        }
        Some(standing)
    }

    /// The layouts put for the connection, for lines that must not name them.
    pub(super) fn connection_layouts(&mut self) -> Vec<Hkl> {
        self.standing();
        self.language.layouts.clone()
    }

    /// A window's layout is changed by us, or asked to be.
    fn note_window(&mut self, window: usize, from: Hkl, to: Hkl, now: Instant) {
        self.note_ours(from, to, now);
        let standing = self.standing();
        let persons = self.ours.as_ref().map_or(from, |ours| ours.whole.back);
        self.language.moved(window, (from, to), standing, persons);
    }

    /// The same of the PC, whatever the window.
    fn note_ours(&mut self, from: Hkl, to: Hkl, now: Instant) {
        let standing = self.standing();
        let layouts = &self.language.layouts;
        match self.ours.as_mut() {
            Some(Ours { whole, .. }) => {
                let gone = layouts.contains(&whole.last) && standing != Some(whole.last);
                whole.back = whole.changed(from, gone || layouts.contains(&from));
                (whole.last, whole.before) = (to, from);
            }
            None => {
                self.ours = Some(Ours {
                    first_at: now,
                    whole: Moved {
                        window: 0,
                        back: from,
                        last: to,
                        before: from,
                    },
                });
            }
        }
    }

    /// Presses that waited for a switch were dropped.
    pub(super) fn dropped(&mut self, presses: u32) {
        self.burst.dropped |= presses > 0;
    }

    /// A tap of the viewer's keyboard was held to the minimum.
    pub(super) fn short_tap(&mut self) {
        self.burst.short_taps = true;
    }

    /// The session's counts so far; `None` when nothing was typed as keys.
    pub(super) fn counts(&self) -> Option<LayoutFollowCounts> {
        let (results, placed) = (self.language.results, self.languages.placed());
        self.typed.then(|| LayoutFollowCounts {
            lang_put: placed.all.into(),
            lang_put_guest: placed.by_guests.into(),
            lang_put_synced: placed.carried.into(),
            lang_left: results.left.into(),
            lang_persons: results.persons.into(),
            ..self.totals().for_server()
        })
    }

    /// Some thirty times a second: see the locks change, forget a window that lost the front, and see
    /// what came of the request (the window may leave that layout before the next key).
    pub(super) fn tick(&mut self, kb: &mut dyn Keyboard, now: Instant) {
        self.look_at_locks(kb, now);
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
        self.locks.another_window();
        self.viewers_caps = None;
        let way = self.window.take().and_then(|w| w.way);
        let t = std::mem::take(&mut self.burst);
        self.session.add(t);
        if t == Marks::default() {
            return;
        }
        // Which layouts is not said: they are the person's languages and the viewer's.
        tracing::debug!(
            way = way.unwrap_or("-"),
            seen = ?t.summed(),
            "the PC's layout and the viewer's typing in a window that lost the front, or the \
             session's last (way: of its first switch)"
        );
    }

    /// The last session ended: put the layout back if it is still ours to, and say the totals. The way
    /// back, if the window in front is one we moved to the connection's language.
    pub(super) fn end(&mut self, kb: &mut dyn Keyboard, now: Instant) -> Option<WayBack> {
        let way_back = self.way_back(kb);
        let put_back = match way_back {
            Some(WayBack { asked: true, .. }) => "yes: from the connection's language",
            Some(_) => "by the hotkey: from the connection's language",
            None => self.put_back(kb, now),
        };
        // Only after the decision: without a share the watch answers that a person is here.
        self.person.let_go();
        self.lost_the_front();
        let t = self.session;
        let [caps_back, num_back] = self.locks_back;
        let ours = std::mem::take(&mut self.language);
        let languages_put = self.languages.placed();
        if t != Marks::default() || languages_put.all > 0 {
            tracing::info!(
                windows = ?t,
                put_back,
                caps_back,
                num_back,
                languages_put = languages_put.all,
                languages_by_guests = languages_put.by_guests,
                languages_not_put = ?ours.not_put,
                "the PC's layout and the viewer's typing: the session"
            );
        } else {
            tracing::debug!("the PC's layout and the viewer's typing: nothing to switch");
        }
        for &(presses, ms, came) in &ours.learnt {
            tracing::debug!(
                presses,
                ms,
                came,
                "the viewer's language: a window taken to it by the language hotkey"
            );
        }
        self.ours = None;
        self.locks = Locks::default();
        self.panel_shifts = 0;
        self.locks_back = ["-"; 2];
        self.session = Marks::default();
        let OurLanguage {
            mut seen, results, ..
        } = ours;
        seen.forget();
        if !std::mem::take(&mut self.typed) {
            self.languages.give_back(results);
        }
        way_back
    }

    /// One request, no wait. A window somebody else moved to the language stays: Windows takes it back
    /// with the language.
    fn way_back(&mut self, kb: &mut dyn Keyboard) -> Option<WayBack> {
        self.standing();
        let window = kb.top_level()?;
        let from = kb.focused_layout()?;
        let moved = self.language.windows.iter().find(|m| m.window == window)?;
        if !self.language.layouts.contains(&from) || moved.back == from || kb.own_window() {
            return None;
        }
        Some(WayBack {
            switch: LayoutSwitch {
                from,
                to: moved.back,
                window,
                by: None,
                new: false,
            },
            asked: kb.request_layout(moved.back).is_ok(),
        })
    }

    /// One request, no wait; what came of it, for the log.
    fn put_back(&self, kb: &mut dyn Keyboard, now: Instant) -> &'static str {
        let Some(ours) = &self.ours else {
            return "nothing: not changed";
        };
        let first_at = ours.first_at;
        let ours = ours.whole;
        // By what the window shows: our last switch may not have landed.
        let Some(read) = kb.focused_layout() else {
            return "no: the layout is unreadable";
        };
        if self.language.layouts.contains(&read) {
            return "no: on the connection's language, and not by us";
        }
        if read == ours.back {
            return if ours.last == ours.back {
                "nothing: it is back already"
            } else {
                "nothing: the layout from before ours, or our switch is still on its way"
            };
        }
        // `before`: our last switch did not land. One to the connection's language says that only of a
        // window we switched: others have layouts of their own meanwhile.
        let front = kb.top_level();
        let moved = |m: &Moved| Some(m.window) == front;
        let not_landed = read == ours.before
            && (!self.language.layouts.contains(&ours.last)
                || self.language.windows.iter().any(moved));
        if read != ours.last && !not_landed {
            return "no: another layout by now";
        }
        if kb.own_window() {
            return "no: a window of AFKLink's own is in front";
        }
        if self.person.absent_for(now) < now.saturating_duration_since(first_at) {
            return "no: a person was at the PC since";
        }
        match kb.request_layout(ours.back) {
            Ok(()) => "yes",
            Err(_) => "no: the window refused",
        }
    }

    pub(crate) fn totals(&self) -> Marks<u32> {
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
    asker: Asker,
    now: Instant,
) -> Press {
    if !matches!(event, InputMessage::Key { d: 1, code, .. } if !sendinput.holds_key(code)) {
        return Press::Go;
    }
    let around = Around {
        modifiers: sendinput.held_modifiers(),
        keys: sendinput.held_scans(),
        hotkey: Hotkey::NoDriver,
        asker,
    };
    // Without the driver it is never `Switch`.
    lock(follow).before_press(kb, event, &around, now)
}

#[cfg(test)]
mod tests;
