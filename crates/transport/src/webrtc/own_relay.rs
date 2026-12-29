//! The peer's second way: a relay of the PC's own (`crate::relay`), over TCP or TLS, for a PC whose
//! UDP does not reach the viewer.
//!
//! The direct way starts alone. At a deadline ([`Ways::due`]) the relay is opened beside it, and its
//! candidate trickled; from then both are open to the viewer, and the first to connect wins. A relay
//! that did not open is tried once more, [`OPEN_LIMIT`] after the first try began. The loser's socket
//! and candidate go at once. A direct way that is silent while the viewer is heard through the relay is
//! withdrawn before that: str0m prefers it, and would send DTLS into it.
//!
//! [`PeerLoop::judge_ways`] is the one place that decides any of this. What the viewer's ICE says of
//! itself, `failed` included, is not asked: a late candidate brings it back.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicBool;

use afklink_protocol::PcRelay;
use str0m::net::Transmit;

use super::*;
use crate::relay::{Datagram, Relay, RelayEnd, OPEN_LIMIT};

/// From our first answer to the relay, with no ICE.
pub(super) const NO_ICE: Duration = Duration::from_secs(4);
/// From ICE to the relay, with not one DTLS packet of the viewer's by the direct way.
const NO_DTLS: Duration = Duration::from_millis(1_500);
/// From the viewer's first check through the relay to the end of a direct way without its DTLS.
const NO_DIRECT_DTLS: Duration = Duration::from_secs(1);

#[derive(Default)]
enum Own {
    /// None was named, or its part is over.
    #[default]
    Off,
    /// The direct way has until the deadline.
    Waiting(Try),
    /// At most [`OPEN_LIMIT`].
    Opening(Pin<Box<dyn Future<Output = Opened> + Send>>),
    /// Offered to the viewer.
    Open(Offered),
}

/// One of the two tries to open the relay.
pub(super) struct Try {
    named: PcRelay,
    /// 1 or 2.
    attempt: u8,
    /// When the first one began.
    began: Option<Instant>,
    /// The relay answered something, in this try or the one before.
    answered: Arc<AtomicBool>,
}

/// The relay, and the try that has ended.
type Opened = (Result<Relay>, Try);

struct Offered {
    relay: Relay,
    candidate: Candidate,
    /// When ICE came up, if it had before the offer: by the direct way then.
    direct_ice: Option<Instant>,
    /// When the viewer's first check in this ICE generation came through it.
    heard: Option<Instant>,
}

/// What the relay has for the loop.
pub(super) enum FromRelay {
    Opened(Opened),
    Came(Result<Datagram, RelayEnd>),
}

/// The ways to the viewer, the direct one and the PC's own relay.
#[derive(Default)]
pub(super) struct Ways {
    own: Own,
    /// The first m-line, which the relay's candidate names.
    mid: Option<String>,
    /// The relayed address once offered: str0m's source for what goes there, also after its end.
    pub(super) relayed: Option<SocketAddr>,
    /// An ICE restart came: when ICE first came up says nothing of the way there is now.
    restarted: bool,
    /// The viewer's DTLS came by the direct way, from an address its checks had come from.
    pub(super) direct_dtls: bool,
    /// The direct candidates are withdrawn: nothing may bring one back.
    pub(super) direct_withdrawn: bool,
    /// The relay was tried, no try is going on, and nothing there answered in any: its address.
    pub(super) unreached: Option<Ipv4Addr>,
    /// The local address of str0m's last DTLS or media datagram.
    pub(super) sent_from: Option<SocketAddr>,
}

impl Ways {
    pub(super) fn new(named: Option<PcRelay>, mid: Option<String>) -> Self {
        let first = |named| Try {
            named,
            attempt: 1,
            began: None,
            answered: Arc::default(),
        };
        Self {
            own: named.map_or(Own::Off, |named| Own::Waiting(first(named))),
            mid,
            ..Self::default()
        }
    }

    pub(super) fn relay_open(&self) -> bool {
        matches!(self.own, Own::Open(_))
    }

    /// Whether `local`, a local address of str0m's, is the relay's.
    pub(super) fn is_relayed(&self, local: Option<SocketAddr>) -> bool {
        local.is_some() && local == self.relayed
    }

    /// Cancel-safe; never comes while there is no relay.
    pub(super) async fn next(&mut self) -> FromRelay {
        match &mut self.own {
            Own::Opening(opening) => FromRelay::Opened(opening.await),
            Own::Open(it) => FromRelay::Came(it.relay.recv().await),
            Own::Off | Own::Waiting(_) => std::future::pending().await,
        }
    }

    /// Our ICE credentials changed: `ufrag` is what the viewer's checks name from here.
    pub(super) fn new_generation(&mut self, ufrag: &str) {
        self.restarted = true;
        if let Own::Open(it) = &mut self.own {
            it.relay.set_ufrag(ufrag);
            it.heard = None;
        }
    }

    /// The next deadline and why: the relay's opening, or the direct way's withdrawal. `from` is our
    /// first answer, `ice` when ICE first came up.
    pub(super) fn due(
        &self,
        from: Instant,
        ice: Option<Instant>,
    ) -> Option<(Instant, &'static str)> {
        match &self.own {
            Own::Waiting(next) => Some(match (next.began, ice) {
                // From the first one's start: a relay that refused at once gets time to recover.
                (Some(began), _) => (began + OPEN_LIMIT, "second_try"),
                (None, Some(ice)) => (ice + NO_DTLS, "no_dtls"),
                (None, None) => (from + NO_ICE, "no_ice"),
            }),
            Own::Open(it) if !self.direct_dtls && !self.direct_withdrawn => {
                let heard = it.heard?;
                let silent = heard + NO_DIRECT_DTLS;
                // With direct ICE that long up already, the viewer's first check is enough.
                let ice = it.direct_ice.filter(|_| !self.restarted);
                let ice = ice.map(|ice| heard.max(ice + NO_DTLS));
                Some((ice.map_or(silent, |ice| ice.min(silent)), "no_direct_dtls"))
            }
            _ => None,
        }
    }
}

/// Close it behind the loop's back: the farewell may take half a second. What waited in it is dropped
/// here and now.
fn let_go(relay: Relay) {
    tokio::spawn(relay.close());
}

impl PeerLoop {
    fn elapsed_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    /// Open the relay, withdraw the direct way or name the winner, when it is time; every turn.
    /// `true` when str0m lost a candidate and wants its clock.
    pub(super) fn judge_ways(&mut self, now: Instant) -> bool {
        let elapsed_ms = self.elapsed_ms();
        // Connected while waiting is connected directly, whatever the path book had room for.
        let direct = self.ways.direct_dtls || self.connected;
        if direct && matches!(self.ways.own, Own::Waiting(_)) {
            self.ways.own = Own::Off;
            tracing::debug!(elapsed_ms, "own relay: not needed, DTLS came directly");
        }
        if self.connected {
            return self.settle_ways(elapsed_ms);
        }
        let due = self.ways.due(self.start, self.dtls.ice_connected_at());
        let Some((_, why)) = due.filter(|(at, _)| *at <= now) else {
            return false;
        };
        match std::mem::take(&mut self.ways.own) {
            Own::Waiting(mut this) => {
                let (attempt, id) = (this.attempt, &this.named.id);
                tracing::info!(elapsed_ms, attempt, why, %id, "own relay: opening");
                this.began.get_or_insert(now);
                // The hint does not go by the first try while the second is going on.
                self.ways.unreached = None;
                let opening = async move {
                    let (creds, ip) = (&this.named.creds, this.named.relay_ip);
                    let opened = Relay::open(creds, ip, &this.answered).await;
                    (opened, this)
                };
                self.ways.own = Own::Opening(Box::pin(opening));
                false
            }
            own => {
                self.ways.own = own;
                self.withdraw_direct(why);
                true
            }
        }
    }

    /// Connected: the way str0m sends by has won, the other goes.
    fn settle_ways(&mut self, elapsed_ms: u64) -> bool {
        match std::mem::take(&mut self.ways.own) {
            Own::Open(it) if self.ways.is_relayed(self.ways.sent_from) => {
                let (first, way) = (!matches!(self.socket, PeerSocket::Closed), it.relay.way);
                self.ways.own = Own::Open(it);
                if first {
                    tracing::info!(elapsed_ms, winner = "relay", ?way, "own relay: won");
                    self.withdraw_direct("relay_won");
                    self.socket = PeerSocket::Closed;
                }
                first
            }
            Own::Open(it) if !self.ways.direct_withdrawn => {
                tracing::info!(elapsed_ms, winner = "direct", "own relay: lost, closing it");
                self.rtc.direct_api().invalidate_candidate(&it.candidate);
                let_go(it.relay);
                true
            }
            // None. Or still opening: closed when it has opened. Or the direct way is withdrawn and str0m not
            // off it yet: the viewer's nomination takes it to the relay.
            own => {
                self.ways.own = own;
                false
            }
        }
    }

    /// Take the direct candidates from str0m, the ones found by STUN too, and stop looking for more.
    fn withdraw_direct(&mut self, why: &'static str) {
        if std::mem::replace(&mut self.ways.direct_withdrawn, true) {
            return;
        }
        let port = self.bound_port;
        let hosts = self.own_ips.iter();
        let hosts = hosts.filter_map(|ip| Candidate::host((*ip, port).into(), "udp").ok());
        let found = std::mem::take(&mut self.srflx_addrs);
        let found = found.iter();
        let found = found.filter_map(|at| srflx_candidate(*at, self.host_ip, port).ok());
        let all: Vec<Candidate> = hosts.chain(found).collect();
        let mut api = self.rtc.direct_api();
        let withdrawn = all.iter().filter(|c| api.invalidate_candidate(c)).count();
        let search_stopped = self.srflx.take().is_some();
        self.stun_servers.clear();
        tracing::info!(
            elapsed_ms = self.elapsed_ms(),
            why,
            withdrawn,
            search_stopped,
            "own relay: the direct candidates are withdrawn"
        );
    }

    /// The peer's end, when the relay's was that of the last way: no ICE restart opens another here,
    /// and a new session does. Only with the page in view, which then starts one by itself. A hidden
    /// page would find its session long over and an end card; kept, it fails to restart ICE once it is
    /// back, and starts the new session from that.
    pub(super) async fn take_from_relay(&mut self, from: FromRelay) -> Result<Option<PeerEnd>> {
        match from {
            FromRelay::Opened(opened) => self.offer_relay(opened).await,
            FromRelay::Came(Ok((datagram, source))) => {
                let now = Instant::now();
                let answered = self.paths.has_our_answer(&datagram);
                let Own::Open(it) = &mut self.ways.own else {
                    return Ok(None);
                };
                let destination = it.relay.address();
                if answered && it.heard.is_none() {
                    it.heard = Some(now);
                    let elapsed_ms = self.elapsed_ms();
                    tracing::info!(elapsed_ms, %source, "own relay: the viewer's first check");
                }
                self.receive(source, destination, &datagram, now)?;
            }
            FromRelay::Came(Err(end)) => {
                let elapsed_ms = self.elapsed_ms();
                let last = matches!(self.socket, PeerSocket::Closed);
                let page_hidden = self.link.page_hidden();
                tracing::warn!(
                    elapsed_ms,
                    ?end,
                    last,
                    page_hidden,
                    "own relay: ended, this way is lost (the last one ends the peer, unless the \
                     page is hidden)"
                );
                if let Own::Open(it) = std::mem::take(&mut self.ways.own) {
                    self.rtc.direct_api().invalidate_candidate(&it.candidate);
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
                if last && !page_hidden {
                    return Ok(Some(PeerEnd::IceTimeout));
                }
            }
        }
        Ok(None)
    }

    /// The opening came to its end: offer the relay to the viewer, unless it is too late for it. Not
    /// opened the first time, it gets its second try.
    async fn offer_relay(&mut self, (opened, this): Opened) {
        self.ways.own = Own::Off;
        let silent = !this.answered.load(Ordering::Relaxed);
        self.ways.unreached = silent.then_some(this.named.relay_ip);
        let (elapsed_ms, attempt) = (self.elapsed_ms(), this.attempt);
        let relay = match opened {
            Ok(relay) => relay,
            Err(e) => {
                tracing::warn!(elapsed_ms, attempt, "own relay: not opened: {e:#}");
                if attempt == 1 {
                    self.ways.own = Own::Waiting(Try { attempt: 2, ..this });
                }
                return;
            }
        };
        let (address, way, connected) = (relay.address(), relay.way, self.connected);
        relay.set_ufrag(&self.rtc.direct_api().local_ice_credentials().ufrag);
        let candidate = Candidate::relayed(address, address, "udp").ok();
        let added = candidate
            .filter(|_| !connected)
            .and_then(|c| self.rtc.add_local_candidate(c).cloned());
        let Some(candidate) = added else {
            // Too late for it, or str0m has refused the candidate.
            tracing::info!(
                elapsed_ms,
                connected,
                "own relay: open, not offered, closed"
            );
            return let_go(relay);
        };
        // First: the candidate names that answer's ufrag, and is what the answer waited for.
        self.release_held_answer("relay_opened").await;
        tracing::info!(elapsed_ms, attempt, %address, ?way, "own relay: open and offered");
        let ice = trickled(&candidate, self.ways.mid.clone());
        self.ways.relayed = Some(address);
        self.ways.own = Own::Open(Offered {
            relay,
            candidate,
            direct_ice: self.dtls.ice_connected_at(),
            heard: None,
        });
        let told = self.events.send(PeerEvent::LocalCandidate(ice)).await;
        if told.is_err() {
            tracing::debug!("the orchestrator is gone; the relay's candidate not trickled");
        }
    }

    /// One of str0m's datagrams from the relayed address. One not taken is a lost one: str0m and
    /// the viewer's reports see it, the client counts it, and nothing else is told.
    pub(super) fn send_by_relay(&mut self, t: &Transmit, kind: Kind) {
        let Own::Open(it) = &self.ways.own else {
            return tracing::trace!("own relay: not sent, it has ended");
        };
        let way = it.relay.way;
        match it.relay.send(&t.contents, t.destination) {
            Ok(()) => {
                let relay = self.is_relay_destination(t.destination);
                self.socket_bytes.note(t.contents.len(), relay);
                if kind == Kind::Rtp && self.last_frame_written.is_some() {
                    self.socket_bytes.picture_by_pc_relay(way);
                }
            }
            Err(why) => tracing::trace!(?why, "own relay: a datagram not taken"),
        }
    }

    /// The peer has ended, whoever ended it: nothing of the relay outlives it but its farewell.
    pub(super) fn end_ways(&mut self) {
        let own = std::mem::take(&mut self.ways.own);
        if self.ways.relayed.is_some() || !matches!(own, Own::Off) {
            let (elapsed_ms, open) = (self.elapsed_ms(), matches!(own, Own::Open(_)));
            tracing::info!(elapsed_ms, open, "own relay: the session ended");
        }
        // An opening is dropped unfinished: its connections close with it.
        if let Own::Open(it) = own {
            let_go(it.relay);
        }
    }
}
