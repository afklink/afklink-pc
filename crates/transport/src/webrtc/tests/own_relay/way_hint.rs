//! Who is to blame when nobody comes (`webrtc/way_hint.rs`): what speaks, and what each condition
//! keeps silent.

use super::super::super::{
    own_relay::NO_ICE,
    way_hint::{hint_by, Adapter, WayHint, HINT_AFTER},
};
use super::*;
use crate::signaling::LinkHealth;

fn adapter(kind: u32, hardware: bool) -> Adapter {
    Adapter {
        kind,
        hardware,
        connector: false,
    }
}

/// The relay has had both its tries by then, whole, and the STUN servers are still being asked, even by an
/// answer that waited its longest for them.
#[test]
fn it_is_judged_after_the_relay_and_before_stun_gives_up() {
    use crate::stun::{lifetime, RELAY_ONLY_ANSWER_BUDGET};
    assert!(NO_ICE + 2 * crate::relay::OPEN_LIMIT < HINT_AFTER);
    assert!(RELAY_ONLY_ANSWER_BUDGET + HINT_AFTER < lifetime());
}

#[test]
fn only_a_sure_adapter_says_a_word() {
    for (kind, hardware, want) in [
        // Wintun, WireGuard, OpenVPN's tap and dco; whatever else they claim.
        (53, false, Some(WayHint::Vpn)),
        (53, true, Some(WayHint::Vpn)),
        (131, false, Some(WayHint::Vpn)),
        // Ethernet, Wi-Fi, a mobile modem.
        (6, true, Some(WayHint::PcNetwork)),
        (71, true, Some(WayHint::PcNetwork)),
        (243, true, Some(WayHint::PcNetwork)),
        // PPP: a VPN or a home line.
        (23, false, None),
        (23, true, None),
        // An external virtual switch, a bridge, a team; loopback.
        (6, false, None),
        (24, false, None),
    ] {
        assert_eq!(hint_by(adapter(kind, hardware)), want, "{kind} {hardware}");
    }
}

/// A server that hears and says nothing.
async fn silent() -> (UdpSocket, String) {
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
    let at = socket.local_addr().expect("addr").to_string();
    (socket, at)
}

/// One more, at another IP: nothing sent from a loopback socket gets there.
fn nowhere() -> String {
    "192.0.2.1:3478".into()
}

/// A relay's port that hangs up on everybody at once and without a word. The system itself refuses a
/// connection as fast only on some systems: Windows tries for two seconds more.
async fn hangs_up() -> u16 {
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await;
    let relay = relay.expect("bind");
    let port = relay.local_addr().expect("addr").port();
    tokio::spawn(async move { while relay.accept().await.is_ok() {} });
    port
}

const JUDGED: Duration = Duration::from_secs(6);

/// A connection to the server on which something was last heard `at` that long from now.
fn server_heard(at: Duration) -> LinkHealth {
    let link = LinkHealth::new(S(20));
    link.heard(Instant::now() + at);
    link
}

/// Everything says that it is this PC, whose server is heard all the while: the servers in `stun` and the relay, unless `port` says so, are
/// silent, the way to the relay is a tunnel, and the viewer never came.
async fn nobody(stun: Vec<String>, port: Option<u16>) -> Setup {
    let mut tuning = loopback(ICE_GRACE, false);
    tuning.hint_after = JUDGED;
    tuning.server = Some(server_heard(S(60)));
    tuning.route_to = |_| Some(adapter(53, false));
    Setup {
        stun,
        tuning,
        port,
        ..Setup::default()
    }
}

impl Scene {
    /// The word this session ended with by `limit`, if it ended.
    async fn word(&mut self, limit: Duration) -> Option<WayHint> {
        let ended = |s: &Self| {
            s.said(|e| matches!(e, PeerEvent::Disconnected { .. }))
                .is_some()
        };
        let until = self.started + limit;
        self.until(limit + S(1), "time", |s| {
            ended(s) || Instant::now() >= until
        })
        .await;
        self.said.iter().find_map(|(_, e)| match e {
            PeerEvent::Disconnected {
                reason: PeerEnd::NoWay(hint),
            } => Some(*hint),
            PeerEvent::Disconnected { reason } => panic!("{reason:?}"),
            _ => None,
        })
    }

    async fn silent_by(&mut self, why: &str) {
        assert_eq!(self.word(JUDGED + S(1)).await, None);
        let line = self.line("way hint: not connected yet");
        assert!(line.contains(why) && line.contains("hint=\"-\""), "{line}");
        self.peer.closer.close();
    }
}

#[tokio::test]
async fn a_pc_nobody_can_reach_ends_the_session_with_the_word() {
    for want in [WayHint::Vpn, WayHint::PcNetwork] {
        let ((_a, a), b) = (silent().await, nowhere());
        let mut setup = nobody(vec![a, b], Some(hangs_up().await)).await;
        if want == WayHint::PcNetwork {
            setup.tuning.route_to = |_| Some(adapter(6, true));
        }
        let mut s = Scene::new(setup).await;
        assert_eq!(s.word(JUDGED + S(1)).await, Some(want));
        let (at, end) = s.said.last().expect("an end");
        assert!(near(*at, JUDGED), "{at:?}");
        assert!(
            matches!(end, PeerEvent::Disconnected { reason } if reason.reason() == "peer_closed")
        );
        let line = s.line("way hint: not connected yet");
        assert_fields(
            &line,
            &[
                "udp_heard=false".into(),
                "stun_silent=2".into(),
                "relay_unreached=true".into(),
                format!("hardware_interface={}", want == WayHint::PcNetwork),
                "connector_present=false".into(),
                format!("hint=\"{}\"", want.as_str()),
            ],
        );
    }
}

/// Nobody listens at the relay's port. However long the system takes to say so, both tries are over by
/// the product's own time of the verdict.
#[tokio::test]
async fn a_refused_connection_is_no_answer() {
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await;
    let port = relay.expect("bind").local_addr().expect("addr").port();
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], Some(port)).await;
    setup.tuning.hint_after = HINT_AFTER;
    let mut s = Scene::new(setup).await;
    assert_eq!(s.word(HINT_AFTER + S(1)).await, Some(WayHint::Vpn));
    assert_eq!(s.lines("own relay: not opened").len(), 2);
}

/// The verdict after both tries: one answer in either is an answer.
async fn an_answer_in_one_try(fails: [Fails; 2]) {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], None).await;
    setup.tuning.hint_after = MS(10_500);
    let mut s = Scene::new(setup).await;
    s.relay_fails(fails);
    assert_eq!(s.word(MS(11_500)).await, None);
    assert_eq!(s.lines("own relay: not opened").len(), 2);
    let line = s.line("way hint: not connected yet");
    assert_fields(
        &line,
        &["stun_silent=2".into(), "relay_unreached=false".into()],
    );
    s.peer.closer.close();
}

#[tokio::test]
async fn an_answer_in_the_second_try_says_nothing() {
    an_answer_in_one_try([Fails::HangsUp, Fails::Answers]).await;
}

#[tokio::test]
async fn an_answer_in_the_first_try_says_nothing() {
    an_answer_in_one_try([Fails::Answers, Fails::HangsUp]).await;
}

/// The second try may still be answered: the first one's silence is no verdict.
#[tokio::test]
async fn a_second_try_going_on_says_nothing() {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], None).await;
    setup.tuning.hint_after = S(10);
    let mut s = Scene::new(setup).await;
    s.relay_fails([Fails::HangsUp, Fails::Silent]);
    assert_eq!(s.word(S(11)).await, None);
    assert_eq!(s.stand.happened().openings, 2);
    assert_eq!(s.lines("own relay: not opened").len(), 1);
    let line = s.line("way hint: not connected yet");
    assert_fields(
        &line,
        &["stun_silent=2".into(), "relay_unreached=false".into()],
    );
    s.peer.closer.close();
}

/// The relay's port takes the connection and says nothing; a STUN server's reply comes from an address
/// nobody asked. Neither is an answer.
#[tokio::test]
async fn silence_after_a_connection_and_a_reply_from_elsewhere_are_no_answers() {
    let ((server, a), b) = (silent().await, nowhere());
    tokio::spawn(async move {
        let elsewhere = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
        let mut buf = [0; 100];
        while let Ok((_, from)) = server.recv_from(&mut buf).await {
            let mapped = "203.0.113.7:40000".parse().expect("addr");
            let reply = crate::stun::test_server::success(&buf[8..20], mapped);
            elsewhere.send_to(&reply, from).await.expect("sent");
        }
    });
    let mut setup = nobody(vec![a, b], None).await;
    setup.tuning.hint_after = S(10);
    let mut s = Scene::new(setup).await;
    s.relay_fails([Fails::Silent, Fails::HangsUp]);
    assert_eq!(s.word(S(11)).await, Some(WayHint::Vpn));
}

/// The verdict comes 12 s after the first answer, which waited 1.5 s for STUN; the server was last
/// heard `at` that long from the offer.
async fn when_the_server_was_heard(at: Option<Duration>, want: Option<WayHint>) {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], Some(hangs_up().await)).await;
    setup.tuning.hint_after = S(12);
    setup.tuning.server = at.map(server_heard);
    let mut s = Scene::new(setup).await;
    assert_eq!(s.word(S(13)).await, want);
    assert_eq!(s.lines("own relay: not opened").len(), 2);
    let line = s.line("way hint: not connected yet");
    // Everything else says that it is this PC.
    for says in ["udp_heard=false", "stun_silent=2", "relay_unreached=true"] {
        assert!(line.contains(says), "{line}");
    }
    assert_eq!(line.contains("server_silent_ms="), at.is_some(), "{line}");
    s.peer.closer.close();
}

#[tokio::test]
async fn a_server_heard_lately_lets_the_word_be_said() {
    when_the_server_was_heard(Some(S(5)), Some(WayHint::Vpn)).await;
}

/// The whole internet went right after the offer; it may be back before the viewer gives up.
#[tokio::test]
async fn a_server_silent_since_the_offer_says_nothing() {
    when_the_server_was_heard(Some(S(2)), None).await;
}

#[tokio::test]
async fn no_connection_to_the_server_says_nothing() {
    when_the_server_was_heard(None, None).await;
}

#[tokio::test]
async fn one_stun_answer_says_nothing() {
    let mapped = "203.0.113.7:40000".parse().expect("addr");
    let (answers, _) = crate::stun::test_server::spawn(0, mapped).await;
    let ((_a, a), b) = (silent().await, nowhere());
    let stun = vec![answers.to_string(), a, b];
    let mut s = Scene::new(nobody(stun, Some(hangs_up().await)).await).await;
    s.silent_by("udp_heard=true").await;
}

/// It came before the loop did, and was no mapping.
#[tokio::test]
async fn a_stun_refusal_says_nothing() {
    let ((server, refuses), (_a, a), b) = (silent().await, silent().await, nowhere());
    tokio::spawn(async move {
        let mut buf = [0; 100];
        while let Ok((_, from)) = server.recv_from(&mut buf).await {
            let mut reply = buf[..20].to_vec();
            reply[..2].copy_from_slice(&[0x01, 0x11]);
            server.send_to(&reply, from).await.expect("sent");
        }
    });
    let stun = vec![refuses, a, b];
    let mut s = Scene::new(nobody(stun, Some(hangs_up().await)).await).await;
    s.silent_by("udp_heard=true").await;
}

#[tokio::test]
async fn one_silent_server_says_nothing() {
    let (_a, a) = silent().await;
    let mut s = Scene::new(nobody(vec![a], Some(hangs_up().await)).await).await;
    s.silent_by("stun_silent=1").await;
}

/// While a discovery runs, and while none does.
#[tokio::test]
async fn a_datagram_from_anybody_says_nothing() {
    let ((_a, a), b) = (silent().await, nowhere());
    for stun in [vec![a, b], vec![]] {
        let mut s = Scene::new(nobody(stun, Some(hangs_up().await)).await).await;
        s.run_to(S(5)).await;
        let anybody = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
        anybody.send_to(&[5; 20], s.agent).await.expect("sent");
        s.silent_by("udp_heard=true").await;
    }
}

/// The network comes back while the answer to a restart waits for its mapping, across the time of the
/// verdict.
#[tokio::test]
async fn a_restart_being_answered_is_not_cut() {
    // Six requests of the first round, asked since 4.5 s before the first answer, and the restart's
    // first three are lost; its fourth, 1.75 s after it, is answered.
    let mapped = "203.0.113.7:40000".parse().expect("addr");
    let (back, _) = crate::stun::test_server::spawn(9, mapped).await;
    let stun = vec![back.to_string(), nowhere()];
    let mut setup = nobody(stun, Some(hangs_up().await)).await;
    setup.typ = "relay";
    let mut s = Scene::new(setup).await;
    s.first_answer(false);
    s.run_to(JUDGED - MS(1_300)).await;
    let answer = s.restarted().await;
    let released = s.line("restart answer released");
    assert!(released.contains("why=\"mapping_arrived\""), "{released}");
    assert!(s.started.elapsed() > JUDGED);
    s.answer(&answer, true);
    s.connects(S(3)).await;
    assert_eq!(s.word(JUDGED + S(4)).await, None);
    s.line("way hint: none, an ICE restart is being answered");
    s.works().await;
    s.peer.closer.close();
}

#[tokio::test]
async fn a_relay_that_answers_opens_or_is_not_named_says_nothing() {
    for case in ["refuses", "opens", "none"] {
        let ((_a, a), b) = (silent().await, nowhere());
        let mut setup = nobody(vec![a, b], None).await;
        setup.relay = case != "none";
        let mut s = Scene::new(setup).await;
        if case == "opens" {
            s.stand.grant();
        }
        if case == "refuses" {
            // It has asked for the credentials, and is gone.
            s.until(S(5), "the PC at the relay", |s| {
                s.stand.happened().accepted.is_some()
            })
            .await;
            s.run(MS(200)).await;
            s.stand.die();
            s.logs(S(1), "own relay: not opened").await;
        }
        s.silent_by("relay_unreached=false").await;
        assert!(s.line("way hint").contains("stun_silent=2"), "{case}");
        let opened = s.log.text().contains("open and offered");
        assert_eq!(opened, case == "opens");
    }
}

#[tokio::test]
async fn an_adapter_that_may_be_anything_says_nothing() {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], Some(hangs_up().await)).await;
    setup.tuning.route_to = |_| Some(adapter(23, false));
    let mut s = Scene::new(setup).await;
    s.silent_by("adapter_kind=23").await;
}

/// The system does not say where the way goes: the session waits a second for it and goes on.
#[tokio::test]
async fn a_route_that_is_not_read_says_nothing() {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut setup = nobody(vec![a, b], Some(hangs_up().await)).await;
    setup.tuning.route_to = |_| {
        std::thread::sleep(S(3));
        Some(adapter(53, false))
    };
    let mut s = Scene::new(setup).await;
    assert_eq!(s.word(JUDGED + S(4)).await, None);
    s.line("way hint: the route was not read");
    let at = ms_in(&s.line("way hint: not connected yet"), "elapsed_ms");
    assert!(near(at, JUDGED + S(1)), "{at:?}");
    s.peer.closer.close();
}

/// A session that is up is not looked at, and one is looked at once: the relay fails only after.
#[tokio::test]
async fn it_is_judged_once_and_never_when_connected() {
    let ((_a, a), b) = (silent().await, nowhere());
    let mut s = Scene::new(nobody(vec![a, b], Some(hangs_up().await)).await).await;
    s.first_answer(true);
    s.connects(S(3)).await;
    assert_eq!(s.word(JUDGED + S(1)).await, None);
    assert!(!s.log.text().contains("way hint"), "{}", s.log.text());
    s.works().await;
    s.peer.closer.close();
    drop(s);

    let ((_a, a), b) = (silent().await, nowhere());
    let relay = tokio::net::TcpListener::bind("127.0.0.1:0").await;
    let relay = relay.expect("bind");
    let port = relay.local_addr().expect("addr").port();
    let mut s = Scene::new(nobody(vec![a, b], Some(port)).await).await;
    assert_eq!(s.word(S(11)).await, None);
    s.line("own relay: not opened");
    let text = s.log.text();
    assert_eq!(text.matches("way hint: not connected yet").count(), 1);
    s.peer.closer.close();
}

/// A server answered once and is silent to the discovery that a restart began: something came.
#[tokio::test]
async fn silence_after_an_answer_says_nothing() {
    let (server, once) = silent().await;
    tokio::spawn(async move {
        let mut buf = [0; 100];
        let (_, from) = server.recv_from(&mut buf).await.expect("asked");
        let mapped = "203.0.113.7:40000".parse().expect("addr");
        let reply = crate::stun::test_server::success(&buf[8..20], mapped);
        server.send_to(&reply, from).await.expect("sent");
        while server.recv_from(&mut buf).await.is_ok() {}
    });
    let stun = vec![once, nowhere()];
    let mut s = Scene::new(nobody(stun, Some(hangs_up().await)).await).await;
    s.viewer.lost = Some(Box::new(|_, _| true));
    s.first_answer(false);
    s.run(MS(500)).await;
    s.restart();
    s.silent_by("stun_silent=2").await;
    assert!(s.line("way hint").contains("udp_heard=true"));
}
