//! `AgentEvent::SessionFailed`: which refusals and ends the agent tells the automatic report of.

use super::*;
use crate::AgentEvent;

/// What was told of the sessions so far, in order: a failure as `Err(detail)`, an end as
/// `Ok(reason)`.
fn told(events: &mut broadcast::Receiver<AgentEvent>) -> Vec<(String, Result<String, String>)> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|e| match e {
            AgentEvent::SessionFailed { session_id, detail } => {
                Some((session_id, Err(detail.to_string())))
            }
            AgentEvent::SessionEnded { session_id, reason } => Some((session_id, Ok(reason))),
            _ => None,
        })
        .collect()
}

fn failure(id: &str, detail: &str) -> (String, Result<String, String>) {
    (id.into(), Err(detail.into()))
}

fn end(id: &str, reason: &str) -> (String, Result<String, String>) {
    (id.into(), Ok(reason.into()))
}

fn set_strict(c: &mut Ctx) {
    let store = c.agent.trusted.store_mut().expect("store");
    store.set_trusted_devices_mode(true).expect("strict");
}

/// An offer the check refuses is told before its end: a first offer without a key, one by a key the
/// PC does not know, and a live session's re-offer with another fingerprint.
#[tokio::test]
async fn a_refused_offer_is_told_before_its_end() {
    let mut c = ctx(true);
    let mut events = c.agent.events.subscribe();
    request(&mut c, "s1", 2, true).await;
    offer_with(&mut c, "s1", &FP, None).await;
    assert_eq!(
        told(&mut events),
        [failure("s1", "key_required"), end("s1", "key_required")]
    );

    let nonce = request(&mut c, "s2", 1, true).await;
    let p = proof(&c, &c.owner, "s2", &nonce);
    offer_with(&mut c, "s2", &FP, Some(p)).await;
    let _peer = make_live(&mut c, "s2");
    offer_with(&mut c, "s2", &OTHER_FP, None).await;
    assert_eq!(
        told(&mut events),
        [
            failure("s2", "fingerprint_changed"),
            end("s2", "fingerprint_changed")
        ]
    );
}

/// An offer that waited for its key's write is refused when the write fails: told as well.
#[tokio::test]
async fn an_offer_refused_after_its_keys_write_is_told() {
    let mut c = ctx(true);
    settle_trusted(&mut c.agent, &c.tx).await;
    let nonce = request(&mut c, "s1", 1, true).await;
    // A folder with something in it where the list's backup goes, which each write puts in place
    // first: no system renames a file over a folder, and the list itself stays readable.
    let backup = c.dir.join(crate::viewer_keys::BACKUP_FILE_NAME);
    std::fs::remove_file(&backup).expect("the backup goes");
    std::fs::create_dir_all(backup.join("jam")).expect("a folder there");
    let mut events = c.agent.events.subscribe();
    endorsed_offer(&mut c, "s1", &nonce).await;
    assert!(c.agent.offers_waiting.contains_key("s1"), "it waits");
    assert_eq!(told(&mut events), []);
    settle_trusted(&mut c.agent, &c.tx).await;
    assert_eq!(
        told(&mut events),
        [
            failure("s1", "key_list_damaged"),
            end("s1", "key_list_damaged")
        ]
    );
}

/// Turning «Доверенные устройства» on ends a live session and a pending request with the very
/// reason a refusal has, and none of it is told as a failure; nor is an offer that comes between the
/// switch and the sweep that ends them. The next device without a key is.
#[tokio::test]
async fn turning_trusted_devices_on_sends_nothing() {
    let mut c = ctx(false);
    request(&mut c, "live", 1, true).await;
    offer_with(&mut c, "live", &FP, None).await;
    let _peer = make_live(&mut c, "live");
    request(&mut c, "pending", 2, true).await;
    request(&mut c, "offers", 2, true).await;
    c.agent.sweep_keys(&c.tx);
    let mut events = c.agent.events.subscribe();
    set_strict(&mut c);
    offer_with(&mut c, "offers", &FP, None).await;
    c.agent.sweep_keys(&c.tx);
    let ended = told(&mut events);
    assert_eq!(
        ended,
        [
            end("offers", "key_required"),
            end("live", "key_required"),
            end("pending", "key_required")
        ]
    );
    request(&mut c, "later", 2, true).await;
    offer_with(&mut c, "later", &FP, None).await;
    assert_eq!(told(&mut events)[0], failure("later", "key_required"));
}

/// Every end by the server's word or the peer's own, with and without a picture: a failed one without
/// a picture is told before it; a viewer that left, or a person's end, never.
#[tokio::test]
async fn a_viewer_that_left_is_no_failure() {
    use afklink_protocol::PeerStage::{Connected, Dtls};
    use transport::PeerEnd;
    let (mut agent, tx, _rx) = harness();
    let mut events = agent.events.subscribe();
    let mut ended_by = |server: Option<&str>, peer: Option<PeerEnd>, stage, frames| {
        let _peer = live_session(&mut agent, "s1");
        let sess = &agent.sessions["s1"];
        sess.path.set(transport::PeerPath {
            stage,
            ..Default::default()
        });
        let encoded = &sess.stats.counters.frames_encoded;
        encoded.store(frames, Ordering::Relaxed);
        if let Some(end) = peer {
            let id = "s1".into();
            agent.handle_session_signal(SessionSignal::Closed { id, end }, &tx);
        } else {
            let msg = ServerToAgent::SessionEnd {
                session_id: "s1".into(),
                reason: server.map(Into::into),
            };
            futures_now(agent.handle_server_msg(msg, &tx));
        }
        let told = told(&mut events);
        assert!(told.last().is_some_and(|(_, e)| e.is_ok()), "{told:?}");
        assert!(told.len() <= 2, "one failure at most: {told:?}");
        told.len() == 2 && told[0] == failure("s1", AgentEvent::NO_FRAME)
    };
    // The viewer gave up waiting: whatever the agent thinks it sent.
    assert!(ended_by(
        Some("viewer_connect_timeout"),
        None,
        Connected,
        90
    ));
    for server in ["viewer_start_failed", "ice_failed"] {
        assert!(ended_by(Some(server), None, Connected, 0), "{server}");
        assert!(ended_by(Some(server), None, Dtls, 90), "{server}");
        assert!(!ended_by(Some(server), None, Connected, 90), "{server}");
    }
    assert!(ended_by(None, Some(PeerEnd::RtcClosed), Connected, 0));
    assert!(ended_by(None, Some(PeerEnd::RtcClosed), Dtls, 90));
    assert!(!ended_by(None, Some(PeerEnd::RtcClosed), Connected, 90));
    // The PC itself said why nobody comes.
    for hint in [transport::WayHint::Vpn, transport::WayHint::PcNetwork] {
        assert!(ended_by(
            None,
            Some(PeerEnd::NoWay(hint)),
            afklink_protocol::PeerStage::Ice,
            90
        ));
    }
    // An end with a reason of its own opens its own report.
    assert!(!ended_by(None, Some(PeerEnd::IceTimeout), Dtls, 0));
    // A viewer that left, a person's end, a pause, an unbind, a restart: never.
    assert!(!ended_by(None, Some(PeerEnd::ViewerClosed), Dtls, 0));
    for server in [
        "viewer_closed",
        "viewer_ended",
        "viewer_cancelled",
        "owner_ended",
        "paused_on_pc",
        "unbound",
        "agent_ended",
    ] {
        assert!(!ended_by(Some(server), None, Dtls, 0), "{server}");
    }
    assert!(!ended_by(None, None, Dtls, 0), "no reason given");
}

/// The page's goodbye, peer to peer, lands before the server's word: the timeout that follows is told
/// after the end, once; a goodbye alone, or followed by any other reason, is a person who left.
#[tokio::test]
async fn a_page_that_gave_up_is_told_when_its_goodbye_comes_first() {
    use transport::PeerEnd::{RtcClosed, ViewerClosed};
    let (agent, tx, _rx) = harness();
    let (mut agent, _journal) = with_journal(agent);
    let mut events = agent.events.subscribe();
    let mut n = 0;
    // A session with `frames` encoded; the peer's end first when `peer_first`, then the server's
    // words, else the first word, then the peer's end.
    let mut run = |peer, peer_first: bool, words: &[&str], frames| {
        n += 1;
        let id = format!("s{n}");
        let _peer = journaled_session(&mut agent, &id, &tx);
        let sess = &agent.sessions[&id];
        sess.path.set(transport::PeerPath {
            stage: afklink_protocol::PeerStage::Connected,
            ..Default::default()
        });
        let encoded = &sess.stats.counters.frames_encoded;
        encoded.store(frames, Ordering::Relaxed);
        let mut closed = Some(SessionSignal::Closed {
            id: id.clone(),
            end: peer,
        });
        if peer_first {
            agent.handle_session_signal(closed.take().expect("one"), &tx);
        }
        for word in words {
            let msg = ServerToAgent::SessionEnd {
                session_id: id.clone(),
                reason: Some((*word).into()),
            };
            futures_now(agent.handle_server_msg(msg, &tx));
        }
        if let Some(closed) = closed {
            agent.handle_session_signal(closed, &tx);
        }
        let told = told(&mut events);
        assert!(told.iter().all(|(of, _)| *of == id), "{told:?}");
        told.into_iter().map(|(_, what)| what).collect::<Vec<_>>()
    };
    let no_frame = || Err(AgentEvent::NO_FRAME.to_string());
    let ended = |reason: &str| Ok(reason.to_string());
    let gave_up = "viewer_connect_timeout";
    // As the timeout alone, whatever this PC encoded.
    for frames in [0, 90] {
        assert_eq!(
            run(ViewerClosed, true, &[gave_up], frames),
            [ended("peer_closed"), no_frame()]
        );
        assert_eq!(
            run(ViewerClosed, false, &[gave_up], frames),
            [no_frame(), ended("server_ended")]
        );
        // Said twice, told once.
        assert_eq!(
            run(ViewerClosed, true, &[gave_up, gave_up], frames),
            [ended("peer_closed"), no_frame()]
        );
        // A person who left.
        assert_eq!(run(ViewerClosed, true, &[], frames), [ended("peer_closed")]);
        for other in ["viewer_closed", "viewer_cancelled", "unknown_session"] {
            assert_eq!(
                run(ViewerClosed, true, &[other], frames),
                [ended("peer_closed")],
                "{other}"
            );
        }
    }
    // Told by the peer's own end already.
    assert_eq!(
        run(RtcClosed, true, &[gave_up], 0),
        [no_frame(), ended("peer_closed")]
    );
}

/// A future that never waits, run to its end inside a test's closure.
fn futures_now<T>(f: impl std::future::Future<Output = T>) -> T {
    let mut f = std::pin::pin!(f);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(out) => out,
        std::task::Poll::Pending => unreachable!("it waited"),
    }
}

/// A pause ends a session that never had a picture: a person's decision, not a failure.
#[tokio::test]
async fn a_pause_or_a_failed_capture_is_not_an_end_without_a_picture() {
    let (mut agent, tx, _rx) = harness();
    let _peer = live_session(&mut agent, "s1");
    let _other = live_session(&mut agent, "s2");
    let mut events = agent.events.subscribe();
    let (id, reason) = ("s2".into(), end_reason::CAPTURE_ERROR);
    agent.handle_session_signal(SessionSignal::PipelineFailed { id, reason }, &tx);
    agent.kill_switch(PauseSource::Window, &tx);
    assert_eq!(
        told(&mut events),
        [end("s2", "capture_error"), end("s1", "kill_switch")]
    );
}

/// Why nobody comes is kept for the window from the session that found it, over later ones that fail as
/// well, until one connects or the server is reached anew; the server is told the word with the end.
#[tokio::test]
async fn why_nobody_comes_stays_until_somebody_does() {
    use transport::{PeerEnd, WayHint};
    let (mut agent, tx, mut rx) = harness();
    let hint = |agent: &Agent| lock(&agent.state).way_hint;
    let mut n = 0;
    let mut end = |agent: &mut Agent, end| {
        n += 1;
        let id = format!("s{n}");
        let _peer = live_session(agent, &id);
        agent.handle_session_signal(SessionSignal::Closed { id, end }, &tx);
    };
    end(&mut agent, PeerEnd::RtcClosed);
    assert_eq!(hint(&agent), None);
    for (word, wire) in [(WayHint::Vpn, "vpn"), (WayHint::PcNetwork, "pc_network")] {
        while rx.try_recv().is_ok() {}
        end(&mut agent, PeerEnd::NoWay(word));
        assert_eq!(hint(&agent), Some(word));
        let told = std::iter::from_fn(|| rx.try_recv().ok()).find_map(|m| match m {
            AgentToServer::SessionEnd { reason, detail, .. } => Some((reason, detail)),
            _ => None,
        });
        let (reason, detail) = told.expect("the end");
        assert_eq!(reason.as_deref(), Some("peer_closed"));
        assert_eq!(
            detail.expect("a detail").base.ended_detail.as_deref(),
            Some(wire)
        );
        // Later failures say nothing of it.
        end(&mut agent, PeerEnd::IceTimeout);
        end(&mut agent, PeerEnd::ViewerClosed);
        assert_eq!(hint(&agent), Some(word));
        agent.handle_session_signal(SessionSignal::Connected("later".into()), &tx);
        assert_eq!(hint(&agent), None, "a session connected");
        end(&mut agent, PeerEnd::NoWay(word));
        agent.take_agent_ready(&[], &tx);
        assert_eq!(hint(&agent), None, "a new link to the server");
    }
    // Paused while the peer was finding out.
    let _peer = live_session(&mut agent, "paused");
    agent.kill_switch(PauseSource::Window, &tx);
    let (id, end) = ("paused".into(), PeerEnd::NoWay(WayHint::Vpn));
    agent.handle_session_signal(SessionSignal::Closed { id, end }, &tx);
    assert_eq!(hint(&agent), None, "a pause");
}
