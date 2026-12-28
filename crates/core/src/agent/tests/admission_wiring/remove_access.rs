//! «Убрать доступ» takes the personal reason only: what the server's word on a guest's reasons and
//! the press at the PC do to the keys, the grant token, the whole screen and the sessions, and what
//! a party's leader can still give afterwards.

use super::*;
use crate::trusted::{TrustedAsk, TrustedReply, TrustedRequest};
use crate::viewer_keys::{Delegation, GrantToken, GroundId, Lookup, StoreError};
use afklink_protocol::BindingRole::{Guest, Owner};
use afklink_protocol::BindingVia;

const A: u8 = 0xA0;
const B: u8 = 0xB0;

fn id(n: u8) -> GroundId {
    GroundId::parse(&b64(&[n; 16])).expect("an id")
}

type Pair = (EcdsaKeyPair, KeyId);

/// The PC, guest 2's device let in by a party, and that device's card.
struct Pc {
    c: Ctx,
    leader: KeyId,
    through: Pair,
}

fn card(spki: &[u8]) -> NewKey {
    NewKey {
        key: ViewerKey::from_spki(spki).expect("spki"),
        rpk: None,
        kind: ClientKind::parse("telegram").expect("kind"),
        platform: Platform::parse("iphone").expect("platform"),
    }
}

fn person(uid: i64) -> Person {
    Person {
        telegram_user_id: uid,
        first_name: None,
        username: None,
    }
}

fn leaders(party: u8, leader: &KeyId, grant: u8, token: GrantToken) -> Ground {
    Ground::Party {
        party_id: id(party),
        by: leader.clone(),
        grant_id: id(grant),
        person: person(2),
        token,
    }
}

/// [`ctx`] in the parties A and B. Guest 2 has the device paired with the owner (`c.guest`), and
/// with `in_party` one the leader of A let in.
fn pc(strict: bool, in_party: bool) -> Pc {
    pc_with(strict, in_party, |_, _| {})
}

/// [`pc`], with `more` done to the list after it, given the leader's key.
fn pc_with(strict: bool, in_party: bool, more: impl FnOnce(&mut TrustStore, &KeyId)) -> Pc {
    let ((_, leader, leader_spki), (pair, kid, spki)) = (new_key(), new_key());
    let by = leader.clone();
    let c = ctx_with(strict, |store| {
        let owner = store.keys().expect("keys")[0].key_id().clone();
        for party in [A, B] {
            let d = Delegation {
                party_id: id(party),
                party: "Орлы".into(),
                leader: person(456),
                leader_key: ViewerKey::from_spki(&leader_spki).expect("spki"),
                by: owner.clone(),
                at: 0,
            };
            store.put_delegation(d).expect("joined");
        }
        if in_party {
            let token = store.grant_token().expect("token");
            store
                .add(card(&spki), leaders(A, &by, 1, token), 1_731_400_000_001)
                .expect("let in by the leader");
        }
        more(store, &by);
    });
    Pc {
        c,
        leader,
        through: (pair, kid),
    }
}

/// Guest 2's reasons on the server's list.
fn reasons(personal: bool, parties: &[u8]) -> [BindingInfo; 2] {
    let mut guest = role_binding(2, Some(Guest));
    guest.via = (!personal).then_some(BindingVia::Party);
    guest.parties = parties.iter().map(|p| id(*p).to_string()).collect();
    [role_binding(1, Some(Owner)), guest]
}

fn said(personal: bool, parties: &[u8], personal_ended: bool) -> ServerToAgent {
    ServerToAgent::GuestReasons {
        telegram_user_id: 2,
        personal,
        parties: parties.iter().map(|p| id(*p).to_string()).collect(),
        personal_ended,
    }
}

impl Pc {
    fn store(&self) -> &TrustStore {
        self.c.agent.trusted.store().expect("store")
    }

    fn token(&self) -> GrantToken {
        self.store().grant_token().expect("token")
    }

    async fn settle(&mut self) {
        settle_trusted(&mut self.c.agent, &self.c.tx).await;
    }

    /// The server's list; guest 2 sees the whole screen.
    async fn connected(&mut self, list: &[BindingInfo]) {
        let _ = self.c.agent.take_agent_ready(list, &self.c.tx);
        self.settle().await;
        self.c.control.set_game_only(true).expect("game-only");
        self.c.control.set_whole_screen(2, true).expect("chosen");
    }

    fn sees_whole_screen(&self) -> bool {
        self.c.control.whole_screen_guests().contains(&2)
    }

    async fn hears(&mut self, msg: ServerToAgent) {
        self.c.agent.handle_server_msg(msg, &self.c.tx).await;
    }

    async fn press(&mut self, ask: TrustedAsk) -> TrustedReply {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let ask = AgentCommand::Trusted(TrustedRequest { ask, reply });
        self.c.agent.handle_command(ask, &self.c.tx).await;
        self.settle().await;
        answer.await.expect("answered")
    }

    async fn remove_access(&mut self) {
        self.c
            .agent
            .handle_command(AgentCommand::Unbind(2), &self.c.tx)
            .await;
    }

    async fn leave(&mut self, party: u8) {
        let left = self.press(TrustedAsk::PartyLeave {
            party_id: id(party),
        });
        left.await.expect("left");
    }

    fn origin(&self, kid: &KeyId) -> Option<&'static str> {
        match self.store().lookup(kid) {
            Lookup::Active(_) => None,
            Lookup::Removed(t) => Some(t.origin.as_str()),
            Lookup::PendingRemoval(_) => self.store().removal_decided(kid),
            other => panic!("{other:?}"),
        }
    }

    /// What a leader's grant signed now, over the PC's token as it is, gives the paired device.
    fn leader_returns(&self, party: u8) -> Result<(), StoreError> {
        let spki = self.store().tombstones().expect("list");
        let spki = spki.iter().find(|t| *t.key_id() == self.c.guest.1);
        let new = card(spki.expect("removed").spki());
        let ground = leaders(party, &self.leader, 0x77, self.token());
        let at = 1_731_500_000_000;
        self.store().check_add(&new, &ground, at).map(|_| ())
    }

    /// What a permission of the owner's, signed over `token` and never used, gives a new device.
    fn owners_unused(&self, token: GrantToken) -> Result<(), StoreError> {
        let ground = Ground::Grant {
            by: self.c.owner.1.clone(),
            grant_id: id(0x55),
            inv_id: None,
            invite: None,
            person: person(9),
            token,
        };
        let new = card(&new_key().2);
        let at = 1_731_500_000_000;
        self.store().check_add(&new, &ground, at).map(|_| ())
    }

    /// A live session of guest 2 signed with the paired device's key or the party's.
    async fn live(&mut self, paired: bool) -> FakePeer {
        let c = &mut self.c;
        let nonce = request(c, "s", 2, true).await;
        let key = if paired { &c.guest } else { &self.through };
        let p = proof(c, key, "s", &nonce);
        offer_with(c, "s", &FP, Some(p)).await;
        let peer = make_live(c, "s");
        ends(c);
        peer
    }
}

/// Who the guest is × where the access was taken × which device their session is on × the mode.
#[tokio::test]
async fn removing_access_takes_what_the_personal_reason_gave_and_no_more() {
    // (personal, parties, a device a leader let in), as before the press.
    let people: [(bool, &[u8], bool); 5] = [
        (true, &[], false),
        (true, &[], true),
        (false, &[A], true),
        (true, &[A], true),
        (false, &[A, B], true),
    ];
    for (personal, parties, let_in) in people {
        for at_pc in [true, false] {
            // The server has nothing personal to take from a guest only through parties.
            if !at_pc && !personal {
                continue;
            }
            for on_paired in [None, Some(true), Some(false)] {
                for strict in [true, false] {
                    let held = !parties.is_empty();
                    if on_paired == Some(false) && !let_in {
                        continue;
                    }
                    let what = format!(
                        "personal {personal}, parties {parties:?}, a leader's device {let_in}, at \
                         the PC {at_pc}, session on the paired device {on_paired:?}, strict {strict}"
                    );
                    let mut p = pc(strict, let_in);
                    p.connected(&reasons(personal, parties)).await;
                    let _peer = match on_paired {
                        Some(paired) => Some(p.live(paired).await),
                        None => None,
                    };
                    let token = p.token();
                    while p.c.rx.try_recv().is_ok() {}

                    if at_pc {
                        p.remove_access().await;
                        let sent: Vec<_> = std::iter::from_fn(|| p.c.rx.try_recv().ok()).collect();
                        assert!(sent.iter().any(|m| m.kind() == "unbind"), "{what}");
                    } else if held {
                        p.hears(said(false, parties, true)).await;
                    } else {
                        p.hears(ServerToAgent::BindingRemoved {
                            telegram_user_id: 2,
                        })
                        .await;
                    }
                    let stays = !at_pc && held;
                    // At once, before any write.
                    let paired = p.c.guest.1.clone();
                    assert_eq!(p.origin(&paired), (!stays).then_some("server"), "{what}");
                    assert!(!p.sees_whole_screen(), "{what}");
                    assert_ne!(p.token(), token, "{what}: the token");
                    if let Some(on_paired) = on_paired {
                        let lives = held && (stays || !on_paired);
                        assert_eq!(p.c.agent.sessions.contains_key("s"), lives, "{what}");
                    }
                    if let_in {
                        let gone = (!held).then_some("server");
                        assert_eq!(p.origin(&p.through.1.clone()), gone, "{what}");
                    }
                    p.settle().await;
                    assert_eq!(
                        p.owners_unused(token),
                        Err(StoreError::GrantStale),
                        "{what}"
                    );
                    let disk = TrustStore::open_in(&p.c.dir);
                    assert_eq!(disk.grant_token(), Some(p.token()), "{what}: written");
                    if at_pc && held {
                        assert_eq!(p.leader_returns(A), Ok(()), "{what}: a leader lets it in");
                    }
                }
            }
        }
    }
}

/// «Убрать доступ» with no word from the server goes by the last known reasons, the previous run's
/// before this run's first list: a device a leader let in stays only while a party holds the person;
/// whoever no list names loses every device.
#[tokio::test]
async fn removing_access_offline_goes_by_the_last_known_reasons() {
    for restarted in [false, true] {
        for (list, stays) in [
            (Some(reasons(true, &[A])), true),
            (Some(reasons(false, &[])), true),
            (Some(reasons(true, &[])), false),
            (None, false),
        ] {
            let mut p = pc(true, true);
            let list = list.map_or_else(|| vec![role_binding(1, Some(Owner))], |l| l.to_vec());
            let what = format!("restarted {restarted}, {list:?}");
            {
                let mut s = lock(&p.c.agent.state);
                s.bindings_known = !restarted;
                s.bindings = if restarted { Vec::new() } else { list.clone() };
            }
            p.c.agent.last_known_bindings = restarted.then_some(list);
            p.remove_access().await;
            let through = p.through.1.clone();
            assert_eq!(p.origin(&through), (!stays).then_some("server"), "{what}");
            assert_eq!(p.origin(&p.c.guest.1.clone()), Some("server"), "{what}");
        }
    }
}

/// «Убрать доступ» of a guest with no device on the list still ends the owner's unused permissions.
#[tokio::test]
async fn removing_access_with_no_device_listed_replaces_the_token() {
    let mut p = pc(false, false);
    let mut list = reasons(true, &[]).to_vec();
    list.push(role_binding(3, Some(Guest)));
    p.connected(&list).await;
    let token = p.token();
    p.c.agent
        .handle_command(AgentCommand::Unbind(3), &p.c.tx)
        .await;
    p.settle().await;
    assert_eq!(p.owners_unused(token), Err(StoreError::GrantStale));
    assert_eq!(p.origin(&p.c.guest.1.clone()), None, "nobody else's device");
}

/// After «Удалить…» at the PC a leader's fresh grant returns nothing — also when «Убрать доступ» had
/// taken the device just before, whose time of removal stays.
#[tokio::test]
async fn a_leader_returns_nothing_deleted_at_the_pc() {
    for access_first in [false, true] {
        for whole_person in [false, true] {
            let what = format!("access first {access_first}, whole person {whole_person}");
            let mut p = pc(true, true);
            p.connected(&reasons(true, &[A])).await;
            let paired = p.c.guest.1.clone();
            let removed_at = |p: &Pc| match p.store().lookup(&paired) {
                Lookup::Removed(t) => t.at,
                other => panic!("{other:?}"),
            };
            let mut at = None;
            if access_first {
                p.remove_access().await;
                p.settle().await;
                assert_eq!(p.leader_returns(A), Ok(()), "{what}");
                at = Some(removed_at(&p));
            }
            let ask = if whole_person {
                TrustedAsk::RemovePerson {
                    telegram_user_id: 2,
                }
            } else {
                TrustedAsk::Remove {
                    key_id: paired.clone(),
                }
            };
            p.press(ask).await.expect("removed");
            assert_eq!(p.origin(&paired), Some("pc"), "{what}");
            assert!(p.leader_returns(A).is_err(), "{what}");
            if let Some(at) = at {
                assert_eq!(removed_at(&p), at, "{what}: the time stays");
            }
            let disk = TrustStore::open_in(&p.c.dir);
            match disk.lookup(&paired) {
                Lookup::Removed(t) => assert_eq!(t.origin.as_str(), "pc", "{what}"),
                other => panic!("{what}: {other:?}"),
            }
        }
    }
}

/// `guest_reasons` that end nothing change the reasons and nothing else; the owner and a stranger are
/// not spoken of.
#[tokio::test]
async fn reasons_that_end_nothing_leave_everything() {
    let mut p = pc(false, true);
    // The owner chose the whole screen for a guest who is here only through a party.
    p.connected(&reasons(false, &[A])).await;
    let token = p.token();
    let of = |p: &Pc| {
        let s = lock(&p.c.agent.state);
        let b = s.bindings.iter().find(|b| b.telegram_user_id == 2);
        b.map(|b| (b.party_only(), b.parties.len())).expect("bound")
    };
    for (msg, now) in [
        (said(false, &[A, B], false), (true, 2)),
        (said(true, &[A], false), (false, 1)),
        (said(true, &[], false), (false, 0)),
    ] {
        p.hears(msg).await;
        assert_eq!(of(&p), now);
        assert!(p.sees_whole_screen());
        assert_eq!(p.token(), token);
    }
    // Given again before the reasons were read: what the earlier one brought goes all the same.
    p.hears(said(true, &[A], true)).await;
    assert_eq!(of(&p), (false, 1));
    assert!(!p.sees_whole_screen());
    assert_ne!(p.token(), token);
    p.settle().await;

    let token = p.token();
    let before = lock(&p.c.agent.state).bindings.clone();
    for uid in [1, 404] {
        p.hears(ServerToAgent::GuestReasons {
            telegram_user_id: uid,
            personal: false,
            parties: vec![id(A).to_string()],
            personal_ended: true,
        })
        .await;
    }
    assert_eq!(lock(&p.c.agent.state).bindings, before);
    assert_eq!(p.token(), token);
}

/// A key «Разрешить» left waiting for the owner's yes is not written by `guest_reasons`, and an open
/// pairing panel stays; the binding itself still writes it.
#[tokio::test]
async fn reasons_do_not_write_a_waiting_key() {
    let mut p = pc(false, true);
    p.connected(&reasons(false, &[A])).await;
    p.c.agent
        .handle_command(AgentCommand::RequestPairing, &p.c.tx)
        .await;
    let (pair, kid, spki) = new_key();
    pair_request_with(&mut p.c, "r1", 2, "Guest", key_card(&pair, &kid, &spki)).await;
    let _peer = crate::agent::tests::live_session(&mut p.c.agent, "s-guest");
    p.c.agent.reconcile_admission();
    let allow = AgentCommand::RespondToPair {
        request_id: "r1".into(),
        accept: true,
        role: None,
        second_step: false,
        shown: None,
    };
    p.c.agent.handle_command(allow, &p.c.tx).await;
    let panel = lock(&p.c.agent.state).pairing_panel.kind();
    p.hears(said(true, &[A], false)).await;
    p.settle().await;
    assert!(matches!(p.store().lookup(&kid), Lookup::Unknown));
    assert_eq!(lock(&p.c.agent.state).pairing_panel.kind(), panel);
    p.hears(ServerToAgent::BindingAdded {
        telegram_user_id: 2,
        username: None,
        first_name: None,
        role: Some(Guest),
        via: None,
        parties: vec![id(A).to_string()],
    })
    .await;
    p.settle().await;
    assert!(matches!(p.store().lookup(&kid), Lookup::Active(_)));
}

/// Personal access that ended while the PC was away is seen in the next list — after a restart
/// against the previous run's, too. A change of role is no such end.
#[tokio::test]
async fn the_next_list_says_the_personal_access_ended() {
    for restarted in [false, true] {
        let mut p = pc(true, true);
        let before = reasons(true, &[A]);
        if restarted {
            p.connected(&before).await;
            lock(&p.c.agent.state).bindings_known = false;
            p.c.agent.last_known_bindings = Some(before.to_vec());
            lock(&p.c.agent.state).bindings.clear();
        } else {
            p.connected(&before).await;
        }
        let token = p.token();
        let _ = p.c.agent.take_agent_ready(&reasons(false, &[A]), &p.c.tx);
        p.settle().await;
        assert!(!p.sees_whole_screen(), "restarted {restarted}");
        assert_eq!(p.owners_unused(token), Err(StoreError::GrantStale));
        assert_eq!(p.origin(&p.c.guest.1.clone()), None, "the keys stay");
        // The same list again ends nothing.
        p.c.control.set_whole_screen(2, true).expect("chosen");
        let token = p.token();
        let _ = p.c.agent.take_agent_ready(&reasons(false, &[A]), &p.c.tx);
        assert!(p.sees_whole_screen());
        assert_eq!(p.token(), token);
    }
    let owner = [role_binding(2, Some(Owner))];
    assert!(personal_ended_since(&owner, &reasons(false, &[A])).is_empty());
    assert!(personal_ended_since(&reasons(true, &[]), &owner).is_empty());
}

/// Leaving a party at the PC takes the device a personal removal in the app left behind, once no
/// other party of the guest is on the PC — by the PC's own delegations, with no word from the server
/// between two leaves. Whoever has a personal reason keeps it, one invited again too.
#[tokio::test]
async fn leaving_a_party_takes_the_devices_only_it_held() {
    // (the last heard reasons, taken by leaving A, taken by leaving B after it)
    let cases: [(bool, &[u8], bool, bool); 6] = [
        (false, &[A], true, true),
        (false, &[A, B], false, true),
        (false, &[B], false, true),
        // Their party waits for its new leader: held until the PC is in none.
        (false, &[], false, true),
        (true, &[A, B], false, false),
        (true, &[], false, false),
    ];
    for restarted in [false, true] {
        for (personal, parties, after_a, after_b) in cases {
            let what = format!("personal {personal}, {parties:?}, restarted {restarted}");
            let mut p = pc(false, false);
            p.connected(&reasons(true, parties)).await;
            p.hears(said(personal, parties, false)).await;
            p.settle().await;
            if restarted {
                let last = lock(&p.c.agent.state).bindings.clone();
                p.c.agent.last_known_bindings = Some(last);
                let mut s = lock(&p.c.agent.state);
                s.bindings_known = false;
                s.bindings.clear();
            }
            let paired = p.c.guest.1.clone();
            for (party, taken) in [(A, after_a), (B, after_b)] {
                p.leave(party).await;
                let origin = taken.then_some("server");
                assert_eq!(p.origin(&paired), origin, "{what}: after {party:#x}");
            }
        }
    }
    // The owner key that signed both delegations deleted: both parties go, and so does the device.
    let mut p = pc(false, false);
    p.connected(&reasons(false, &[A, B])).await;
    let key_id = p.c.owner.1.clone();
    p.press(TrustedAsk::Remove { key_id }).await.expect("ok");
    assert_eq!(p.origin(&p.c.guest.1.clone()), Some("server"));
    // The server's own word takes only the party's devices.
    let mut p = pc(false, true);
    p.connected(&reasons(false, &[A])).await;
    let party_id = id(A).to_string();
    p.hears(ServerToAgent::PartyLeave { party_id }).await;
    p.settle().await;
    assert_eq!(p.origin(&p.through.1.clone()), Some("server"));
    assert_eq!(p.origin(&p.c.guest.1.clone()), None);
}

/// A leave takes nothing of a guest only through parties who holds a working owner-role key: an owner
/// by the PC's list.
#[tokio::test]
async fn leaving_a_party_takes_nothing_of_an_owner_by_the_list() {
    let mut p = pc_with(false, false, |store, _| {
        let ground = Ground::Pair {
            person: person(2),
            role: Owner,
            unconfirmed: false,
        };
        let key = card(&new_key().2);
        store.add(key, ground, 1_731_400_000_002).expect("added");
    });
    p.connected(&reasons(false, &[A])).await;
    let uid = 2;
    let keys = p.store().person_keys(uid).expect("keys");
    assert!(keys.owner_by_keys() && !keys.listed_guest.is_empty());
    p.leave(A).await;
    assert_eq!(p.store().person_keys(uid).expect("keys"), keys);
}

/// A device whose way in passes only through a party the PC has left, let in personally since, goes
/// with the personal access, though another party holds the person.
#[tokio::test]
async fn a_device_of_a_party_left_goes_with_the_personal_access() {
    let mut now = None;
    let mut p = pc_with(false, false, |store, leader| {
        let token = store.grant_token().expect("token");
        let ground = leaders(A, leader, 1, token);
        now = Some(recovered(store, &new_key().2, ground));
    });
    let (pair, kid, spki) = now.expect("the new key");
    p.connected(&reasons(true, &[A, B])).await;
    let through = |p: &Pc| {
        let view = p.c.control.trusted_view();
        let mut devices = view.people.iter().flat_map(|x| &x.devices);
        let device = devices.find(|d| d.key_id == kid);
        device.expect("listed").through_party
    };
    assert!(through(&p), "while the PC is in the party");
    p.leave(A).await;
    assert_eq!(p.origin(&kid), Some("server"));
    p.connected(&reasons(true, &[B])).await;
    // The owner lets it in at the PC.
    p.c.agent
        .handle_command(AgentCommand::RequestPairing, &p.c.tx)
        .await;
    pair_request_with(&mut p.c, "r1", 2, "Guest", key_card(&pair, &kid, &spki)).await;
    let allow = AgentCommand::RespondToPair {
        request_id: "r1".into(),
        accept: true,
        role: None,
        second_step: false,
        shown: None,
    };
    p.c.agent.handle_command(allow, &p.c.tx).await;
    p.hears(ServerToAgent::BindingAdded {
        telegram_user_id: 2,
        username: None,
        first_name: None,
        role: Some(Guest),
        via: None,
        parties: vec![id(B).to_string()],
    })
    .await;
    p.settle().await;
    assert_eq!(p.origin(&kid), None, "let in by the owner");
    assert!(!through(&p));
    p.remove_access().await;
    assert_eq!(p.origin(&kid), Some("server"));
}

/// Whoever was the owner is a guest by a personal reason afterwards, whatever held them before.
#[tokio::test]
async fn the_owner_keeps_no_reasons_of_a_guest() {
    let mut p = pc(false, true);
    p.connected(&reasons(false, &[A])).await;
    for owner in [2, 1] {
        p.hears(ServerToAgent::OwnerChanged {
            telegram_user_id: Some(owner),
        })
        .await;
    }
    let s = lock(&p.c.agent.state);
    let b = s.bindings.iter().find(|b| b.telegram_user_id == 2);
    let b = b.expect("bound");
    assert_eq!(b.role, Some(Guest));
    assert!(!b.party_only() && b.parties.is_empty());
}

/// The window learns which device came through a party: the same walk the press goes by.
#[tokio::test]
async fn the_window_says_which_device_came_through_a_party() {
    let mut p = pc(false, true);
    p.connected(&reasons(true, &[A])).await;
    let view = p.c.control.trusted_view();
    let through: Vec<_> = view
        .people
        .iter()
        .flat_map(|x| &x.devices)
        .filter(|d| d.through_party)
        .map(|d| d.key_id.clone())
        .collect();
    assert_eq!(through, [p.through.1.clone()]);
}
