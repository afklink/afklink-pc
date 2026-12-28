//! «Сбросить доступ к этому ПК»: everybody unbound by one press at the PC. The PC stays the same
//! (device id, key, name, settings, the trusted devices' switch); who is bound is the server's to
//! say, which devices are trusted is the PC's, and each clears its own.
//!
//! The order: new sessions are refused and every session ends; the trusted devices are cleared;
//! only once that is on disk the people who see the whole screen are taken off their list and
//! `access_reset` goes to the server. The PC first, since the server's
//! word never removes an owner's key. Whether it worked is the server's list: `access_reset_done`
//! with `ok`, or the next `agent_ready` — after a refusal or [`WAIT`] without an answer the
//! connection is made again for it. The request is never repeated and never held offline
//! (`crate::relay::class`), so a late one cannot unbind a new owner. All of it is memory only.

use super::*;
use crate::offload::{run_bounded, Bounded};
use crate::trusted::TrustedError::{self, NewerVersion, Refused};
use crate::trusted::TrustedReply;

/// How long the trusted list's write, and then the server's answer, are waited for.
const WAIT: Duration = Duration::from_secs(10);

/// How long the question waits for the input driver to drop what it queued.
const DROP_WAIT: Duration = Duration::from_secs(2);

/// How the access reset stands, for the window ([`AgentState::access_reset`]): its word in the wire
/// form, `busy`, `failed`, `half`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessReset {
    /// Going on: new sessions are refused.
    Busy,
    /// Nothing was sent: no connection, or the trusted devices could not be saved.
    Failed,
    /// The trusted devices are cleared, but the server's list still names people.
    Half,
}

/// The reset going on.
pub(super) struct Run {
    /// The trusted list's answer; `None` once `access_reset` is sent.
    pub(super) written: Option<oneshot::Receiver<TrustedReply>>,
    /// The end of [`WAIT`].
    pub(super) until: Instant,
}

impl Run {
    fn new(written: Option<oneshot::Receiver<TrustedReply>>) -> Self {
        let until = Instant::now() + WAIT;
        Self { written, until }
    }
}

impl AgentControl {
    /// Open the window's question before the reset: every session's input stops, then what the
    /// injector queued before that is dropped and what it holds let go, on a thread of its own; `Ok`
    /// only once both hold, so the page draws the question after it. `Err("busy")`: no question, the
    /// driver did not answer within [`DROP_WAIT`].
    pub async fn open_reset_question(&self) -> Result<(), &'static str> {
        self.trust_windows.open_question();
        let injector = self.injector.clone();
        let drop_all = move || injector.release_all();
        let dropped = run_bounded("reset-question", "-", DROP_WAIT, drop_all, |()| {}).await;
        if !matches!(dropped, Bounded::Done(())) {
            tracing::warn!(why = %dropped.why_not(), "access reset: input not dropped: no question");
            self.close_reset_question();
            return Err("busy");
        }
        Ok(())
    }

    /// The question ended in any way: sessions' input goes again. Whether it was open.
    pub fn close_reset_question(&self) -> bool {
        self.trust_windows.close_question()
    }

    /// «Сбросить» pressed: refused (`false`) unless its question is open and the PC is connected (a
    /// press never waits for a connection). It ends the question; how the reset goes is
    /// [`AgentState::access_reset`].
    pub fn reset_access(&self) -> bool {
        let asked = self.close_reset_question();
        let online = lock(&self.state).connected;
        let told = asked && online && self.commands.send(AgentCommand::ResetAccess).is_ok();
        tracing::info!(asked, online, told, "access reset: pressed in the window");
        told
    }
}

impl Agent {
    /// The press. Without a connection nothing is wiped or sent.
    pub(super) fn reset_access(&mut self, outgoing: &mpsc::UnboundedSender<AgentToServer>) {
        if self.reset.is_some() {
            tracing::debug!("access reset: one is going on already; the press changes nothing");
            return;
        }
        if !lock(&self.state).connected {
            self.reset_over(Some(AccessReset::Failed), "no connection: nothing wiped");
            return;
        }
        tracing::warn!("ACCESS RESET: every session ends, the trusted devices are cleared");
        lock(&self.state).access_reset = Some(AccessReset::Busy);
        let (reply, written) = oneshot::channel();
        self.reset = Some(Run::new(Some(written)));
        self.end_sessions(outgoing);
        self.trusted.reset_access(reply);
    }

    /// The reset's next step, if it is due: at every turn of the serving loop, which the pairing
    /// tick keeps under half a second. True: the connection is to be made again, for its
    /// `agent_ready`.
    pub(super) fn reset_turn(&mut self, outgoing: &mpsc::UnboundedSender<AgentToServer>) -> bool {
        let Some(run) = &mut self.reset else {
            return false;
        };
        let late = Instant::now() >= run.until;
        let Some(written) = &mut run.written else {
            if late {
                tracing::warn!("access reset: no yes from the server; connecting again");
            }
            return late;
        };
        let answer = match written.try_recv() {
            Err(oneshot::error::TryRecvError::Empty) if !late => return false,
            answer => answer.unwrap_or(Err(TrustedError::WriteFailed)),
        };
        // A list that cannot be reset (none here, unreadable, a newer version's) lets nobody in by
        // a key and keeps its own repair: the server's part goes on.
        let kept = matches!(answer, Err(Refused | NewerVersion))
            && self.trusted.store().is_none_or(|s| s.is_damaged());
        if let Some(e) = answer.err().filter(|_| !kept) {
            tracing::warn!(late, "access reset: trusted devices not saved ({e})");
            self.reset_over(Some(AccessReset::Failed), "nothing sent");
            return false;
        }
        tracing::info!(
            kept,
            "access reset: trusted devices cleared (`kept`: no list that can be); asking the server"
        );
        // Whoever is bound again starts with the games only; the owner's own switch is his role's.
        // In force before the request goes, whoever holds the config; its list may follow later.
        self.drop_whole_screen(|_| true, "the access reset at the PC");
        self.reset = Some(Run::new(None));
        send_to_backend(outgoing, AgentToServer::AccessReset {});
        false
    }

    /// `access_reset_done`. A no is not the end: the server's list says how it stands.
    pub(super) fn reset_answered(
        &mut self,
        ok: bool,
        outgoing: &mpsc::UnboundedSender<AgentToServer>,
    ) {
        let Some(run) = self.reset.as_mut().filter(|r| r.written.is_none()) else {
            tracing::warn!(ok, "access_reset_done nothing waits for: ignored");
            return;
        };
        tracing::info!(ok, "access reset: the server answered");
        run.until = Instant::now();
        if ok {
            // The server's list as it stands now: nobody.
            let _ = self.take_agent_ready(&[], outgoing);
        }
    }

    /// The reset is over (`outcome`: what the window is left with); sessions are accepted again.
    pub(super) fn reset_over(&mut self, outcome: Option<AccessReset>, why: &str) {
        tracing::info!(?outcome, why, "access reset: over");
        self.reset = None;
        lock(&self.state).access_reset = outcome;
    }
}
