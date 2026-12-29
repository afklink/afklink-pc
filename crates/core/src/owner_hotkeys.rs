//! The owner's hotkeys on this PC — «Прервать сеанс» (Ctrl+Alt+Backspace by default) and
//! «Приостановить доступ» (Ctrl+Alt+P) — as config.json keeps them, and the guard that keeps a
//! viewer from pressing them through the agent.
//!
//! The desktop app registers the combinations with Windows (`RegisterHotKey`), which fires them
//! whoever presses the keys: the owner at the PC, or a viewer's key injected by the agent. So a
//! viewer could end the owner's sessions or pause the PC from afar. [`HotkeyGuard`] is the one
//! decision against that, asked by the injector right before a key-down leaves for Windows, by
//! whichever path and however long it waited ([`HotkeyGuard::judge`]): one that would make a
//! registered combination with the modifiers down at that moment is not sent. Key-ups always go: a
//! hotkey fires on its key-down. A viewer's text the driver types as keys is judged key by key the
//! same way ([`HotkeyGuard::action_for_vk`]); such a character goes by Unicode instead.
//!
//! What is compared is what Windows compares: the virtual key registered and the one the viewer's
//! key makes on this PC's layout, and the modifiers down (Ctrl, Alt, Shift, Win — either side;
//! every one of the combination's, extra ones allowed). The modifiers come from
//! Windows' own keyboard state ([`KeyboardProbe`]), which holds the owner's physical keys and every
//! session's injected ones; those the injector itself holds, for any session, are added as a second
//! reading, for one the system state has not caught up with yet. One the injector has just let up may
//! be down for Windows still or not: the key waits a moment until that shows ([`Verdict::Settles`]),
//! or, by a path that can overtake the letting up, counts it as down.
//!
//! Key names and codes are never logged here: what a viewer presses is not for the log.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Deserializer, Serialize};

use crate::sync::lock;

/// `RegisterHotKey`'s modifier bits, which the combination carries as they are.
pub const MOD_ALT: u8 = 0x1;
pub const MOD_CONTROL: u8 = 0x2;
pub const MOD_SHIFT: u8 = 0x4;
pub const MOD_WIN: u8 = 0x8;

/// What a hotkey does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyAction {
    /// «Прервать сеанс»: `AgentCommand::EndSessions`.
    EndSession,
    /// «Приостановить доступ»: `AgentCommand::KillSwitch`.
    Pause,
}

impl HotkeyAction {
    pub const ALL: [Self; 2] = [Self::EndSession, Self::Pause];

    /// Its name in config.json, the window's API and the log.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EndSession => "end_session",
            Self::Pause => "pause",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// The combination a config that chose nothing gives it. Not one a game uses: Windows takes a
    /// registered combination from every program. On a layout with AltGr the character typed at the
    /// PC itself with AltGr+P (US-International's ö) is taken by the pause: accepted.
    pub fn default_combo(self) -> Combo {
        let code = match self {
            Self::EndSession => "Backspace",
            Self::Pause => "KeyP",
        };
        Combo {
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            code: code.into(),
        }
    }

    /// The other one: two actions, one combination each, never the same.
    pub const fn other(self) -> Self {
        match self {
            Self::EndSession => Self::Pause,
            Self::Pause => Self::EndSession,
        }
    }
}

/// A combination: modifiers and one key by its `KeyboardEvent.code` (a physical key: `F3`,
/// `KeyQ`, `Digit1`). Written in config.json as `Ctrl+Alt+Shift+Win+<code>` with the modifiers
/// present, in that order.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub code: String,
}

/// Why a combination cannot be bound (the window's API names them as they are).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    /// No Ctrl, Alt or Win, and not F1–F24: it would fire on ordinary typing.
    NeedsModifier,
    /// The key is a modifier itself, or has no virtual key.
    UnknownKey,
}

impl Invalid {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NeedsModifier => "needs_modifier",
            Self::UnknownKey => "unknown_key",
        }
    }
}

/// The modifier keys by `code`, each as its modifier bit: never a combination's key.
fn modifier_bit(code: &str) -> Option<u8> {
    Some(match code {
        "ControlLeft" | "ControlRight" => MOD_CONTROL,
        "AltLeft" | "AltRight" => MOD_ALT,
        "ShiftLeft" | "ShiftRight" => MOD_SHIFT,
        "MetaLeft" | "MetaRight" | "OSLeft" | "OSRight" => MOD_WIN,
        _ => return None,
    })
}

/// The number of a function key's `code`: `F1`–`F24`, written exactly so. `F012` or `F+12`, which a
/// plain number parse would take too, is no key: code is compared by its text in more than one place
/// (the game guard's tables, the held keys), so a key has one spelling. The input backends' keymaps
/// read function keys by this too.
pub fn function_key(code: &str) -> Option<u8> {
    let digits = code.strip_prefix('F')?;
    if !digits.starts_with(|c: char| matches!(c, '1'..='9')) {
        return None;
    }
    digits.parse().ok().filter(|n| (1..=24).contains(n))
}

impl Combo {
    /// `RegisterHotKey`'s modifier bits (without `MOD_NOREPEAT`).
    pub fn mods(&self) -> u8 {
        let mut m = 0;
        if self.ctrl {
            m |= MOD_CONTROL;
        }
        if self.alt {
            m |= MOD_ALT;
        }
        if self.shift {
            m |= MOD_SHIFT;
        }
        if self.win {
            m |= MOD_WIN;
        }
        m
    }

    /// The rules a combination meets before it is bound: a key that is not a modifier, and Ctrl,
    /// Alt or Win with it unless the key is F1–F24. Whether the key has a virtual key at all is the
    /// caller's to add (it has the keymap).
    pub fn check(&self) -> Result<(), Invalid> {
        if self.code.is_empty() || modifier_bit(&self.code).is_some() || self.code.contains('+') {
            return Err(Invalid::UnknownKey);
        }
        if !(self.ctrl || self.alt || self.win || function_key(&self.code).is_some()) {
            return Err(Invalid::NeedsModifier);
        }
        Ok(())
    }

    /// As config.json writes it: `Ctrl+Shift+F3`.
    pub fn to_text(&self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        for (on, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if on {
                parts.push(name);
            }
        }
        parts.push(&self.code);
        parts.join("+")
    }

    /// From config.json's text; `None` for one that is not a combination this build can bind
    /// (each modifier at most once, then a key that passes [`Self::check`]).
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
        let code = parts.pop()?.to_string();
        let mut combo = Self {
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
            code,
        };
        for part in parts {
            let flag = match part {
                "Ctrl" => &mut combo.ctrl,
                "Alt" => &mut combo.alt,
                "Shift" => &mut combo.shift,
                "Win" => &mut combo.win,
                _ => return None,
            };
            if std::mem::replace(flag, true) {
                return None;
            }
        }
        combo.check().ok()?;
        Some(combo)
    }
}

/// config.json's `hotkeys`: per action, absent = its default combination, `null` = off, a text =
/// that combination ([`Combo::to_text`]). Nothing is written while both are the defaults, so a
/// change of the defaults reaches everyone who chose nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeysConfig {
    #[serde(
        default,
        deserialize_with = "explicit_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub end_session: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "explicit_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub pause: Option<Option<String>>,
}

/// A field that is present reads as `Some`: `null` is `Some(None)` (off), not absent (default).
fn explicit_null<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

impl HotkeysConfig {
    pub fn is_default(&self) -> bool {
        self.end_session.is_none() && self.pause.is_none()
    }

    fn slot(&self, action: HotkeyAction) -> &Option<Option<String>> {
        match action {
            HotkeyAction::EndSession => &self.end_session,
            HotkeyAction::Pause => &self.pause,
        }
    }

    fn slot_mut(&mut self, action: HotkeyAction) -> &mut Option<Option<String>> {
        match action {
            HotkeyAction::EndSession => &mut self.end_session,
            HotkeyAction::Pause => &mut self.pause,
        }
    }

    /// What the owner chose for `action`: `Some(None)` is off, `None` nothing chosen (or a text
    /// this build cannot read).
    fn chosen(&self, action: HotkeyAction) -> Option<Option<Combo>> {
        match self.slot(action) {
            None => None,
            Some(None) => Some(None),
            Some(Some(text)) => Combo::parse(text).map(Some),
        }
    }

    /// What `action` is bound to: its default when nothing is written, `None` when turned off.
    /// A text this build cannot read (written by hand, or by a newer build) is the default; the
    /// desktop app says so once a load ([`Self::unreadable`]).
    ///
    /// When the other action's own choice is this one's default ([`Self::displaced`]: chosen
    /// before the defaults were these), this one takes the other's default, which that choice left
    /// free: the choice stays, both work, and the two never share a combination.
    pub fn binding(&self, action: HotkeyAction) -> Option<Combo> {
        match self.chosen(action) {
            Some(chosen) => chosen,
            None if self.displaced(action) => Some(action.other().default_combo()),
            None => Some(action.default_combo()),
        }
    }

    /// Whether `action`, with nothing chosen for it, finds its default held by the other action's
    /// own choice, and so stands on the other's default ([`Self::binding`]).
    pub fn displaced(&self, action: HotkeyAction) -> bool {
        self.chosen(action).is_none()
            && self.chosen(action.other()) == Some(Some(action.default_combo()))
    }

    /// The actions whose text this build cannot read: [`Self::binding`] gives their default.
    pub fn unreadable(&self) -> Vec<HotkeyAction> {
        HotkeyAction::ALL
            .into_iter()
            .filter(|a| matches!(self.slot(*a), Some(Some(text)) if Combo::parse(text).is_none()))
            .collect()
    }

    /// Bind `action` to `combo` (`None`: off). Its default is kept as nothing written.
    pub fn set(&mut self, action: HotkeyAction, combo: Option<&Combo>) {
        *self.slot_mut(action) = match combo {
            Some(c) if *c == action.default_combo() => None,
            Some(c) => Some(Some(c.to_text())),
            None => Some(None),
        };
    }

    /// Back to the default.
    pub fn reset(&mut self, action: HotkeyAction) {
        *self.slot_mut(action) = None;
    }

    /// Whether `action` is bound to its default.
    pub fn is_default_for(&self, action: HotkeyAction) -> bool {
        self.binding(action) == Some(action.default_combo())
    }
}

/// Windows' keyboard as the guard reads it; a fake in tests.
pub trait KeyboardProbe: Send + Sync {
    /// The modifiers down right now in the system's keyboard state (`GetAsyncKeyState`): what
    /// `RegisterHotKey` matches against. `RegisterHotKey`'s bits.
    fn modifiers(&self) -> u8;
    /// The virtual key Windows makes of the physical key `code` on this PC's current layout; `None`
    /// for a code with no key.
    fn vk(&self, code: &str) -> Option<u16>;
}

/// One combination registered with Windows, as the guard holds it.
#[derive(Debug, Clone)]
struct Bound {
    action: HotkeyAction,
    mods: u8,
    vk: u16,
}

/// What becomes of a viewer's key-down about to go to Windows ([`HotkeyGuard::judge`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Goes,
    /// It makes a combination only if a modifier just let up counts: judged again once that shows.
    Settles,
    /// Not sent: it would press the owner's combination.
    HeldBack,
}

/// Held-back presses are said at `debug` once in this long; a held key's repeats go to `trace`.
const SAY_EVERY: Duration = Duration::from_secs(1);

/// The combinations registered with Windows right now and the probe to judge a viewer's key by.
/// One for the process, shared by the input backend (every session's) and the desktop app's
/// hotkey thread, which sets it to exactly what it registered after each change, and empties it
/// while nothing is registered (a capture in Settings, the thread gone): nothing can fire then.
pub struct HotkeyGuard {
    probe: Box<dyn KeyboardProbe>,
    /// Short lock: copied out or compared under it, nothing waits while it is held.
    bound: Mutex<Vec<Bound>>,
    /// Key-downs held back so far, and when that was last said. A leaf, as `bound`.
    held_back: Mutex<(u64, Option<Instant>)>,
}

impl HotkeyGuard {
    pub fn new(probe: Box<dyn KeyboardProbe>) -> Self {
        Self {
            probe,
            bound: Mutex::new(Vec::new()),
            held_back: Mutex::default(),
        }
    }

    pub fn probe(&self) -> &dyn KeyboardProbe {
        &*self.probe
    }

    /// The combinations registered from now on: `(action, RegisterHotKey's modifier bits,
    /// virtual key)` each. Empty: none.
    pub fn set(&self, registered: Vec<(HotkeyAction, u8, u16)>) {
        let names: Vec<&'static str> = registered.iter().map(|(a, _, _)| a.as_str()).collect();
        *lock(&self.bound) = registered
            .into_iter()
            .map(|(action, mods, vk)| Bound { action, mods, vk })
            .collect();
        tracing::debug!(
            actions = ?names,
            "hotkeys: viewers' presses of these combinations are held back from now on"
        );
    }

    /// The one question before a viewer's key-down of `code` goes to Windows, by any path: could
    /// Windows see a registered combination? `own`: the modifiers the injector holds; `let_up`: those
    /// it let up so lately that Windows may not show it yet. Non-blocking reads and two leaf locks;
    /// a key no combination uses costs one layout lookup.
    pub fn judge(&self, code: &str, own: u8, let_up: u8) -> Verdict {
        if !self.binds_key(code) {
            return Verdict::Goes;
        }
        let Some(action) = self.action_for(code, own | let_up) else {
            return Verdict::Goes;
        };
        if let_up != 0 {
            return Verdict::Settles;
        }
        let now = Instant::now();
        let mut held_back = lock(&self.held_back);
        held_back.0 += 1;
        // The action and a count only: never which key.
        if held_back
            .1
            .is_none_or(|said| now.saturating_duration_since(said) >= SAY_EVERY)
        {
            held_back.1 = Some(now);
            tracing::debug!(
                action = action.as_str(),
                held_back = held_back.0,
                "owner hotkey: a viewer's press of the owner's combination held back, not injected"
            );
        } else {
            tracing::trace!(
                action = action.as_str(),
                held_back = held_back.0,
                "owner hotkey: another press held back"
            );
        }
        Verdict::HeldBack
    }

    /// Whether a registered combination uses the key `code` — the virtual key this layout makes of
    /// it (`Enter` and `NumpadEnter` are one): only such a key is judged further
    /// ([`Self::action_for`]).
    pub fn binds_key(&self, code: &str) -> bool {
        let Some(vk) = self.probe.vk(code) else {
            return false;
        };
        lock(&self.bound).iter().any(|b| b.vk == vk)
    }

    /// The action a press of `code` may fire now, or `None`: a bound combination of that key whose
    /// modifiers are all down — in the system's state or among those the injector holds (`own`).
    /// All down, not exactly these: the system's state lags behind injected input both ways (a
    /// modifier just pressed not there yet, one just released still there), and Windows fires on
    /// what it has when the key arrives. So a viewer's bound key with extra modifiers is held back
    /// too. Of several, the one with the most modifiers.
    pub fn action_for(&self, code: &str, own: u8) -> Option<HotkeyAction> {
        self.action_for_vk(self.probe.vk(code)?, own)
    }

    /// [`Self::action_for`] by the virtual key the press makes: for text the agent types as keys
    /// (the driver's typing), which knows the key it is about to press by its layout.
    pub fn action_for_vk(&self, vk: u16, own: u8) -> Option<HotkeyAction> {
        let down = self.probe.modifiers() | own;
        lock(&self.bound)
            .iter()
            .filter(|b| b.vk == vk && b.mods & !down == 0)
            .max_by_key(|b| b.mods.count_ones())
            .map(|b| b.action)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Arc;

    /// Modifiers set by the test; virtual keys as the US layout has them, unless `layout` says
    /// otherwise for a code (a layout switched).
    #[derive(Default)]
    pub(crate) struct FakeKeyboard {
        pub(crate) mods: AtomicU8,
        pub(crate) layout: Mutex<Vec<(&'static str, u16)>>,
    }

    impl KeyboardProbe for Arc<FakeKeyboard> {
        fn modifiers(&self) -> u8 {
            self.mods.load(Ordering::SeqCst)
        }
        fn vk(&self, code: &str) -> Option<u16> {
            if let Some((_, vk)) = lock(&self.layout).iter().find(|(c, _)| *c == code) {
                return Some(*vk);
            }
            if let Some(n) = code.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
                return Some(0x6F + n);
            }
            if let Some(c) = code.strip_prefix("Key") {
                return Some(u16::from(c.as_bytes()[0]));
            }
            match code {
                "Backspace" => Some(0x08),
                "Enter" | "NumpadEnter" => Some(0x0D),
                _ => None,
            }
        }
    }

    /// A guard with the defaults registered, as the hotkey thread leaves it.
    pub(crate) fn guard_with(keyboard: &Arc<FakeKeyboard>) -> Arc<HotkeyGuard> {
        let guard = Arc::new(HotkeyGuard::new(Box::new(keyboard.clone())));
        register(
            &guard,
            &[
                (HotkeyAction::EndSession, "Ctrl+Alt+Backspace"),
                (HotkeyAction::Pause, "Ctrl+Alt+KeyP"),
            ],
        );
        guard
    }

    /// As the hotkey thread does once these are registered: their virtual keys on the probe's
    /// layout of this moment.
    pub(crate) fn register(guard: &HotkeyGuard, combos: &[(HotkeyAction, &str)]) {
        guard.set(
            combos
                .iter()
                .map(|(action, text)| {
                    let combo = Combo::parse(text).expect("a combination");
                    let vk = guard.probe().vk(&combo.code).expect("a key");
                    (*action, combo.mods(), vk)
                })
                .collect(),
        );
    }

    fn combo(text: &str) -> Combo {
        Combo::parse(text).expect("a combination")
    }

    #[test]
    fn combinations_read_and_write_as_text() {
        for text in [
            "Ctrl+F3",
            "Ctrl+Shift+F3",
            "Ctrl+Alt+KeyQ",
            "Win+Digit1",
            "F9",
            "Alt+Shift+F24",
        ] {
            assert_eq!(combo(text).to_text(), text);
        }
        assert_eq!(
            combo("Shift+Ctrl+F3").to_text(),
            "Ctrl+Shift+F3",
            "one order"
        );
        for bad in [
            "",
            "Ctrl+",
            "Ctrl+Ctrl+F3",
            "Hyper+F3",
            "KeyQ",
            "Shift+KeyQ",
            "Ctrl+ShiftLeft",
            "F25",
            "F03",
        ] {
            assert_eq!(Combo::parse(bad), None, "{bad:?}");
        }
        assert_eq!(
            HotkeyAction::EndSession.default_combo().to_text(),
            "Ctrl+Alt+Backspace"
        );
        assert_eq!(
            HotkeyAction::Pause.default_combo().to_text(),
            "Ctrl+Alt+KeyP"
        );
        for action in HotkeyAction::ALL {
            let default = action.default_combo();
            assert_eq!(
                Combo::parse(&default.to_text()),
                Some(default),
                "reads back"
            );
        }
    }

    #[test]
    fn a_function_key_has_one_spelling() {
        for n in 1..=24 {
            assert_eq!(function_key(&format!("F{n}")), Some(n));
        }
        for bad in [
            "F", "F0", "F00", "F01", "F012", "F+1", "F+12", "F-1", "F25", "F268", "F12 ", " F12",
            "F1+2", "F１", "f12", "12", "",
        ] {
            assert_eq!(function_key(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_key_needs_ctrl_alt_or_win_unless_it_is_a_function_key() {
        let c = |ctrl, alt, shift, win, code: &str| Combo {
            ctrl,
            alt,
            shift,
            win,
            code: code.into(),
        };
        assert_eq!(
            c(false, false, false, false, "KeyQ").check(),
            Err(Invalid::NeedsModifier)
        );
        assert_eq!(
            c(false, false, true, false, "KeyQ").check(),
            Err(Invalid::NeedsModifier)
        );
        assert_eq!(c(false, false, false, false, "F3").check(), Ok(()));
        assert_eq!(c(false, true, false, false, "KeyQ").check(), Ok(()));
        assert_eq!(c(false, false, false, true, "KeyQ").check(), Ok(()));
        assert_eq!(
            c(true, false, false, false, "ControlLeft").check(),
            Err(Invalid::UnknownKey)
        );
    }

    #[test]
    fn absent_is_the_default_null_is_off() {
        let cfg: HotkeysConfig = serde_json::from_str("{}").expect("reads");
        assert!(cfg.is_default());
        assert_eq!(
            cfg.binding(HotkeyAction::EndSession),
            Some(combo("Ctrl+Alt+Backspace"))
        );
        assert_eq!(
            cfg.binding(HotkeyAction::Pause),
            Some(combo("Ctrl+Alt+KeyP"))
        );

        let cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":null,"pause":"Ctrl+Alt+KeyQ"}"#).expect("reads");
        assert_eq!(cfg.binding(HotkeyAction::EndSession), None, "null: off");
        assert_eq!(
            cfg.binding(HotkeyAction::Pause),
            Some(combo("Ctrl+Alt+KeyQ"))
        );
        assert_eq!(
            serde_json::to_string(&cfg).expect("writes"),
            r#"{"end_session":null,"pause":"Ctrl+Alt+KeyQ"}"#
        );

        let cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":"Nonsense+F3"}"#).expect("reads");
        assert_eq!(
            cfg.binding(HotkeyAction::EndSession),
            Some(combo("Ctrl+Alt+Backspace")),
            "unreadable: the default"
        );
    }

    #[test]
    fn setting_the_default_writes_nothing() {
        let mut cfg = HotkeysConfig::default();
        cfg.set(HotkeyAction::Pause, Some(&combo("Alt+F4")));
        assert!(!cfg.is_default_for(HotkeyAction::Pause));
        cfg.set(HotkeyAction::Pause, Some(&combo("Ctrl+Alt+KeyP")));
        assert!(cfg.is_default());
        cfg.set(HotkeyAction::EndSession, None);
        assert_eq!(cfg.binding(HotkeyAction::EndSession), None);
        cfg.reset(HotkeyAction::EndSession);
        assert!(cfg.is_default());
    }

    /// config.json files as an earlier build (defaults Ctrl+F3 and Ctrl+Shift+F3) left them, and
    /// what each gives now: `(file, «Прервать сеанс», «Приостановить доступ»)`. Nothing chosen
    /// moves to the new default; a choice stays; the two never share; none is lost.
    #[test]
    fn a_config_from_before_these_defaults_keeps_every_choice() {
        const END: &str = "Ctrl+Alt+Backspace";
        const PAUSE: &str = "Ctrl+Alt+KeyP";
        for (json, end, pause) in [
            ("{}", Some(END), Some(PAUSE)),
            // Own choices, off included.
            (r#"{"end_session":null}"#, None, Some(PAUSE)),
            (r#"{"pause":null}"#, Some(END), None),
            (r#"{"end_session":null,"pause":null}"#, None, None),
            (
                r#"{"pause":"Ctrl+Alt+KeyQ"}"#,
                Some(END),
                Some("Ctrl+Alt+KeyQ"),
            ),
            // The earlier default of the other action, chosen for this one.
            (
                r#"{"end_session":null,"pause":"Ctrl+F3"}"#,
                None,
                Some("Ctrl+F3"),
            ),
            // Chosen: what is this action's default now.
            (
                r#"{"end_session":"Ctrl+Alt+Backspace"}"#,
                Some(END),
                Some(PAUSE),
            ),
            (r#"{"pause":"Ctrl+Alt+KeyP"}"#, Some(END), Some(PAUSE)),
            // Chosen: what is the other action's default now. The other takes the free one.
            (r#"{"end_session":"Ctrl+Alt+KeyP"}"#, Some(PAUSE), Some(END)),
            (r#"{"pause":"Ctrl+Alt+Backspace"}"#, Some(PAUSE), Some(END)),
            // The other is off: it stays off.
            (
                r#"{"end_session":null,"pause":"Ctrl+Alt+Backspace"}"#,
                None,
                Some(END),
            ),
            // The other is unreadable: as nothing chosen.
            (
                r#"{"end_session":"Nonsense+F3","pause":"Ctrl+Alt+Backspace"}"#,
                Some(PAUSE),
                Some(END),
            ),
        ] {
            let cfg: HotkeysConfig = serde_json::from_str(json).expect("reads");
            let text = |a| cfg.binding(a).map(|c| c.to_text());
            assert_eq!(text(HotkeyAction::EndSession).as_deref(), end, "{json}");
            assert_eq!(text(HotkeyAction::Pause).as_deref(), pause, "{json}");
            assert_eq!(
                serde_json::to_string(&cfg).expect("writes"),
                json,
                "the file keeps what was chosen, as it was"
            );
        }
    }

    /// An action moved off its default by the other's choice says so, is not «default», and comes
    /// back to its default once that choice goes.
    #[test]
    fn an_action_off_its_default_returns_once_the_other_lets_go() {
        let mut cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":"Ctrl+Alt+KeyP"}"#).expect("reads");
        assert!(cfg.displaced(HotkeyAction::Pause));
        assert!(!cfg.displaced(HotkeyAction::EndSession), "its own choice");
        assert!(!cfg.is_default_for(HotkeyAction::Pause));
        cfg.set(HotkeyAction::EndSession, Some(&combo("Ctrl+Alt+KeyQ")));
        assert!(!cfg.displaced(HotkeyAction::Pause));
        assert!(cfg.is_default_for(HotkeyAction::Pause));
    }

    #[test]
    fn the_guard_holds_back_a_bound_key_with_its_modifiers_down() {
        let kb = Arc::new(FakeKeyboard::default());
        let guard = guard_with(&kb);
        assert!(!guard.binds_key("F3"), "an unbound key is not judged");
        for (key, action) in [
            ("Backspace", HotkeyAction::EndSession),
            ("KeyP", HotkeyAction::Pause),
        ] {
            assert!(guard.binds_key(key));
            for mods in [
                0,
                MOD_CONTROL,
                MOD_ALT,
                MOD_SHIFT,
                MOD_CONTROL | MOD_SHIFT,
                MOD_ALT | MOD_SHIFT,
            ] {
                kb.mods.store(mods, Ordering::SeqCst);
                assert_eq!(guard.action_for(key, 0), None, "{key} {mods:#x}");
            }
            for extra in [0, MOD_SHIFT, MOD_WIN] {
                kb.mods
                    .store(MOD_CONTROL | MOD_ALT | extra, Ordering::SeqCst);
                assert_eq!(
                    guard.action_for(key, 0),
                    Some(action),
                    "extra modifiers: held back all the same (the system's state may lag a release)"
                );
            }
            kb.mods.store(MOD_ALT, Ordering::SeqCst);
            assert_eq!(
                guard.action_for(key, MOD_CONTROL),
                Some(action),
                "the injector's own Ctrl, not yet in the system's state"
            );
        }
        guard.set(Vec::new());
        assert!(!guard.binds_key("KeyP"), "nothing bound: nothing judged");
    }

    /// The three answers of the one question, and what is counted.
    #[test]
    fn a_press_waits_for_a_modifier_just_let_up_and_is_held_back_by_one_down() {
        const BOTH: u8 = MOD_CONTROL | MOD_ALT;
        let kb = Arc::new(FakeKeyboard::default());
        let guard = guard_with(&kb);
        assert_eq!(guard.judge("KeyP", 0, 0), Verdict::Goes);
        assert_eq!(guard.judge("KeyP", 0, MOD_SHIFT), Verdict::Goes, "no wait");
        assert_eq!(guard.judge("KeyW", BOTH, BOTH), Verdict::Goes, "unbound");
        assert_eq!(guard.judge("KeyP", 0, BOTH), Verdict::Settles);
        assert_eq!(guard.judge("KeyP", MOD_ALT, MOD_CONTROL), Verdict::Settles);
        assert_eq!(lock(&guard.held_back).0, 0);
        assert_eq!(guard.judge("KeyP", BOTH, 0), Verdict::HeldBack);
        kb.mods.store(BOTH, Ordering::SeqCst);
        assert_eq!(guard.judge("Backspace", 0, 0), Verdict::HeldBack);
        assert_eq!(lock(&guard.held_back).0, 2);
    }

    /// Two combinations of one key, one with a modifier more: of the two, the fuller one.
    #[test]
    fn the_fuller_of_two_combinations_of_a_key_is_the_one_judged() {
        let kb = Arc::new(FakeKeyboard::default());
        let guard = guard_with(&kb);
        register(
            &guard,
            &[
                (HotkeyAction::EndSession, "Ctrl+KeyP"),
                (HotkeyAction::Pause, "Ctrl+Shift+KeyP"),
            ],
        );
        kb.mods.store(MOD_CONTROL, Ordering::SeqCst);
        assert_eq!(guard.action_for("KeyP", 0), Some(HotkeyAction::EndSession));
        kb.mods.store(MOD_CONTROL | MOD_SHIFT, Ordering::SeqCst);
        assert_eq!(guard.action_for("KeyP", 0), Some(HotkeyAction::Pause));
    }

    /// Negative: the layout changes after the registration (AZERTY swaps the keys at Q and A).
    /// Windows fires on the registered virtual key, so the key that now makes it is held back.
    #[test]
    fn the_registered_virtual_key_is_what_is_held_back() {
        let kb = Arc::new(FakeKeyboard::default());
        let guard = Arc::new(HotkeyGuard::new(Box::new(kb.clone())));
        register(&guard, &[(HotkeyAction::EndSession, "Ctrl+Alt+KeyQ")]);
        *lock(&kb.layout) = vec![("KeyQ", u16::from(b'A')), ("KeyA", u16::from(b'Q'))];
        kb.mods.store(MOD_CONTROL | MOD_ALT, Ordering::SeqCst);
        assert_eq!(
            guard.action_for("KeyA", 0),
            Some(HotkeyAction::EndSession),
            "the key that makes the registered virtual key now"
        );
        assert_eq!(
            guard.action_for("KeyQ", 0),
            None,
            "the bound code no longer fires it"
        );
    }

    #[test]
    fn an_unreadable_combination_is_named_once_and_reads_as_the_default() {
        let cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":"Nonsense+F3","pause":null}"#).expect("reads");
        assert_eq!(cfg.unreadable(), [HotkeyAction::EndSession]);
        assert_eq!(
            cfg.binding(HotkeyAction::EndSession),
            Some(combo("Ctrl+Alt+Backspace"))
        );
        assert!(HotkeysConfig::default().unreadable().is_empty());
    }
}
