//! What the window's pairing panel shows, and how one opening of it went.
//!
//! The panel's own state is the orchestrator's (`crate::pairing`); this is the window's side of it.
//! While the PC is not clean — a session other than the owner's from a confirmed device is live or
//! pending (`TrustedView::clean`) — whoever it is sees the screen, and the code with it: the code,
//! its ceiling and its link are then withheld from the window together ([`Shown::of`]), and come
//! back as they were once it is.
//!
//! Pure: the caller holds the locks and records the event.

use afklink_protocol::metrics::{PairingPanelCode, PairingPanelEnd};

use crate::agent::AgentState;

/// The panel as it goes to the window, read under one lock: never one code's digits with another's
/// link.
#[derive(Debug)]
pub struct Shown {
    /// `PairingPanel::kind`.
    pub panel: &'static str,
    pub code: Option<String>,
    pub expires_at: Option<i64>,
    /// The code's deep link, which the QR is made of; `None` without a code or a known bot.
    pub link: Option<String>,
}

impl Shown {
    /// The state's panel, with the code only while the PC is `clean`.
    pub fn of(state: &AgentState, clean: bool) -> Self {
        let code = state.pairing_code.clone().filter(|_| clean);
        Self {
            panel: state.pairing_panel.kind(),
            expires_at: state.pairing_expires_at.filter(|_| clean),
            link: code
                .as_deref()
                .and_then(|code| Some(state.pairing_link.as_ref()?.link(code))),
            code,
        }
    }
}

/// The openings of the panel, for the counter, and the last word on the PC, for the log.
#[derive(Debug, Default)]
pub struct Openings {
    /// The opening not closed yet: whether its code was withheld for at least part of it.
    withheld: Option<bool>,
    /// The last look found the PC not clean.
    unclean: bool,
}

impl Openings {
    /// The window asks for a code. Whether that is a new opening: a retry, or a page loaded again
    /// over an open panel, goes on with the one there is.
    pub fn open(&mut self, clean: bool) -> bool {
        let new = self.withheld.is_none();
        self.withheld = Some(self.withheld.unwrap_or(false) || !clean);
        new
    }

    /// A status read. Whether the PC turned clean, or not clean, since the last one.
    pub fn look(&mut self, clean: bool) -> bool {
        if let Some(withheld) = &mut self.withheld {
            *withheld |= !clean;
        }
        std::mem::replace(&mut self.unclean, !clean) == clean
    }

    /// The panel is closed: whether the opening's code was withheld, once per opening (`None`:
    /// closed already).
    pub fn close(&mut self) -> Option<PairingPanelCode> {
        self.withheld.take().map(|withheld| {
            if withheld {
                PairingPanelCode::Withheld
            } else {
                PairingPanelCode::Visible
            }
        })
    }
}

/// How the panel ended, by the window's word for closing it. A word this build does not know, or
/// none, is an ordinary close.
pub fn end_of(reason: Option<&str>) -> PairingPanelEnd {
    PairingPanelEnd::ALL
        .into_iter()
        .find(|end| reason == Some(end.as_str()))
        .unwrap_or(PairingPanelEnd::Closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While the PC is not clean, nothing of the code goes to the window: not its digits, nor its
    /// ceiling, nor its link. Clean, the same code does.
    #[test]
    fn nothing_of_the_code_is_shown_while_not_clean() {
        let state = AgentState {
            pairing_panel: crate::pairing::PairingPanel::Open,
            pairing_code: Some("482913".into()),
            pairing_expires_at: Some(1),
            pairing_link: Some(crate::qr::LinkTarget {
                bot_username: "afklink_bot".into(),
                short_name: "app".into(),
                bot_from: crate::qr::LinkSource::Server,
                short_name_from: crate::qr::LinkSource::Server,
            }),
            ..AgentState::default()
        };
        for clean in [true, false, true] {
            let shown = Shown::of(&state, clean);
            assert_eq!(shown.panel, "open");
            assert_eq!(shown.code.as_deref(), clean.then_some("482913"));
            assert_eq!(shown.expires_at, clean.then_some(1));
            assert_eq!(
                shown.link.as_deref(),
                clean.then_some("https://t.me/afklink_bot/app?startapp=482913")
            );
        }
    }

    /// One end per opening: a retry starts none, a second close has none to give. Withheld when the
    /// PC was not clean at the button, or at any look.
    #[test]
    fn an_opening_is_counted_once() {
        use PairingPanelCode::{Visible, Withheld};
        let mut openings = Openings::default();
        assert!(openings.open(false));
        assert!(!openings.open(true), "a retry");
        assert_eq!(openings.close(), Some(Withheld), "no look");
        assert_eq!(openings.close(), None);

        openings.open(true);
        openings.look(true);
        assert_eq!(openings.close(), Some(Visible));

        openings.open(true);
        for (clean, changed) in [(false, true), (false, false), (true, true)] {
            assert_eq!(openings.look(clean), changed);
        }
        assert_eq!(openings.close(), Some(Withheld));
    }

    #[test]
    fn the_end_is_the_windows_word() {
        for end in PairingPanelEnd::ALL {
            assert_eq!(end_of(Some(end.as_str())), end);
        }
        assert_eq!(end_of(Some("something new")), PairingPanelEnd::Closed);
        assert_eq!(end_of(None), PairingPanelEnd::Closed);
    }
}
