//! The owner's hotkeys on this PC — «Прервать сеанс» (Ctrl+F3 by default) and
//! «Приостановить доступ» (Ctrl+Shift+F3) — as config.json keeps them, and the guard that keeps a
//! viewer from pressing them through the agent.
//!
//! The desktop app registers the combinations with Windows (`RegisterHotKey`), which fires them
//! whoever presses the keys: the owner at the PC, or a viewer's key injected by the agent. So a
//! viewer could end the owner's sessions or pause the PC from afar. [`HotkeyGuard`] is the one
//! decision against that: a viewer's key-down that, with the modifiers held at that moment, makes
//! one of the registered combinations is not injected (`InputSession::hotkey_held_back`). Key-ups
//! always go: a hotkey fires on its key-down.
//!
//! What is compared is what Windows compares: the virtual key registered and the one the viewer's
//! key makes on this PC's layout, and the modifiers down (Ctrl, Alt, Shift, Win — either side;
//! every one of the combination's, extra ones allowed). The modifiers come from
//! Windows' own keyboard state ([`KeyboardProbe`]), which holds the owner's physical keys and every
//! session's injected ones; the session's own held modifiers are added as a second reading, for an
//! injected modifier the system state has not caught up with yet.
//!
//! Key names and codes are never logged here: what a viewer presses is not for the log.

use std::sync::Mutex;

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

    /// The combination a fresh config gives it (Parsec's «Kick All» is Ctrl+F3).
    pub fn default_combo(self) -> Combo {
        let shift = matches!(self, Self::Pause);
        Combo {
            ctrl: true,
            alt: false,
            shift,
            win: false,
            code: "F3".into(),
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

/// The modifiers among `codes` (keys held), as `RegisterHotKey`'s bits. Right Alt counts as Ctrl
/// and Alt both: on a layout with AltGr, Windows presses Left Ctrl with it.
pub fn modifiers_of<'a>(codes: impl IntoIterator<Item = &'a str>) -> u8 {
    codes
        .into_iter()
        .filter_map(|code| {
            modifier_bit(code).map(|b| {
                if code == "AltRight" {
                    b | MOD_CONTROL
                } else {
                    b
                }
            })
        })
        .fold(0, |m, b| m | b)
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
/// that combination ([`Combo::to_text`]). Nothing is written while both are the defaults.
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

    /// What `action` is bound to: its default when nothing is written, `None` when turned off.
    /// A text this build cannot read (written by hand, or by a newer build) is the default; the
    /// desktop app says so once a load ([`Self::unreadable`]).
    pub fn binding(&self, action: HotkeyAction) -> Option<Combo> {
        match self.slot(action) {
            None => Some(action.default_combo()),
            Some(None) => None,
            Some(Some(text)) => Combo::parse(text).or_else(|| Some(action.default_combo())),
        }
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

/// The combinations registered with Windows right now and the probe to judge a viewer's key by.
/// One for the process, shared by every session's input (`InputSession`) and the desktop app's
/// hotkey thread, which sets it to exactly what it registered after each change, and empties it
/// while nothing is registered (a capture in Settings, the thread gone): nothing can fire then.
pub struct HotkeyGuard {
    probe: Box<dyn KeyboardProbe>,
    /// Short lock: copied out or compared under it, nothing waits while it is held.
    bound: Mutex<Vec<Bound>>,
}

impl HotkeyGuard {
    pub fn new(probe: Box<dyn KeyboardProbe>) -> Self {
        Self {
            probe,
            bound: Mutex::new(Vec::new()),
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
    /// modifiers are all down — in the system's state or among the session's own held modifiers
    /// (`own`). All down, not exactly these: the system's state lags behind injected input both
    /// ways (a modifier just pressed not there yet, one just released still there), and Windows
    /// fires on what it has when the key arrives. So a viewer's bound key with extra modifiers is
    /// held back too. Of several, the one with the most modifiers.
    pub fn action_for(&self, code: &str, own: u8) -> Option<HotkeyAction> {
        let vk = self.probe.vk(code)?;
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
                (HotkeyAction::EndSession, "Ctrl+F3"),
                (HotkeyAction::Pause, "Ctrl+Shift+F3"),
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
            "Ctrl+F3"
        );
        assert_eq!(
            HotkeyAction::Pause.default_combo().to_text(),
            "Ctrl+Shift+F3"
        );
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
            Some(combo("Ctrl+F3"))
        );
        assert_eq!(
            cfg.binding(HotkeyAction::Pause),
            Some(combo("Ctrl+Shift+F3"))
        );

        let cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":null,"pause":"Ctrl+Alt+KeyP"}"#).expect("reads");
        assert_eq!(cfg.binding(HotkeyAction::EndSession), None, "null: off");
        assert_eq!(
            cfg.binding(HotkeyAction::Pause),
            Some(combo("Ctrl+Alt+KeyP"))
        );
        assert_eq!(
            serde_json::to_string(&cfg).expect("writes"),
            r#"{"end_session":null,"pause":"Ctrl+Alt+KeyP"}"#
        );

        let cfg: HotkeysConfig =
            serde_json::from_str(r#"{"end_session":"Nonsense+F3"}"#).expect("reads");
        assert_eq!(
            cfg.binding(HotkeyAction::EndSession),
            Some(combo("Ctrl+F3")),
            "unreadable: the default"
        );
    }

    #[test]
    fn setting_the_default_writes_nothing() {
        let mut cfg = HotkeysConfig::default();
        cfg.set(HotkeyAction::Pause, Some(&combo("Alt+F4")));
        assert!(!cfg.is_default_for(HotkeyAction::Pause));
        cfg.set(HotkeyAction::Pause, Some(&combo("Ctrl+Shift+F3")));
        assert!(cfg.is_default());
        cfg.set(HotkeyAction::EndSession, None);
        assert_eq!(cfg.binding(HotkeyAction::EndSession), None);
        cfg.reset(HotkeyAction::EndSession);
        assert!(cfg.is_default());
    }

    #[test]
    fn the_guard_holds_back_a_bound_key_with_its_modifiers_down() {
        let kb = Arc::new(FakeKeyboard::default());
        let guard = guard_with(&kb);
        assert!(guard.binds_key("F3"));
        assert!(!guard.binds_key("F4"), "an unbound key is not judged");
        let f3 = "F3";
        assert_eq!(guard.action_for(f3, 0), None, "F3 alone fires nothing");
        kb.mods.store(MOD_CONTROL, Ordering::SeqCst);
        assert_eq!(guard.action_for(f3, 0), Some(HotkeyAction::EndSession));
        kb.mods.store(MOD_CONTROL | MOD_SHIFT, Ordering::SeqCst);
        assert_eq!(
            guard.action_for(f3, 0),
            Some(HotkeyAction::Pause),
            "of the two, the one with more modifiers"
        );
        kb.mods.store(MOD_ALT | MOD_SHIFT, Ordering::SeqCst);
        assert_eq!(guard.action_for(f3, 0), None, "no Ctrl: neither");
        kb.mods.store(MOD_CONTROL | MOD_ALT, Ordering::SeqCst);
        assert_eq!(
            guard.action_for(f3, 0),
            Some(HotkeyAction::EndSession),
            "extra modifiers: held back all the same (the system's state may lag a release)"
        );
        kb.mods.store(0, Ordering::SeqCst);
        assert_eq!(
            guard.action_for(f3, MOD_CONTROL),
            Some(HotkeyAction::EndSession),
            "the session's own Ctrl, not yet in the system's state"
        );
        guard.set(Vec::new());
        assert!(!guard.binds_key("F3"), "nothing bound: nothing judged");
    }

    #[test]
    fn right_alt_is_ctrl_and_alt() {
        assert_eq!(modifiers_of(["AltRight"]), MOD_CONTROL | MOD_ALT);
        assert_eq!(modifiers_of(["AltLeft"]), MOD_ALT);
        assert_eq!(
            modifiers_of(["ShiftLeft", "KeyW", "MetaRight"]),
            MOD_SHIFT | MOD_WIN
        );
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
            Some(combo("Ctrl+F3"))
        );
        assert!(HotkeysConfig::default().unreadable().is_empty());
    }
}
