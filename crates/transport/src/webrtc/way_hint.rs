//! What keeps this PC's connections from everybody, when that is plain: a VPN on it, or its network.
//!
//! Judged once a session, [`HINT_AFTER`] its first answer ([`PeerLoop::judge_hint`]). Every condition
//! rules out one way the fault could be the viewer's or ours; whatever is not certain says nothing.

use super::*;

/// From the first answer. By then the PC's own relay has had both its tries, fourteen seconds, and the
/// viewer still waits: its own limit is thirty.
pub(super) const HINT_AFTER: Duration = Duration::from_secs(15);
/// STUN servers that must be silent, so that one that is down blames nobody.
const SILENT_SERVERS: usize = 2;
/// The server pings every five seconds. Heard this lately, the PC's internet works, and only its ways
/// to the viewer do not.
const SERVER_HEARD: Duration = Duration::from_secs(10);
/// The routing table answers at once. It is asked off the loop all the same, for this long at most.
const ROUTE_LIMIT: Duration = Duration::from_secs(1);

/// Why nobody can reach this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayHint {
    /// What it sends goes into a tunnel.
    Vpn,
    /// It goes out by a real adapter: the network, a firewall or an antivirus.
    PcNetwork,
}

impl WayHint {
    /// The word on the wire (`session_end.detail.ended_detail`).
    pub fn as_str(self) -> &'static str {
        use afklink_protocol::metrics::ended_detail;
        match self {
            Self::Vpn => ended_detail::VPN,
            Self::PcNetwork => ended_detail::PC_NETWORK,
        }
    }
}

/// The adapter a route leaves by.
#[derive(Debug, Clone, Copy)]
pub(super) struct Adapter {
    /// `MIB_IF_ROW2::Type`, an IANA interface type.
    pub(super) kind: u32,
    /// `HardwareInterface`: the interface is for hardware.
    pub(super) hardware: bool,
    /// `ConnectorPresent`: it has a physical connector. For the log only.
    pub(super) connector: bool,
}

/// How the adapter towards an address is found; a test names its own.
pub(super) type RouteTo = fn(Ipv4Addr) -> Option<Adapter>;

/// Wintun, WireGuard, OpenVPN's tap and dco all call themselves virtual in their INF. PPP is a VPN as
/// well as a home line, and an adapter that is neither virtual nor hardware may be a bridge or a
/// virtual switch over the real one: no word for either.
pub(super) fn hint_by(adapter: Adapter) -> Option<WayHint> {
    const PPP: u32 = 23;
    const PROP_VIRTUAL: u32 = 53;
    const TUNNEL: u32 = 131;
    match adapter.kind {
        PROP_VIRTUAL | TUNNEL => Some(WayHint::Vpn),
        PPP => None,
        _ => adapter.hardware.then_some(WayHint::PcNetwork),
    }
}

/// The adapter Windows would send to `ip` by. Nothing is sent.
#[cfg(windows)]
pub(super) fn route_to(ip: Ipv4Addr) -> Option<Adapter> {
    use windows::Win32::NetworkManagement::IpHelper::{GetBestInterface, GetIfEntry2, MIB_IF_ROW2};
    let mut row = MIB_IF_ROW2::default();
    // An `IPAddr` holds the address in network byte order.
    let to = u32::from_ne_bytes(ip.octets());
    // SAFETY: the pointer is to a live u32 of ours, for the call only.
    let mut error = unsafe { GetBestInterface(to, &mut row.InterfaceIndex) };
    if error == 0 {
        // SAFETY: a live, zeroed row of ours that names its interface by the index alone.
        error = unsafe { GetIfEntry2(&mut row) }.0;
    }
    if error != 0 {
        tracing::debug!(error, "way hint: the route's adapter could not be read");
        return None;
    }
    Some(Adapter {
        kind: row.Type,
        // The first and the third of the bit fields.
        hardware: row.InterfaceAndOperStatusFlags._bitfield & 1 != 0,
        connector: row.InterfaceAndOperStatusFlags._bitfield & (1 << 2) != 0,
    })
}

#[cfg(not(windows))]
pub(super) fn route_to(_: Ipv4Addr) -> Option<Adapter> {
    None
}

impl PeerLoop {
    /// Whether this PC is what keeps the viewer out, once, when it is time. Not one datagram came on
    /// this socket from anybody, so nothing was on its way; two STUN servers or more were asked over
    /// and over and are silent; the PC's own relay, tried over TCP and TLS, never answered; and the
    /// server is heard all the while, for an internet gone as a whole may be back before the viewer
    /// gives up. Then the way towards that relay says which it is.
    pub(super) async fn judge_hint(&mut self, now: Instant) -> Option<WayHint> {
        self.hint_due.take_if(|at| *at <= now)?;
        if self.connected {
            return None;
        }
        if self.held_answer.is_some() {
            tracing::debug!("way hint: none, an ICE restart is being answered");
            return None;
        }
        // Its own schedule is longer than ours: gone means answered, or with nobody left to ask.
        let stun = self.srflx.as_ref().map(|late| &late.probe);
        let silent = stun.map_or(0, stun::Probe::silent);
        let heard = self.udp_heard;
        let unreached = self.ways.unreached;
        let server = self.server.as_ref();
        let server_silent = server.map(|link| now.saturating_duration_since(link.last_heard()));
        let online = server_silent.is_some_and(|silent| silent <= SERVER_HEARD);
        let adapter = match unreached.filter(|_| silent >= SILENT_SERVERS && !heard && online) {
            Some(ip) => adapter_to(self.route_to, ip).await,
            None => None,
        };
        let hint = adapter.and_then(hint_by);
        tracing::info!(
            elapsed_ms = self.start.elapsed().as_millis() as u64,
            udp_heard = heard,
            stun_silent = silent,
            stun = %stun.map_or_else(|| "over".into(), stun::Probe::describe),
            relay_unreached = unreached.is_some(),
            server_silent_ms = server_silent.map(|d| d.as_millis() as u64),
            adapter_kind = adapter.map(|a| a.kind),
            hardware_interface = adapter.map(|a| a.hardware),
            connector_present = adapter.map(|a| a.connector),
            hint = hint.map_or("-", WayHint::as_str),
            "way hint: not connected yet; whether this PC's VPN or network is why (a hint ends the \
             session with that word)"
        );
        hint
    }
}

async fn adapter_to(route_to: RouteTo, ip: Ipv4Addr) -> Option<Adapter> {
    let asked = tokio::task::spawn_blocking(move || route_to(ip));
    let read = tokio::time::timeout(ROUTE_LIMIT, asked).await;
    let Ok(Ok(adapter)) = read else {
        tracing::warn!(?read, limit = ?ROUTE_LIMIT, "way hint: the route was not read");
        return None;
    };
    adapter
}
