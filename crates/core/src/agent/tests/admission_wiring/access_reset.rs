//! The access reset (`crate::agent::access_reset`) on the orchestrator, with a real trusted list.

use super::*;
use crate::agent::AccessReset;
use crate::agent::PairAnswer;
use crate::own_windows::TrustWindows;
use crate::viewer_keys::{Attempt, ClientKind, Lookup, Platform, Removal, ViewerKey};
use afklink_protocol::BindingRole;

/// Every frame sent so far, by kind, and the sessions ended with their reasons.
fn sent(c: &mut Ctx) -> (Vec<&'static str>, Vec<(String, String)>) {
    let (mut kinds, mut ended) = (Vec::new(), Vec::new());
    while let Ok(m) = c.rx.try_recv() {
        kinds.push(m.kind());
        if let AgentToServer::SessionEnd {
            session_id, reason, ..
        } = m
        {
            ended.push((session_id, reason.unwrap_or_default()));
        }
    }
    (kinds, ended)
}

fn resets(kinds: &[&str]) -> usize {
    kinds.iter().filter(|k| **k == "access_reset").count()
}

fn press(c: &mut Ctx) {
    lock(&c.agent.state).connected = true;
    c.agent.reset_access(&c.tx);
}

fn turn(c: &mut Ctx) -> bool {
    c.agent.reset_turn(&c.tx)
}

fn status(c: &Ctx) -> Option<AccessReset> {
    lock(&c.agent.state).access_reset
}

async fn settle(c: &mut Ctx) {
    settle_trusted(&mut c.agent, &c.tx).await;
}

async fn answer(c: &mut Ctx, ok: bool) {
    let done = ServerToAgent::AccessResetDone { ok };
    c.agent.handle_server_msg(done, &c.tx).await;
}

/// Pressed, written, asked: waiting for the server.
async fn asked(c: &mut Ctx) {
    press(c);
    settle(c).await;
    assert!(!turn(c));
    let (kinds, _) = sent(c);
    assert_eq!(resets(&kinds), 1, "{kinds:?}");
}

fn people() -> [BindingInfo; 2] {
    [
        role_binding(1, Some(BindingRole::Owner)),
        role_binding(2, Some(BindingRole::Guest)),
    ]
}

/// The whole way in either mode: every session and request ends, a new one — a guest's, the
/// owner's from his confirmed device — is refused while it goes on, the request goes out once and
/// only after the wipe is on disk, and after the yes nobody is bound, sessions are decided by
/// the usual rules again, and the switch and the PC's identity are as they were.
#[tokio::test]
async fn everybody_goes_and_the_server_is_asked_only_after_the_disk() {
    for strict in [false, true] {
        let mut c = ctx(strict);
        let config = lock(&c.agent.config).clone();
        request(&mut c, "s-live", 1, true).await;
        let _peer = make_live(&mut c, "s-live");
        request(&mut c, "s-waits", 1, true).await;
        sent(&mut c);
        let (release, gate) = std::sync::mpsc::channel();
        c.agent.trusted.gate_jobs(gate);

        press(&mut c);
        assert_eq!(status(&c), Some(AccessReset::Busy));
        assert!(c.agent.sessions.is_empty() && c.agent.pending.is_empty());
        assert!(!turn(&mut c));
        let (kinds, ended) = sent(&mut c);
        assert_eq!(resets(&kinds), 0, "the write has not landed");
        for sid in ["s-live", "s-waits"] {
            assert!(
                ended.contains(&(sid.into(), "owner_ended".into())),
                "{ended:?}"
            );
        }
        for (sid, uid) in [("n-owner", 1), ("n-guest", 2)] {
            request(&mut c, sid, uid, true).await;
            assert!(c.agent.pending.is_empty(), "{sid}");
            assert_eq!(sent(&mut c).1, [(sid.into(), "owner_ended".into())]);
        }
        // A second press changes nothing.
        press(&mut c);

        for _ in 0..4 {
            let _ = release.send(());
        }
        settle(&mut c).await;
        assert!(!turn(&mut c));
        assert!(!turn(&mut c));
        assert_eq!(resets(&sent(&mut c).0), 1, "once");
        let disk = TrustStore::open_in(&c.dir);
        for kid in [&c.owner.1, &c.guest.1] {
            assert!(matches!(disk.lookup(kid), Lookup::Removed(_)));
        }
        assert_eq!(disk.switches().unwrap().trusted_devices_mode, strict);
        request(&mut c, "n-late", 1, true).await;
        assert_eq!(sent(&mut c).1, [("n-late".into(), "owner_ended".into())]);

        answer(&mut c, true).await;
        assert_eq!(status(&c), None);
        assert!(lock(&c.agent.state).bindings.is_empty());
        assert!(!turn(&mut c));
        settle(&mut c).await;
        assert_eq!(resets(&sent(&mut c).0), 0, "never repeated");
        // The owner's old device: refused by the usual rules.
        let nonce = request(&mut c, "s-after", 1, true).await;
        assert_eq!(c.agent.pending.contains_key("s-after"), strict);
        let ended = sent(&mut c).1;
        if strict {
            assert!(ended.is_empty(), "waits for the proof: {ended:?}");
            let p = proof(&c, &c.owner, "s-after", &nonce);
            offer_with(&mut c, "s-after", &FP, Some(p)).await;
            settle(&mut c).await;
            let ended = sent(&mut c).1;
            assert_eq!(ended, [("s-after".into(), "key_revoked".into())]);
        } else {
            assert_eq!(ended, [("s-after".into(), "unbound".into())]);
        }
        assert!(!c.agent.pending.contains_key("s-after"));
        assert_eq!(c.agent.admission_strict(), strict);
        let now = lock(&c.agent.config).clone();
        assert_eq!((now.device_id, now.name), (config.device_id, config.name));
    }
}

/// Guest 2 sees the whole screen, and so does the owner by his own switch.
fn whole_screen(c: &Ctx) {
    c.agent.game_access.set_roles(&people(), "test: bound");
    let mut config = lock(&c.agent.config);
    config.game_only = true;
    config.game_only_for_guests = true;
    config.whole_screen_guests = [2].into();
    let policy = crate::game_access::GamePolicy::from_config(&config);
    c.agent.game_access.set_policy(policy, "test: chosen");
}

fn whole_screen_list(c: &Ctx) -> Vec<i64> {
    let list = lock(&c.agent.config).whole_screen_guests.clone();
    list.into_iter().collect()
}

/// The list of who sees the whole screen goes with the trusted devices: there until their wipe is on
/// disk, empty in force once the server is asked. A person bound again sees the games only; the
/// owner's switch stays on, for whoever is the owner.
#[tokio::test]
async fn the_whole_screens_list_goes_with_the_devices() {
    let mut c = ctx(false);
    whole_screen(&c);
    press(&mut c);
    settle(&mut c).await;
    assert_eq!(whole_screen_list(&c), [2], "until the wipe is taken in");
    assert_eq!(resets(&sent(&mut c).0), 0);
    assert!(!turn(&mut c));
    assert_eq!(resets(&sent(&mut c).0), 1);
    assert!(
        whole_screen_list(&c).is_empty(),
        "with the server only asked"
    );
    assert!(c.agent.game_access.policy().whole_screen.is_empty());
    answer(&mut c, true).await;

    for (telegram_user_id, role) in [(1, BindingRole::Owner), (2, BindingRole::Guest)] {
        let again = ServerToAgent::BindingAdded {
            telegram_user_id,
            username: None,
            first_name: None,
            role: Some(role),
            via: None,
            parties: Vec::new(),
        };
        c.agent.handle_server_msg(again, &c.tx).await;
    }
    let bindings = lock(&c.agent.state).bindings.clone();
    let games_only = |uid| {
        let cell = c.agent.game_access.open("s-again", uid, &bindings);
        cell.current().0.is_game()
    };
    assert!(games_only(2), "the guest starts over");
    assert!(!games_only(1), "the owner's switch stays");
}

/// Nothing wiped, nobody taken off the whole screen's list.
#[tokio::test]
async fn a_failed_reset_keeps_the_whole_screens_list() {
    for online in [false, true] {
        let mut c = ctx(false);
        whole_screen(&c);
        let (_release, gate) = std::sync::mpsc::channel();
        c.agent.trusted.gate_jobs(gate);
        lock(&c.agent.state).connected = online;
        c.agent.reset_access(&c.tx);
        if online {
            c.agent.reset.as_mut().unwrap().until = Instant::now();
            assert!(!turn(&mut c));
        }
        assert_eq!(status(&c), Some(AccessReset::Failed));
        assert_eq!(whole_screen_list(&c), [2], "online {online}");
    }
}

/// Without a connection nothing is wiped, ended or sent.
#[tokio::test]
async fn offline_nothing_happens() {
    let mut c = ctx(true);
    request(&mut c, "s1", 1, true).await;
    let _peer = make_live(&mut c, "s1");
    sent(&mut c);
    lock(&c.agent.state).connected = false;
    let cmd = AgentCommand::ResetAccess;
    c.agent.handle_command(cmd, &c.tx).await;
    settle(&mut c).await;
    assert!(!turn(&mut c));
    assert_eq!(status(&c), Some(AccessReset::Failed));
    assert!(sent(&mut c).0.is_empty());
    assert!(c.agent.sessions.contains_key("s1"));
    let store = c.agent.trusted.store().unwrap();
    assert!(matches!(store.lookup(&c.owner.1), Lookup::Active(_)));
}

/// The list cannot be written (the file changes under every attempt), or the disk does not answer
/// in the write's time (`Slow`) or in the reset's own: `failed`, nothing sent — nor when the write lands after all — and sessions are
/// decided as before.
#[tokio::test]
async fn an_unsaved_wipe_sends_nothing() {
    for slow in ["no", "write", "reset"] {
        let mut c = ctx(false);
        let (release, gate) = std::sync::mpsc::channel();
        c.agent.trusted.gate_jobs(gate);
        if slow == "write" {
            let limit = Duration::from_millis(50);
            c.agent.trusted.set_write_limit(limit);
        }
        press(&mut c);
        if slow == "reset" {
            c.agent.reset.as_mut().unwrap().until = Instant::now();
            assert!(!turn(&mut c));
        } else if slow == "write" {
            let mut signals = c.agent.sess_ev_rx.take().unwrap();
            let signal = tokio::time::timeout(SETTLE_BOUND, signals.recv()).await;
            assert_eq!(status(&c), Some(AccessReset::Busy));
            let signal = signal.unwrap().unwrap();
            c.agent.handle_session_signal(signal, &c.tx);
            assert!(Instant::now() < c.agent.reset.as_ref().unwrap().until);
            assert!(!turn(&mut c));
            c.agent.sess_ev_rx = Some(signals);
            c.agent.trusted.set_write_limit(TEST_WRITE_LIMIT);
        } else {
            let mut signals = c.agent.sess_ev_rx.take().unwrap();
            while status(&c) == Some(AccessReset::Busy) {
                let mut other = TrustStore::open_in(&c.dir);
                let now = other.switches().unwrap().trusted_devices_mode;
                other.set_trusted_devices_mode(!now).unwrap();
                let _ = release.send(());
                let signal = tokio::time::timeout(SETTLE_BOUND, signals.recv()).await;
                let signal = signal.unwrap().unwrap();
                c.agent.handle_session_signal(signal, &c.tx);
                assert!(!turn(&mut c));
            }
            c.agent.sess_ev_rx = Some(signals);
        }
        assert_eq!(status(&c), Some(AccessReset::Failed), "slow: {slow}");
        for _ in 0..16 {
            let _ = release.send(());
        }
        settle(&mut c).await;
        assert!(!turn(&mut c));
        assert_eq!(resets(&sent(&mut c).0), 0, "slow: {slow}");
        request(&mut c, "s1", 2, true).await;
        assert!(c.agent.pending.contains_key("s1"), "accepted again");
    }
}

/// A no, or no answer in time: the connection is made again, and its list is the truth — people
/// left is `half` until nobody is, nobody left is done. Nothing is asked twice.
#[tokio::test]
async fn without_a_yes_the_next_list_decides() {
    for (no, left) in [(true, true), (true, false), (false, true), (false, false)] {
        let mut c = ctx(false);
        asked(&mut c).await;
        assert!(!turn(&mut c), "waits");
        if no {
            answer(&mut c, false).await;
        } else {
            c.agent.reset.as_mut().unwrap().until = Instant::now();
        }
        assert!(turn(&mut c), "connect again");
        assert_eq!(status(&c), Some(AccessReset::Busy), "until the list comes");
        let list = if left { &people()[..] } else { &[] };
        c.agent.take_agent_ready(list, &c.tx);
        assert_eq!(status(&c), left.then_some(AccessReset::Half));
        assert!(!turn(&mut c));
        assert_eq!(resets(&sent(&mut c).0), 0, "not asked again");
        if !left {
            continue;
        }
        request(&mut c, "s1", 2, true).await;
        assert!(c.agent.pending.contains_key("s1"), "accepted again");
        for telegram_user_id in [2, 1] {
            assert_eq!(status(&c), Some(AccessReset::Half));
            let gone = ServerToAgent::BindingRemoved { telegram_user_id };
            c.agent.handle_server_msg(gone, &c.tx).await;
        }
        assert_eq!(status(&c), None, "nobody is left");
    }
}

/// The connection drops while the list is still being written: the next list decides, and the
/// write that lands after it sends nothing.
#[tokio::test]
async fn a_break_before_the_write_landed_sends_nothing_later() {
    let mut c = ctx(false);
    let (release, gate) = std::sync::mpsc::channel();
    c.agent.trusted.gate_jobs(gate);
    press(&mut c);
    c.agent.take_agent_ready(&people(), &c.tx);
    assert_eq!(status(&c), Some(AccessReset::Half));
    for _ in 0..8 {
        let _ = release.send(());
    }
    settle(&mut c).await;
    assert!(!turn(&mut c));
    assert_eq!(resets(&sent(&mut c).0), 0);
}

/// A binding that came while the server was asked goes with its yes; a yes nobody waits for
/// takes nobody away.
#[tokio::test]
async fn a_late_binding_goes_and_a_late_yes_is_ignored() {
    let mut c = ctx(false);
    asked(&mut c).await;
    let late = |uid| ServerToAgent::BindingAdded {
        telegram_user_id: uid,
        username: None,
        first_name: None,
        role: Some(BindingRole::Owner),
        via: None,
        parties: Vec::new(),
    };
    c.agent.handle_server_msg(late(7), &c.tx).await;
    answer(&mut c, true).await;
    assert!(lock(&c.agent.state).bindings.is_empty());
    // A new owner paired since.
    c.agent.handle_server_msg(late(8), &c.tx).await;
    answer(&mut c, true).await;
    assert_eq!(lock(&c.agent.state).bindings.len(), 1);
    assert!(!turn(&mut c));
}

/// The server tells everybody's removal before its yes: the yes ends the reset, nobody left.
#[tokio::test]
async fn the_removals_that_come_before_the_yes_change_nothing() {
    let mut c = ctx(false);
    asked(&mut c).await;
    for telegram_user_id in [1, 2] {
        let gone = ServerToAgent::BindingRemoved { telegram_user_id };
        c.agent.handle_server_msg(gone, &c.tx).await;
        assert_eq!(status(&c), Some(AccessReset::Busy));
    }
    let nobody = ServerToAgent::OwnerChanged {
        telegram_user_id: None,
    };
    c.agent.handle_server_msg(nobody, &c.tx).await;
    assert_eq!(status(&c), Some(AccessReset::Busy));
    answer(&mut c, true).await;
    settle(&mut c).await;
    assert!(!turn(&mut c));
    assert_eq!(status(&c), None);
    assert!(lock(&c.agent.state).bindings.is_empty());
    assert_eq!(resets(&sent(&mut c).0), 0);
    let disk = TrustStore::open_in(&c.dir);
    assert!(disk.keys().unwrap().is_empty());
}

/// A person approved at the PC while the reset runs: the request does not wait any more, nothing is
/// answered and no key comes behind the wipe.
#[tokio::test]
async fn an_approval_during_the_reset_adds_no_key() {
    let mut c = ctx(false);
    let (pair, kid, spki) = new_key();
    pair_request_with(&mut c, "r1", 7, "Vera", key_card(&pair, &kid, &spki)).await;
    let (release, gate) = std::sync::mpsc::channel();
    c.agent.trusted.gate_jobs(gate);
    press(&mut c);
    let approve = AgentCommand::RespondToPair {
        request_id: "r1".into(),
        accept: true,
        role: None,
        second_step: false,
        shown: None,
    };
    c.agent.handle_command(approve, &c.tx).await;
    for _ in 0..8 {
        let _ = release.send(());
    }
    settle(&mut c).await;
    assert!(!turn(&mut c));
    let (kinds, _) = sent(&mut c);
    assert_eq!(resets(&kinds), 1);
    assert!(!kinds.contains(&"pair_response"), "{kinds:?}");
    let told = lock(&c.agent.state).pair_answers.get("r1");
    assert_eq!(told, Some(PairAnswer::NotWaiting));
    let disk = TrustStore::open_in(&c.dir);
    assert!(disk.keys().unwrap().is_empty());
    assert!(matches!(disk.lookup(&kid), Lookup::Unknown));
}

/// Requests refused during the reset still leave the server with numbers for the owner.
#[tokio::test]
async fn a_request_refused_during_the_reset_asks_for_new_numbers() {
    let mut c = ctx(false);
    asked(&mut c).await;
    c.agent.nonce_pool = true;
    request_with(&mut c, "s1", 2, None).await;
    let (kinds, ended) = sent(&mut c);
    assert_eq!(ended, [("s1".into(), "owner_ended".into())]);
    assert!(kinds.contains(&"session_nonces"), "{kinds:?}");
}

/// A list of a newer version cannot be reset: the server is asked all the same, the file stays.
/// One whose content is broken is started over first, then its earlier removals are dated.
#[tokio::test]
async fn a_damaged_list_does_not_hold_the_reset_up() {
    let mut c = ctx(false);
    let file = c.dir.join("viewer_keys.json");
    std::fs::write(&file, br#"{"version":99}"#).unwrap();
    c.agent.trusted.attach(TrustStore::open_in(&c.dir));
    asked(&mut c).await;
    assert_eq!(std::fs::read(&file).unwrap(), br#"{"version":99}"#);

    // Its backup holds a device removed long ago and a new device's attempt.
    let (_, tried, spki) = new_key();
    let begun = crate::journal::now_ms();
    let mut c = ctx_with(true, |store| {
        let guest = store.keys().unwrap()[1].key_id().clone();
        store.remove(&guest, Removal::Pc, 5).unwrap();
        let attempt = Attempt {
            telegram_user_id: 1,
            role: BindingRole::Owner,
            key: ViewerKey::from_spki(&spki).unwrap(),
            kind: ClientKind::parse("telegram").unwrap(),
            platform: Platform::parse("android").unwrap(),
            rpk: None,
            first_at: begun,
            last_at: begun,
            count: 1,
        };
        assert!(store.note_attempt(attempt, begun));
    });
    let file = c.dir.join("viewer_keys.json");
    std::fs::copy(&file, c.dir.join("viewer_keys.json.bak")).unwrap();
    let before = TrustStore::open_in(&c.dir);
    assert_eq!(before.attempts()[0].key_id(), &tried);
    assert!(matches!(before.lookup(&c.guest.1), Lookup::Removed(t) if t.at == 5));
    std::fs::write(&file, b"garbage").unwrap();
    c.agent.trusted.attach(TrustStore::open_in(&c.dir));
    asked(&mut c).await;
    let disk = TrustStore::open_in(&c.dir);
    for kid in [&c.owner.1, &c.guest.1] {
        assert!(matches!(disk.lookup(kid), Lookup::Removed(t) if t.at >= begun));
    }
    assert!(disk.attempts().is_empty());
    assert!(!disk.is_damaged() && disk.keys().unwrap().is_empty());
    assert!(
        disk.switches().unwrap().trusted_devices_mode,
        "still strict"
    );
}

/// An injector whose release waits at a gate while `stuck`, and notes whether the main window was
/// closed to everybody by then.
#[derive(Default)]
struct Driver {
    windows: Arc<TrustWindows>,
    stuck: AtomicBool,
    gate: crate::offload::tests::Gate,
    closed_first: AtomicBool,
}

impl InputInjector for Driver {
    fn inject(&self, _: &InputMessage) -> anyhow::Result<()> {
        Ok(())
    }
    fn release_all(&self) {
        let closed = self.windows.question_is_open();
        self.closed_first.store(closed, Ordering::SeqCst);
        if self.stuck.load(Ordering::SeqCst) {
            self.gate.wait();
        }
    }
}

/// The window's question: none while the driver is stuck (and input goes again); otherwise input
/// stops first, then the queue is dropped, then it answers. Only a press under an open question on a
/// connected PC reaches the orchestrator, once.
#[tokio::test]
async fn the_question_opens_only_once_the_queue_is_gone_and_the_press_needs_it() {
    let (mut agent, mut control) = test_agent(None);
    let mut commands = agent.commands_rx.take().unwrap();
    let driver = Arc::new(Driver::default());
    control.injector = driver.clone();
    let windows = driver.windows.clone();
    control.trust_windows = windows.clone();
    lock(&control.state).connected = true;
    let failed = |c: &AgentControl| lock(&c.state).access_reset;
    lock(&control.state).access_reset = Some(AccessReset::Failed);

    assert!(!control.reset_access(), "no question, no reset");

    driver.stuck.store(true, Ordering::SeqCst);
    assert_eq!(control.open_reset_question().await, Err("busy"));
    assert!(!windows.question_is_open(), "open again");
    assert_eq!(failed(&control), Some(AccessReset::Failed));
    assert!(!control.reset_access());
    driver.stuck.store(false, Ordering::SeqCst);
    driver.gate.open();

    // Cancelled, or the window closed.
    assert_eq!(control.open_reset_question().await, Ok(()));
    assert!(
        driver.closed_first.load(Ordering::SeqCst),
        "closed before the drop"
    );
    assert!(windows.question_is_open());
    assert_eq!(failed(&control), Some(AccessReset::Failed), "until a press");
    assert!(control.close_reset_question());
    assert!(!windows.question_is_open());
    assert!(!control.reset_access());
    assert!(commands.try_recv().is_err());

    assert_eq!(control.open_reset_question().await, Ok(()));
    assert!(control.reset_access());
    assert!(!windows.question_is_open(), "the press ends the question");
    assert!(!control.reset_access(), "one press");
    assert!(matches!(commands.try_recv(), Ok(AgentCommand::ResetAccess)));
    assert!(commands.try_recv().is_err());

    // Its limit passed with nobody closing it.
    assert_eq!(control.open_reset_question().await, Ok(()));
    windows.expire_question();
    assert!(!control.reset_access());
    assert!(commands.try_recv().is_err());

    // The connection is being made again: refused, and nothing waits for it.
    assert_eq!(control.open_reset_question().await, Ok(()));
    lock(&control.state).connected = false;
    assert!(!control.reset_access());
    lock(&control.state).connected = true;
    assert!(!control.reset_access(), "that press ended the question");
    assert!(commands.try_recv().is_err());
}

/// Through the real signaling client: the server says no, then goes away without an answer. Each
/// time the agent connects again by itself, and `access_reset` is on neither new connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reset_is_never_sent_again_on_the_next_connection() {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws/agent", listener.local_addr().unwrap());
    let (agent, control) = test_agent(Some(url));
    let running = tokio::spawn(agent.run());
    let mut ws = accept_agent(&listener).await;
    for says_no in [true, false] {
        // Accepted only once served: the name opens every connection.
        while next_frame(&mut ws).await["type"] != "device_name" {}
        control.commands.send(AgentCommand::ResetAccess).unwrap();
        while next_frame(&mut ws).await["type"] != "access_reset" {}
        assert_eq!(lock(&control.state).access_reset, Some(AccessReset::Busy));
        if says_no {
            let no = r#"{"type":"access_reset_done","ok":false}"#;
            ws.send(Message::text(no)).await.unwrap();
        } else {
            drop(ws);
        }
        ws = accept_agent(&listener).await;
        let quiet = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                assert_ne!(next_frame(&mut ws).await["type"], "access_reset");
            }
        });
        // Its first frames are read here: another connection for the next round.
        assert!(quiet.await.is_err());
        assert_eq!(lock(&control.state).access_reset, Some(AccessReset::Half));
        drop(ws);
        ws = accept_agent(&listener).await;
    }
    running.abort();
}
