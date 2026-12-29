//! The keeper on a fake Windows, and the choice of a layout.
#![allow(clippy::unwrap_used)]

use std::sync::Mutex;

use super::fake::{hkl, Event, Pc, Program, BE, RU, UK, US};
use super::keeper::RETRIES;
use super::record::{
    made_of, same_language, Data, Found, Language, Place, Record, Settings, Stage, Store, Whose,
    Written,
};
use super::table::{all, get, same_letter, NoChoice, Seen, Typed};
use super::*;

type Shared = Arc<Mutex<Pc>>;

/// Russian and English, as the PC measured.
fn pc() -> Shared {
    Arc::new(Mutex::new(Pc::new(Instant::now(), &[RU, US])))
}

fn settings(pc: &Shared) -> Settings {
    lock(pc).settings.clone()
}

/// The settings, and what lies beside them.
fn whole(pc: &Shared) -> (Settings, Settings) {
    let pc = lock(pc);
    (pc.settings.clone(), pc.outside.clone())
}

fn stage(pc: &Shared) -> Option<Stage> {
    let disk = lock(pc).disk.clone()?;
    Some(serde_json::from_slice::<Record>(&disk).unwrap().stage)
}

/// A program whose connection has Ukrainian.
fn standing(pc: &Shared) -> Program {
    let mut program = Program::start(pc);
    program.languages.begin();
    let id = program.order(UK);
    let answer = program.languages.answer(id);
    let there = Standing {
        layout: UK,
        hkl: hkl(UK),
    };
    assert_eq!(answer, Some(Ok(there)));
    assert_eq!(program.languages.standing(), Some(there));
    program
}

/// Where two PCs differ, for reading.
fn other(pc: &Shared, was: &(Settings, Settings)) -> Vec<String> {
    let is = whole(pc);
    let places = made_of(&is.0, &was.0)
        .into_iter()
        .chain(made_of(&is.1, &was.1));
    places
        .map(|(place, to)| format!("{place:?} not {to:?}"))
        .collect()
}

/// The person's settings and Windows' list as they were, and nothing left to do.
fn as_it_was(pc: &Shared, was: &(Settings, Settings), when: &str) {
    assert_eq!(other(pc, was), [""; 0], "{when}");
    assert!(
        !lock(pc).is_listed(UK),
        "still in reach of Alt+Shift: {when}"
    );
    assert!(
        matches!(stage(pc), None | Some(Stage::Taken)),
        "the record is open: {when}"
    );
}

#[test]
fn a_language_stands_for_the_connection_and_goes_with_it() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = Program::start(&pc);
    assert_eq!(lock(&pc).done, [""; 0], "nothing to do at the start");
    program.languages.begin();
    program.order(UK);
    assert!(lock(&pc).has(UK));
    assert_eq!(
        lock(&pc).done,
        [&["record", "put"][..], &["beside"; 5], &["record"]].concat(),
        "on the disk before anything changes, and what is beside the languages goes back at once"
    );
    assert_eq!(lock(&pc).outside, was.1);
    assert!(matches!(stage(&pc), Some(Stage::Stands)));
    assert_eq!(program.languages.placed().all, 1);
    lock(&pc).done.clear();
    assert_eq!(program.end(), None);
    as_it_was(&pc, &was, "after the connection");
    assert_eq!(lock(&pc).done[..2], ["record", "take"]);
    assert_eq!(program.languages.standing(), None);
    // The next connection has its own.
    program.languages.begin();
    program.order(BE);
    assert!(lock(&pc).has(BE) && !lock(&pc).has(UK));
    program.end();
    assert_eq!(whole(&pc), was);
}

/// Every step of a run with a crash before or after it, then starts until nothing is left: the PC is
/// as it was, whether Windows was signed out of in between or not, and the start crashed too.
#[test]
fn a_crash_between_any_two_steps_leaves_nothing() {
    crashes(0, None);
}

/// The same where the layout stays in Windows' list and is mended, the mending's own call failing once
/// too.
#[test]
fn a_crash_between_any_two_steps_of_the_mending_leaves_nothing() {
    crashes(1, None);
    crashes(1, Some(2));
}

fn crashes(traces: u32, failing_take: Option<u32>) {
    let pc = || {
        let pc = pc();
        (lock(&pc).traces, lock(&pc).failing_take) = (traces, failing_take);
        pc
    };
    let run = |pc: &Shared| {
        let mut program = Program::start(pc);
        program.languages.begin();
        if program.languages.order(UK, Asker::Owner).is_some() {
            program.step();
        }
        while let Some(due) = program.end() {
            lock(pc).now = due;
        }
    };
    let counted = pc();
    run(&counted);
    let steps = lock(&counted).steps;
    assert!(steps > 15, "{steps}");
    let mut stages = std::collections::BTreeSet::new();
    // The second crash: at every step after some first one, not after each.
    let stride = 13;
    for step in 1..=steps {
        for event in [Event::CrashBefore, Event::CrashAfter] {
            for sign_out in [false, true] {
                for again in (step % stride..=steps).step_by(stride) {
                    let when = format!("step {step} of {steps}, then {again}, out {sign_out}");
                    let pc = pc();
                    let was = whole(&pc);
                    lock(&pc).at = Some((step, event));
                    run(&pc);
                    stages.insert(match stage(&pc) {
                        None => "none",
                        Some(Stage::Putting) => "putting",
                        Some(Stage::Stands) => "stands",
                        Some(Stage::Taking { .. }) => "taking",
                        Some(Stage::Taken) => "taken",
                    });
                    if sign_out {
                        lock(&pc).sign_in_again();
                    }
                    if again > 0 {
                        let mut pc = lock(&pc);
                        pc.at = Some((pc.steps + again, event));
                        drop(pc);
                    }
                    Program::start(&pc);
                    lock(&pc).at = None;
                    let mut program = Program::start(&pc);
                    // A failed call is tried again, then again.
                    while let Some(due) = program.step() {
                        lock(&pc).now = due;
                    }
                    as_it_was(&pc, &was, &when);
                }
            }
        }
    }
    assert_eq!(
        stages.len(),
        5,
        "a crash was tried at every stage: {stages:?}"
    );
}

/// The person in the settings at every step: what the person did stays, and nothing of ours but what
/// the person made theirs.
#[test]
fn the_persons_edit_at_any_step_stays() {
    type Hand = fn(&mut Pc);
    let adds: Hand = |pc| pc.put(BE);
    let removes_english: Hand = |pc| pc.person_removes(US);
    let removes_ours: Hand = |pc| pc.person_removes(UK);
    let prefers: Hand = |pc| {
        if pc.has(UK) {
            pc.person_prefers(UK);
        }
    };
    let second: Hand = |pc| {
        if pc.has(UK) {
            pc.put(LayoutId(0x0000_0422));
        }
    };
    let (mut kept, mut unseen) = (std::collections::BTreeMap::new(), Vec::new());
    let mut beside = 0;
    for (name, hand, makes_theirs) in [
        ("adds", adds, false),
        ("formats", |pc| pc.person_formats(), false),
        ("hotkeys", |pc| pc.person_hotkeys(), false),
        ("removes English", removes_english, false),
        ("removes ours", removes_ours, false),
        ("prefers", prefers, true),
        ("a second keyboard", second, true),
    ] {
        // The same done with no language of ours about.
        let theirs = pc();
        hand(&mut lock(&theirs));
        for step in 1..200 {
            let when = format!("{name} at {step}");
            let pc = pc();
            let was = whole(&pc);
            lock(&pc).at = Some((step, Event::Hand(hand)));
            let mut program = Program::start(&pc);
            program.languages.begin();
            program.languages.order(UK, Asker::Owner);
            program.step();
            let stood = lock(&pc).has(UK);
            program.end();
            // Whatever is due later.
            for _ in 0..6 {
                lock(&pc).now += RETRIES[2];
                program.step();
            }
            if lock(&pc).steps < step {
                break;
            }
            let now = lock(&pc).languages();
            let tags: Vec<&str> = now.iter().map(|(t, _)| t.as_str()).collect();
            match name {
                // Whole: their keyboards, and what Windows made of it beside them.
                "adds" | "formats" | "hotkeys" => {
                    let theirs = whole(&theirs);
                    assert_eq!(settings(&pc), theirs.0, "{when}");
                    // While what lies beside the languages is being put back.
                    beside += usize::from(whole(&pc).1 != theirs.1);
                }
                // Between the last reading before the call that takes ours away and the first after
                // it: it looks as if the call had lost the language. Nowhere else is an edit undone.
                "removes English" if tags != ["ru"] => {
                    unseen.push(step);
                    as_it_was(&pc, &was, &when);
                }
                "removes ours" => assert_eq!(settings(&pc), was.0, "{when}"),
                _ => {}
            }
            if makes_theirs && tags.contains(&"uk") {
                *kept.entry(name).or_insert(0) += 1;
                assert_eq!(program.languages.take_results().persons, 1, "{when}");
                assert!(
                    stage(&pc).is_none(),
                    "nothing is ever done to it again: {when}"
                );
            } else {
                assert!(!lock(&pc).is_listed(UK), "{when}, stood {stood}");
            }
        }
    }
    assert_eq!(unseen.len(), 2, "{unseen:?}");
    assert!(beside <= 12, "a read and five places, twice: {beside}");
    for name in ["prefers", "a second keyboard"] {
        let times = kept.get(name).copied().unwrap_or(0);
        assert!(times > 5, "{name}: it stayed the person's {times} times");
    }
}

#[test]
fn the_rows_of_the_record() {
    // Being taken away, the list half written by the call: the person's language comes back.
    let lost = |after: i64| {
        let pc = pc();
        let was = whole(&pc);
        let program = standing(&pc);
        drop(program);
        // As a crash inside the call leaves it: written down, and one language in the list.
        let disk = lock(&pc).disk.clone().unwrap();
        let mut record: Record = serde_json::from_slice(&disk).unwrap();
        let mut p = lock(&pc);
        record.stage = Stage::Taking {
            goal: record.goal(&p.settings),
            at: Written::clean_up(p.clock),
            outside: p.outside.clone(),
        };
        p.disk = Some(serde_json::to_vec(&record).unwrap());
        p.clock = p.clock.strict_add_signed(after);
        p.person_removes(US);
        p.person_removes(UK);
        drop(p);
        Program::start(&pc);
        (pc, was)
    };
    let (pc_, was) = lost(100_000);
    as_it_was(&pc_, &was, "a list the crash left half written");
    for minutes in [1, -1] {
        // The clock may have been set back meanwhile.
        let (pc_, _) = lost(minutes * 60 * 10_000_000);
        assert!(!lock(&pc_).has(US), "{minutes} min later the person did it");
    }

    // Taken away, a trace in Windows' memory: the same sign-in mends it, a new one has none.
    let pc_ = pc();
    let was = whole(&pc_);
    standing(&pc_).end();
    lock(&pc_).listed.push(hkl(UK));
    lock(&pc_).done.clear();
    Program::start(&pc_);
    as_it_was(&pc_, &was, "a trace");
    assert_eq!(
        lock(&pc_).done,
        [
            &["record", "record", "put", "take"][..],
            &["beside"; 4],
            &["set"; 6],
            &["record"]
        ]
        .concat()
    );
    lock(&pc_).sign_in_again();
    lock(&pc_).done.clear();
    Program::start(&pc_);
    assert_eq!(lock(&pc_).done, ["forget"]);

    // Taken away, and the power went before Windows wrote the registry down.
    let pc_ = pc();
    let was = whole(&pc_);
    let mut program = standing(&pc_);
    let stood = settings(&pc_);
    program.end();
    lock(&pc_).settings = stood.clone();
    lock(&pc_).sign_in_again();
    Program::start(&pc_);
    as_it_was(&pc_, &was, "the power went");

    // Another's file, and one that is none: nothing is touched, and nothing put.
    for other_account in [true, false] {
        let pc = pc();
        drop(standing(&pc));
        let mut p = lock(&pc);
        if other_account {
            p.user.sid = "S-1-5-21-2".into();
        } else {
            p.disk = Some(b"{\"v\":1}".to_vec());
        }
        let (left, disk) = (p.settings.clone(), p.disk.clone());
        p.done.clear();
        drop(p);
        let mut program = Program::start(&pc);
        program.languages.begin();
        assert_eq!(program.languages.may_order(), Err(NotPut::Record));
        program.end();
        assert_eq!((settings(&pc), lock(&pc).disk.clone()), (left, disk));
        assert_eq!(lock(&pc).done, [""; 0]);
        assert!(program
            .languages
            .leave(Duration::ZERO, Instant::now, |_| ()));
    }
}

#[test]
fn a_late_language_only_goes_again() {
    // The viewer left before the keeper came to it.
    let pc = pc();
    let was = whole(&pc);
    let mut program = Program::start(&pc);
    program.languages.begin();
    let id = program.languages.order(UK, Asker::Owner).unwrap();
    program.end();
    assert_eq!(lock(&pc).done, [""; 0]);
    assert_eq!(program.languages.answer(id), Some(Err(NotPut::Ended)));

    // While Windows was putting it; at each moment of that: the next test.
    let order = program.an_order(UK);
    {
        for next_comes in [false, true] {
            let pc = Arc::new(Mutex::new(Pc::new(Instant::now(), &[RU, US])));
            let mut program = Program::start(&pc);
            program.languages.begin();
            let id = program.languages.order(UK, Asker::Owner).unwrap();
            assert_eq!(id, order.id);
            let languages = Arc::clone(&program.languages);
            // The keeper has taken the order: the connection ends inside its work.
            let taken = languages.next();
            assert!(matches!(taken, Some(Task::Put(_))));
            languages.end(None);
            if next_comes {
                languages.begin();
            }
            languages.answered(order, Err(NotPut::Ended));
            assert_eq!(languages.standing(), None);
            program.step();
            as_it_was(&pc, &was, "late");
        }
    }
}

/// The connection ends at each step of putting, by the hand that the fake runs there.
#[test]
fn a_connection_that_ends_while_windows_works_leaves_nothing() {
    static NOW: Mutex<Option<Arc<Languages>>> = Mutex::new(None);
    let ends: fn(&mut Pc) = |_| {
        if let Some(languages) = lock(&NOW).as_ref() {
            languages.end(None);
            languages.begin();
        }
    };
    let mut put = 0;
    for after in 1..60 {
        let pc = pc();
        let was = whole(&pc);
        let mut program = Program::start(&pc);
        let step = lock(&pc).steps + after;
        program.languages.begin();
        *lock(&NOW) = Some(Arc::clone(&program.languages));
        lock(&pc).at = Some((step, Event::Hand(ends)));
        program.order(UK);
        let gone = program.languages.connection() > 1;
        assert_eq!(program.languages.standing().is_none(), gone, "{step}");
        if !gone {
            break;
        }
        put += usize::from(lock(&pc).done.contains(&"put"));
        as_it_was(&pc, &was, &format!("ended at {step}"));
    }
    assert!(put > 2, "Windows had been asked already {put} times");
    *lock(&NOW) = None;
}

#[test]
fn nothing_is_put_without_the_record() {
    let pc = pc();
    let was = whole(&pc);
    lock(&pc).disk_full = true;
    let mut program = Program::start(&pc);
    program.languages.begin();
    let id = program.order(UK);
    assert_eq!(program.languages.answer(id), Some(Err(NotPut::Record)));
    assert_eq!(lock(&pc).done, ["record"]);
    assert_eq!(whole(&pc), was);

    // The second record is not written: the language goes at once.
    let full: fn(&mut Pc) = |pc| pc.disk_full = true;
    let pc = super::tests::pc();
    let mut program = Program::start(&pc);
    program.languages.begin();
    let steps = lock(&pc).steps;
    // user, settings, list, beside, record, put, then this.
    lock(&pc).at = Some((steps + 7, Event::Hand(full)));
    let id = program.order(UK);
    assert_eq!(program.languages.answer(id), Some(Err(NotPut::Failed)));
    // Nor is it taken away before the disk says so: cut short inside that, the person's would be lost.
    assert!(lock(&pc).has(UK) && !lock(&pc).done.contains(&"take"));
    assert_eq!(program.languages.may_order(), Err(NotPut::Record));
    {
        let mut pc = lock(&pc);
        pc.disk_full = false;
        pc.now += RETRIES[0];
    }
    program.step();
    as_it_was(&pc, &was, "the disk has room again");
}

#[test]
fn what_the_person_has_or_another_account_sees_is_not_put() {
    for theirs in [true, false] {
        let pc = pc();
        if theirs {
            // Another layout of the language.
            lock(&pc).put(LayoutId(0x0000_0422));
        } else {
            lock(&pc).user.desktop = false;
        }
        let was = whole(&pc);
        let mut program = Program::start(&pc);
        program.languages.begin();
        let id = program.order(UK);
        assert!(matches!(program.languages.answer(id), Some(Err(_))));
        program.end();
        assert_eq!(whole(&pc), was);
        assert_eq!(lock(&pc).done, [""; 0]);
    }
}

#[test]
fn a_layout_left_listed_is_mended_at_once() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    lock(&pc).traces = 1;
    lock(&pc).done.clear();
    assert_eq!(program.end(), None);
    as_it_was(&pc, &was, "mended");
    let calls: Vec<_> = lock(&pc).done.to_vec();
    let calls: Vec<_> = calls
        .into_iter()
        .filter(|d| matches!(*d, "put" | "take"))
        .collect();
    assert_eq!(calls, ["take", "put", "take"]);
}

#[test]
fn a_failed_clean_up_is_tried_again_and_nothing_is_put_meanwhile() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    lock(&pc).no_take = true;
    let mut due = program.end();
    for pause in RETRIES {
        let at = due.unwrap();
        assert_eq!(at, lock(&pc).now + pause);
        program.languages.begin();
        assert_eq!(program.languages.may_order(), Err(NotPut::Record));
        program.languages.end(None);
        lock(&pc).now = at;
        due = program.step();
    }
    assert_eq!(due, None);
    let results = program.languages.take_results();
    assert_eq!((results.left, results.persons), (1, 0));
    // The next connection is another try.
    lock(&pc).no_take = false;
    program.step();
    assert!(lock(&pc).has(UK));
    program.languages.begin();
    program.step();
    as_it_was(&pc, &was, "with the next connection");
    assert_eq!(program.languages.may_order(), Ok(()));
}

#[test]
fn leaving_takes_it_away_whether_the_connection_ended_or_not() {
    for (ended, broken) in [(true, false), (false, false), (true, true)] {
        let pc = pc();
        let was = whole(&pc);
        let program = std::cell::RefCell::new(standing(&pc));
        let languages = Arc::clone(&program.borrow().languages);
        lock(&pc).no_take = broken;
        if ended {
            languages.end(None);
        }
        let now = std::cell::Cell::new(Instant::now());
        let started = now.get();
        let left = languages.leave(
            Duration::from_secs(2),
            || now.get(),
            |pause| {
                now.set(now.get() + pause);
                program.borrow_mut().step();
            },
        );
        assert!(
            now.get() - started < Duration::from_secs(1),
            "no longer than it takes"
        );
        assert_eq!(left, !broken, "it says what came of it");
        assert_eq!(languages.may_order(), Err(NotPut::Ended));
        if broken {
            assert!(matches!(stage(&pc), Some(Stage::Taking { .. })));
            lock(&pc).no_take = false;
            Program::start(&pc);
        }
        as_it_was(&pc, &was, "on the way out");
    }
    // A keeper that hangs in Windows holds nobody longer than that.
    let program = standing(&pc());
    let now = std::cell::Cell::new(Instant::now());
    let started = now.get();
    let wait = |pause| now.set(now.get() + pause);
    let limit = Duration::from_secs(2);
    assert!(!program.languages.leave(limit, || now.get(), wait));
    assert!(now.get() - started <= limit + PUT_POLL);
}

#[test]
fn one_replaces_another_once() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = Program::start(&pc);
    program.languages.begin();
    program.order(BE);
    program.order(UK);
    assert!(lock(&pc).has(UK) && !lock(&pc).has(BE));
    assert_eq!(program.languages.may_order(), Err(NotPut::HadOne));
    assert_eq!(program.languages.order(BE, Asker::Owner), None);
    assert_eq!(program.languages.placed().all, 2);
    program.end();
    as_it_was(&pc, &was, "both are gone");
}

#[test]
fn the_end_waits_for_the_window_and_the_next_beginning_for_the_driver() {
    let pc = pc();
    let mut program = standing(&pc);
    let languages = Arc::clone(&program.languages);
    let there = Arc::new(Mutex::new(None));
    let (seen, at) = (Arc::clone(&there), Arc::clone(&pc));
    languages.end(Some(Box::new(move || {
        *lock(&seen) = Some(lock(&at).has(UK));
    })));
    let short = Duration::from_millis(1);
    let slot = Mutex::new(());
    let past = || languages.past_farewells(&slot, short).1;
    assert!(!past(), "the farewell has it");
    program.step();
    assert_eq!(
        *lock(&there),
        Some(true),
        "the window goes before the language"
    );
    assert!(!lock(&pc).has(UK));
    assert!(past());
}

/// The connection before ends while the next one waits for the slot: it has the slot, the driver not
/// yet.
#[test]
fn a_farewell_that_comes_while_the_slot_is_waited_for_is_waited_for_too() {
    let languages = Arc::<Languages>::default();
    languages.kept(Ok(()), Box::new(|| {}));
    languages.begin();
    let slot = Mutex::new(());
    let held = lock(&slot);
    let over = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|threads| {
        let next = threads.spawn(|| {
            let (_slot, back) = languages.past_farewells(&slot, Duration::from_secs(20));
            (back, over.load(std::sync::atomic::Ordering::SeqCst))
        });
        // It is at the slot by now, or comes to it later: both are to end the same.
        std::thread::sleep(Duration::from_millis(50));
        languages.end(Some(Box::new(|| {})));
        drop(held);
        std::thread::sleep(Duration::from_millis(50));
        let Some(Task::Farewell(farewell)) = languages.next() else {
            panic!("no farewell");
        };
        farewell();
        over.store(true, std::sync::atomic::Ordering::SeqCst);
        languages.driver_back();
        assert_eq!(next.join().unwrap(), (true, true));
    });
}

/// The keeper hangs in Windows over two connections: neither farewell is lost, or dropped under a lock.
#[test]
fn no_farewell_takes_the_place_of_another() {
    let pc = pc();
    let mut program = standing(&pc);
    let languages = Arc::clone(&program.languages);
    let ran = Arc::new(Mutex::new(Vec::new()));
    for n in [1, 2] {
        let ran = Arc::clone(&ran);
        languages.end(Some(Box::new(move || lock(&ran).push(n))));
        languages.begin();
    }
    languages.end(None);
    let past = |limit| languages.past_farewells(&Mutex::new(()), limit).1;
    assert!(!past(Duration::from_millis(1)));
    program.step();
    assert_eq!(*lock(&ran), [1, 2]);
    assert!(past(Duration::from_millis(1)));
}

/// The way out finds the connection still on: its end, a moment later, comes before the clean-up.
#[test]
fn leaving_waits_a_moment_for_the_windows_way_back() {
    let pc = pc();
    let was = whole(&pc);
    let program = std::cell::RefCell::new(standing(&pc));
    let languages = Arc::clone(&program.borrow().languages);
    let there = Arc::new(Mutex::new(None));
    let now = std::cell::Cell::new(Instant::now());
    let mut looks = 0;
    let gone = languages.leave(
        Duration::from_secs(2),
        || now.get(),
        |pause| {
            now.set(now.get() + pause);
            looks += 1;
            // Its keeper is woken at once, the end comes after 200 ms.
            if looks == 20 {
                let (seen, at) = (Arc::clone(&there), Arc::clone(&pc));
                languages.end(Some(Box::new(move || {
                    *lock(&seen) = Some(lock(&at).has(UK));
                })));
            }
            program.borrow_mut().step();
        },
    );
    assert!(gone);
    assert_eq!(
        *lock(&there),
        Some(true),
        "still there when the window went"
    );
    as_it_was(&pc, &was, "left");
}

/// The person adds the very language after AFKLink is through with it, or never got to it: it is theirs,
/// at the next start and every one after, added once more as well.
#[test]
fn a_language_the_person_adds_later_is_never_taken_away() {
    let refused: fn(&mut Pc) = |pc| pc.no_put = true;
    let nothing: fn(&mut Pc) = |_| {};
    let unread: fn(&mut Pc) = |pc| pc.list_unread = true;
    // A crash at each step of putting, a put that failed, and one that went well.
    let crashes = (0..24).flat_map(|n| {
        [Event::CrashBefore, Event::CrashAfter].map(|event| (Some((n + 1, event)), nothing))
    });
    let runs = crashes.chain([(None, refused), (None, unread), (None, nothing)]);
    let mut after = std::collections::BTreeSet::new();
    for (i, (crash, trouble)) in runs.enumerate() {
        for sign_out in [false, true] {
            let when = format!("run {i}, out {sign_out}");
            let pc = pc();
            let mut program = Program::start(&pc);
            program.languages.begin();
            {
                let mut p = lock(&pc);
                p.at = crash.map(|(n, event)| (p.steps + n, event));
                trouble(&mut p);
            }
            program.languages.order(UK, Asker::Owner);
            program.step();
            if crash.is_none() {
                let mut p = lock(&pc);
                (p.no_put, p.list_unread) = (false, false);
                p.now += RETRIES[0];
                drop(p);
                program.end();
            }
            drop(program);
            after.insert(
                format!("{:?}", stage(&pc))
                    .chars()
                    .take(12)
                    .collect::<String>(),
            );
            if lock(&pc).has(UK) {
                // Ours stands: that a person's is told from it is another test's.
                continue;
            }
            for again in 0..2 {
                {
                    let mut p = lock(&pc);
                    p.at = None;
                    // A minute later.
                    p.clock += 60 * 10_000_000;
                    if sign_out {
                        p.sign_in_again();
                    }
                    p.put(UK);
                }
                let theirs = whole(&pc);
                for _ in 0..2 {
                    Program::start(&pc);
                    assert_eq!(whole(&pc), theirs, "{when}, {again}");
                }
                lock(&pc).person_removes(UK);
            }
        }
    }
    assert!(after.len() >= 3, "every record there may be: {after:?}");
}

/// The same with the clock set back, or a few seconds after a clean-up that never saw our language come.
#[test]
fn a_language_the_person_adds_is_told_by_the_time_from_both_ends() {
    const SECOND: i64 = 10_000_000;
    let crash: fn(&mut Pc) = |pc| pc.at = Some((pc.steps + 6, Event::CrashBefore));
    let refused: fn(&mut Pc) = |pc| pc.no_put = true;
    let hours_back = -3 * 3600 * SECOND;
    for (trouble, after, when) in [
        (crash, hours_back, "cut short, the clock back"),
        (refused, hours_back, "refused, the clock back"),
        (refused, 5 * SECOND, "refused, five seconds later"),
    ] {
        let pc = pc();
        // Time enough to go back.
        lock(&pc).clock += 1_000 * 3600 * SECOND as u64;
        let mut program = Program::start(&pc);
        program.languages.begin();
        trouble(&mut lock(&pc));
        program.languages.order(UK, Asker::Owner);
        program.step();
        program.end();
        drop(program);
        assert!(!lock(&pc).has(UK) && stage(&pc).is_some(), "{when}");
        {
            let mut p = lock(&pc);
            (p.no_put, p.at) = (false, None);
            p.clock = p.clock.strict_add_signed(after);
            p.put(UK);
        }
        let theirs = whole(&pc);
        for _ in 0..2 {
            Program::start(&pc);
            assert_eq!(whole(&pc), theirs, "{when}");
        }
    }
}

/// The person takes our language out and puts the very same back, or puts it back right after we took
/// it: theirs, at every step but the two between the last look at its key and a call, the mending's too.
#[test]
fn the_same_language_put_back_by_the_person_stays() {
    let again: fn(&mut Pc) = |pc| {
        if pc.has(UK) {
            pc.person_removes(UK);
            pc.put(UK);
            pc.done.push("again");
        }
    };
    let after: fn(&mut Pc) = |pc| {
        if !pc.has(UK) && pc.done.contains(&"take") {
            pc.put(UK);
            pc.done.push("again");
        }
    };
    for (name, hand, traces, unseen) in [
        ("again", again, 0, 2),
        ("after", after, 0, 0),
        ("after, mended", after, 1, 2),
    ] {
        let (mut stayed, mut lost) = (0, Vec::new());
        for step in 1..200 {
            let pc = pc();
            let mut program = standing(&pc);
            {
                let mut p = lock(&pc);
                p.traces = traces;
                p.at = Some((p.steps + step, Event::Hand(hand)));
            }
            let until = lock(&pc).steps + step;
            program.end();
            for _ in 0..6 {
                lock(&pc).now += RETRIES[2];
                program.step();
            }
            if lock(&pc).steps < until {
                break;
            }
            let p = lock(&pc);
            if !p.done.contains(&"again") {
                continue;
            }
            if p.has(UK) {
                stayed += 1;
            } else {
                // What was undone, or when, for reading.
                let from = p.done.iter().position(|d| *d == "again").unwrap();
                lost.push((step, p.done[from - 1]));
            }
        }
        assert!(stayed > 1, "{name}: {stayed}");
        assert_eq!(lost.len(), unseen, "{name}: {lost:?}");
    }
}

/// Cut short, what each call writes beside the languages goes back, but not a display language the
/// person chose since.
#[test]
fn a_display_language_chosen_after_a_crash_stays() {
    for (steps, taking) in [(6, false), (7, true)] {
        for chosen in [false, true] {
            let pc = pc();
            let was = whole(&pc);
            let mut program = Program::start(&pc);
            program.languages.begin();
            if taking {
                program.order(UK);
            }
            {
                let mut p = lock(&pc);
                p.at = Some((p.steps + steps, Event::CrashAfter));
            }
            if taking {
                program.end();
            } else {
                program.languages.order(UK, Asker::Owner);
                program.step();
            }
            assert!(lock(&pc).outside != was.1, "cut right after the call");
            if chosen {
                lock(&pc).person_displays("en-US");
            }
            let theirs = whole(&pc).1;
            Program::start(&pc);
            let (settings, beside) = whole(&pc);
            assert_eq!(settings, was.0, "taking {taking}");
            let desktop = |all: Settings| {
                let mut all = all.0;
                all.retain(|place, _| place.path.starts_with(r"Control Panel\Desktop"));
                all
            };
            let expected = if chosen { theirs } else { was.1 };
            assert_eq!(desktop(beside), desktop(expected), "chosen {chosen}");
        }
    }
}

#[test]
fn one_language_by_two_tags() {
    for (list, display, same) in [
        ("ru", "ru-RU", true),
        ("en-US", "en-us", true),
        ("zh-Hans-CN", "zh-CN", true),
        ("zh-Hant-TW", "zh-TW", true),
        ("zh-Hant-TW", "zh-CN", false),
        ("zh-TW", "zh-CN", false),
        ("sr-Latn-RS", "sr-Cyrl-RS", false),
        ("ru", "uk-UA", false),
        ("be", "bg-BG", false),
    ] {
        assert_eq!(same_language(list, display), same, "{list} {display}");
        assert_eq!(same_language(display, list), same, "{display} {list}");
    }
}

/// A clean-up's call lost a language with two keyboards; bringing it back is cut short at every step.
#[test]
fn every_keyboard_of_a_lost_language_comes_back_in_the_end() {
    let international = LayoutId(0x0002_0409);
    // Its settings, its key, beside, the record, its key, the settings again, then the call.
    const STEPS: usize = 7;
    let mut cut = 0;
    for step in 1..40 {
        for event in [Event::CrashBefore, Event::CrashAfter] {
            let pc = Arc::new(Mutex::new(Pc::new(
                Instant::now(),
                &[RU, US, international],
            )));
            let was = lock(&pc).languages();
            let mut program = standing(&pc);
            {
                let mut p = lock(&pc);
                p.loses = Some(1);
                p.at = Some((p.steps + STEPS, Event::CrashAfter));
            }
            program.end();
            assert_eq!(lock(&pc).languages().len(), 1, "{:?}", lock(&pc).done);
            // The next start is a minute later, and the one after it another.
            lock(&pc).clock += 60 * 10_000_000;
            let started = lock(&pc).steps;
            lock(&pc).at = Some((started + step, event));
            Program::start(&pc);
            cut += usize::from(lock(&pc).steps == started + step);
            lock(&pc).at = None;
            lock(&pc).clock += 60 * 10_000_000;
            Program::start(&pc);
            assert_eq!(lock(&pc).languages(), was, "{step}");
        }
    }
    assert!(cut > 20, "{cut}");
}

/// The call that takes it away was cut short inside: the language is in the list with no keyboard. It
/// is ours, put whole and taken away; written at another time, the person's.
#[test]
fn a_language_left_with_no_keyboard_by_a_cut_goes() {
    for (key_too, later) in [(false, false), (true, false), (false, true)] {
        for sign_out in [false, true] {
            let pc = pc();
            let was = whole(&pc);
            drop(standing(&pc));
            {
                let mut p = lock(&pc);
                let mut record: Record = serde_json::from_slice(p.disk.as_ref().unwrap()).unwrap();
                record.stage = Stage::Taking {
                    goal: record.goal(&p.settings),
                    at: Written::clean_up(p.clock),
                    outside: p.outside.clone(),
                };
                p.disk = Some(serde_json::to_vec(&record).unwrap());
                p.clock += if later { 60 * 10_000_000 } else { 100_000 };
                p.half_take(UK, key_too);
                if sign_out {
                    p.sign_in_again();
                }
            }
            Program::start(&pc);
            if later {
                assert!(lock(&pc).has(UK) && stage(&pc).is_none());
            } else {
                let when = format!("key too {key_too}, out {sign_out}");
                as_it_was(&pc, &was, &when);
            }
        }
    }
}

#[test]
fn nothing_is_put_into_an_empty_list() {
    let pc = Arc::new(Mutex::new(Pc::new(Instant::now(), &[])));
    let was = whole(&pc);
    let mut program = Program::start(&pc);
    program.languages.begin();
    let id = program.order(UK);
    assert_eq!(program.languages.answer(id), Some(Err(NotPut::Failed)));
    assert_eq!(whole(&pc), was);
    assert_eq!(lock(&pc).done, [""; 0]);
}

/// The connection ends between the keeper's last look for work and the clean-up: the window goes first.
#[test]
fn a_farewell_not_run_yet_keeps_the_language() {
    let languages = Arc::<Languages>::default();
    languages.kept(Ok(()), Box::new(|| {}));
    languages.begin();
    let of = languages.connection();
    assert!(languages.next().is_none() && languages.stays(of));
    languages.end(Some(Box::new(|| {})));
    assert!(languages.stays(of) && !languages.goes_on(of));
    assert!(matches!(languages.next(), Some(Task::Farewell(_))));
    assert!(!languages.stays(of));
}

/// The same by the keeper's own step: nothing is taken away until the window went.
#[test]
fn the_keeper_waits_for_a_farewell_that_comes_past_its_last_look() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    let there = Arc::new(Mutex::new(None));
    let (languages, seen, at) = (
        Arc::clone(&program.languages),
        Arc::clone(&there),
        Arc::clone(&pc),
    );
    lock(&pc).at_the_notes = Some(Box::new(move || {
        languages.end(Some(Box::new(move || {
            *lock(&seen) = Some(lock(&at).has(UK));
        })));
    }));
    lock(&pc).done.clear();
    assert_eq!(program.step(), None);
    assert_eq!(*lock(&there), None, "it came too late for this step");
    assert_eq!(lock(&pc).done, [""; 0], "nor is the language touched");
    program.step();
    assert_eq!(*lock(&there), Some(true));
    as_it_was(&pc, &was, "the window went first");
}

/// A PC with English alone that had Russian first before: the call writes the first language's keyboard
/// anew, and the settings are as they were after it all the same.
#[test]
fn what_the_call_writes_of_the_first_language_goes_back() {
    let pc = Arc::new(Mutex::new(Pc::new(Instant::now(), &[US])));
    lock(&pc).assemblies(RU);
    let was = whole(&pc);
    let mut program = standing(&pc);
    assert!(other(&pc, &was).iter().any(|p| p.contains("Assemblies")));
    program.end();
    as_it_was(&pc, &was, "after the connection");
}

/// Not known whether the layout is gone is not gone.
#[test]
fn a_list_that_cannot_be_read_is_not_an_empty_one() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    (lock(&pc).traces, lock(&pc).list_unread) = (1, true);
    let due = program.end().unwrap();
    assert!(matches!(stage(&pc), Some(Stage::Taking { .. })));
    lock(&pc).list_unread = false;
    lock(&pc).now = due;
    assert_eq!(program.step(), None);
    as_it_was(&pc, &was, "read again");

    // Nor at the next start.
    let pc = super::tests::pc();
    standing(&pc).end();
    lock(&pc).listed.push(hkl(UK));
    lock(&pc).list_unread = true;
    let mut program = Program::start(&pc);
    lock(&pc).list_unread = false;
    lock(&pc).now += RETRIES[0];
    program.step();
    as_it_was(&pc, &was, "a trace of before");
}

/// Cut short after the language went and before Windows' list was looked at: what may be left in its
/// memory is mended, though nothing shows it.
#[test]
fn a_run_cut_short_is_mended_whatever_the_list_says() {
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    let steps = lock(&pc).steps;
    // Beside, settings, its key, ... : the crash comes right after the call.
    lock(&pc).at = (1..40)
        .map(|n| (steps + n, Event::CrashAfter))
        .find(|&(at, _)| {
            let there = self::pc();
            let mut other = standing(&there);
            lock(&there).at = Some((at, Event::CrashAfter));
            other.end();
            let taken = lock(&there).done.last() == Some(&"take");
            taken
        });
    program.end();
    lock(&pc).list_is_through();
    assert!(!lock(&pc).has(UK) && !lock(&pc).is_listed(UK));
    lock(&pc).done.clear();
    Program::start(&pc);
    let done = lock(&pc).done.clone();
    assert!(done.contains(&"put") && done.contains(&"take"), "{done:?}");
    as_it_was(&pc, &was, "mended");
    // Signed in anew, there is no such memory.
}

/// What the calls write beside the languages: as the person left it, whoever wrote last.
#[test]
fn what_lies_beside_the_languages_is_the_persons() {
    // Windows wrote the viewer's language in there later, and the person something else.
    let pc = pc();
    let was = whole(&pc);
    let mut program = standing(&pc);
    let written = |path: &str, name: &str, says: &str| {
        let place = Place {
            path: path.into(),
            value: Some(name.into()),
        };
        let units = says.encode_utf16().chain([0]);
        let bytes = units.flat_map(u16::to_le_bytes).collect();
        (place, Data { kind: 1, bytes })
    };
    let web = r"Software\Microsoft\Internet Explorer\International";
    let (web, ours) = written(web, "AcceptLanguage", "ru,en-US;q=0.7,uk;q=0.3");
    let desktop = r"Control Panel\Desktop";
    let (pending, theirs) = written(desktop, "PreferredUILanguagesPending", "en-US");
    lock(&pc).outside.0.insert(web, ours);
    lock(&pc).outside.0.insert(pending.clone(), theirs.clone());
    program.end();
    let mut expected = was.1;
    expected.0.insert(pending, theirs);
    assert_eq!(whole(&pc), (was.0, expected));
}

/// The person's edit right before our call: what Windows made of it beside the languages stays there
/// while ours stands, too.
#[test]
fn what_an_edit_made_beside_the_languages_stays_while_ours_stands() {
    let pc = pc();
    let mut program = Program::start(&pc);
    program.languages.begin();
    let steps = lock(&pc).steps;
    // user, settings, list, beside, record, then the call.
    lock(&pc).at = Some((steps + 6, Event::Hand(|pc| pc.put(BE))));
    program.order(UK);
    assert!(lock(&pc).has(UK) && lock(&pc).has(BE));
    let pending = |place: &Place| place.value.as_deref() == Some("PreferredUILanguagesPending");
    assert!(lock(&pc).outside.0.keys().any(pending));
}

#[test]
fn what_is_put_is_counted_by_whom_and_where() {
    let pc = pc();
    lock(&pc).carried = true;
    let mut program = Program::start(&pc);
    program.languages.begin();
    program.languages.order(BE, Asker::Guest).unwrap();
    program.step();
    program.languages.order(UK, Asker::Owner).unwrap();
    program.step();
    let placed = Placed {
        all: 2,
        by_guests: 1,
        carried: 2,
    };
    assert_eq!(program.languages.placed(), placed);
    program.end();
    program.languages.begin();
    assert_eq!(program.languages.placed(), Placed::default());
}

/// What went wrong while keys came is said when they do not.
#[test]
fn nothing_is_said_at_the_moment_of_a_key() {
    use crate::fakerinput::typing::tests::logged;
    let pc = pc();
    let mut program = Program::start(&pc);
    program.languages.begin();
    lock(&pc).notes.push("a note of Windows'".into());
    let while_typing = logged(|| {
        program.order(UK);
    });
    assert_eq!(while_typing, "");
    let log = logged(|| {
        program.end();
    });
    assert!(
        log.contains("a note of Windows'") && log.contains("put in "),
        "{log}"
    );
}

#[test]
fn the_file_is_whole_or_the_old_one() {
    let dir = std::env::temp_dir().join(format!("afklink-language-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut file = record::File(dir.join("in").join(record::FILE_NAME));
    assert!(matches!(file.read(), Found::Nothing));
    let pc = pc();
    let user = lock(&pc).user.clone();
    let (before, mut outside) = whole(&pc);
    // Keys under the one that is there whole.
    let under = r"Control Panel\Desktop\LanguageConfigurationPending\ru";
    let under = Place {
        path: under.into(),
        value: None,
    };
    outside.0.insert(under, Data::KEY);
    let mut record = Record::new(&user, UK, before, outside, 1);
    file.write(&record).unwrap();
    // A keyboard that is a text service's, too.
    let service =
        "0411:{03B5835F-F03C-411B-9CE2-AA23E1171E36}{A76C93D9-5523-4E90-AAFA-4DB112F9AC76}";
    let japanese = Language {
        tag: "ja".into(),
        tips: vec![service.into(), "0411:00000411".into()],
    };
    record.stage = Stage::Taking {
        goal: vec![japanese],
        at: Written::clean_up(2),
        outside: record.outside.clone(),
    };
    file.write(&record).unwrap();
    match file.read() {
        Found::Record(read) => assert_eq!(*read, record),
        other => panic!("{other:?}"),
    }
    assert_eq!(std::fs::read_dir(dir.join("in")).unwrap().count(), 1);
    // Not ours: a place outside the settings, a layout not of the table, half a file.
    let text = std::fs::read_to_string(&file.0).unwrap();
    for bad in [
        text.replace(r"Keyboard Layout\\Preload", r"Software\\Run"),
        text.replace(&format!("\"layout\":{}", UK.0), "\"layout\":1"),
        text.replace("\"v\":1", "\"v\":2"),
        text.replace("0411:00000411", "a.dll"),
        text.replace("\"ja\"", r#""..\\Run""#),
        text.replace("AcceptLanguage", "ProxyServer"),
        text[..text.len() / 2].to_owned(),
        String::new(),
    ] {
        assert_ne!(bad, text);
        std::fs::write(&file.0, bad).unwrap();
        assert!(matches!(file.read(), Found::Unknown(_)));
    }
    file.remove().unwrap();
    file.remove().unwrap();
    // No folder can be made there.
    std::fs::write(dir.join("a"), "").unwrap();
    assert!(record::File(dir.join("a").join("b"))
        .write(&record)
        .is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn whose_a_language_is() {
    let pc = pc();
    drop(standing(&pc));
    let record: Record = serde_json::from_slice(&lock(&pc).disk.clone().unwrap()).unwrap();
    let now = settings(&pc);
    let written = (0..=lock(&pc).clock).rev().take(1_000_000).find(|at| {
        let whose = record.whose(&now, |_| Some(*at));
        whose == Whose::Ours
    });
    let written = written.unwrap();
    assert_eq!(record.written, Written::at(written), "one moment");
    assert_eq!(record.whose(&now, |_| Some(written)), Whose::Ours);
    let persons = |whose| matches!(whose, Whose::Persons(_));
    assert!(persons(record.whose(&now, |_| Some(written + 1))));
    lock(&pc).person_prefers(UK);
    assert!(persons(record.whose(&settings(&pc), |_| Some(written))));
    lock(&pc).person_removes(UK);
    assert_eq!(record.whose(&settings(&pc), |_| None), Whose::Gone);
}

// The table and the choice.

#[test]
fn the_table_is_whole() {
    assert_eq!(all().len(), 183);
    for layout in all() {
        let letters = (0x10..=0x19).chain(0x1E..=0x26);
        let made = letters.filter(|&scan| {
            let made = |shift| layout.makes(scan, shift, false).is_some();
            made(false) || made(true)
        });
        assert!(made.count() > 4, "{:?}", layout.id);
    }
    assert_eq!(UK.tip(), "0422:00020422");
    let uk = get(UK).unwrap();
    assert_eq!(uk.makes(0x1F, false, false), Some('і'));
    assert_eq!(uk.makes(0x1F, true, false), Some('І'));
    assert_eq!(uk.makes(0x1F, true, true), Some('і'));
    assert_eq!(uk.makes(0x1A, false, true), Some('Х'));
    assert_eq!(get(US).unwrap().makes(0x04, true, true), Some('#'));
    assert!(
        get(LayoutId(0x0411)).is_none(),
        "Japanese is an input method"
    );
}

/// A key that makes `ch` on `viewer`.
fn key(viewer: LayoutId, ch: char) -> Option<Typed> {
    let layout = get(viewer).unwrap();
    let scans = (0x02..=0x56).flat_map(|scan| [(scan, false), (scan, true)]);
    let made = |&(scan, shift): &(u16, bool)| layout.makes(scan, shift, false) == Some(ch);
    let (scan, shift) = scans.into_iter().find(made)?;
    Some(Typed { scan, shift, ch })
}

/// A phrase typed on `viewer`'s keyboard to a PC with `persons`: the characters that went wrong, and
/// the languages put.
fn play(persons: &[LayoutId], viewer: LayoutId, phrase: &str) -> (usize, Vec<LayoutId>) {
    let makes = |id: LayoutId, typed: Typed| {
        let made = |caps| get(id).unwrap().makes(typed.scan, typed.shift, caps);
        [false, true]
            .iter()
            .any(|&c| made(c).is_some_and(|m| same_letter(m, typed.ch)))
    };
    let had: Vec<u16> = persons.iter().map(|p| p.lang()).collect();
    let (mut seen, mut put, mut wrong) = (Seen::default(), Vec::new(), 0);
    for typed in phrase.chars().filter_map(|ch| key(viewer, ch)) {
        let lacks = !persons.iter().any(|&p| makes(p, typed));
        seen.add(typed, || lacks);
        if !lacks || put.last().is_some_and(|&p| makes(p, typed)) {
            continue;
        }
        let front = get(persons[0]).unwrap();
        let choice = seen.choose(typed, &had, |s| front.vk(s).unwrap(), !put.is_empty());
        match choice {
            Ok(layout) if put.len() <= usize::from(REPLACEMENTS) => put.push(layout.id),
            _ => wrong += 1,
        }
    }
    (wrong, put)
}

#[test]
fn the_measured_phrases() {
    let kk = LayoutId(0x0000_043F);
    let ukrainian = "привіт, ти де? їжа є";
    let belarusian = "прывітанне, ты дзе? ўсё";
    let kazakh = "сәлем, қайдасың? үй";
    // Russian and English on the PC.
    for (viewer, phrase) in [(UK, ukrainian), (BE, belarusian), (kk, kazakh)] {
        for persons in [&[US, RU][..], &[RU][..]] {
            assert_eq!(
                play(persons, viewer, phrase),
                (0, vec![viewer]),
                "{persons:?}"
            );
        }
        // English alone: Russian first, and its one replacement.
        assert_eq!(play(&[US], viewer, phrase), (0, vec![RU, viewer]));
    }
    assert_eq!(play(&[US, RU], RU, "привет, ты где? объём №5"), (0, vec![]));
    let german = LayoutId(0x0000_0407);
    let (wrong, put) = play(&[german], UK, ukrainian);
    assert!(put.is_empty() && wrong > 10, "its letters are elsewhere");
}

#[test]
fn a_sign_alone_tells_no_language() {
    let front = |scan| get(US).unwrap().vk(scan).unwrap();
    let had = [US.lang(), RU.lang()];
    let mut seen = Seen::default();
    let pound = key(LayoutId(0x0000_0809), '£').unwrap();
    seen.add(pound, || true);
    let choice = seen.choose(pound, &had, front, false).map(|l| l.id);
    assert_eq!(choice, Err(NoChoice::Waits));
    // Two different ones, and a layout that has both.
    let quote = key(LayoutId(0x0000_0809), '¬').unwrap();
    seen.add(quote, || true);
    let choice = seen
        .choose(quote, &had, front, false)
        .map(|l| l.id)
        .unwrap();
    for sign in [pound, quote] {
        assert_eq!(
            get(choice).unwrap().makes(sign.scan, sign.shift, false),
            Some(sign.ch)
        );
    }
    // A letter with no case is a letter.
    let shin = key(LayoutId(0x0000_040D), 'ש').unwrap();
    let mut seen = Seen::default();
    seen.add(shin, || true);
    let choice = seen.choose(shin, &had, front, false).map(|l| l.id.lang());
    assert_eq!(choice, Ok(0x040D));
}

/// In memory the characters lie by their keys: nothing tells in which order they came.
#[test]
fn what_was_seen_has_no_order() {
    let phrase: Vec<Typed> = "ключ".chars().filter_map(|ch| key(RU, ch)).collect();
    let seen = |typed: Vec<Typed>| {
        let mut seen = Seen::default();
        typed.into_iter().for_each(|t| seen.add(t, || false));
        seen.0
    };
    let there = seen(phrase.clone());
    assert_eq!(there.len(), 4);
    assert_eq!(there, seen(phrase.into_iter().rev().collect()));
}

#[test]
fn what_was_seen_is_forgotten() {
    let mut seen = Seen::default();
    let typed = key(UK, 'і').unwrap();
    seen.add(typed, || true);
    seen.add(typed, || panic!("asked twice for one character"));
    seen.forget();
    let front = |scan| get(US).unwrap().vk(scan).unwrap();
    let mut asked = false;
    seen.add(typed, || {
        asked = true;
        true
    });
    assert!(asked);
    assert!(seen.choose(typed, &[], front, false).is_ok());
}
