//! A Windows too old to capture the screen: an admitted offer ends before its peer.

use super::*;
use crate::AgentEvent;

fn old_end(sid: &str) -> (String, String, Option<String>) {
    (
        sid.into(),
        end_reason::CAPTURE_ERROR.into(),
        Some("windows_old".into()),
    )
}

/// No peer is tried (the test's SDP would end `peer_error`), nothing of the request stays, and
/// no event opens an automatic report. The oldest build that captures goes on to its peer.
#[tokio::test]
async fn an_old_windows_ends_before_the_peer() {
    let mut c = ctx(true);
    c.agent.hold_peers = false;
    c.agent.windows_build = Some(OLDEST_WINDOWS_BUILD - 1);
    let nonce = request(&mut c, "s1", 1, true).await;
    let p = proof(&c, &c.owner, "s1", &nonce);
    let mut events = c.agent.events.subscribe();
    offer_with(&mut c, "s1", &FP, Some(p)).await;
    assert_eq!(ends(&mut c), [old_end("s1")]);
    assert!(c.agent.pending.is_empty() && c.agent.sessions.is_empty());
    assert!(c.agent.keyed.is_empty() && !c.agent.admission_ids.contains("s1"));
    while let Ok(e) = events.try_recv() {
        assert!(
            !matches!(
                e,
                AgentEvent::SessionEnded { .. } | AgentEvent::SessionFailed { .. }
            ),
            "{e:?}"
        );
    }

    c.agent.windows_build = Some(OLDEST_WINDOWS_BUILD);
    let nonce = request(&mut c, "s2", 1, true).await;
    let p = proof(&c, &c.owner, "s2", &nonce);
    offer_with(&mut c, "s2", &FP, Some(p)).await;
    assert_eq!(
        ends(&mut c),
        [("s2".into(), end_reason::PEER_ERROR.into(), None)]
    );
}

/// An offer that waited for its key's write ends the same way once it is admitted.
#[tokio::test]
async fn an_old_windows_ends_an_offer_admitted_after_its_write() {
    let mut c = ctx(true);
    settle_trusted(&mut c.agent, &c.tx).await;
    c.agent.windows_build = Some(OLDEST_WINDOWS_BUILD - 1);
    let nonce = request(&mut c, "s1", 1, true).await;
    endorsed_offer(&mut c, "s1", &nonce).await;
    assert!(ends(&mut c).is_empty(), "it waits for the write");
    settle_trusted(&mut c.agent, &c.tx).await;
    c.agent.start_admitted(&c.tx.clone()).await;
    assert_eq!(ends(&mut c), [old_end("s1")]);
}

#[tokio::test]
async fn an_unknown_build_is_not_refused() {
    let mut c = ctx(true);
    let (agent, _control) = test_agent(None);
    let unknown = agent.with_windows_build(Err("unreadable".into()));
    c.agent.windows_build = unknown.windows_build;
    let nonce = request(&mut c, "s1", 1, true).await;
    let p = proof(&c, &c.owner, "s1", &nonce);
    offer_with(&mut c, "s1", &FP, Some(p)).await;
    assert!(ends(&mut c).is_empty());
    assert!(c.agent.pending.contains_key("s1"), "on its way to its peer");
}

/// A viewer the check refuses hears its own refusal, never what Windows the PC has.
#[tokio::test]
async fn an_unadmitted_viewer_gets_no_windows_detail() {
    let mut c = ctx(true);
    c.agent.windows_build = Some(OLDEST_WINDOWS_BUILD - 1);
    // No key, a forged signature, and an offer nobody asked for.
    request(&mut c, "s1", 2, true).await;
    offer_with(&mut c, "s1", &FP, None).await;
    let nonce = request(&mut c, "s2", 1, true).await;
    let mut forged = proof(&c, &c.owner, "s2", &nonce);
    forged["sig"] = proof(&c, &c.guest, "s2", &nonce)["sig"].clone();
    offer_with(&mut c, "s2", &FP, Some(forged)).await;
    offer_with(&mut c, "s3", &FP, None).await;
    let ended = ends(&mut c);
    let reasons: Vec<_> = ended
        .iter()
        .map(|(s, r, _)| (s.as_str(), r.as_str()))
        .collect();
    assert_eq!(
        reasons,
        [
            ("s1", "key_required"),
            ("s2", "proof_invalid"),
            ("s3", "no_session_request")
        ]
    );
    assert!(
        ended.iter().all(|e| e.2.as_deref() != Some("windows_old")),
        "{ended:?}"
    );
}
