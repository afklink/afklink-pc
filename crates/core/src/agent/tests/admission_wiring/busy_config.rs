//! People taken off «Кто видит весь экран» while another thread holds the config's lock, as a slow
//! config.json write does: the orchestrator goes on, the right is gone before the server hears of
//! it, and the list follows once the lock is free.

use super::*;
use crate::agent::AccessReset;
use afklink_protocol::BindingRole::{Guest, Owner};

/// How long [`Held`] keeps the lock when nobody lets it go: an orchestrator that waits for it fails
/// its test instead of hanging it.
const HOLD: Duration = Duration::from_secs(3);

type Use = Box<dyn FnOnce(&AgentControl, &Config) + Send>;

/// The config's lock in another thread's hands.
struct Held {
    uses: std::sync::mpsc::Sender<Use>,
    thread: std::thread::JoinHandle<()>,
}

fn hold(control: &AgentControl) -> Held {
    let control = control.clone();
    let (uses, asked) = std::sync::mpsc::channel::<Use>();
    let (taken, ready) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let config = lock(&control.config);
        taken.send(()).unwrap();
        while let Ok(act) = asked.recv_timeout(HOLD) {
            act(&control, &config);
        }
    });
    ready.recv().unwrap();
    Held { uses, thread }
}

impl Held {
    /// The orchestrator has not waited for the lock: it is still held.
    fn still(&self, what: &str) {
        assert!(
            !self.thread.is_finished(),
            "{what}: waited for the config's lock"
        );
    }

    /// `act` under the lock, done before this returns.
    fn with(&self, act: impl FnOnce(&AgentControl, &Config) + Send + 'static) {
        let (done, wait) = std::sync::mpsc::channel();
        let act = move |control: &AgentControl, config: &Config| {
            act(control, config);
            done.send(()).unwrap();
        };
        self.uses.send(Box::new(act)).unwrap();
        wait.recv().unwrap();
    }

    fn let_go(self) {
        drop(self.uses);
        self.thread.join().unwrap();
    }
}

/// Owner 1 and guests 2 and 3 bound, game-only on, both guests chosen; and guest 2's live session.
fn chosen(strict: bool) -> (Ctx, Arc<crate::game::CaptureModeCell>) {
    let mut c = ctx(strict);
    let _ = c.agent.take_agent_ready(&everybody(), &c.tx);
    c.control.set_game_only(true).unwrap();
    c.control.set_whole_screen(2, true).unwrap();
    c.control.set_whole_screen(3, true).unwrap();
    let cell = c.agent.game_access.open("s-seen", 2, &everybody());
    assert!(!cell.current().0.is_game());
    while c.rx.try_recv().is_ok() {}
    (c, cell)
}

fn everybody() -> [BindingInfo; 3] {
    [
        role_binding(1, Some(Owner)),
        role_binding(2, Some(Guest)),
        role_binding(3, Some(Guest)),
    ]
}

fn kinds(c: &mut Ctx) -> Vec<&'static str> {
    std::iter::from_fn(|| c.rx.try_recv().ok())
        .map(|m| m.kind())
        .collect()
}

/// The list in memory and in config.json, once what waited for the lock is through; bounded.
async fn listed_at_last(c: &Ctx, expected: &[i64]) {
    let expected: std::collections::BTreeSet<i64> = expected.iter().copied().collect();
    let path = lock(&c.control.config).path().unwrap().to_path_buf();
    for _ in 0..500 {
        let saved = Config::load_or_create_at(path.clone()).unwrap();
        if c.control.whole_screen_guests() == expected && saved.whole_screen_guests == expected {
            let policy = c.agent.game_access.policy();
            assert_eq!(policy.whole_screen, expected, "in force");
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{:?} never became {expected:?} in memory and on disk",
        c.control.whole_screen_guests()
    );
}

async fn removed(c: &mut Ctx, telegram_user_id: i64) {
    let gone = ServerToAgent::BindingRemoved { telegram_user_id };
    c.agent.handle_server_msg(gone, &c.tx).await;
}

async fn bound_again(c: &mut Ctx, telegram_user_id: i64) {
    let again = ServerToAgent::BindingAdded {
        telegram_user_id,
        username: None,
        first_name: None,
        role: Some(Guest),
        via: None,
        parties: Vec::new(),
    };
    c.agent.handle_server_msg(again, &c.tx).await;
}

/// The access reset: the server is asked at once, with nobody left seeing the whole screen; other
/// commands are served; its yes, or its silence past the limit, ends the reset as ever — whether or
/// not the lock was ever let go.
#[tokio::test]
async fn the_reset_does_not_wait_for_the_config() {
    for answered in [true, false] {
        let (mut c, cell) = chosen(false);
        lock(&c.agent.state).connected = true;
        c.agent.reset_access(&c.tx);
        settle_trusted(&mut c.agent, &c.tx).await;
        let held = hold(&c.control);

        assert!(!c.agent.reset_turn(&c.tx));
        held.still("the reset's turn");
        assert!(kinds(&mut c).contains(&"access_reset"));
        assert!(cell.current().0.is_game());
        c.agent
            .handle_command(AgentCommand::RequestPairing, &c.tx)
            .await;
        assert!(kinds(&mut c).contains(&"request_pairing"), "served");

        if answered {
            let yes = ServerToAgent::AccessResetDone { ok: true };
            c.agent.handle_server_msg(yes, &c.tx).await;
            assert_eq!(lock(&c.agent.state).access_reset, None);
        } else {
            let left = c.agent.reset.as_ref().unwrap().until - Instant::now();
            assert!(left > Duration::from_secs(8), "the limit runs: {left:?}");
            c.agent.reset.as_mut().unwrap().until = Instant::now();
            assert!(c.agent.reset_turn(&c.tx), "connect again");
            let busy = lock(&c.agent.state).access_reset;
            assert_eq!(busy, Some(AccessReset::Busy));
        }
        held.still("the reset's end");
        held.let_go();
        listed_at_last(&c, &[]).await;
    }
}

/// «Отвязать»: the server is told and the person's devices are refused at once, their removal's own
/// write not landed either.
#[tokio::test]
async fn unbind_does_not_wait_for_the_config() {
    let (mut c, cell) = chosen(true);
    settle_trusted(&mut c.agent, &c.tx).await;
    let nonce = request(&mut c, "s-late", 2, true).await;
    let p = proof(&c, &c.guest, "s-late", &nonce);
    kinds(&mut c);
    let (_release, gate) = std::sync::mpsc::channel();
    c.agent.trusted.gate_jobs(gate);
    let held = hold(&c.control);

    c.agent.handle_command(AgentCommand::Unbind(2), &c.tx).await;
    held.still("the unbind");
    assert_eq!(kinds(&mut c), ["unbind"]);
    assert!(cell.current().0.is_game());
    offer_with(&mut c, "s-late", &FP, Some(p)).await;
    let ended = ends(&mut c);
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert_eq!((&*ended[0].0, &*ended[0].1), ("s-late", "key_revoked"));
    held.still("the offer's refusal");
    held.let_go();
    listed_at_last(&c, &[3]).await;
}

/// The server's list names a person no more: the same, and a settings write that began with the old
/// list does not put the right back.
#[tokio::test]
async fn the_servers_list_does_not_wait_for_the_config() {
    let (mut c, cell) = chosen(false);
    let held = hold(&c.control);
    removed(&mut c, 2).await;
    held.still("binding_removed");
    assert!(cell.current().0.is_game());
    held.with(|control, config| {
        assert!(config.whole_screen_guests.contains(&2));
        control.take_game_policy(config, "test: another setting");
    });
    assert!(cell.current().0.is_game(), "an old list put in force");
    let policy = c.agent.game_access.policy();
    assert_eq!(policy.whole_screen, [3].into());
    held.with(|_, config| {
        config.save().unwrap();
    });
    held.let_go();
    listed_at_last(&c, &[3]).await;
}

/// The window's switch for a person against their removal, both behind a held lock and both at
/// once: whoever is gone is never left on the list.
#[tokio::test]
async fn a_switch_racing_a_removal_leaves_nobody_gone_on_the_list() {
    for round in 0..40 {
        let (mut c, cell) = chosen(false);
        c.control.set_whole_screen(2, false).unwrap();
        let held = (round % 2 == 0).then(|| hold(&c.control));
        let control = c.control.clone();
        let switch = std::thread::spawn(move || {
            let _ = control.set_whole_screen(2, true);
        });
        if round % 4 < 2 {
            std::thread::sleep(Duration::from_millis(2));
        }
        removed(&mut c, 2).await;
        if let Some(held) = held {
            held.still("binding_removed");
            held.let_go();
        }
        switch.join().unwrap();
        listed_at_last(&c, &[3]).await;
        assert!(cell.current().0.is_game(), "round {round}");
    }
}

/// Removed while the lock was held, bound again, chosen anew by the owner: the choice stays,
/// whichever of it and the late removal gets the lock first.
#[tokio::test]
async fn a_late_removal_does_not_take_a_new_choice_away() {
    for round in 0..20 {
        let (mut c, cell) = chosen(false);
        let held = hold(&c.control);
        removed(&mut c, 2).await;
        bound_again(&mut c, 2).await;
        held.still("removed and bound again");
        assert!(cell.current().0.is_game(), "back, and the games only");
        let control = c.control.clone();
        let switch = std::thread::spawn(move || control.set_whole_screen(2, true));
        if round % 2 == 0 {
            std::thread::sleep(Duration::from_millis(2));
        }
        held.let_go();
        assert!(switch.join().unwrap().is_ok());
        listed_at_last(&c, &[2, 3]).await;
        assert!(!cell.current().0.is_game(), "round {round}");
    }
}

/// As above with the owner's choice first for certain: it settles the removal, and the late one
/// finds nobody. The list's counter hears only of a list left empty.
#[test]
fn a_new_choice_settles_the_removals_before_it() {
    use afklink_protocol::metrics::{AgentEventKind, PcSettingKey, PcSettingValue};
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _in = rt.enter();
    let (c, _) = chosen(false);
    let access = &c.agent.game_access;
    let list = || c.control.whole_screen_guests();
    let queue = Arc::new(crate::agent_events::EventQueue::in_memory());
    crate::agent_events::record_on_this_thread(Some(queue.clone()));

    assert!(access.take_off(|_| true, "test"), "the first to wait");
    assert!(!access.take_off(|id| id == 2, "test"), "one job for both");
    assert!(access.policy().whole_screen.is_empty());
    assert_eq!(list(), [2, 3].into());
    c.control.set_whole_screen(2, true).unwrap();
    assert_eq!(
        (list(), access.policy().whole_screen),
        ([2].into(), [2].into())
    );
    crate::agent::settle_whole_screen(&c.control.config, access);
    assert_eq!(
        (list(), access.policy().whole_screen),
        ([2].into(), [2].into())
    );
    assert!(queue.waiting().is_empty(), "somebody was on it all along");

    // Refused, and the removals before it are settled all the same.
    assert!(access.take_off(|id| id == 2, "test"));
    assert!(c.control.set_whole_screen(9, true).is_err());
    assert!(list().is_empty());
    c.control.set_whole_screen(3, true).unwrap();
    assert!(access.take_off(|id| id == 3, "test"));
    crate::agent::settle_whole_screen(&c.control.config, access);
    assert!(list().is_empty());
    crate::agent_events::record_on_this_thread(None);
    let seen: Vec<_> = queue.waiting().into_iter().map(|e| e.event).collect();
    let expected = [false, true, false].map(|on| AgentEventKind::PcSettingChanged {
        key: PcSettingKey::WholeScreenGuests,
        value: PcSettingValue::Flag(on),
    });
    assert_eq!(seen, expected);
}

/// The right goes before the server is told, with the config free or held: while the decisions are
/// stopped, so that it cannot go, nothing is sent.
#[tokio::test]
async fn the_server_is_told_only_once_the_right_is_gone() {
    for (reset, busy) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut c, cell) = chosen(false);
        lock(&c.agent.state).connected = true;
        if reset {
            c.agent.reset_access(&c.tx);
        }
        settle_trusted(&mut c.agent, &c.tx).await;
        kinds(&mut c);
        let held = busy.then(|| hold(&c.control));
        let access = c.agent.game_access.clone();
        let frozen = access.frozen();
        let runtime = tokio::runtime::Handle::current();
        let (agent, tx, rx) = (&mut c.agent, &c.tx, &mut c.rx);
        std::thread::scope(|s| {
            s.spawn(move || {
                let _in = runtime.enter();
                if reset {
                    agent.reset_turn(tx);
                } else {
                    agent.unbind(2, tx);
                }
            });
            std::thread::sleep(Duration::from_millis(100));
            let early = rx.try_recv();
            drop(frozen);
            assert!(early.is_err(), "reset {reset}, busy {busy}: {early:?}");
        });
        assert!(cell.current().0.is_game());
        let word = if reset { "access_reset" } else { "unbind" };
        assert_eq!(kinds(&mut c), [word]);
        if let Some(held) = held {
            held.let_go();
        }
        listed_at_last(&c, if reset { &[] } else { &[3] }).await;
    }
}
