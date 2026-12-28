//! A scripted relay on an in-memory stream, on a clock the tests move; and, on demand, coturn.

pub(crate) mod stand;

use super::*;
use tokio::io::DuplexStream;
use tokio::time::advance;

const IP: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);
const RELAYED: SocketAddrV4 = SocketAddrV4::new(IP, 50_000);
/// The `relay_ip` of the tests that go through real sockets.
const HERE: Ipv4Addr = Ipv4Addr::LOCALHOST;
const RTP: u8 = 0x80;
const DTLS: u8 = 22;

const PERMITTED: u16 = CREATE_PERMISSION | SUCCESS;
const BOUND: u16 = CHANNEL_BIND | SUCCESS;

fn creds(urls: &[String]) -> TurnCreds {
    TurnCreds {
        urls: urls.to_vec(),
        username: "1900000000:session:pc".into(),
        credential: "very-secret".into(),
    }
}

fn viewer(n: u8) -> SocketAddr {
    SocketAddrV4::new([198, 51, 100, n].into(), 4000).into()
}

fn v4(addr: SocketAddr) -> SocketAddrV4 {
    match addr {
        SocketAddr::V4(addr) => addr,
        SocketAddr::V6(_) => unreachable!(),
    }
}

/// The relay's side of the stream, checking every request's signature with its own key.
struct Server<S = DuplexStream> {
    incoming: Incoming<tokio::io::ReadHalf<S>>,
    writer: tokio::io::WriteHalf<S>,
    auth: Auth,
}

/// A frame the client wrote.
struct Seen {
    raw: Vec<u8>,
}

impl Seen {
    fn m(&self) -> Message<'_> {
        Message::parse(&self.raw).unwrap()
    }
    fn kind(&self) -> u16 {
        u16::from_be_bytes([self.raw[0], self.raw[1]])
    }
}

impl<S: AsyncRead + AsyncWrite> Server<S> {
    fn new(stream: S) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        let c = creds(&[]);
        Self {
            incoming: Incoming::new(reader),
            writer,
            auth: Auth {
                username: c.username,
                credential: c.credential,
                ..Auth::default()
            },
        }
    }

    async fn seen(&mut self) -> Seen {
        let raw = self.incoming.next().await.expect("a frame").to_vec();
        Seen { raw }
    }

    /// The next frame, which is a request of this method, signed.
    async fn request(&mut self, method: u16) -> Seen {
        let seen = self.seen().await;
        assert_eq!(seen.kind(), method, "{:x?}", seen.raw);
        assert!(seen.m().vouched(&self.auth));
        assert_eq!(seen.m().nonce, Some(&self.auth.nonce[..]));
        seen
    }

    async fn write(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).await.expect("a write");
        self.writer.flush().await.expect("a flush");
    }

    async fn grant(&mut self, to: &Seen, attrs: &[(u16, &[u8])]) {
        let reply = message(to.kind() | SUCCESS, &to.m().id, attrs, Some(&self.auth));
        self.write(&reply).await;
    }

    async fn refuse(&mut self, to: &Seen, code: u16) {
        let code = [0, 0, (code / 100) as u8, (code % 100) as u8];
        let attrs: [(u16, &[u8]); 3] = [
            (ERROR_CODE, &code),
            (REALM, b"test.invalid"),
            (NONCE, &self.auth.nonce),
        ];
        let reply = message(to.kind() | ERROR, &to.m().id, &attrs, None);
        self.write(&reply).await;
    }

    /// From now on this is the nonce; the first call also names the realm.
    fn nonce(&mut self, nonce: &[u8]) {
        let named = Message {
            realm: Some(b"test.invalid"),
            nonce: Some(nonce),
            ..Message::default()
        };
        self.auth.renew(&named).unwrap();
    }

    /// The first, unsigned Allocate and its 401; the signed one, not answered yet.
    async fn challenge(&mut self) -> Seen {
        let bare = self.seen().await;
        assert_eq!(bare.kind(), ALLOCATE);
        assert!(bare.m().signed.is_none());
        self.nonce(b"nonce-1");
        self.refuse(&bare, 401).await;
        self.request(ALLOCATE).await
    }

    async fn accept(&mut self) {
        self.accept_at(RELAYED).await;
    }

    async fn accept_at(&mut self, at: SocketAddrV4) {
        let asked = self.challenge().await;
        self.allocated(&asked, at, 600).await;
    }

    async fn allocated(&mut self, to: &Seen, at: SocketAddrV4, lifetime: u32) {
        let (at, lifetime) = (xor_address(at), lifetime.to_be_bytes());
        self.grant(to, &[(XOR_RELAYED_ADDRESS, &at), (LIFETIME, &lifetime)])
            .await;
    }

    async fn data(&mut self, from: SocketAddr, data: &[u8]) {
        let from = xor_address(v4(from));
        let attrs: [(u16, &[u8]); 2] = [(XOR_PEER_ADDRESS, &from), (DATA, data)];
        self.write(&message(DATA_INDICATION, &[7; 12], &attrs, None))
            .await;
    }
}

async fn open() -> (Relay, Server) {
    open_over(1 << 20).await
}

/// Open on a stream that holds `room` bytes each way.
async fn open_over(room: usize) -> (Relay, Server) {
    let (ours, theirs) = tokio::io::duplex(room);
    let mut server = Server::new(theirs);
    let c = creds(&[]);
    let (relay, ()) = tokio::join!(
        Relay::allocate(ours, &c, IP, Arc::default()),
        server.accept()
    );
    (relay.expect("open"), server)
}

/// A relay with one viewer whose channel is bound.
async fn bound() -> (Relay, Server) {
    bound_over(1 << 20).await
}

async fn bound_over(room: usize) -> (Relay, Server) {
    let (relay, mut server) = open_over(room).await;
    relay.send(&[DTLS, 1], viewer(1)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.grant(&asked, &[]).await;
    let asked = server.request(CHANNEL_BIND).await;
    server.grant(&asked, &[]).await;
    assert_eq!(server.seen().await.m().data, Some(&[DTLS, 1][..]));
    settle(&relay).await;
    (relay, server)
}

/// Let the relay's task handle all that was written to it.
async fn settle(_: &Relay) {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

fn counts(relay: &Relay) -> Counts {
    relay.shared.state().counts
}

async fn refused(script: impl AsyncFnOnce(&mut Server)) -> String {
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let mut server = Server::new(theirs);
    let c = creds(&[]);
    let (relay, ()) = tokio::join!(
        Relay::allocate(ours, &c, IP, Arc::default()),
        script(&mut server)
    );
    relay.err().expect("refused").to_string()
}

/// A STUN Binding request for `ufrag`.
fn check(ufrag: &str) -> Vec<u8> {
    let name = format!("{ufrag}:theirs");
    message(1, &[3; 12], &[(USERNAME, name.as_bytes())], None)
}

#[test]
fn the_signature_is_the_rfc_test_vectors() {
    // RFC 5769 §2.4: a request with long-term authentication.
    let hex = "000100602112a44278ad3433c6ad72c029da412e00060012e3839ee38388e383aae38383e382af\
               e382b900000015001c662f2f3439396b39353464364f4c33346f4c394653547679363473410014000b6578\
               616d706c652e6f72670000080014f67024656dd64a3e02b8e0712e85c9a28ca89666";
    let raw: Vec<u8> = (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
        .collect();
    let m = Message::parse(&raw).unwrap();
    let mut auth = Auth {
        username: "\u{30DE}\u{30C8}\u{30EA}\u{30C3}\u{30AF}\u{30B9}".into(),
        credential: "TheMatrIX".into(),
        ..Auth::default()
    };
    assert!(!m.vouched(&auth), "never before there is a key");
    auth.renew(&m).unwrap();
    assert!(m.vouched(&auth));
    auth.key[0] ^= 1;
    assert!(!m.vouched(&auth));
}

#[test]
fn an_address_survives_the_xor() {
    let value = xor_address(RELAYED);
    assert_eq!(read_address(&value), Some(RELAYED));
    let mut v6 = value;
    v6[1] = 2;
    assert_eq!(read_address(&v6), None);
    assert_eq!(read_address(&value[..7]), None);
}

#[test]
fn only_tcp_and_tls_addresses_are_dialled() {
    for (url, want) in [
        ("turn:h:3478?transport=tcp", Some((false, "h", 3478))),
        ("turns:h.x:443?transport=tcp", Some((true, "h.x", 443))),
        ("turn:h:3478?transport=udp", None),
        ("turn:h:3478", None),
        ("stun:h:3478?transport=tcp", None),
        ("turns::443?transport=tcp", None),
        ("turns:h:99999?transport=tcp", None),
        ("", None),
    ] {
        assert_eq!(target(url), want, "{url}");
    }
}

#[test]
fn private_addresses_are_told_from_public_ones() {
    for ip in [
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "127.0.0.1",
        "169.254.1.1",
        "100.64.0.1",
        "100.127.9.9",
        "198.18.0.1",
        "198.19.255.1",
        "0.1.2.3",
        "224.0.0.1",
        "255.255.255.255",
    ] {
        assert!(!public(ip.parse().unwrap()), "{ip}");
    }
    // Just past the ranges above.
    for ip in [
        [203, 0, 113, 1],
        [100, 128, 0, 1],
        [198, 20, 0, 1],
        [172, 32, 0, 1],
    ] {
        assert!(public(ip.into()), "{ip:?}");
    }
}

/// Every frame a stream holds, or the frames before the broken one and what is wrong with it.
fn split(input: &[u8], step: usize) -> (Vec<Vec<u8>>, Option<&'static str>, u64) {
    let (mut frames, mut out) = (Frames::default(), Vec::new());
    for mut part in input.chunks(step) {
        loop {
            match frames.take(&mut part) {
                Ok(true) => out.push(frames.buf.clone()),
                Ok(false) => break,
                Err(why) => return (out, Some(why), frames.oversized),
            }
            assert!(frames.buf.len() <= MAX_FRAME);
        }
        assert!(frames.buf.capacity() <= 2 * MAX_FRAME);
    }
    (out, None, frames.oversized)
}

#[test]
fn frames_come_whole_however_the_stream_is_cut() {
    let from = xor_address(RELAYED);
    let whole = [
        channel_data(0x4001, &[1, 2, 3, 4, 5]),
        message(
            DATA_INDICATION,
            &[1; 12],
            &[(XOR_PEER_ADDRESS, &from), (DATA, b"abc")],
            None,
        ),
        channel_data(0x4fff, &[]),
        message(REFRESH | SUCCESS, &[2; 12], &[], None),
        channel_data(0x4000, &[9; 1200]),
    ];
    // Between the second and the third: one of each kind that is too long to be taken.
    let mut stream = whole[..2].concat();
    stream.extend(channel_data(0x4000, &[0x99; 65_533]));
    stream.extend([0x00, 0x17, 0xff, 0xfc]);
    stream.extend([0x99; 16 + 65_532]);
    stream.extend(whole[2..].concat());
    for step in [1, 2, 3, 5, 7, 19, 1000, 16 * 1024, stream.len()] {
        assert_eq!(split(&stream, step), (whole.to_vec(), None, 2), "{step}");
    }
    let small = whole.concat();
    for at in 0..small.len() {
        let mut frames = Frames::default();
        let mut out = Vec::new();
        for mut part in [&small[..at], &small[at..]] {
            while frames.take(&mut part).unwrap() {
                out.push(frames.buf.clone());
            }
        }
        assert_eq!(out, whole, "cut at {at}");
    }
}

#[test]
fn broken_framing_is_named() {
    let ok = message(DATA_INDICATION, &[1; 12], &[(DATA, b"abcd")], None);
    let damaged = |at: usize, byte: u8| {
        let mut m = ok.clone();
        m[at] = byte;
        m
    };
    for (what, raw) in [
        ("first bits 10", vec![0x80, 0, 0, 0]),
        ("first bits 11", vec![0xff; 4]),
        ("a channel past 0x4fff", vec![0x50, 0, 0, 0]),
        ("the last reserved channel", vec![0x7f, 0xff, 0, 0]),
        ("a length of 7", damaged(3, 7)),
    ] {
        assert!(split(&raw, 1).1.is_some(), "{what}");
    }
    for (what, raw) in [
        ("a wrong cookie", damaged(4, 0)),
        ("an attribute past the end", damaged(23, 5)),
        ("a huge attribute", damaged(22, 0xff)),
        ("nothing", Vec::new()),
        ("half a header", ok[..19].to_vec()),
        ("half an attribute head", ok[..22].to_vec()),
        ("half a value", ok[..26].to_vec()),
    ] {
        assert!(Message::parse(&raw).is_err(), "{what}");
    }
}

fn state() -> State {
    let mut auth = Auth::default();
    let named = Message {
        realm: Some(b"r"),
        nonce: Some(b"n"),
        ..Message::default()
    };
    auth.renew(&named).unwrap();
    State {
        auth,
        relay_ip: IP,
        ufrag: b"ours".to_vec(),
        peers: Vec::new(),
        asked: Vec::new(),
        urgent: Lane::default(),
        video: Lane::default(),
        refresh_at: Instant::now() + REFRESH_FLOOR,
        end: None,
        answered: Arc::default(),
        counts: Counts::default(),
    }
}

/// Every truncation, every single damaged byte, and a lot of noise: never a panic, never a frame
/// over the limit.
#[tokio::test]
async fn no_input_panics() {
    let from = xor_address(v4(viewer(1)));
    let signed = {
        let s = state();
        message(
            REFRESH | SUCCESS,
            &[5; 12],
            &[(LIFETIME, &[0, 0, 2, 88])],
            Some(&s.auth),
        )
    };
    let samples = [
        signed,
        message(
            DATA_INDICATION,
            &[1; 12],
            &[(XOR_PEER_ADDRESS, &from), (DATA, &check("ours"))],
            None,
        ),
        message(
            ALLOCATE | ERROR,
            &[1; 12],
            &[(ERROR_CODE, &[0, 0, 4, 1]), (REALM, b"r")],
            None,
        ),
        channel_data(FIRST_CHANNEL, b"hello"),
    ];
    let mut s = state();
    s.send(&[DTLS], viewer(1), Instant::now()).unwrap();
    let mut feed = |raw: &[u8]| {
        for frame in split(raw, 11).0 {
            let _ = s.take(&frame, Instant::now());
        }
    };
    for sample in &samples {
        for at in 0..sample.len() {
            let _ = Message::parse(&sample[..at]);
            feed(&sample[..at]);
            for byte in [0, 1, 0x3f, 0x40, 0x7f, 0x80, 0xff] {
                let mut damaged = sample.clone();
                damaged[at] = byte;
                let _ = Message::parse(&damaged);
                feed(&damaged);
            }
        }
    }
    let mut seed = 1_u32;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed as u8
    };
    for _ in 0..5000 {
        let mut raw: Vec<u8> = (0..64).map(|_| noise()).collect();
        // Half of it with a plausible header, so that the attributes are reached.
        if noise() & 1 == 0 {
            raw[..8].copy_from_slice(&[0, 0x17, 0, 44, 0x21, 0x12, 0xa4, 0x42]);
            raw[20..24].copy_from_slice(&[0, noise() & 0x1f, 0, noise() & 0x3f]);
        }
        let _ = Message::parse(&raw);
        feed(&raw);
    }
}

#[tokio::test(start_paused = true)]
async fn a_session_from_the_allocation_to_the_farewell() {
    let (mut relay, mut server) = open().await;
    assert_eq!(relay.address(), RELAYED.into());
    // The first check goes right behind the permission it needs, with no wait for the answer.
    relay.send(&check("theirs"), viewer(1)).unwrap();
    let permission = server.request(CREATE_PERMISSION).await;
    assert_eq!(permission.m().peer, Some(v4(viewer(1))));
    let sent = server.seen().await;
    assert_eq!(sent.kind(), SEND_INDICATION);
    assert_eq!(sent.m().peer, Some(v4(viewer(1))));
    assert_eq!(sent.m().data, Some(&check("theirs")[..]));
    // DTLS asks for a channel and does not wait for it either.
    relay.send(&[DTLS, 1, 2], viewer(1)).unwrap();
    let bind = server.request(CHANNEL_BIND).await;
    assert_eq!(bind.m().peer, Some(v4(viewer(1))));
    assert_eq!(server.seen().await.kind(), SEND_INDICATION);
    server.grant(&permission, &[]).await;
    server.grant(&bind, &[]).await;
    server.data(viewer(1), b"by indication").await;
    server.write(&channel_data(0x4000, b"by channel")).await;
    for want in [&b"by indication"[..], b"by channel"] {
        assert_eq!(relay.recv().await.unwrap(), (want.to_vec(), viewer(1)));
    }
    relay.send(&[RTP, 1, 2, 3, 4], viewer(1)).unwrap();
    assert_eq!(
        server.seen().await.raw,
        channel_data(0x4000, &[RTP, 1, 2, 3, 4])
    );
    let ((), ()) = tokio::join!(relay.close(), async {
        let farewell = server.request(REFRESH).await;
        assert_eq!(farewell.m().lifetime, Some(0));
        server.grant(&farewell, &[]).await;
        assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
    });
}

/// Nothing of the session follows its end: what waited in either lane is dropped.
#[tokio::test(start_paused = true)]
async fn what_waits_does_not_go_before_the_farewell() {
    let (relay, mut server) = bound().await;
    relay.send(&[RTP, 1], viewer(1)).unwrap();
    relay.send(&[DTLS, 9], viewer(1)).unwrap();
    let ((), ()) = tokio::join!(relay.close(), async {
        let farewell = server.request(REFRESH).await;
        server.grant(&farewell, &[]).await;
        assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
    });
}

/// The network takes nothing while video waits, and the session ends: the video is gone at once, not
/// when the farewell first runs. Only the frame already being written goes out before it.
#[tokio::test(start_paused = true)]
async fn the_end_drops_waiting_video_before_the_writer_can_take_it() {
    let (relay, mut server) = bound_over(512).await;
    for n in 0..5 {
        relay
            .send(&[[RTP; 1000], [n; 1000]].concat(), viewer(1))
            .unwrap();
    }
    settle(&relay).await;
    assert_eq!(
        relay.shared.state().video.frames.len(),
        4,
        "one is being written"
    );
    let closing = relay.close();
    let first = channel_data(0x4000, &[[RTP; 1000], [0; 1000]].concat());
    assert!(server.seen().await.raw == first);
    let farewell = server.request(REFRESH).await;
    assert_eq!(farewell.m().lifetime, Some(0));
    let ((), ()) = tokio::join!(closing, async {
        server.grant(&farewell, &[]).await;
        assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
    });
}

#[tokio::test(start_paused = true)]
async fn a_farewell_without_an_answer_takes_half_a_second() {
    let (relay, _server) = open().await;
    let started = Instant::now();
    relay.close().await;
    assert_eq!(started.elapsed(), CLOSE_LIMIT);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_relay_closes_the_connection() {
    let (relay, mut server) = open().await;
    drop(relay);
    assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
}

#[tokio::test(start_paused = true)]
async fn an_allocation_on_other_terms_is_refused() {
    let elsewhere = SocketAddrV4::new([203, 0, 113, 10].into(), 50_000);
    for (at, lifetime) in [(elsewhere, 600), (RELAYED, 0)] {
        let why = refused(async |s| {
            let asked = s.challenge().await;
            s.allocated(&asked, at, lifetime).await;
        });
        assert!(why.await.starts_with("Terms"), "{at} {lifetime}");
    }
    let quota = refused(async |s| {
        let asked = s.challenge().await;
        s.refuse(&asked, 486).await;
    });
    assert_eq!(quota.await, "Refused(486)");
    let wrong_password = refused(async |s| {
        let asked = s.challenge().await;
        s.refuse(&asked, 401).await;
    });
    assert_eq!(wrong_password.await, "Refused(401)");
    let stale_twice = refused(async |s| {
        let asked = s.challenge().await;
        s.nonce(b"nonce-2");
        s.refuse(&asked, 438).await;
        let asked = s.request(ALLOCATE).await;
        s.refuse(&asked, 438).await;
    });
    assert_eq!(stale_twice.await, "Refused(438)");
    let no_nonce = refused(async |s| {
        let bare = s.seen().await;
        s.refuse(&bare, 401).await;
    });
    assert_eq!(no_nonce.await, "Refused(401)");
    // An answer signed with another key is as good as none.
    let unsigned = refused(async |s| {
        let asked = s.challenge().await;
        s.auth.key = [0; 16];
        s.allocated(&asked, RELAYED, 600).await;
        advance(REQUEST_LIMIT).await;
    });
    assert_eq!(unsigned.await, "Silent");
}

#[tokio::test(start_paused = true)]
async fn a_stale_nonce_costs_one_more_request_and_a_new_realm_is_refused() {
    let (relay, mut server) = open().await;
    relay.send(&[DTLS], viewer(1)).unwrap();
    let permission = server.request(CREATE_PERMISSION).await;
    let bind = server.request(CHANNEL_BIND).await;
    server.seen().await;
    server.nonce(b"nonce-2");
    server.refuse(&permission, 438).await;
    let again = server.request(CREATE_PERMISSION).await;
    assert_ne!(again.m().id, permission.m().id);
    server.refuse(&bind, 438).await;
    let again = server.request(CHANNEL_BIND).await;
    server.refuse(&again, 438).await;
    // The second 438 is final: nothing is asked again, and data goes on in indications.
    relay.send(&[DTLS, 2], viewer(1)).unwrap();
    assert_eq!(server.seen().await.m().data, Some(&[DTLS, 2][..]));

    let mut auth = Auth::default();
    let mut said = Message {
        realm: Some(b"one"),
        nonce: Some(b"n"),
        ..Message::default()
    };
    auth.renew(&said).unwrap();
    said.realm = Some(b"two");
    assert_eq!(auth.renew(&said), Err("the realm changed"));
    said.realm = None;
    assert!(auth.renew(&said).is_err());
}

#[tokio::test(start_paused = true)]
async fn each_thing_is_refreshed_once_a_period() {
    let (relay, mut server) = bound().await;
    relay.send(&check("x"), viewer(2)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.grant(&asked, &[]).await;
    server.seen().await;
    let started = Instant::now();
    let mut seen = Vec::new();
    while started.elapsed() < Duration::from_secs(960) || seen.len() < 11 {
        let Ok(asked) = timeout(Duration::from_secs(300), server.seen()).await else {
            break;
        };
        seen.push((started.elapsed().as_secs(), asked.kind()));
        server
            .grant(&asked, &[(LIFETIME, &600_u32.to_be_bytes())])
            .await;
    }
    let count = |kind| seen.iter().filter(|s| s.1 == kind).count();
    // By 960 s: the allocation every 300 s, the bound peer's channel and the other's permission
    // every 240.
    assert_eq!(count(REFRESH), 3, "{seen:?}");
    assert_eq!(count(CHANNEL_BIND), 4, "{seen:?}");
    assert_eq!(count(CREATE_PERMISSION), 4, "{seen:?}");
    drop(relay);
}

#[tokio::test(start_paused = true)]
async fn a_short_lifetime_does_not_make_a_storm() {
    let (relay, mut server) = open().await;
    let started = Instant::now();
    let asked = server.request(REFRESH).await;
    assert_eq!(started.elapsed().as_secs(), 300);
    server.grant(&asked, &[(LIFETIME, &[0, 0, 0, 1])]).await;
    let asked = server.request(REFRESH).await;
    assert_eq!(started.elapsed().as_secs(), 360);
    // Until it is answered there is no second one.
    assert!(timeout(REQUEST_LIMIT / 2, server.incoming.next())
        .await
        .is_err());
    server.grant(&asked, &[(LIFETIME, &[0, 0, 0, 1])]).await;
    drop(relay);
}

#[tokio::test(start_paused = true)]
async fn a_failed_refresh_ends_the_relay_at_once() {
    for (code, end) in [
        (Some(437), RelayEnd::Refused(437)),
        (Some(500), RelayEnd::Refused(500)),
        (None, RelayEnd::Silent),
    ] {
        let (mut relay, mut server) = open().await;
        let started = Instant::now();
        let asked = server.request(REFRESH).await;
        if let Some(code) = code {
            server.refuse(&asked, code).await;
        }
        assert_eq!(relay.recv().await, Err(end));
        let waited = if code.is_some() { 300 } else { 310 };
        assert_eq!(started.elapsed().as_secs(), waited);
        assert_eq!(relay.send(&[DTLS], viewer(1)), Err(Unsent::Ended));
    }
    let (mut relay, mut server) = open().await;
    let asked = server.request(REFRESH).await;
    server.grant(&asked, &[(LIFETIME, &[0; 4])]).await;
    assert_eq!(relay.recv().await, Err(RelayEnd::Terms("no lifetime")));
}

#[tokio::test(start_paused = true)]
async fn the_end_of_the_stream_and_a_broken_frame_end_the_relay_at_once() {
    let (mut relay, server) = open().await;
    drop(server);
    assert!(matches!(
        relay.recv().await,
        Err(RelayEnd::Gone | RelayEnd::Io(_))
    ));

    let (mut relay, mut server) = bound().await;
    server.write(&channel_data(0x4000, b"last")).await;
    server.write(&[0xff; 8]).await;
    assert_eq!(relay.recv().await, Ok((b"last".to_vec(), viewer(1))));
    assert!(matches!(relay.recv().await, Err(RelayEnd::Broken(_))));
    // The writer's half is gone with the reader's.
    assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
}

#[tokio::test(start_paused = true)]
async fn a_write_stuck_for_five_seconds_ends_the_relay() {
    let (mut relay, _server) = open_over(1024).await;
    let started = Instant::now();
    relay.send(&[RTP; 1200], viewer(1)).unwrap();
    // Sending goes on being instant while the socket takes nothing, and the queue stays bounded.
    let full = (0..1000).filter(|_| relay.send(&[RTP; 1200], viewer(1)) == Err(Unsent::Full));
    assert!(full.count() > 800);
    assert!(relay.shared.state().video.bytes <= VIDEO_BYTES);
    assert_eq!(started.elapsed(), Duration::ZERO);
    assert_eq!(relay.recv().await, Err(RelayEnd::Stuck));
    assert_eq!(started.elapsed(), WRITE_LIMIT);
}

#[tokio::test(start_paused = true)]
async fn control_goes_ahead_of_video_and_old_video_is_dropped() {
    let mut s = state();
    let now = Instant::now();
    for n in 0..3 {
        s.send(&[RTP, n], viewer(1), now).unwrap();
    }
    s.send(&[DTLS], viewer(1), now).unwrap();
    s.send(&check("x"), viewer(1), now).unwrap();
    s.send(&[RTP, 3], viewer(1), now + VIDEO_AGE).unwrap();
    s.tick(now + VIDEO_AGE).unwrap();
    assert_eq!((s.video.frames.len(), s.counts.old), (4, 0));
    s.tick(now + VIDEO_AGE + Duration::from_millis(1)).unwrap();
    assert_eq!((s.video.frames.len(), s.counts.old), (1, 3));
    // The permission, the channel, then what is not RTP in the order it came.
    let mut kinds = Vec::new();
    while let Some(frame) = s.urgent.pop() {
        let m = Message::parse(&frame).unwrap();
        kinds.push((m.kind, m.data.map(Kind::of)));
    }
    assert_eq!(
        kinds,
        [
            (CREATE_PERMISSION, None),
            (CHANNEL_BIND, None),
            (SEND_INDICATION, Some(Kind::Dtls)),
            (SEND_INDICATION, Some(Kind::Stun)),
        ]
    );
    assert_eq!(s.urgent.bytes, 0);
    s.video.pop().unwrap();
    assert_eq!(s.video.bytes, 0);
}

#[tokio::test(start_paused = true)]
async fn requests_fit_when_the_urgent_lane_is_full() {
    let mut s = state();
    let now = Instant::now();
    while s.send(&[DTLS; 1200], viewer(1), now).is_ok() {}
    assert_eq!(s.send(&[DTLS; 1200], viewer(1), now), Err(Unsent::Full));
    let frames = s.urgent.frames.len();
    assert_eq!(s.send(&[DTLS; 1200], viewer(2), now), Err(Unsent::Full));
    assert_eq!(
        s.urgent.frames.len(),
        frames + 2,
        "its permission and its channel"
    );
    // Video has its own room.
    s.send(&[RTP; 1200], viewer(1), now).unwrap();
    // New addresses cannot pile requests up by taking one place over and over.
    for n in 3..250 {
        let _ = s.send(&check("x"), viewer(n), now);
    }
    assert_eq!(s.peers.len(), MAX_PEERS);
    assert!(s.urgent.bytes < URGENT_BYTES + MAX_PEERS * 200);
}

/// The writer sits in one frame for a second: what was queued behind it is old, what comes now is not.
#[tokio::test(start_paused = true)]
async fn fresh_video_survives_a_stalled_writer() {
    let (relay, mut server) = open_over(1024).await;
    while relay.send(&[RTP; 1200], viewer(1)).is_ok() {}
    settle(&relay).await;
    // The writer has taken the first one; the room it left is filled again.
    while relay.send(&[RTP; 1200], viewer(1)).is_ok() {}
    let waiting = relay.shared.state().video.frames.len() as u64;
    assert!(waiting > 100);
    advance(Duration::from_secs(1)).await;
    for n in 0..3 {
        assert_eq!(relay.send(&[RTP, n], viewer(1)), Ok(()));
    }
    assert_eq!(counts(&relay).old, waiting);
    server.request(CREATE_PERMISSION).await;
    server.request(CHANNEL_BIND).await;
    let stuck = server.seen().await;
    assert_eq!(stuck.m().data, Some(&[RTP; 1200][..]));
    for n in 0..3 {
        assert_eq!(server.seen().await.m().data, Some(&[RTP, n][..]));
    }
}

#[tokio::test(start_paused = true)]
async fn the_relay_sees_control_before_the_video_queued_ahead_of_it() {
    let (relay, mut server) = bound().await;
    for n in 0..3 {
        relay.send(&[RTP, n], viewer(1)).unwrap();
    }
    relay.send(&[DTLS, 9], viewer(1)).unwrap();
    relay.send(&check("x"), viewer(1)).unwrap();
    relay.send(&check("x"), viewer(2)).unwrap();
    assert_eq!(server.seen().await.raw, channel_data(0x4000, &[DTLS, 9]));
    assert_eq!(server.seen().await.raw, channel_data(0x4000, &check("x")));
    server.request(CREATE_PERMISSION).await;
    assert_eq!(server.seen().await.m().peer, Some(v4(viewer(2))));
    for n in 0..3 {
        assert_eq!(server.seen().await.raw, channel_data(0x4000, &[RTP, n]));
    }
}

#[tokio::test(start_paused = true)]
async fn what_may_not_be_asked_never_reaches_the_relay() {
    let (relay, mut server) = open().await;
    for to in [
        "192.168.1.5:4000",
        "10.0.0.1:1",
        "100.64.3.2:4000",
        "127.0.0.1:9",
        "[2001:db8::1]:4000",
    ] {
        let sent = relay.send(&[DTLS], to.parse().unwrap());
        assert_eq!(sent, Err(Unsent::NotPublic), "{to}");
    }
    assert_eq!(relay.send(&[DTLS], RELAYED.into()), Err(Unsent::NotPublic));
    let long = relay.send(&[DTLS; MAX_DATAGRAM + 1], viewer(1));
    assert_eq!(long, Err(Unsent::TooLong));
    settle(&relay).await;
    assert!(timeout(Duration::from_secs(60), server.incoming.next())
        .await
        .is_err());
}

#[tokio::test(start_paused = true)]
async fn a_403_is_remembered_for_the_address_and_holds_nobody_else() {
    let (relay, mut server) = open().await;
    let other_port = SocketAddr::new(viewer(1).ip(), 4001);
    for to in [viewer(1), other_port, viewer(2)] {
        relay.send(&check("x"), to).unwrap();
    }
    let first = server.request(CREATE_PERMISSION).await;
    server.seen().await;
    let second = server.request(CREATE_PERMISSION).await;
    server.seen().await;
    server.request(CREATE_PERMISSION).await;
    server.seen().await;
    server.refuse(&first, 403).await;
    server.grant(&second, &[]).await;
    settle(&relay).await;
    for to in [viewer(1), other_port, SocketAddr::new(viewer(1).ip(), 4002)] {
        assert_eq!(relay.send(&check("x"), to), Err(Unsent::Refused));
    }
    relay.send(&check("x"), viewer(2)).unwrap();
    assert_eq!(server.seen().await.m().peer, Some(v4(viewer(2))));
    // At the next refresh only the other address is asked about.
    let asked = server.request(CREATE_PERMISSION).await;
    assert_eq!(asked.m().peer, Some(v4(viewer(2))));
    assert!(timeout(Duration::from_secs(30), server.incoming.next())
        .await
        .is_err());
}

#[tokio::test(start_paused = true)]
async fn a_peer_request_that_fails_otherwise_ends_nothing() {
    let (relay, mut server) = open().await;
    relay.send(&check("x"), viewer(1)).unwrap();
    server.request(CREATE_PERMISSION).await;
    server.seen().await;
    relay.send(&check("x"), viewer(2)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.seen().await;
    server.refuse(&asked, 508).await;
    settle(&relay).await;
    let started = Instant::now();
    advance(REQUEST_LIMIT + Duration::from_secs(1)).await;
    settle(&relay).await;
    assert!(relay.shared.state().asked.is_empty(), "both came to an end");
    relay.send(&check("x"), viewer(1)).unwrap();
    assert_eq!(server.seen().await.kind(), SEND_INDICATION);
    // Both are asked again a minute after they failed, one by its answer and one by its silence.
    let asked = server.request(CREATE_PERMISSION).await;
    assert_eq!(asked.m().peer, Some(v4(viewer(2))));
    assert_eq!(started.elapsed(), REFRESH_FLOOR);
    server.grant(&asked, &[]).await;
    let asked = server.request(CREATE_PERMISSION).await;
    assert_eq!(asked.m().peer, Some(v4(viewer(1))));
    assert!(started.elapsed() <= REQUEST_LIMIT + REFRESH_FLOOR + Duration::from_secs(1));
    // An answer that there is no allocation is about more than the peer.
    server.refuse(&asked, 437).await;
    let mut relay = relay;
    assert_eq!(relay.recv().await, Err(RelayEnd::Refused(437)));
}

#[tokio::test(start_paused = true)]
async fn sixteen_peers_and_no_more() {
    let (relay, _server) = open().await;
    for n in 0..MAX_PEERS as u8 {
        relay.send(&[DTLS], viewer(n)).unwrap();
    }
    assert_eq!(
        relay.send(&check("x"), viewer(99)),
        Err(Unsent::TooManyPeers)
    );
    relay.send(&check("x"), viewer(0)).unwrap();
}

/// Every ICE restart brings new addresses; those only checked give their places up, and the one with
/// a channel and the refused one stay.
#[tokio::test(start_paused = true)]
async fn addresses_of_several_generations_fit() {
    let (log, _logging) = written();
    let (mut relay, mut server) = bound().await;
    relay.send(&check("x"), viewer(2)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.seen().await;
    server.refuse(&asked, 403).await;
    settle(&relay).await;
    let mut requests = Vec::new();
    for n in 10..55 {
        relay.send(&check("x"), viewer(n)).unwrap();
        let asked = server.request(CREATE_PERMISSION).await;
        assert_eq!(asked.m().peer, Some(v4(viewer(n))));
        assert_eq!(server.seen().await.m().peer, Some(v4(viewer(n))));
        requests.push(asked);
        advance(Duration::from_millis(100)).await;
    }
    assert_eq!(relay.shared.state().peers.len(), MAX_PEERS);
    assert_eq!(relay.shared.state().asked.len(), MAX_PEERS - 2);
    // Late refusals of addresses that are gone say nothing about those in their places.
    let gone = requests.len() - (MAX_PEERS - 2);
    for asked in &requests[..gone] {
        server.refuse(asked, 403).await;
    }
    settle(&relay).await;
    assert_eq!(counts(&relay).unmatched, gone as u64);
    // A place taken over is counted, not written about: addresses are the viewer's to invent.
    assert_eq!(counts(&relay).reused, gone as u64);
    assert_eq!(log.text().matches("a new peer").count(), MAX_PEERS);
    // Of the answers about a peer, the channel's and the refusal.
    assert_eq!(log.text().matches("relay: answered").count(), 4);
    for n in 41..55 {
        assert_eq!(relay.send(&check("x"), viewer(n)), Ok(()), "{n}");
        assert_eq!(server.seen().await.m().peer, Some(v4(viewer(n))));
    }
    assert_eq!(relay.send(&check("x"), viewer(2)), Err(Unsent::Refused));
    server.write(&channel_data(0x4000, b"viewer 1")).await;
    assert_eq!(relay.recv().await, Ok((b"viewer 1".to_vec(), viewer(1))));
    relay.send(&[DTLS], viewer(1)).unwrap();
    assert_eq!(server.seen().await.raw, channel_data(0x4000, &[DTLS]));
}

#[tokio::test(start_paused = true)]
async fn after_a_403_nothing_from_the_address_is_delivered() {
    // The refusal comes for another port of the bound peer's address, then for its own channel.
    for own in [false, true] {
        let (mut relay, mut server) = bound().await;
        relay.set_ufrag("ours");
        let other = SocketAddr::new(viewer(1).ip(), 4001);
        let asked = if own {
            server.request(CHANNEL_BIND).await
        } else {
            relay.send(&check("x"), other).unwrap();
            let asked = server.request(CREATE_PERMISSION).await;
            server.seen().await;
            asked
        };
        server.write(&channel_data(0x4000, b"before")).await;
        server.data(viewer(1), b"before").await;
        for _ in 0..2 {
            assert_eq!(relay.recv().await, Ok((b"before".to_vec(), viewer(1))));
        }
        server.refuse(&asked, 403).await;
        server.write(&channel_data(0x4000, b"after")).await;
        for from in [viewer(1), other] {
            server.data(from, &check("ours")).await;
        }
        settle(&relay).await;
        assert!(relay.inbound.try_recv().is_err(), "own: {own}");
        let seen = counts(&relay);
        assert_eq!((seen.unknown_channel, seen.stranger), (1, 2), "own: {own}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_403_on_the_first_channel_refuses_the_address() {
    let (relay, mut server) = open().await;
    relay.send(&[DTLS], viewer(1)).unwrap();
    let permission = server.request(CREATE_PERMISSION).await;
    let bind = server.request(CHANNEL_BIND).await;
    server.grant(&permission, &[]).await;
    server.refuse(&bind, 403).await;
    settle(&relay).await;
    let other = SocketAddr::new(viewer(1).ip(), 4001);
    for to in [viewer(1), other] {
        assert_eq!(relay.send(&[DTLS], to), Err(Unsent::Refused));
    }
    assert_eq!(relay.send(&[DTLS], viewer(2)), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_comes_after_the_farewell_does_no_harm() {
    let (relay, mut server) = open().await;
    relay.send(&[DTLS], viewer(1)).unwrap();
    server.request(CREATE_PERMISSION).await;
    let bind = server.request(CHANNEL_BIND).await;
    server.seen().await;
    let ((), ()) = tokio::join!(relay.close(), async {
        let farewell = server.request(REFRESH).await;
        server.grant(&bind, &[]).await;
        // The relay's task is alive and goes on waiting for the answer to the farewell.
        let more = timeout(CLOSE_LIMIT / 2, server.incoming.next()).await;
        assert!(more.is_err(), "{more:?}");
        server.grant(&farewell, &[]).await;
        assert_eq!(server.incoming.next().await, Err(RelayEnd::Gone));
    });
}

#[tokio::test(start_paused = true)]
async fn data_before_the_allocation_is_dropped() {
    let (ours, theirs) = tokio::io::duplex(1 << 16);
    let mut server = Server::new(theirs);
    let c = creds(&[]);
    let (relay, ()) = tokio::join!(Relay::allocate(ours, &c, IP, Arc::default()), async {
        server.data(viewer(1), b"early").await;
        let asked = server.challenge().await;
        server.data(viewer(1), &check("ours")).await;
        server.write(&channel_data(0x4000, b"early")).await;
        server.allocated(&asked, RELAYED, 600).await;
    });
    let mut relay = relay.unwrap();
    assert_eq!(relay.address(), RELAYED.into());
    assert!(relay.inbound.try_recv().is_err());
    let seen = counts(&relay);
    assert_eq!((seen.stranger, seen.unknown_channel), (2, 1));
}

#[tokio::test(start_paused = true)]
async fn only_what_the_signature_covers_counts() {
    let mut s = state();
    let now = Instant::now();
    s.ask(What::Refresh, false, now);
    let (id, auth) = (s.asked[0].id, &s.auth);
    let long = 1200_u32.to_be_bytes();
    let signed = message(REFRESH | SUCCESS, &id, &[(LIFETIME, &long)], Some(auth));
    let covered = Message::parse(&signed).unwrap().signed.unwrap().0;
    // The length, bytes 2 and 3, is not what was sent: the signature is checked over its own.
    for at in (0..covered).filter(|at| !(2..4).contains(at)) {
        let mut damaged = signed.clone();
        damaged[at] ^= 1;
        let taken = Message::parse(&damaged).is_ok_and(|m| m.vouched(&s.auth));
        assert!(!taken, "byte {at}");
    }
    let mut damaged = signed.clone();
    damaged[27] ^= 1;
    assert_eq!(s.take(&damaged, now), Ok(None));
    assert_eq!((s.counts.unmatched, s.asked.len()), (1, 1));

    // A lifetime of nothing and another relay's address, put behind the signature.
    let elsewhere = xor_address(v4(viewer(1)));
    let extra = message(
        0,
        &id,
        &[(LIFETIME, &[0; 4]), (XOR_RELAYED_ADDRESS, &elsewhere)],
        None,
    );
    let mut longer = [&signed[..], &extra[20..]].concat();
    let len = (longer.len() - 20) as u16;
    longer[2..4].copy_from_slice(&len.to_be_bytes());
    let m = Message::parse(&longer).unwrap();
    assert_eq!((m.lifetime, m.relayed), (Some(1200), None));
    assert_eq!(s.take(&longer, now), Ok(None));
    assert_eq!(s.refresh_at, now + Duration::from_secs(600));
    assert!(s.asked.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_flood_is_counted_in_one_line() {
    let (log, _logging) = written();
    let (relay, mut server) = bound().await;
    let before = log.text().lines().count();
    for _ in 0..1000 {
        server.write(&message(PERMITTED, &[1; 12], &[], None)).await;
        settle(&relay).await;
    }
    assert_eq!(counts(&relay).unmatched, 1000);
    assert_eq!(log.text().lines().count(), before);
    drop(relay);
    let log = log.text();
    let last = log.lines().last().unwrap();
    assert!(
        last.contains("relay: dropped") && last.contains("unmatched: 1000"),
        "{last}"
    );
}

#[tokio::test(start_paused = true)]
async fn from_an_unknown_port_only_a_check_for_us_passes() {
    let (mut relay, mut server) = bound().await;
    let moved = SocketAddr::new(viewer(1).ip(), 9999);
    server.data(moved, &check("ours")).await;
    settle(&relay).await;
    assert_eq!(counts(&relay).stranger, 1, "no ufrag is known yet");
    relay.set_ufrag("ours");
    let mut answer = check("ours");
    answer[0] = 1;
    for (from, data) in [
        (moved, vec![DTLS, 1]),
        (moved, vec![RTP; 20]),
        (moved, check("theirs")),
        (moved, check("our")),
        (moved, answer),
        (moved, Vec::new()),
        (viewer(7), check("ours")),
    ] {
        server.data(from, &data).await;
    }
    server.data(moved, &check("ours")).await;
    assert_eq!(relay.recv().await, Ok((check("ours"), moved)));
    assert_eq!(counts(&relay).stranger, 8);
    // Our answer to it makes it a peer, and then anything passes.
    relay.send(&[1, 1], moved).unwrap();
    server.data(moved, &[DTLS, 1]).await;
    assert_eq!(relay.recv().await, Ok((vec![DTLS, 1], moved)));
    // After an ICE restart the old name opens nothing.
    relay.set_ufrag("new");
    server
        .data(SocketAddr::new(moved.ip(), 1), &check("ours"))
        .await;
    settle(&relay).await;
    assert_eq!(counts(&relay).stranger, 9);
}

#[tokio::test(start_paused = true)]
async fn what_makes_no_sense_is_counted_and_skipped() {
    let (mut relay, mut server) = bound().await;
    relay.send(&check("x"), viewer(2)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.write(&channel_data(0x4001, b"not bound")).await;
    server.write(&channel_data(0x4fff, b"nobody")).await;
    server.write(&channel_data(0x4000, &[1; 5000])).await;
    // An answer to nothing, a request, an unknown method, a data indication without data.
    for kind in [
        PERMITTED,
        ALLOCATE,
        0x0fff & !CLASS,
        BOUND | ERROR,
        DATA_INDICATION,
    ] {
        server.write(&message(kind, &[1; 12], &[], None)).await;
    }
    // The right number, no signature.
    let id = asked.m().id;
    server.write(&message(PERMITTED, &id, &[], None)).await;
    server.write(&channel_data(0x4000, b"still here")).await;
    assert_eq!(relay.recv().await.unwrap().0, b"still here");
    let want = Counts {
        unknown_channel: 2,
        oversized: 1,
        unmatched: 5,
        stranger: 1,
        ..Counts::default()
    };
    assert_eq!(counts(&relay), want);
    assert_eq!(
        relay.shared.state().asked.len(),
        1,
        "still waiting for a signed answer"
    );
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_does_not_read_loses_packets_and_not_the_relay() {
    let (mut relay, mut server) = bound().await;
    for n in 0..INBOUND + 10 {
        server.write(&channel_data(0x4000, &[n as u8])).await;
    }
    settle(&relay).await;
    while counts(&relay).loop_behind < 10 {
        tokio::task::yield_now().await;
    }
    for n in 0..INBOUND {
        assert_eq!(relay.recv().await.unwrap().0, [n as u8]);
    }
    server.write(&channel_data(0x4000, b"next")).await;
    assert_eq!(relay.recv().await.unwrap().0, b"next");
}

/// A relay's port here, under a name that is nowhere: only `relay_ip` is connected to.
async fn listen() -> (tokio::net::TcpListener, String) {
    let listener = tokio::net::TcpListener::bind((HERE, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, format!("turn:relay.invalid:{port}?transport=tcp"))
}

/// The first address accepts and says nothing; the second one opens without waiting for it.
#[tokio::test]
async fn two_addresses_race() {
    let ((silent, first), (listener, second)) = (listen().await, listen().await);
    let (log, _logging) = written();
    let c = creds(&[first.clone(), second.clone()]);
    let (relay, _server) = tokio::join!(
        async {
            let started = Instant::now();
            let relay = Relay::open(&c, HERE, &Arc::default()).await.unwrap();
            assert!(started.elapsed() < OPEN_LIMIT / 2);
            relay
        },
        async {
            let mut server = Server::new(listener.accept().await.unwrap().0);
            server.accept_at(SocketAddrV4::new(HERE, 50_000)).await;
            server
        }
    );
    assert_eq!(relay.address(), SocketAddrV4::new(HERE, 50_000).into());
    let log = log.text();
    let won: Vec<_> = log.lines().filter(|l| l.contains("relay: open")).collect();
    assert!(won.len() == 1 && won[0].contains(&second), "{log}");
    assert!(!log.contains("very-secret") && !log.contains("1900000000"));
    // The loser's connection is closed.
    let (mut lost, _) = silent.accept().await.unwrap();
    let mut rest = Vec::new();
    timeout(Duration::from_secs(1), lost.read_to_end(&mut rest))
        .await
        .expect("closed")
        .ok();
}

#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl io::Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Written {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

/// Everything this thread logs from now on, until the second value is dropped. The tests' runtime
/// has one thread, so the relay's own task writes here too.
fn written() -> (Written, impl Sized) {
    let log = Written::default();
    let to = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || to.clone())
        .finish();
    // While there is only one subscriber, a log line first reached on another test's thread is
    // switched off for all; with a second one it is not.
    let second = tracing::Dispatch::new(tracing_subscriber::registry());
    (log, (tracing::subscriber::set_default(subscriber), second))
}

/// All five seconds pass, a name that is no address fails at once, and nothing secret is written.
#[tokio::test]
async fn an_opening_that_fails_says_so_without_the_credentials() {
    let (log, _logging) = written();
    let (_silent, first) = listen().await;
    let started = Instant::now();
    let c = creds(&[first, "turn:127.0.0.1:1?transport=udp".into()]);
    let error = Relay::open(&c, HERE, &Arc::default())
        .await
        .err()
        .expect("silent");
    assert!(started.elapsed() >= OPEN_LIMIT);
    assert!(!format!("{error:?}{c:?}").contains("very-secret"));
    assert!(Relay::open(&creds(&[]), IP, &Arc::default()).await.is_err());
    let (relay, mut server) = open().await;
    relay.send(&[DTLS], viewer(1)).unwrap();
    let asked = server.request(CREATE_PERMISSION).await;
    server.request(CHANNEL_BIND).await;
    server.seen().await;
    server.nonce(b"nonce-2");
    server.refuse(&asked, 438).await;
    server.request(CREATE_PERMISSION).await;
    drop(server);
    settle(&relay).await;
    relay.close().await;
    let log = log.text();
    assert!(
        log.contains("relay: not open in time") && log.contains("relay: dead"),
        "{log}"
    );
    for secret in ["very-secret", "1900000000", "nonce-2"] {
        assert!(!log.contains(secret), "{secret}: {log}");
    }
}

/// The certificate is the system's to check: one nobody vouches for is refused. Not on Windows:
/// there the test's own server would have to put its key into the user's key store.
#[cfg(not(windows))]
#[tokio::test]
async fn an_untrusted_certificate_is_refused() {
    use base64::prelude::{Engine as _, BASE64_STANDARD};
    let pem = |label: &str, der: &[u8]| {
        let body = BASE64_STANDARD.encode(der);
        format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n")
    };
    let key = rcgen::KeyPair::generate_rsa_for(&rcgen::PKCS_RSA_SHA256, rcgen::RsaKeySize::_2048)
        .unwrap();
    let cert = rcgen::CertificateParams::new(vec!["localhost".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let identity = native_tls::Identity::from_pkcs8(
        pem("CERTIFICATE", cert.der()).as_bytes(),
        pem("PRIVATE KEY", &key.serialize_der()).as_bytes(),
    )
    .unwrap();
    let acceptor = native_tls::TlsAcceptor::new(identity).unwrap();
    let acceptor = tokio_native_tls::TlsAcceptor::from(acceptor);
    let (listener, url) = listen().await;
    tokio::spawn(async move {
        let _ = acceptor.accept(listener.accept().await.unwrap().0).await;
    });
    let url = url.replace("turn:relay.invalid", "turns:localhost");
    let error = Relay::open(&creds(&[url]), HERE, &Arc::default())
        .await
        .err()
        .expect("refused");
    let error = format!("{error:#}").to_lowercase();
    assert!(error.contains("tls") && error.contains("cert"), "{error}");
}
