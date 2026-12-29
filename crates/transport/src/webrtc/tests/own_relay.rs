//! The direct way and the PC's own relay (`webrtc/own_relay.rs`): the real loop and the real relay
//! client, a scripted relay and a str0m viewer, on the clock.

use std::sync::atomic::Ordering::SeqCst;

use afklink_protocol::metrics::PcRelayWay;
use afklink_protocol::{PcRelay, TurnCreds};

mod way_hint;

use super::*;
use crate::paths::Kind;
use crate::relay::tests::stand::{seen_as, Fails, Stand};
use crate::shaper::{LinkProfile, LinkShaper};
use crate::signaling::stall;
use crate::socket::PeerSocket;

const MS: fn(u64) -> Duration = Duration::from_millis;

fn named(port: u16, relay_ip: Ipv4Addr) -> PcRelay {
    PcRelay {
        id: "test".into(),
        creds: TurnCreds {
            urls: vec![format!("turn:relay.invalid:{port}?transport=tcp")],
            username: "1900000000:session:pc".into(),
            credential: "very-secret".into(),
        },
        relay_ip,
    }
}

/// A viewer and a peer with a relay to open. The viewer names only the address the relay knows it
/// by, so the PC finds no direct way of its own; the viewer finds one if it is told the PC's
/// address ([`Scene::open_direct`]).
struct Scene {
    log: CapturedLog,
    _log: tracing::subscriber::DefaultGuard,
    viewer: TestViewer,
    peer: super::super::Peer,
    pending: Option<SdpPendingOffer>,
    stand: Stand,
    /// Where the direct way is.
    agent: SocketAddr,
    started: Instant,
    /// Everything the peer said, and when.
    said: Vec<(Duration, PeerEvent)>,
    /// How long a trickled candidate travels, and those under way.
    signalling: Duration,
    trickled: Vec<(Instant, Candidate)>,
}

struct Setup {
    stun: Vec<String>,
    tuning: Tuning,
    /// Before its own pair is found dead, a viewer of str0m takes some 20 s; a browser takes far less.
    fast_viewer: bool,
    relay: bool,
    /// How the viewer's only candidate is called.
    typ: &'static str,
    /// The PC sees the viewer at the relay's address of it too, as behind an ordinary NAT.
    one_address: bool,
    /// An address of the relay before the stand's.
    also: Option<String>,
    /// The relay's port instead of the stand's.
    port: Option<u16>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            stun: vec![],
            tuning: loopback(ICE_GRACE, false),
            fast_viewer: false,
            relay: true,
            typ: "srflx",
            one_address: false,
            also: None,
            port: None,
        }
    }
}

impl Scene {
    async fn new(setup: Setup) -> Self {
        let log = CapturedLog::default();
        let guard = log.install();
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind viewer");
        let timing = setup.fast_viewer.then_some(FAST_CHECKS);
        let (viewer, offer, pending) = TestViewer::timed(socket, false, false, timing);
        let stand = Stand::new(viewer.addr).await;
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind agent");
        let agent = socket.local_addr().expect("agent addr");
        let mut relay = named(setup.port.unwrap_or(stand.port), Ipv4Addr::LOCALHOST);
        relay.creds.urls.splice(0..0, setup.also);
        let tuning = Tuning {
            pc_relay: setup.relay.then_some(relay),
            ..setup.tuning
        };
        let offer = known_to_the_relay(&offer, 0, setup.typ);
        let peer = if setup.one_address {
            let socket = PeerSocket::Nat(socket, viewer.addr, seen_as(0));
            let task =
                super::super::spawn_peer_task(socket, agent.port(), &offer, setup.stun, tuning);
            task.await.expect("a peer").0
        } else {
            let peer = spawn_peer_on(socket, &offer, setup.stun, tuning);
            peer.await.expect("a peer")
        };
        Self {
            log,
            _log: guard,
            viewer,
            peer,
            pending: Some(pending),
            stand,
            agent,
            started: Instant::now(),
            said: Vec::new(),
            signalling: Duration::ZERO,
            trickled: Vec::new(),
        }
    }

    /// The viewer takes `answer`; the PC's direct addresses in it only if `direct`.
    fn answer(&mut self, answer: &str, direct: bool) {
        let relayed = format!(
            " {} {} typ relay",
            self.stand.relayed.ip(),
            self.stand.relayed.port()
        );
        let known: String = answer
            .split_inclusive("\r\n")
            .filter(|l| direct || !l.starts_with("a=candidate:") || l.contains(&relayed))
            .collect();
        let pending = self.pending.take().expect("an offer to answer");
        self.viewer.accept(pending, &known);
    }

    fn first_answer(&mut self, direct: bool) {
        let answer = self.peer.answer_sdp.clone();
        self.answer(&answer, direct);
    }

    /// From here the viewer checks the PC's own address.
    fn open_direct(&mut self) {
        let host = Candidate::host(self.agent, "udp").expect("a candidate");
        self.viewer.rtc.add_remote_candidate(host);
    }

    fn restart(&mut self) {
        let (offer, pending) = self.viewer.restart_offer();
        let which = self.stand.viewers.lock().expect("viewers").len() - 1;
        let offer = known_to_the_relay(&offer, which, "relay");
        self.pending = Some(pending);
        signal(&self.peer, PeerSignal::Renegotiate(offer));
    }

    /// The viewer restarts ICE: the peer's answer, not yet taken.
    async fn restarted(&mut self) -> String {
        self.restart();
        self.said.clear();
        self.until(S(3), "an answer", |s| {
            s.said(|e| matches!(e, PeerEvent::Answer(_))).is_some()
        })
        .await;
        let answer = self.said.iter().find_map(|(_, e)| sdp_in(e));
        answer.expect("an answer")
    }

    /// Serve the viewer until `done`; it takes every candidate the peer trickles.
    async fn until(&mut self, limit: Duration, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + limit;
        while !done(self) {
            let text = self.log.text();
            assert!(Instant::now() < end, "{what}: not in {limit:?}\n{text}");
            self.viewer.pump(MS(20)).await;
            while let Ok(e) = self.peer.events.try_recv() {
                if let PeerEvent::LocalCandidate(c) = &e {
                    let c = Candidate::from_sdp_string(&c.candidate).expect("a candidate");
                    self.trickled.push((Instant::now() + self.signalling, c));
                }
                self.said.push((self.started.elapsed(), e));
            }
            let now = Instant::now();
            for (_, c) in self.trickled.extract_if(.., |(at, _)| *at <= now) {
                self.viewer.rtc.add_remote_candidate(c);
            }
        }
    }

    async fn run(&mut self, dur: Duration) {
        let end = Instant::now() + dur;
        self.until(dur + S(1), "time", |_| Instant::now() >= end)
            .await;
    }

    /// Until `elapsed` since the peer's first answer.
    async fn run_to(&mut self, elapsed: Duration) {
        self.run(elapsed.saturating_sub(self.started.elapsed()))
            .await;
    }

    async fn logs(&mut self, limit: Duration, line: &str) {
        self.until(limit, line, |s| s.log.text().contains(line))
            .await;
    }

    async fn connects(&mut self, limit: Duration) {
        self.until(limit, "connected", |s| {
            s.said(|e| matches!(e, PeerEvent::Connected)).is_some()
        })
        .await;
    }

    /// Data and a picture, both ways that they go.
    async fn works(&mut self) {
        self.viewer.frames = 0;
        self.viewer.heard.clear();
        flows_both_ways(&mut self.viewer, &mut self.peer).await;
    }

    /// When the peer first said what `is` takes.
    fn said(&self, is: impl Fn(&PeerEvent) -> bool) -> Option<Duration> {
        self.said.iter().find(|(_, e)| is(e)).map(|(at, _)| *at)
    }

    fn candidates(&self) -> usize {
        let is = |e: &PeerEvent| matches!(e, PeerEvent::LocalCandidate(_));
        self.said.iter().filter(|(_, e)| is(e)).count()
    }

    fn line(&self, needle: &str) -> String {
        line_with(&self.log.text(), needle).to_string()
    }

    fn opened_after(&self) -> Option<Duration> {
        let at = self.stand.happened().accepted?;
        Some(at.saturating_duration_since(self.started))
    }

    /// The relay fails its first tries so, one each.
    fn relay_fails(&self, how: impl IntoIterator<Item = Fails>) {
        let mut happened = self.stand.happened.lock().expect("happened");
        happened.fails.extend(how);
    }

    /// The lines of the log with `needle`.
    fn lines(&self, needle: &str) -> Vec<String> {
        let text = self.log.text();
        let with = text.lines().filter(|l| l.contains(needle));
        with.map(str::to_string).collect()
    }

    /// Whether the peer still holds its UDP port.
    fn direct_socket_open(&self) -> bool {
        std::net::UdpSocket::bind(self.agent).is_err()
    }
}

fn known_to_the_relay(offer: &str, which: usize, typ: &str) -> String {
    let (seen, mut first) = (seen_as(which), true);
    let line = format!(
        "a=candidate:1 1 udp 1677729535 {} {} typ {typ} raddr 0.0.0.0 rport 0\r\n",
        seen.ip(),
        seen.port()
    );
    offer
        .split_inclusive("\r\n")
        .filter_map(|l| {
            let candidate = l.starts_with("a=candidate:");
            (!candidate || std::mem::take(&mut first)).then(|| if candidate { &line } else { l })
        })
        .collect()
}

fn sdp_in(e: &PeerEvent) -> Option<String> {
    match e {
        PeerEvent::Answer(sdp) => Some(sdp.clone()),
        _ => None,
    }
}

fn near(at: Duration, want: Duration) -> bool {
    at >= want.saturating_sub(MS(30)) && at < want + MS(400)
}

/// The number of `name=` in a log line.
fn ms_in(line: &str, name: &str) -> Duration {
    MS(field_u64(line, name))
}

#[tokio::test]
async fn a_pc_whose_udp_reaches_nobody_connects_by_its_relay() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.first_answer(false);
    s.connects(S(8)).await;
    assert!(
        near(s.opened_after().expect("opened"), S(4)),
        "{:?}",
        s.opened_after()
    );
    s.logs(S(1), "own relay: won").await;
    s.works().await;
    assert!(
        s.stand.happened().from_pc.contains(&Some(Kind::Rtp)),
        "the picture went by the relay"
    );
    assert_eq!(s.peer.socket_bytes.pc_relay(), Some(PcRelayWay::Tcp));
    assert_eq!(s.peer.path_kind.load(Ordering::Relaxed), PATH_KIND_RELAY);
    assert!(!s.direct_socket_open(), "the direct socket goes at once");
    assert_eq!(s.candidates(), 1);
    // An ICE restart on it: nothing direct comes back, and the picture goes on.
    let answer = s.restarted().await;
    let lines = candidate_lines(&answer);
    assert!(
        lines.len() == 1 && lines[0].contains("typ relay"),
        "{answer}"
    );
    s.answer(&answer, true);
    s.logs(S(5), "ICE path restored").await;
    s.works().await;

    s.peer.closer.close();
    s.logs(S(2), "own relay: the session ended").await;
    s.until(S(2), "the farewell", |s| {
        s.stand.happened().closed.is_some()
    })
    .await;
    assert!(s.stand.happened().farewell);
    let detail = s.peer.path.get();
    assert_eq!(detail.pair_local_kind, Some("relay"));
    let text = s.log.text();
    for (line, with) in [
        ("own relay: opening", "why=\"no_ice\""),
        ("own relay: open and offered", "way=Tcp"),
        (
            "own relay: the viewer's first check",
            "source=198.51.100.7:4000",
        ),
        ("own relay: won", "winner=\"relay\""),
        (
            "own relay: the direct candidates are withdrawn",
            "why=\"relay_won\"",
        ),
        ("own relay: the session ended", "open=true"),
    ] {
        let line = line_with(&text, line);
        assert!(
            line.contains(with) && line.contains("elapsed_ms="),
            "{line}"
        );
    }
    for secret in ["very-secret", "1900000000"] {
        assert!(!text.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn without_a_relay_named_nothing_is_new() {
    let mut silent = Scene::new(Setup {
        relay: false,
        ..Setup::default()
    })
    .await;
    silent.first_answer(false);
    silent.run_to(S(6)).await;
    silent.open_direct();
    silent.connects(S(3)).await;
    silent.works().await;
    assert_eq!(silent.candidates(), 0);
    assert!(silent.stand.happened().accepted.is_none());
    assert!(silent.direct_socket_open());
    assert_eq!(silent.peer.path.get().pair_local_kind, Some("host"));
    silent.peer.closer.close();
    silent.logs(S(2), "webrtc peer loop ended").await;
    let text = silent.log.text();
    assert!(
        !text.contains("own relay") && !text.contains("relay:"),
        "{text}"
    );
}

/// STUN crosses the direct way and nothing else does: the relay opens a second and a half after
/// ICE, and the direct candidates, the one found by STUN among them, go with the viewer's first
/// check through it. The search for addresses, one server still silent, stops.
#[tokio::test]
async fn stun_without_dtls_leaves_the_direct_way_at_the_first_check() {
    let mapped = "203.0.113.7:40000".parse().expect("addr");
    let (answering, _) = crate::stun::test_server::spawn(0, mapped).await;
    let silent = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
    let silent_at = silent.local_addr().expect("addr").to_string();
    let mut s = Scene::new(Setup {
        stun: vec![answering.to_string(), silent_at],
        fast_viewer: true,
        ..Setup::default()
    })
    .await;
    assert!(s.peer.answer_sdp.contains("typ srflx"));
    s.stand.grant();
    // The relayed address is the stand's; every other one is direct.
    let relayed = s.stand.relayed;
    s.viewer.lost = Some(Box::new(move |with, kind| {
        kind != Kind::Stun && with != relayed
    }));
    s.first_answer(true);
    s.logs(S(3), "ICE connected for the first time").await;
    let ice = ms_in(&s.line("ICE connected for the first time"), "elapsed_ms");
    s.logs(S(4), "the direct candidates are withdrawn").await;
    // The PC answers there no more. A browser is off a silent pair in seconds; str0m keeps one for
    // 15 s after the other side's last check.
    let direct = Candidate::host(s.agent, "udp").expect("a candidate");
    assert!(s.viewer.rtc.direct_api().invalidate_candidate(&direct));
    s.connects(S(8)).await;
    s.logs(S(1), "own relay: won").await;
    let opening = s.line("own relay: opening");
    assert!(opening.contains("why=\"no_dtls\""), "{opening}");
    let opened = ms_in(&opening, "elapsed_ms");
    assert!(near(opened, ice + MS(1500)), "{opened:?} after {ice:?}");
    let withdrawn = s.line("the direct candidates are withdrawn");
    assert_fields(
        &withdrawn,
        &[
            "why=\"no_direct_dtls\"".into(),
            "withdrawn=2".into(),
            "search_stopped=true".into(),
        ],
    );
    let check = ms_in(&s.line("the viewer's first check"), "elapsed_ms");
    let gone = ms_in(&withdrawn, "elapsed_ms");
    assert!(gone < check + MS(100), "{check:?} then {gone:?}");
    s.works().await;
    s.peer.closer.close();
}

/// The viewer's ClientHello comes directly and our flight is lost: DTLS is slow, and the deadline
/// is off for good.
#[tokio::test]
async fn the_first_dtls_packet_by_the_direct_way_cancels_the_deadline() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.viewer.drop_in_over = Some(400);
    s.first_answer(true);
    s.run_to(S(6)).await;
    assert!(s.said(|e| matches!(e, PeerEvent::Connected)).is_none());
    assert!(s.stand.happened().accepted.is_none(), "{}", s.log.text());
    s.line("own relay: not needed, DTLS came directly");
    s.viewer.drop_in_over = None;
    s.connects(S(10)).await;
    s.peer.closer.close();
}

fn a_second_away() -> Tuning {
    let mut profile = LinkProfile::default();
    profile.egress.delay_ms = 500;
    profile.ingress.delay_ms = 500;
    let mut tuning = loopback(ICE_GRACE, false);
    tuning.shaper = Some(LinkShaper::new(profile));
    tuning
}

/// A round trip of one second and every fifth check lost: the relay is not even opened. The first
/// ClientHello lost instead: it comes again up to two seconds after ICE, so the relay may be opened
/// (the DTLS library spreads its repeats at random), and the direct way wins all the same.
#[tokio::test]
async fn a_healthy_slow_direct_way_stays_direct() {
    for hello_lost in [false, true] {
        let mut s = Scene::new(Setup {
            tuning: a_second_away(),
            ..Setup::default()
        })
        .await;
        s.stand.grant();
        // The viewer is as far from the relay and from the server.
        s.stand.delay_ms.store(500, SeqCst);
        s.signalling = MS(500);
        let (started, mut n) = (s.started, 0);
        s.viewer.lost = Some(Box::new(move |_, kind| {
            if hello_lost {
                return kind == Kind::Dtls && started.elapsed() < MS(1_300);
            }
            n += u32::from(kind == Kind::Stun);
            kind == Kind::Stun && n % 5 == 0
        }));
        s.first_answer(true);
        s.connects(S(12)).await;
        s.viewer.lost = None;
        s.works().await;
        let text = s.log.text();
        let opened = s.stand.happened().accepted.is_some();
        assert!(hello_lost || !opened, "{text}");
        assert_eq!(text.contains("winner=\"direct\""), opened, "{text}");
        assert!(!text.contains("are withdrawn"), "{text}");
        assert_eq!(s.peer.socket_bytes.pc_relay(), None);
        s.peer.closer.close();
    }
}

/// Its ClientHellos lost for three seconds, so the direct way is withdrawn, and then a later one connects by it:
/// the picture goes where str0m sends, and moves to the relay with the viewer, never without a way.
#[tokio::test]
async fn a_direct_way_that_connects_when_withdrawn_carries_the_picture_until_the_viewer_moves() {
    let mut s = Scene::new(Setup {
        tuning: a_second_away(),
        ..Setup::default()
    })
    .await;
    s.stand.grant();
    let (relayed, started) = (s.stand.relayed, s.started);
    s.viewer.lost = Some(Box::new(move |with, kind| {
        kind == Kind::Dtls && with != relayed && started.elapsed() < MS(3_300)
    }));
    s.first_answer(true);
    s.connects(S(12)).await;
    assert!(s.log.text().contains("are withdrawn"), "{}", s.log.text());
    s.works().await;
    assert_eq!(s.peer.socket_bytes.pc_relay(), None);
    assert!(s.direct_socket_open() && !s.log.text().contains("winner="));
    let direct = Candidate::host(s.agent, "udp").expect("a candidate");
    assert!(s.viewer.rtc.direct_api().invalidate_candidate(&direct));
    s.logs(S(5), "own relay: won").await;
    s.works().await;
    assert_eq!(s.peer.socket_bytes.pc_relay(), Some(PcRelayWay::Tcp));
    assert!(!s.direct_socket_open());
    s.peer.closer.close();
}

/// The relay opens and carries nothing; the direct way opens long after.
#[tokio::test]
async fn a_dead_relay_does_not_cost_a_late_direct_way() {
    for late in [7_000, 10_500] {
        let mut s = Scene::new(Setup::default()).await;
        s.stand.grant();
        s.stand.deaf.store(true, SeqCst);
        s.first_answer(false);
        s.run_to(MS(late)).await;
        assert_eq!(s.candidates(), 1, "the relay was offered");
        assert!(!s.log.text().contains("are withdrawn"));
        s.open_direct();
        s.connects(S(4)).await;
        s.logs(S(1), "own relay: lost, closing it").await;
        s.until(S(1), "closed", |s| s.stand.happened().closed.is_some())
            .await;
        assert!(s.stand.happened().farewell);
        s.works().await;
        assert_eq!(s.peer.socket_bytes.pc_relay(), None);
        // Its candidate went with it.
        let answer = s.restarted().await;
        assert!(
            !answer.contains("typ relay") && answer.contains("typ host"),
            "{answer}"
        );
        s.peer.closer.close();
    }
}

#[tokio::test]
async fn a_relay_open_after_the_connection_is_closed_and_not_offered() {
    let mut s = Scene::new(Setup::default()).await;
    s.first_answer(false);
    s.logs(S(5), "own relay: opening").await;
    s.open_direct();
    s.connects(S(3)).await;
    s.stand.grant();
    s.logs(S(1), "own relay: open, not offered, closed").await;
    s.until(S(1), "closed", |s| s.stand.happened().closed.is_some())
        .await;
    assert!(s.stand.happened().farewell);
    s.works().await;
    assert_eq!(s.candidates(), 0);
    s.peer.closer.close();
}

/// Silent for its whole time, the relay is tried once more nine seconds after the first answer, and
/// what opens then is a relay like any other.
#[tokio::test]
async fn a_relay_that_was_silent_is_tried_once_more_and_connects() {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([Fails::Silent]);
    s.stand.grant();
    s.first_answer(false);
    s.connects(S(12)).await;
    let opened = s.opened_after().expect("opened");
    assert!(near(opened, S(9)), "{opened:?}");
    s.logs(S(1), "own relay: won").await;
    s.works().await;
    assert_eq!(s.peer.socket_bytes.pc_relay(), Some(PcRelayWay::Tcp));
    assert_eq!((s.stand.happened().openings, s.candidates()), (2, 1));
    let opening = s.lines("own relay: opening");
    assert_eq!(opening.len(), 2, "{opening:?}");
    assert_fields(&opening[0], &["attempt=1".into(), "why=\"no_ice\"".into()]);
    assert_fields(
        &opening[1],
        &["attempt=2".into(), "why=\"second_try\"".into()],
    );
    let failed = s.line("own relay: not opened");
    assert_fields(&failed, &["attempt=1".into()]);
    assert_fields(
        &s.line("own relay: open and offered"),
        &["attempt=2".into()],
    );
    s.peer.closer.close();
}

/// The direct way is as good after both as if there had been no relay.
#[tokio::test]
async fn two_failed_tries_leave_the_direct_way() {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([Fails::HangsUp, Fails::HangsUp]);
    s.stand.grant();
    s.first_answer(false);
    s.until(S(11), "both failed", |s| {
        s.lines("own relay: not opened").len() == 2
    })
    .await;
    assert_eq!(s.ended(), None);
    s.open_direct();
    s.connects(S(4)).await;
    s.works().await;
    assert_eq!((s.stand.happened().openings, s.candidates()), (2, 0));
    s.peer.closer.close();
}

/// By the deadline after ICE the tries begin sooner, so that the time of a third one is seen to pass.
#[tokio::test]
async fn there_is_no_third_try() {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([Fails::HangsUp, Fails::HangsUp]);
    s.stand.grant();
    s.viewer.lost = Some(Box::new(|_, kind| kind != Kind::Stun));
    s.first_answer(true);
    s.logs(S(3), "own relay: opening").await;
    let first = ms_in(&s.line("own relay: opening"), "elapsed_ms");
    s.run_to(first + S(10) + MS(500)).await;
    let opening = s.lines("own relay: opening");
    assert_eq!(opening.len(), 2, "{opening:?}");
    let second = ms_in(&opening[1], "elapsed_ms");
    assert!(near(second, first + S(5)), "{first:?} then {second:?}");
    assert_eq!(s.stand.happened().openings, 2);
    let failed = s.lines("own relay: not opened");
    assert_eq!(failed.len(), 2, "{failed:?}");
    assert_eq!(s.ended(), None);
    s.peer.closer.close();
}

/// A connection while the first try is silent, whose end is the second one's time; or the viewer's DTLS
/// alone between the two.
async fn the_direct_way_cancels_the_second_try(connected: bool) {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([if connected {
        Fails::Silent
    } else {
        Fails::HangsUp
    }]);
    s.stand.grant();
    s.first_answer(false);
    s.run_to(S(5)).await;
    assert_eq!(s.stand.happened().openings, 1);
    // The viewer's DTLS comes and ours is lost, unless they are to connect.
    s.viewer.drop_in_over = (!connected).then_some(400);
    s.open_direct();
    s.run_to(S(10)).await;
    let is = s.said(|e| matches!(e, PeerEvent::Connected)).is_some();
    assert_eq!(is, connected);
    s.line("own relay: not opened");
    s.line("own relay: not needed, DTLS came directly");
    assert_eq!(s.stand.happened().openings, 1, "{}", s.log.text());
    if connected {
        s.works().await;
    }
    s.peer.closer.close();
}

#[tokio::test]
async fn direct_dtls_between_the_tries_cancels_the_second() {
    the_direct_way_cancels_the_second_try(false).await;
}

#[tokio::test]
async fn a_connection_during_the_first_try_cancels_the_second() {
    the_direct_way_cancels_the_second_try(true).await;
}

fn alive_tasks() -> usize {
    let runtime = tokio::runtime::Handle::current();
    runtime.metrics().num_alive_tasks()
}

#[tokio::test]
async fn a_peer_that_ends_between_the_tries_leaves_nothing() {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([Fails::HangsUp]);
    s.stand.grant();
    s.first_answer(false);
    s.logs(S(5), "own relay: not opened").await;
    s.run(MS(100)).await;
    let tasks = alive_tasks();
    s.peer.closer.close();
    s.logs(S(1), "own relay: the session ended").await;
    s.run(MS(300)).await;
    assert!(!s.direct_socket_open());
    // The peer's loop is gone, and with it whatever would open the relay. The stand waits on.
    assert_eq!(alive_tasks() + 1, tasks, "{}", s.log.text());
    assert_eq!(s.stand.happened().openings, 1);
}

#[tokio::test]
async fn a_peer_closed_during_the_second_try_leaves_nothing() {
    let mut s = Scene::new(Setup::default()).await;
    s.relay_fails([Fails::HangsUp]);
    s.first_answer(false);
    s.until(S(11), "the second try", |s| {
        s.stand.happened().openings == 2
    })
    .await;
    ends_while_the_relay_opens(s, false).await;
}

/// Unbind, block and the kill switch all end a peer by its closer; the orchestrator's end drops it.
#[tokio::test]
async fn a_peer_that_ends_while_the_relay_opens_leaves_nothing() {
    for dropped in [false, true] {
        let mut s = Scene::new(Setup::default()).await;
        s.first_answer(false);
        s.logs(S(5), "own relay: opening").await;
        s.until(S(1), "the PC at the relay", |s| {
            s.stand.happened().accepted.is_some()
        })
        .await;
        ends_while_the_relay_opens(s, dropped).await;
    }
}

async fn ends_while_the_relay_opens(mut s: Scene, dropped: bool) {
    // The opening waits for its answer.
    s.run(MS(100)).await;
    let tasks = alive_tasks();
    let ended = Instant::now();
    if dropped {
        let (closer, _) = super::super::PeerCloser::new();
        drop(std::mem::replace(&mut s.peer.closer, closer));
    } else {
        s.peer.closer.close();
    }
    s.logs(S(1), "own relay: the session ended").await;
    s.until(S(1), "closed", |s| s.stand.happened().closed.is_some())
        .await;
    assert!(ended.elapsed() < MS(300), "{:?}", ended.elapsed());
    s.stand.grant();
    s.run(MS(300)).await;
    assert_eq!(s.candidates(), 0);
    assert!(!s.direct_socket_open());
    // The peer's loop, the relay's own task and the stand's are gone.
    let left = alive_tasks();
    assert_eq!(left + 3, tasks, "dropped: {dropped}\n{}", s.log.text());
}

/// A relay-only viewer restarts while no STUN server answers: its answer is held, goes out when the
/// relay opens and before the relay's candidate; the next one is not held.
#[tokio::test]
async fn a_held_answer_goes_before_the_relays_candidate_and_no_later_one_is_held() {
    let silent = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
    let mut s = Scene::new(Setup {
        stun: vec![silent.local_addr().expect("addr").to_string()],
        typ: "relay",
        ..Setup::default()
    })
    .await;
    s.stand.grant();
    s.stand.deaf.store(true, SeqCst);
    s.first_answer(false);
    s.run_to(MS(1000)).await;
    s.restart();
    s.until(S(8), "the candidate", |s| s.candidates() == 1)
        .await;
    let of_note: Vec<_> = s.said.iter().filter(|(_, e)| of_note(e)).collect();
    let [(answered, PeerEvent::Answer(answer)), (_, PeerEvent::LocalCandidate(c))] = &of_note[..]
    else {
        panic!("{of_note:?}");
    };
    assert!(near(*answered, S(4)), "{answered:?}");
    assert_eq!(c.username_fragment, Some(ice_ufrag(answer)));
    assert_eq!(c.sdp_mid, first_mid(answer));
    assert!(s
        .line("restart answer released")
        .contains("why=\"relay_opened\""));

    // Nothing came through; once more.
    let answer = answer.clone();
    s.answer(&answer, false);
    s.said.clear();
    s.restart();
    let asked = s.started.elapsed();
    s.until(S(3), "an answer", |s| {
        s.said(|e| matches!(e, PeerEvent::Answer(_))).is_some()
    })
    .await;
    let (at, answer) = (s.said[0].0, s.said.iter().find_map(|(_, e)| sdp_in(e)));
    assert!(at - asked < MS(200), "{:?}", at - asked);
    s.stand.deaf.store(false, SeqCst);
    s.answer(&answer.expect("one"), false);
    s.connects(S(5)).await;
    s.works().await;
    s.peer.closer.close();
}

/// After a restart the relay lets the viewer's checks in from a port nobody has sent to: it knows
/// the new name of ours.
#[tokio::test]
async fn a_restart_from_a_new_port_passes_the_relay() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.first_answer(false);
    s.connects(S(8)).await;
    // The end of the handshakes too. What is on its way to the old port is lost with it, and DTLS and
    // SCTP send theirs again only after some five seconds.
    s.works().await;
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind viewer");
    s.viewer.addr = socket.local_addr().expect("addr");
    s.viewer.socket = socket;
    let host = Candidate::host(s.viewer.addr, "udp").expect("a candidate");
    s.viewer.rtc.add_local_candidate(host);
    // The PC is told the old address; the new one it can learn only from a check.
    let (offer, pending) = s.viewer.restart_offer();
    s.pending = Some(pending);
    s.stand.viewers.lock().expect("viewers").push(s.viewer.addr);
    let offer = known_to_the_relay(&offer, 0, "srflx");
    s.said.clear();
    signal(&s.peer, PeerSignal::Renegotiate(offer));
    s.until(S(3), "an answer", |s| {
        s.said(|e| matches!(e, PeerEvent::Answer(_))).is_some()
    })
    .await;
    let answer = s.said.iter().find_map(|(_, e)| sdp_in(e)).expect("one");
    s.answer(&answer, false);
    s.logs(S(5), "ICE path restored").await;
    s.works().await;
    s.peer.closer.close();
}

/// Neither end's ICE giving up is a reason to give the relay up: its candidate brings both back.
#[tokio::test]
async fn ice_failed_on_both_sides_and_the_relay_still_connects() {
    let mut s = Scene::new(Setup {
        tuning: loopback(ICE_GRACE, true),
        fast_viewer: true,
        ..Setup::default()
    })
    .await;
    s.first_answer(false);
    // An address where nobody answers.
    let nobody = Candidate::host("127.0.0.1:9".parse().expect("addr"), "udp").expect("one");
    s.viewer.rtc.add_remote_candidate(nobody);
    s.logs(S(5), "own relay: opening").await;
    assert!(
        s.said(|e| matches!(e, PeerEvent::LinkLost)).is_some(),
        "{:?}",
        s.said
    );
    s.stand.grant();
    s.connects(S(5)).await;
    s.works().await;
    s.peer.closer.close();
}

/// The second without DTLS runs from the viewer's first check with our latest answer: checks of the
/// generation a restart replaced start nothing.
#[tokio::test]
async fn the_second_without_dtls_waits_for_the_answer_to_reach_the_viewer() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    // STUN alone crosses the relay too, so that nothing connects.
    s.viewer.lost = Some(Box::new(|_, kind| kind != Kind::Stun));
    s.first_answer(false);
    s.logs(S(6), "own relay: the viewer's first check").await;
    s.run(MS(500)).await;
    s.restart();
    s.said.clear();
    // The answer is on its way for two seconds; the viewer goes on checking under the old name.
    s.run(S(2)).await;
    assert!(!s.log.text().contains("are withdrawn"), "{}", s.log.text());
    let answer = s.said.iter().find_map(|(_, e)| sdp_in(e)).expect("one");
    s.answer(&answer, false);
    s.logs(S(4), "the direct candidates are withdrawn").await;
    let text = s.log.text();
    let mut checks = text
        .lines()
        .filter(|l| l.contains("the viewer's first check"));
    let last = ms_in(checks.next_back().expect("a check"), "elapsed_ms");
    let gone = ms_in(&s.line("are withdrawn"), "elapsed_ms");
    assert!(near(gone, last + S(1)), "{last:?} then {gone:?}");
    s.peer.closer.close();
}

/// A session by the relay alone, its page hidden or not, whose relay then dies.
async fn the_last_way_dies(page_hidden: bool) -> Scene {
    let mut s = Scene::new(Setup {
        tuning: Tuning {
            ice_grace_hidden: S(3),
            ..loopback(ICE_GRACE, false)
        },
        ..Setup::default()
    })
    .await;
    s.stand.grant();
    s.first_answer(false);
    s.connects(S(8)).await;
    s.logs(S(1), "own relay: won").await;
    assert!(!s.direct_socket_open());
    let hidden = PeerControl::ViewerHidden(page_hidden);
    s.peer.control_tx.send(hidden).await.expect("control");
    s.run(MS(300)).await;
    s.said.clear();
    s.stand.die();
    s.logs(S(1), "own relay: ended, this way is lost").await;
    let line = s.line("own relay: ended, this way is lost");
    assert!(
        line.contains("end=Gone") || line.contains("end=Io("),
        "{line}"
    );
    assert_fields(
        &line,
        &["last=true".into(), format!("page_hidden={page_hidden}")],
    );
    s
}

impl Scene {
    fn ended(&self) -> Option<PeerEnd> {
        self.said.iter().find_map(|(_, e)| match e {
            PeerEvent::Disconnected { reason } => Some(*reason),
            _ => None,
        })
    }
}

/// Nothing is waited for: the page starts a new session by itself after this end.
#[tokio::test]
async fn a_relay_that_dies_later_ends_the_peer_at_once() {
    let mut s = the_last_way_dies(false).await;
    s.until(MS(500), "the end", |s| s.ended().is_some()).await;
    assert_eq!(s.ended(), Some(PeerEnd::IceTimeout));
}

/// A hidden page is kept its whole window, as with any lost path.
#[tokio::test]
async fn a_relay_that_dies_under_a_hidden_page_leaves_the_session_to_it() {
    let mut s = the_last_way_dies(true).await;
    s.until(S(1), "the path lost", |s| {
        s.said(|e| matches!(e, PeerEvent::LinkLost)).is_some()
    })
    .await;
    s.run(S(2)).await;
    assert_eq!(s.ended(), None);
    s.until(S(2), "the end", |s| s.ended().is_some()).await;
    assert_eq!(s.ended(), Some(PeerEnd::IceTimeout));
}

/// It dies before it carried anything: the direct way goes on as if there had been none.
async fn a_relay_that_is_lost_before_the_connection(offered: bool) {
    let mut s = Scene::new(Setup::default()).await;
    if offered {
        s.stand.grant();
        s.stand.deaf.store(true, SeqCst);
    }
    s.first_answer(false);
    s.logs(S(5), "own relay: opening").await;
    s.run(MS(300)).await;
    s.stand.die();
    let line = if offered {
        "own relay: ended, this way is lost"
    } else {
        "own relay: not opened"
    };
    s.logs(S(1), line).await;
    if offered {
        assert!(s.line(line).contains("last=false"));
    }
    // Past the time of a second try, which is only for a relay that did not open.
    s.run(if offered { S(5) } else { MS(500) }).await;
    assert_eq!(s.lines("own relay: opening").len(), 1);
    assert_eq!(s.ended(), None, "the UDP socket is still a way");
    assert!(s.direct_socket_open());
    s.open_direct();
    s.connects(S(4)).await;
    s.works().await;
    s.peer.closer.close();
}

#[tokio::test]
async fn a_relay_that_dies_before_the_connection_changes_nothing_and_gets_no_second_try() {
    a_relay_that_is_lost_before_the_connection(true).await;
}

#[tokio::test]
async fn a_relay_that_refuses_before_the_connection_changes_nothing() {
    a_relay_that_is_lost_before_the_connection(false).await;
}

/// What the relay does not take is counted by its client and told to nobody: the peer's other
/// numbers stand as for any lost datagram.
#[tokio::test]
async fn what_the_relay_does_not_take_is_counted() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.first_answer(false);
    // A private address: the client never asks a relay about one.
    let private = viewer_ice(
        "192.168.77.1:4000".parse().expect("addr"),
        "host",
        &ice_ufrag(&s.viewer.restart_offer().0),
    );
    let unstamped = afklink_protocol::IceCandidate {
        username_fragment: None,
        ..private
    };
    signal(&s.peer, PeerSignal::AddRemoteIce(unstamped));
    s.connects(S(8)).await;
    s.works().await;
    s.peer.closer.close();
    s.logs(S(2), "relay: closed").await;
    let line = s.line("relay: closed");
    assert!(
        line.contains("unsent: ") && !line.contains("unsent: 0,"),
        "{line}"
    );
    assert_eq!(s.peer.discarded_frames.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_relay_at_a_private_address_is_refused() {
    let log = CapturedLog::default();
    let _log = log.install();
    let (viewer, offer, _pending) = TestViewer::new(false).await;
    let stand = Stand::new(viewer.addr).await;
    let relay = named(stand.port, Ipv4Addr::LOCALHOST);
    let offer = known_to_the_relay(&offer, 0, "srflx");
    let peer = super::super::spawn_peer_with(&offer, vec![], Some(relay), None, None)
        .await
        .expect("a peer: the field is lost and not the session");
    tokio::time::sleep(MS(4_500)).await;
    assert!(stand.happened().accepted.is_none());
    assert!(log.text().contains("own relay: refused"), "{}", log.text());
    peer.closer.close();
}

/// The ICE that came up before a restart says nothing of the network after it: the direct way gets its
/// whole second, whether the relay was offered before the restart or after.
#[tokio::test]
async fn after_a_restart_the_direct_way_has_its_second_again() {
    for offered in [true, false] {
        let mut s = Scene::new(Setup::default()).await;
        s.stand.deaf.store(true, SeqCst);
        if offered {
            s.stand.grant();
        }
        // STUN alone crosses both ways, so that nothing connects.
        s.viewer.lost = Some(Box::new(|_, kind| kind != Kind::Stun));
        s.first_answer(true);
        s.logs(S(3), "ICE connected for the first time").await;
        s.logs(S(3), "own relay: opening").await;
        s.run(MS(300)).await;
        assert_eq!(s.candidates(), usize::from(offered));
        let answer = s.restarted().await;
        s.answer(&answer, true);
        s.stand.deaf.store(false, SeqCst);
        if !offered {
            s.stand.grant();
        }
        s.logs(S(4), "the direct candidates are withdrawn").await;
        let check = ms_in(&s.line("the viewer's first check"), "elapsed_ms");
        let gone = ms_in(&s.line("are withdrawn"), "elapsed_ms");
        assert!(
            near(gone, check + S(1)),
            "offered: {offered}, {check:?} then {gone:?}"
        );
        s.peer.closer.close();
    }
}

/// A packet that looks like DTLS, from an address no check has come from, is no word of the viewer's:
/// neither the relay's opening nor the withdrawal is called off for it.
#[tokio::test]
async fn a_strangers_dtls_byte_calls_nothing_off() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.viewer.lost = Some(Box::new(|_, kind| kind != Kind::Stun));
    s.first_answer(false);
    let stranger = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
    s.run(MS(500)).await;
    for line in [
        "own relay: the viewer's first check",
        "the direct candidates are withdrawn",
    ] {
        for first in [20, 22, 63] {
            let stray = [first; 40];
            stranger.send_to(&stray, s.agent).await.expect("sent");
        }
        s.logs(S(6), line).await;
    }
    let from = format!("from={}", stranger.local_addr().expect("addr"));
    assert!(s.log.text().contains(&from), "the strays came");
    let opened = s.opened_after().expect("opened");
    assert!(near(opened, S(4)), "{opened:?}");
    let check = ms_in(&s.line("the viewer's first check"), "elapsed_ms");
    let gone = ms_in(&s.line("are withdrawn"), "elapsed_ms");
    assert!(near(gone, check + S(1)), "{check:?} then {gone:?}");
    s.peer.closer.close();
}

/// Withdrawn, and the viewer restarts ICE while a STUN server would answer: nobody asks it, and no
/// direct address comes back, in the answer or after it.
#[tokio::test]
async fn a_restart_after_the_withdrawal_finds_no_direct_address() {
    let mapped = "203.0.113.7:40000".parse().expect("addr");
    let (server, asked) = crate::stun::test_server::spawn(0, mapped).await;
    let mut s = Scene::new(Setup {
        stun: vec![server.to_string()],
        ..Setup::default()
    })
    .await;
    assert!(s.peer.answer_sdp.contains("typ srflx"));
    s.stand.grant();
    s.viewer.lost = Some(Box::new(|_, kind| kind != Kind::Stun));
    s.first_answer(false);
    s.logs(S(7), "the direct candidates are withdrawn").await;
    let before = asked.load(SeqCst);
    let answer = s.restarted().await;
    let lines = candidate_lines(&answer);
    assert!(
        lines.len() == 1 && lines[0].contains("typ relay"),
        "{answer}"
    );
    s.answer(&answer, true);
    s.run(S(1)).await;
    assert_eq!(s.candidates(), 0, "{:?}", s.said);
    assert_eq!(asked.load(SeqCst), before);
    s.viewer.lost = None;
    s.connects(S(5)).await;
    s.works().await;
    s.peer.closer.close();
}

/// The viewer at one address by both ways, so that what is known of the address is shared: whichever
/// way wins, the picture stays on it.
#[tokio::test]
async fn a_viewer_at_one_address_by_both_ways_connects_by_either() {
    for relay_wins in [true, false] {
        let mut s = Scene::new(Setup {
            fast_viewer: relay_wins,
            one_address: true,
            ..Setup::default()
        })
        .await;
        s.stand.grant();
        s.stand.deaf.store(!relay_wins, SeqCst);
        let (relayed, started) = (s.stand.relayed, s.started);
        s.viewer.lost = Some(Box::new(move |with, kind| {
            let direct = with != relayed;
            // STUN crosses the direct way and nothing else does; or nothing does for five seconds.
            direct
                && if relay_wins {
                    kind != Kind::Stun
                } else {
                    started.elapsed() < S(5)
                }
        }));
        s.first_answer(relay_wins);
        if relay_wins {
            s.logs(S(5), "the direct candidates are withdrawn").await;
            let direct = Candidate::host(s.agent, "udp").expect("a candidate");
            assert!(s.viewer.rtc.direct_api().invalidate_candidate(&direct));
        } else {
            s.run_to(S(5)).await;
            assert_eq!(s.candidates(), 1, "the relay was offered");
            s.open_direct();
        }
        s.connects(S(8)).await;
        let winner = if relay_wins { "relay" } else { "direct" };
        s.logs(S(1), &format!("winner=\"{winner}\"")).await;
        s.works().await;
        // Longer than the send-pair watch waits before it leaves a pair.
        s.run(S(5)).await;
        s.works().await;
        assert!(s.said(|e| matches!(e, PeerEvent::LinkLost)).is_none());
        let went = relay_wins.then_some(PcRelayWay::Tcp);
        assert_eq!(s.peer.socket_bytes.pc_relay(), went);
        assert_eq!(s.direct_socket_open(), !relay_wins);
        let real = s.viewer.addr.to_string();
        assert!(!s.log.text().contains(&real), "one address");
        s.peer.closer.close();
    }
}

/// Access is taken away while the picture goes by the relay and frames keep coming: the picture stops
/// with it, and the allocation given back is the last word.
#[tokio::test]
async fn a_peer_closed_on_the_relay_sends_no_more_picture() {
    let mut s = Scene::new(Setup::default()).await;
    s.stand.grant();
    s.first_answer(false);
    s.connects(S(8)).await;
    s.logs(S(1), "own relay: won").await;
    s.works().await;
    let (media, queued) = (s.peer.media_tx.clone(), s.peer.queued_media_bytes.clone());
    let frames = tokio::spawn(async move {
        for n in 0u64.. {
            let mut data = vec![0x84; 6_000];
            data[..5].copy_from_slice(&[0, 0, 0, 1, 0x65]);
            queued.fetch_add(6_000, Ordering::Relaxed);
            let sample = MediaSample {
                data,
                is_keyframe: true,
                timestamp_ms: 1_000 + n * 10,
                qp: None,
            };
            if media.send(sample).await.is_err() {
                return n;
            }
            tokio::time::sleep(MS(10)).await;
        }
        0
    });
    let rtp = |s: &Scene| {
        let sent = s.stand.happened().from_pc;
        sent.iter().filter(|k| **k == Some(Kind::Rtp)).count()
    };
    let before = rtp(&s);
    s.until(S(3), "the picture", |s| rtp(s) > before + 50).await;
    let handed = s.peer.socket_bytes.total();
    s.peer.closer.close();
    s.until(S(2), "closed", |s| s.stand.happened().closed.is_some())
        .await;
    s.run(MS(300)).await;
    let sent = s.stand.happened().from_pc;
    // What the network held already still comes. Of the peer's own, one turn's packets at most.
    let more = s.peer.socket_bytes.total() - handed;
    assert!(more < 12_000, "{more} bytes after the close");
    let given_back = sent.iter().position(Option::is_none);
    assert_eq!(given_back, Some(sent.len() - 1), "{sent:?}");
    assert!(frames.await.expect("the frames") > 0, "they kept coming");
}

/// The system's TLS blocks its thread inside a poll: neither the relay's other address, nor the direct
/// way, nor the session's end waits for it, and the connection is closed once it is over.
#[tokio::test]
async fn a_tls_handshake_that_blocks_its_thread_holds_nothing_up() {
    for other_address in [true, false] {
        let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await;
        let slow = slow.expect("bind");
        let port = slow.local_addr().expect("addr").port();
        let mut s = Scene::new(Setup {
            also: Some(format!("turns:{}:{port}?transport=tcp", stall::HOST)),
            ..Setup::default()
        })
        .await;
        s.first_answer(false);
        s.logs(S(5), "own relay: opening").await;
        // By the line's own time: a loop held up would let this test see it only afterwards.
        let opening = ms_in(&s.line("own relay: opening"), "elapsed_ms");
        if other_address {
            s.stand.grant();
            s.logs(S(1), "own relay: open and offered").await;
        } else {
            s.open_direct();
        }
        s.connects(S(1)).await;
        s.works().await;
        s.peer.closer.close();
        s.logs(S(1), "own relay: the session ended").await;
        let took = s.started.elapsed().saturating_sub(opening);
        assert!(took < stall::FOR * 3 / 4, "{took:?}");
        let (mut tcp, _) = slow.accept().await.expect("the handshake's connection");
        let mut rest = Vec::new();
        let gone = tokio::io::AsyncReadExt::read_to_end(&mut tcp, &mut rest);
        let gone = tokio::time::timeout(stall::FOR + S(1), gone).await;
        gone.expect("closed").ok();
    }
}

/// Strangers have filled the path book before the viewer came, so its DTLS is not told from theirs:
/// connected is connected, and the relay's deadline goes.
#[tokio::test]
async fn a_connection_ends_the_wait_with_the_path_book_full() {
    let mut s = Scene::new(Setup::default()).await;
    for _ in 0..crate::paths::MAX_PATHS {
        let stranger = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
        stranger.send_to(&[5; 20], s.agent).await.expect("sent");
    }
    s.run(MS(200)).await;
    s.first_answer(true);
    s.connects(S(3)).await;
    s.logs(S(1), "own relay: not needed").await;
    s.run_to(S(5)).await;
    assert!(s.stand.happened().accepted.is_none());
    s.works().await;
    s.peer.closer.close();
}
