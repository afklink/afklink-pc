//! The PC's own relay: a small TURN client (RFC 8656) over TCP or TLS, for a PC whose UDP does not
//! get out. TCP or TLS to the relay, UDP beyond it; RFC 6062 is not used.
//!
//! ## One stream, one task
//!
//! [`Relay`] owns one tokio task that runs a reader and a writer side by side; the first of them to
//! fail ends the relay, and [`Relay::recv`] says why. Everything they share is [`State`], behind a
//! std mutex that is never held across an await. [`Relay::send`] only queues, so the peer loop
//! waits neither for the network nor for an answer of the relay. The TLS handshake runs on a thread of
//! the blocking pool: the system may look up a certificate chain inside one poll.
//!
//! ## Two lanes
//!
//! Requests to the relay, STUN and DTLS go ahead of RTP. The RTP lane is bounded by bytes and by
//! age: over TCP a lost packet turns into delay, and an old picture is worth less than none.
//!
//! ## Requests
//!
//! Each is matched to its answer by transaction id and has its own deadline; nothing waits for it.
//! A new peer's first packet follows its CreatePermission at once: the relay reads the stream in
//! order. A channel is bound when something other than STUN goes to the peer; until the relay has
//! confirmed it, data travels in Send indications.
//!
//! ## What the network can do
//!
//! Only broken framing of the relay itself ends the connection. What a stranger can cause through
//! the relay is dropped and counted ([`Counts`]). No length read from the stream sizes a buffer: a
//! frame over [`MAX_FRAME`] is skipped as it arrives.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use afklink_protocol::metrics::PcRelayWay;
use afklink_protocol::TurnCreds;
use anyhow::{bail, ensure, Context, Result};
use md5::{Digest, Md5};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, Notify};
use tokio::time::{sleep_until, timeout, Instant};

use crate::paths::{peek_stun, Kind, StunClass, STUN_MAGIC};
use crate::signaling::{shake_hands, Stream};
use crate::stun::random_txid;

const ALLOCATE: u16 = 0x003;
const REFRESH: u16 = 0x004;
const SEND_INDICATION: u16 = 0x016;
const DATA_INDICATION: u16 = 0x017;
const CREATE_PERMISSION: u16 = 0x008;
const CHANNEL_BIND: u16 = 0x009;
/// The two class bits of a message type: neither for a request, one for a success, both for an error.
const CLASS: u16 = 0x110;
const SUCCESS: u16 = 0x100;
const ERROR: u16 = 0x110;

const USERNAME: u16 = 0x0006;
const MESSAGE_INTEGRITY: u16 = 0x0008;
const ERROR_CODE: u16 = 0x0009;
const CHANNEL_NUMBER: u16 = 0x000c;
const LIFETIME: u16 = 0x000d;
const XOR_PEER_ADDRESS: u16 = 0x0012;
const DATA: u16 = 0x0013;
const REALM: u16 = 0x0014;
const NONCE: u16 = 0x0015;
const XOR_RELAYED_ADDRESS: u16 = 0x0016;
const REQUESTED_TRANSPORT: u16 = 0x0019;

/// The whole opening, both addresses together.
pub(crate) const OPEN_LIMIT: Duration = Duration::from_secs(5);
/// One request to its answer.
const REQUEST_LIMIT: Duration = Duration::from_secs(10);
/// One frame into the socket.
const WRITE_LIMIT: Duration = Duration::from_secs(5);
/// The farewell: giving the allocation back.
const CLOSE_LIMIT: Duration = Duration::from_millis(500);
/// Between two refreshes of one peer. A permission lives 5 min, a channel 10.
const PEER_REFRESH: Duration = Duration::from_secs(240);
/// The shortest time between two refreshes of the allocation, whatever lifetime the relay names, and
/// from a failed request about a peer to the next one.
const REFRESH_FLOOR: Duration = Duration::from_secs(60);

/// The longest datagram sent. The peer loop's are under a path MTU.
const MAX_DATAGRAM: usize = 2048;
/// The longest frame taken from the relay.
const MAX_FRAME: usize = 4096;
/// The first channel; a peer's is this plus its place in [`State::peers`].
const FIRST_CHANNEL: u16 = 0x4000;
/// Viewer addresses in use at once. Past it a new one takes the place of one without a channel.
const MAX_PEERS: usize = 16;
/// Room for RTP waiting to be written: half a second at 3 Mbit/s.
const VIDEO_BYTES: usize = 200_000;
const VIDEO_AGE: Duration = Duration::from_millis(500);
/// Room for STUN and DTLS. Requests to the relay always fit: at most two per peer and one of the
/// allocation are out at a time, and no place in [`State::peers`] is reused while the lane is full.
const URGENT_BYTES: usize = 64 * 1024;
/// Datagrams waiting for the peer loop; past it they are dropped, as a full UDP socket would.
const INBOUND: usize = 256;
/// The kernel's share of what waits to be sent. Left to the system it grows to megabytes, and a
/// packet that is in there can be neither overtaken nor dropped.
const SOCKET_BYTES: u32 = 128 * 1024;

/// What a peer sent, and the peer.
pub(crate) type Datagram = (Vec<u8>, SocketAddr);

/// Runs until the relay is dead.
type Never = Result<Infallible, RelayEnd>;

/// Why the relay is dead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{self:?}")]
pub(crate) enum RelayEnd {
    /// By us.
    Closed,
    /// By the relay.
    Gone,
    Io(io::ErrorKind),
    /// A write did not finish in [`WRITE_LIMIT`].
    Stuck,
    /// The relay's framing makes no sense.
    Broken(&'static str),
    /// The allocation was refused, not refreshed, or is not there: the relay's error code.
    Refused(u16),
    /// No answer about the allocation in [`REQUEST_LIMIT`].
    Silent,
    /// The allocation was granted on terms we do not take.
    Terms(&'static str),
}

/// Why a datagram was not queued. The caller treats it as a lost one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unsent {
    /// Private, IPv6, or the relay itself: never asked for.
    NotPublic,
    /// The relay answered 403 for this address.
    Refused,
    TooManyPeers,
    TooLong,
    Full,
    Ended,
}

/// An open allocation. Dropping it closes the connection, and the relay frees the allocation then;
/// [`Self::close`] gives it back first.
pub(crate) struct Relay {
    shared: Arc<Shared>,
    inbound: mpsc::Receiver<Datagram>,
    address: SocketAddr,
    /// How the relay is reached.
    pub(crate) way: PcRelayWay,
    task: tokio::task::AbortHandle,
}

impl Relay {
    /// Open an allocation by the first of (at most two) addresses that gives one, both tried at
    /// once, in [`OPEN_LIMIT`]. The addresses are `turn:host:port?transport=tcp` and
    /// `turns:host:port?transport=tcp`. The connection goes to `relay_ip`, which the relay must hand
    /// out too; the host is only the name on its certificate. Safe to drop unfinished. `answered` is
    /// set once a relay has answered a request, refusals included.
    pub(crate) async fn open(
        creds: &TurnCreds,
        relay_ip: Ipv4Addr,
        answered: &Arc<AtomicBool>,
    ) -> Result<Self> {
        ensure!(!creds.urls.is_empty(), "the relay has no address");
        let started = Instant::now();
        let ways = creds.urls.iter().take(2).map(|url| {
            Box::pin(async move {
                let opened = async {
                    let stream = dial(url, relay_ip).await?;
                    let mut relay =
                        Self::allocate(stream, creds, relay_ip, answered.clone()).await?;
                    if url.starts_with("turns:") {
                        relay.way = PcRelayWay::Tls;
                    }
                    anyhow::Ok(relay)
                }
                .await;
                let elapsed_ms = started.elapsed().as_millis() as u64;
                match &opened {
                    Ok(it) => tracing::info!(url, relayed = %it.address, elapsed_ms, "relay: open"),
                    Err(e) => tracing::debug!(url, elapsed_ms, "relay: an address failed: {e:#}"),
                }
                opened
            })
        });
        match timeout(OPEN_LIMIT, futures_util::future::select_ok(ways)).await {
            Ok(first) => Ok(first?.0),
            Err(_) => {
                tracing::debug!(?creds, limit = ?OPEN_LIMIT, "relay: not open in time; giving it up");
                bail!("the relay did not open in time")
            }
        }
    }

    /// Start the task on a fresh stream and wait for the allocation. The caller bounds it.
    async fn allocate<S>(
        stream: S,
        creds: &TurnCreds,
        relay_ip: Ipv4Addr,
        answered: Arc<AtomicBool>,
    ) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        let now = Instant::now();
        let mut state = State {
            auth: Auth {
                username: creds.username.clone(),
                credential: creds.credential.clone(),
                ..Auth::default()
            },
            relay_ip,
            ufrag: Vec::new(),
            peers: Vec::new(),
            asked: Vec::new(),
            urgent: Lane::default(),
            video: Lane::default(),
            refresh_at: now + REFRESH_FLOOR,
            end: None,
            answered,
            counts: Counts::default(),
        };
        state.ask(What::Allocate, false, now);
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            kick: Notify::new(),
        });
        let (to_loop, inbound) = mpsc::channel(INBOUND);
        let (reader, writer) = tokio::io::split(stream);
        let task = tokio::spawn(run(shared.clone(), Incoming::new(reader), writer, to_loop));
        let mut relay = Self {
            shared,
            inbound,
            address: SocketAddrV4::new(relay_ip, 0).into(),
            way: PcRelayWay::Tcp,
            task: task.abort_handle(),
        };
        // The first thing that comes is the allocation's own address, with nothing in it.
        relay.address = relay.recv().await?.1;
        Ok(relay)
    }

    /// The relayed address: the candidate to offer, and str0m's local address for what comes here.
    pub(crate) fn address(&self) -> SocketAddr {
        self.address
    }

    /// Our ICE user fragment, now and after every ICE restart. Until it is set, nothing passes from
    /// a port we have not sent to.
    pub(crate) fn set_ufrag(&self, ufrag: &str) {
        self.shared.state().ufrag = ufrag.as_bytes().to_vec();
    }

    /// Queue one datagram for `to`. Never waits.
    pub(crate) fn send(&self, datagram: &[u8], to: SocketAddr) -> Result<(), Unsent> {
        let mut state = self.shared.state();
        let queued = state.send(datagram, to, Instant::now());
        state.counts.unsent += u64::from(queued.is_err());
        drop(state);
        self.shared.kick.notify_one();
        queued
    }

    /// The next datagram and the peer it came from, or why there will be none. Cancel-safe.
    pub(crate) async fn recv(&mut self) -> Result<Datagram, RelayEnd> {
        match self.inbound.recv().await {
            Some(datagram) => Ok(datagram),
            None => Err(self.shared.state().end.unwrap_or(RelayEnd::Closed)),
        }
    }

    /// Drop what waits to be sent, before this returns. The future gives the allocation back (a Refresh
    /// with lifetime 0) and closes, in [`CLOSE_LIMIT`] at most.
    pub(crate) fn close(mut self) -> impl Future<Output = ()> + Send {
        self.shared.state().release(Instant::now());
        self.shared.kick.notify_one();
        async move {
            let ended = async { while self.recv().await.is_ok() {} };
            if timeout(CLOSE_LIMIT, ended).await.is_err() {
                tracing::debug!(counts = ?self.shared.state().counts, "relay: no answer to the farewell");
            }
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        let state = self.shared.state();
        if state.end.is_none() {
            tracing::debug!(counts = ?state.counts, "relay: dropped");
        }
    }
}

/// Whether the connection is TLS, and the host and port of a relay address over TCP.
fn target(url: &str) -> Option<(bool, &str, u16)> {
    let (scheme, rest) = url.split_once(':')?;
    let (host, port) = rest.strip_suffix("?transport=tcp")?.rsplit_once(':')?;
    let tls = scheme == "turns";
    ((tls || scheme == "turn") && !host.is_empty()).then_some((tls, host, port.parse().ok()?))
}

/// TCP to `relay_ip`, and TLS as the system does it, the certificate checked for the url's host. No
/// name is looked up. The caller bounds it.
async fn dial(url: &str, relay_ip: Ipv4Addr) -> Result<Stream> {
    let (tls, host, port) = target(url).context("not a TCP or TLS relay address")?;
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.set_send_buffer_size(SOCKET_BYTES)?;
    let relay = (relay_ip, port).into();
    let tcp = socket.connect(relay).await.context("TCP")?;
    tcp.set_nodelay(true)?;
    if !tls {
        return Ok(Stream::Plain(tcp));
    }
    shake_hands(host.to_string(), tcp).await.context("TLS")
}

struct Shared {
    state: Mutex<State>,
    /// Something was queued, or a deadline moved: the writer looks again.
    kick: Notify,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The relay's task. `to_loop` goes last, so that whoever finds it closed finds the reason too.
async fn run<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    shared: Arc<Shared>,
    incoming: Incoming<R>,
    writer: W,
    to_loop: mpsc::Sender<Datagram>,
) {
    let Err(end) = tokio::select! {
        end = read(&shared, incoming, &to_loop) => end,
        end = write(&shared, writer) => end,
    };
    let mut state = shared.state();
    let end = *state.end.get_or_insert(end);
    if end == RelayEnd::Closed {
        tracing::debug!(counts = ?state.counts, "relay: closed");
    } else {
        tracing::warn!(?end, counts = ?state.counts, "relay: dead");
    }
}

async fn read<R: AsyncRead + Unpin>(
    shared: &Shared,
    mut incoming: Incoming<R>,
    to_loop: &mpsc::Sender<Datagram>,
) -> Never {
    loop {
        let frame = incoming.next().await?;
        let mut state = shared.state();
        match state.take(frame, Instant::now())? {
            Some(d) => state.counts.loop_behind += u64::from(to_loop.try_send(d).is_err()),
            None => shared.kick.notify_one(),
        }
        state.counts.oversized = incoming.frames.oversized;
    }
}

async fn write<W: AsyncWrite + Unpin>(shared: &Shared, mut writer: W) -> Never {
    loop {
        let (frame, wake) = {
            let mut state = shared.state();
            state.tick(Instant::now())?;
            let frame = state.urgent.pop().or_else(|| state.video.pop());
            (frame, state.wake())
        };
        let Some(frame) = frame else {
            tokio::select! {
                () = shared.kick.notified() => {}
                () = sleep_until(wake) => {}
            }
            continue;
        };
        let written = async {
            writer.write_all(&frame).await?;
            writer.flush().await
        };
        let written = timeout(WRITE_LIMIT, written).await;
        let written = written.map_err(|_| RelayEnd::Stuck)?;
        written.map_err(|e| RelayEnd::Io(e.kind()))?;
    }
}

/// Frames waiting to be written, and since when.
#[derive(Default)]
struct Lane {
    frames: VecDeque<(Instant, Vec<u8>)>,
    bytes: usize,
}

impl Lane {
    fn push(&mut self, frame: Vec<u8>, now: Instant) {
        self.bytes += frame.len();
        self.frames.push_back((now, frame));
    }

    fn pop(&mut self) -> Option<Vec<u8>> {
        let (_, frame) = self.frames.pop_front()?;
        self.bytes -= frame.len();
        Some(frame)
    }

    /// Drop what has waited longer than [`VIDEO_AGE`]; how many frames that was.
    fn expire(&mut self, now: Instant) -> u64 {
        let old = |(since, _): &(Instant, Vec<u8>)| now - *since > VIDEO_AGE;
        let count = self.frames.partition_point(old);
        (0..count).for_each(|_| drop(self.pop()));
        count as u64
    }
}

/// What a request is for; a peer by its place in [`State::peers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    Allocate,
    Refresh,
    Release,
    Permission(usize),
    Bind(usize),
}

struct Asked {
    id: [u8; 12],
    what: What,
    until: Instant,
    /// It is the one repeat a stale nonce gets.
    renewed: bool,
}

struct Peer {
    addr: SocketAddrV4,
    /// The relay answered 403: nothing goes to this IP address again.
    refused: bool,
    bind_asked: bool,
    bound: bool,
    refresh_at: Instant,
}

/// What was dropped over the relay's life.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Counts {
    /// RTP that waited longer than [`VIDEO_AGE`].
    old: u64,
    /// What [`Relay::send`] did not queue, for whatever reason; `full` is one of them.
    unsent: u64,
    /// STUN, DTLS or RTP that found its lane full.
    full: u64,
    /// Peers whose place another address took.
    reused: u64,
    unknown_channel: u64,
    /// From an address or port we have not sent to, and not a check with our ufrag.
    stranger: u64,
    /// Requests, answers to nothing we asked, unknown methods, answers without a valid signature.
    unmatched: u64,
    oversized: u64,
    /// The peer loop did not take them in time.
    loop_behind: u64,
}

struct State {
    auth: Auth,
    relay_ip: Ipv4Addr,
    ufrag: Vec<u8>,
    peers: Vec<Peer>,
    asked: Vec<Asked>,
    urgent: Lane,
    video: Lane,
    refresh_at: Instant,
    end: Option<RelayEnd>,
    /// See [`Relay::open`].
    answered: Arc<AtomicBool>,
    counts: Counts,
}

impl State {
    fn send(&mut self, datagram: &[u8], to: SocketAddr, now: Instant) -> Result<(), Unsent> {
        if self.end.is_some() {
            return Err(Unsent::Ended);
        }
        if datagram.len() > MAX_DATAGRAM {
            return Err(Unsent::TooLong);
        }
        let kind = Kind::of(datagram);
        let i = self.peer(to, now)?;
        let peer = &mut self.peers[i];
        let frame = if peer.bound {
            channel_data(channel(i), datagram)
        } else {
            let to = xor_address(peer.addr);
            let attrs: [(u16, &[u8]); 2] = [(XOR_PEER_ADDRESS, &to), (DATA, datagram)];
            message(SEND_INDICATION, &random_txid(i), &attrs, None)
        };
        if kind != Kind::Stun && !std::mem::replace(&mut peer.bind_asked, true) {
            self.ask(What::Bind(i), false, now);
        }
        // Here too: a writer stuck in one frame does not tick, and old frames would keep the room.
        self.counts.old += self.video.expire(now);
        let (lane, room) = match kind {
            Kind::Rtp => (&mut self.video, VIDEO_BYTES),
            _ => (&mut self.urgent, URGENT_BYTES),
        };
        if lane.bytes + frame.len() > room {
            self.counts.full += 1;
            return Err(Unsent::Full);
        }
        lane.push(frame, now);
        Ok(())
    }

    /// The peer at `to`; a new one is asked a permission for.
    fn peer(&mut self, to: SocketAddr, now: Instant) -> Result<usize, Unsent> {
        let addr = match to {
            SocketAddr::V4(to) if public(*to.ip()) && *to.ip() != self.relay_ip => to,
            _ => return Err(Unsent::NotPublic),
        };
        if self.refuses(*addr.ip()) {
            return Err(Unsent::Refused);
        }
        if let Some(i) = self.peers.iter().position(|p| p.addr == addr) {
            return Ok(i);
        }
        let n = self.peers.len();
        let free = (n < MAX_PEERS).then_some(n).or_else(|| self.spare());
        let i = free.ok_or(Unsent::TooManyPeers)?;
        // An answer about the address that was here must not reach the new one.
        self.asked.retain(|a| a.what != What::Permission(i));
        let new = Peer {
            addr,
            refused: false,
            bind_asked: false,
            bound: false,
            refresh_at: now + PEER_REFRESH,
        };
        self.peers.splice(i..n.min(i + 1), [new]);
        if i == n {
            tracing::debug!(peer = %addr, i, "relay: a new peer");
        } else {
            self.counts.reused += 1;
        }
        self.ask(What::Permission(i), false, now);
        Ok(i)
    }

    /// The place to reuse: of those that never asked for a channel, the one asked about longest ago.
    /// A channel's number stays with its peer, and a refusal is kept.
    fn spare(&self) -> Option<usize> {
        let idle = |i: &usize| !self.peers[*i].bind_asked && !self.peers[*i].refused;
        let room = self.urgent.bytes < URGENT_BYTES;
        let places = (0..self.peers.len()).filter(|i| room && idle(i));
        places.min_by_key(|i| self.peers[*i].refresh_at)
    }

    fn refuses(&self, ip: Ipv4Addr) -> bool {
        self.peers.iter().any(|p| p.refused && *p.addr.ip() == ip)
    }

    fn ask(&mut self, what: What, renewed: bool, now: Instant) {
        let id = random_txid(self.asked.len());
        let (to, number);
        let (method, attrs): (u16, &[(u16, &[u8])]) = match what {
            // 17 is UDP.
            What::Allocate => (ALLOCATE, &[(REQUESTED_TRANSPORT, &[17, 0, 0, 0])]),
            What::Refresh => (REFRESH, &[]),
            What::Release => (REFRESH, &[(LIFETIME, &[0; 4])]),
            What::Permission(i) => {
                to = xor_address(self.peers[i].addr);
                (CREATE_PERMISSION, &[(XOR_PEER_ADDRESS, &to)])
            }
            What::Bind(i) => {
                to = xor_address(self.peers[i].addr);
                let [hi, lo] = channel(i).to_be_bytes();
                number = [hi, lo, 0, 0];
                (
                    CHANNEL_BIND,
                    &[(CHANNEL_NUMBER, &number), (XOR_PEER_ADDRESS, &to)],
                )
            }
        };
        let frame = message(method, &id, attrs, Some(&self.auth));
        self.urgent.push(frame, now);
        self.asked.push(Asked {
            id,
            what,
            until: now + REQUEST_LIMIT,
            renewed,
        });
    }

    /// Drop what waits, take no more, and give the allocation back. Nothing queued is worth sending: the
    /// peer says no goodbye of its own, and the viewer hears of the end from the server.
    fn release(&mut self, now: Instant) {
        self.end = Some(RelayEnd::Closed);
        (self.urgent, self.video) = (Lane::default(), Lane::default());
        self.asked.clear();
        self.peers.clear();
        self.refresh_at = now + REFRESH_FLOOR;
        self.ask(What::Release, false, now);
    }

    /// One frame of the relay: the datagram in it, if it carries one we take.
    fn take(&mut self, frame: &[u8], now: Instant) -> Result<Option<Datagram>, RelayEnd> {
        if let [hi @ 0x40..=0x4f, lo, a, b, rest @ ..] = frame {
            let i = usize::from(u16::from_be_bytes([*hi, *lo]) - FIRST_CHANNEL);
            let open = |p: &&Peer| p.bound && !self.refuses(*p.addr.ip());
            let peer = self.peers.get(i).filter(open);
            let data = rest.get(..usize::from(u16::from_be_bytes([*a, *b])));
            if let (Some(peer), Some(data)) = (peer, data) {
                return Ok(Some((data.to_vec(), peer.addr.into())));
            }
            self.counts.unknown_channel += 1;
            return Ok(None);
        }
        let m = Message::parse(frame).map_err(RelayEnd::Broken)?;
        if m.kind != DATA_INDICATION {
            return self.answered(&m, now);
        }
        if let (Some(from), Some(data)) = (m.peer, m.data) {
            if self.admits(from, data) {
                return Ok(Some((data.to_vec(), from.into())));
            }
        }
        self.counts.stranger += 1;
        Ok(None)
    }

    /// From a peer we have sent to, anything. From another port of its address (a viewer behind a
    /// symmetric NAT) only a check meant for us; str0m proves it and answers, and that makes it a peer.
    fn admits(&self, from: SocketAddrV4, data: &[u8]) -> bool {
        if self.refuses(*from.ip()) {
            return false;
        }
        let check = peek_stun(data);
        let ours = check.class == StunClass::Request
            && !self.ufrag.is_empty()
            && check.recipient_ufrag == Some(&self.ufrag[..]);
        let known = |p: &Peer| p.addr == from || (ours && p.addr.ip() == from.ip());
        self.peers.iter().any(known)
    }

    /// An answer; the allocation's address when that is what it grants.
    fn answered(&mut self, m: &Message<'_>, now: Instant) -> Result<Option<Datagram>, RelayEnd> {
        let class = m.kind & CLASS;
        let found = self.asked.iter().position(|a| a.id == m.id);
        let trusted = class == ERROR || (class == SUCCESS && m.vouched(&self.auth));
        let Some(i) = found.filter(|_| trusted) else {
            self.counts.unmatched += 1;
            return Ok(None);
        };
        self.answered.store(true, Ordering::Relaxed);
        let Asked { what, renewed, .. } = self.asked.swap_remove(i);
        let (error, lifetime_s) = (m.error, m.lifetime);
        if class == ERROR || !matches!(what, What::Permission(_)) {
            tracing::debug!(?what, error, lifetime_s, "relay: answered");
        }
        if class == ERROR {
            let code = m.error.unwrap_or(0);
            let first = code == 401 && self.auth.realm.is_empty();
            if first || (code == 438 && !renewed) {
                match self.auth.renew(m) {
                    Ok(()) => {
                        self.ask(what, !first, now);
                        return Ok(None);
                    }
                    Err(why) => tracing::debug!(why, "relay: not asking again"),
                }
            }
            return self.failed(what, Some(code), now).map(|()| None);
        }
        match what {
            What::Release => return Err(RelayEnd::Closed),
            What::Allocate | What::Refresh => {
                let lifetime = m.lifetime.filter(|s| *s > 0);
                let half = lifetime.ok_or(RelayEnd::Terms("no lifetime"))? / 2;
                self.refresh_at = now + REFRESH_FLOOR.max(Duration::from_secs(half.into()));
                if what == What::Allocate {
                    let at = m.relayed.filter(|at| *at.ip() == self.relay_ip);
                    let at = at.ok_or(RelayEnd::Terms("not this relay's address"))?;
                    return Ok(Some((Vec::new(), at.into())));
                }
            }
            What::Bind(peer) => self.peers[peer].bound = true,
            What::Permission(_) => {}
        }
        Ok(None)
    }

    /// A request came to nothing: `code`, or no answer in time. The allocation's own ends the relay,
    /// and so does an answer that there is no allocation (437). A refused address is never asked
    /// about again; any other peer is, after [`REFRESH_FLOOR`]: for its channel when it has one, for
    /// its permission otherwise. So a first ChannelBind that failed is not repeated, and data to that
    /// peer stays in Send indications.
    fn failed(&mut self, what: What, code: Option<u16>, now: Instant) -> Result<(), RelayEnd> {
        // not-a-key-name: a TURN error code
        tracing::debug!(?what, code, "relay: a request failed");
        match (what, code) {
            (What::Release, _) => Err(RelayEnd::Closed),
            (What::Allocate | What::Refresh, Some(code)) => Err(RelayEnd::Refused(code)),
            (What::Allocate | What::Refresh, None) => Err(RelayEnd::Silent),
            (_, Some(437)) => Err(RelayEnd::Refused(437)),
            (What::Permission(i) | What::Bind(i), code) => {
                let peer = &mut self.peers[i];
                peer.refused |= code == Some(403);
                peer.refresh_at = peer.refresh_at.min(now + REFRESH_FLOOR);
                Ok(())
            }
        }
    }

    /// Everything that is due by the clock.
    fn tick(&mut self, now: Instant) -> Result<(), RelayEnd> {
        while let Some(i) = self.asked.iter().position(|a| a.until <= now) {
            let what = self.asked.swap_remove(i).what;
            self.failed(what, None, now)?;
        }
        self.counts.old += self.video.expire(now);
        if self.refresh_at <= now {
            // Its answer sets the next one, its deadline ends the relay: never two at once.
            self.refresh_at = now + 2 * REQUEST_LIMIT;
            tracing::debug!(counts = ?self.counts, "relay: refreshing the allocation");
            self.ask(What::Refresh, false, now);
        }
        for i in 0..self.peers.len() {
            let peer = &mut self.peers[i];
            if peer.refresh_at <= now {
                peer.refresh_at = now + PEER_REFRESH;
                // Binding a channel renews the permission as well (RFC 8656 §12).
                let Peer { addr, bound, .. } = *peer;
                let what = if bound { What::Bind } else { What::Permission };
                if !self.refuses(*addr.ip()) {
                    self.ask(what(i), false, now);
                }
            }
        }
        Ok(())
    }

    /// When [`Self::tick`] has something to do next.
    fn wake(&self) -> Instant {
        let peers = self.peers.iter().map(|p| p.refresh_at);
        let asked = self.asked.iter().map(|a| a.until);
        peers.chain(asked).fold(self.refresh_at, Instant::min)
    }
}

fn channel(peer: usize) -> u16 {
    FIRST_CHANNEL + peer as u16
}

/// An address the relay may be asked about. A private one would only tell the relay about the
/// viewer's home network.
pub(crate) fn public(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || a == 0
        || a >= 224
        || (a == 100 && (64..128).contains(&b))
        || (a == 198 && (18..20).contains(&b)))
}

/// Long-term credentials (RFC 8489 §9.2). The realm is empty until the relay has named it, and
/// requests go unsigned until then.
#[derive(Default)]
struct Auth {
    username: String,
    credential: String,
    realm: Vec<u8>,
    nonce: Vec<u8>,
    key: [u8; 16],
}

impl Auth {
    /// Take the nonce of a 401 or a 438, and at the first of them the realm.
    fn renew(&mut self, reply: &Message<'_>) -> Result<(), &'static str> {
        let named = |text: &&[u8]| !text.is_empty();
        let realm = reply.realm.filter(named).ok_or("no realm")?;
        let nonce = reply.nonce.filter(named).ok_or("no nonce")?;
        if self.realm.is_empty() {
            self.realm = realm.to_vec();
            let (user, secret) = (self.username.as_bytes(), self.credential.as_bytes());
            self.key = Md5::digest([user, realm, secret].join(&b':')).into();
        } else if self.realm != realm {
            return Err("the realm changed");
        }
        self.nonce = nonce.to_vec();
        Ok(())
    }
}

/// The signature that follows `before`, the message so far; the length it covers counts it already.
fn sign(auth: &Auth, before: &[u8]) -> [u8; 20] {
    let len = (before.len() as u16 - 20 + 24).to_be_bytes();
    let provider = str0m::crypto::from_feature_flags().sha1_hmac_provider;
    provider.sha1_hmac(&auth.key, &[&before[..2], &len, &before[4..]])
}

/// A STUN message, signed when `auth` is given and has a realm.
fn message(kind: u16, id: &[u8; 12], attrs: &[(u16, &[u8])], auth: Option<&Auth>) -> Vec<u8> {
    let mut m = Vec::with_capacity(256);
    m.extend_from_slice(&[kind.to_be_bytes(), [0; 2]].concat());
    m.extend_from_slice(&STUN_MAGIC);
    m.extend_from_slice(id);
    let put = |m: &mut Vec<u8>, attr: u16, value: &[u8]| {
        m.extend_from_slice(&attr.to_be_bytes());
        m.extend_from_slice(&(value.len() as u16).to_be_bytes());
        m.extend_from_slice(value);
        m.resize(m.len().next_multiple_of(4), 0);
    };
    for (attr, value) in attrs {
        put(&mut m, *attr, value);
    }
    if let Some(auth) = auth.filter(|a| !a.realm.is_empty()) {
        put(&mut m, USERNAME, auth.username.as_bytes());
        put(&mut m, REALM, &auth.realm);
        put(&mut m, NONCE, &auth.nonce);
        let tag = sign(auth, &m);
        put(&mut m, MESSAGE_INTEGRITY, &tag);
    }
    let len = (m.len() - 20) as u16;
    m[2..4].copy_from_slice(&len.to_be_bytes());
    m
}

fn channel_data(channel: u16, data: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(data.len() + 7);
    frame.extend_from_slice(&channel.to_be_bytes());
    frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
    frame.extend_from_slice(data);
    frame.resize(frame.len().next_multiple_of(4), 0);
    frame
}

/// XOR the port and the address in an address attribute with the cookie; its own inverse.
fn xor(value: &mut [u8; 8]) {
    let mask = STUN_MAGIC[..2].iter().chain(&STUN_MAGIC);
    value[2..].iter_mut().zip(mask).for_each(|(v, m)| *v ^= m);
}

fn xor_address(addr: SocketAddrV4) -> [u8; 8] {
    let ([p, q], [a, b, c, d]) = (addr.port().to_be_bytes(), addr.ip().octets());
    let mut value = [0, 1, p, q, a, b, c, d];
    xor(&mut value);
    value
}

fn read_address(value: &[u8]) -> Option<SocketAddrV4> {
    let mut value: [u8; 8] = value.try_into().ok()?;
    xor(&mut value);
    let [_, family, p, q, a, b, c, d] = value;
    (family == 1).then(|| SocketAddrV4::new([a, b, c, d].into(), u16::from_be_bytes([p, q])))
}

/// A STUN message as read; nothing past the signature counts.
#[derive(Debug, Default)]
struct Message<'a> {
    raw: &'a [u8],
    kind: u16,
    id: [u8; 12],
    error: Option<u16>,
    realm: Option<&'a [u8]>,
    nonce: Option<&'a [u8]>,
    data: Option<&'a [u8]>,
    peer: Option<SocketAddrV4>,
    relayed: Option<SocketAddrV4>,
    lifetime: Option<u32>,
    /// Where the signature's attribute starts, and the signature.
    signed: Option<(usize, &'a [u8])>,
}

impl<'a> Message<'a> {
    /// A whole frame; what is wrong with it otherwise.
    fn parse(raw: &'a [u8]) -> Result<Self, &'static str> {
        let (Some(head), Some(id)) = (raw.get(..8), raw.get(8..20)) else {
            return Err("a STUN header cut short");
        };
        if head[4..] != STUN_MAGIC {
            return Err("a wrong cookie");
        }
        let mut m = Message {
            raw,
            kind: u16::from_be_bytes([head[0], head[1]]),
            ..Message::default()
        };
        m.id.copy_from_slice(id);
        let mut at = 20;
        while at < raw.len() {
            let head = raw.get(at..at + 4).ok_or("an attribute cut short")?;
            let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
            let value = raw.get(at + 4..at + 4 + len);
            let value = value.ok_or("an attribute past the end")?;
            if m.signed.is_none() {
                m.note(u16::from_be_bytes([head[0], head[1]]), value, at);
            }
            at += 4 + len.next_multiple_of(4);
        }
        Ok(m)
    }

    fn note(&mut self, attr: u16, value: &'a [u8], at: usize) {
        match attr {
            ERROR_CODE => {
                if let [_, _, class, number, ..] = value {
                    self.error = Some(u16::from(class & 7) * 100 + u16::from(*number));
                }
            }
            REALM => self.realm = Some(value),
            NONCE => self.nonce = Some(value),
            DATA => self.data = Some(value),
            XOR_PEER_ADDRESS => self.peer = read_address(value),
            XOR_RELAYED_ADDRESS => self.relayed = read_address(value),
            LIFETIME => self.lifetime = value.try_into().ok().map(u32::from_be_bytes),
            MESSAGE_INTEGRITY => self.signed = Some((at, value)),
            _ => {}
        }
    }

    /// Signed with our key; never before there is one.
    fn vouched(&self, auth: &Auth) -> bool {
        let ours = |(at, tag): (usize, &[u8])| tag == sign(auth, &self.raw[..at]);
        !auth.realm.is_empty() && self.signed.is_some_and(ours)
    }
}

/// The length of the whole frame from its first four bytes; `None` until they are there.
fn frame_len(start: &[u8]) -> Result<Option<usize>, &'static str> {
    let Some(&[first, _, hi, lo]) = start.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = usize::from(u16::from_be_bytes([hi, lo]));
    match first {
        0x00..=0x3f if len % 4 == 0 => Ok(Some(20 + len)),
        0x00..=0x3f => Err("a STUN length that is not a multiple of 4"),
        0x40..=0x4f => Ok(Some(4 + len.next_multiple_of(4))),
        _ => Err("neither STUN nor channel data"),
    }
}

/// Frames out of a stream, however it is cut.
#[derive(Default)]
struct Frames {
    /// The frame being put together, or the one just handed out; at most [`MAX_FRAME`].
    buf: Vec<u8>,
    whole: bool,
    /// What is left of a frame that is too long.
    skip: usize,
    oversized: u64,
}

impl Frames {
    /// Take bytes off `input` until a frame is whole (it is in `buf` then) or `input` is empty.
    fn take(&mut self, input: &mut &[u8]) -> Result<bool, &'static str> {
        if std::mem::take(&mut self.whole) {
            self.buf.clear();
        }
        loop {
            let skipped = self.skip.min(input.len());
            self.skip -= skipped;
            *input = &input[skipped..];
            let len = frame_len(&self.buf)?;
            if len == Some(self.buf.len()) {
                self.whole = true;
                return Ok(true);
            }
            if let Some(len) = len.filter(|len| *len > MAX_FRAME) {
                self.oversized += 1;
                self.skip = len - self.buf.len();
                self.buf.clear();
                continue;
            }
            if input.is_empty() {
                return Ok(false);
            }
            let wanted = len.unwrap_or(4) - self.buf.len();
            let (now, rest) = input.split_at(wanted.min(input.len()));
            self.buf.extend_from_slice(now);
            *input = rest;
        }
    }
}

/// The reading half and the frames in it.
struct Incoming<R> {
    half: R,
    buf: Vec<u8>,
    /// The part of `buf` that is read and not yet taken.
    left: std::ops::Range<usize>,
    frames: Frames,
}

impl<R: AsyncRead + Unpin> Incoming<R> {
    fn new(half: R) -> Self {
        Self {
            half,
            buf: vec![0; 16 * 1024],
            left: 0..0,
            frames: Frames::default(),
        }
    }

    async fn next(&mut self) -> Result<&[u8], RelayEnd> {
        loop {
            let mut input = &self.buf[self.left.clone()];
            let whole = self.frames.take(&mut input).map_err(RelayEnd::Broken)?;
            self.left.start = self.left.end - input.len();
            if whole {
                break;
            }
            match self.half.read(&mut self.buf).await {
                Ok(0) => return Err(RelayEnd::Gone),
                Ok(n) => self.left = 0..n,
                Err(e) => return Err(RelayEnd::Io(e.kind())),
            }
        }
        Ok(&self.frames.buf)
    }
}

#[cfg(test)]
pub(crate) mod tests;
