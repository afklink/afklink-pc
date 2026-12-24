//! Platform-free tests of the monitor list's decisions: ids, numbers, order, rectangles of the three
//! measured layouts, and the capture's choice.

use super::*;

const PATH_A: &str =
    "\\\\?\\DISPLAY#ABC1234#5&1a2b3c4d&0&UID4352#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";
const PATH_B: &str =
    "\\\\?\\DISPLAY#ABC1234#5&1a2b3c4d&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";

fn id(text: &str) -> MonitorId {
    MonitorId::derive(text, TEST_ONLY_SALT)
}

fn path_identity(path: &str, target: u32) -> Identity {
    Identity::of("\\\\.\\DISPLAY1", &[path.to_owned()], target)
}

fn mon(name: &str, rect: Rect, primary: bool, scale: u32) -> MonitorInfo {
    MonitorInfo {
        id: id(name),
        id_stable: true,
        number: 0,
        rect,
        primary,
        scale_percent: scale,
        name: name.to_owned(),
    }
}

/// The primary of the measured PC: 3600x2400 at 150 %.
fn primary() -> MonitorInfo {
    mon("primary", Rect::at(0, 0, 3600, 2400), true, 150)
}

fn ordered(mut list: Vec<MonitorInfo>) -> Vec<String> {
    list.sort_by_key(order_key);
    list.into_iter().map(|m| m.name).collect()
}

#[test]
fn id_is_stable_for_the_same_path_and_salt() {
    assert_eq!(id(PATH_A), id(PATH_A));
    assert_eq!(id(PATH_A), id(&PATH_A.to_ascii_lowercase()));
}

#[test]
fn id_differs_for_another_salt() {
    assert_ne!(
        MonitorId::derive(PATH_A, b"salt one"),
        MonitorId::derive(PATH_A, b"salt two")
    );
    // The length prefix keeps salt and identity from trading bytes.
    assert_ne!(MonitorId::derive("bc", b"a"), MonitorId::derive("c", b"ab"));
}

#[test]
fn id_differs_for_another_path() {
    assert_ne!(id(PATH_A), id(PATH_B));
}

#[test]
fn id_has_the_alphabet_and_length_and_no_path_fragment() {
    for path in [PATH_A, PATH_B, "", "gdi:\\\\.\\display1"] {
        let text = id(path).as_str().to_owned();
        assert_eq!(text.len(), 32);
        assert!(text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(!text.to_ascii_lowercase().contains("abc1234"));
        assert_eq!(MonitorId::parse(&text), Some(id(path)));
    }
}

#[test]
fn parse_takes_only_the_id_alphabet_and_length() {
    assert!(MonitorId::parse("aZ09_-").is_some());
    assert!(MonitorId::parse(&"a".repeat(64)).is_some());
    assert!(MonitorId::parse("").is_none());
    assert!(MonitorId::parse(&"a".repeat(65)).is_none());
    for bad in ["a b", "a/b", "a.b", "é", "a\\b", "a\0"] {
        assert!(MonitorId::parse(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn ids_of_distinct_paths_come_from_the_paths() {
    let ids = assign_ids(
        &[path_identity(PATH_A, 1), path_identity(PATH_B, 2)],
        TEST_ONLY_SALT,
    );
    assert_eq!(ids[0], (id(PATH_A), IdFrom::Identity));
    assert_eq!(ids[1], (id(PATH_B), IdFrom::Identity));
}

#[test]
fn a_shared_path_is_told_apart_by_target_then_by_position() {
    let by_target = assign_ids(
        &[path_identity(PATH_A, 1), path_identity(PATH_A, 2)],
        TEST_ONLY_SALT,
    );
    assert_ne!(by_target[0].0, by_target[1].0);
    assert!(by_target
        .iter()
        .all(|(_, f)| *f == IdFrom::IdentityAndTarget));
    // Stable: the same pair gives the same ids again.
    let again = assign_ids(
        &[path_identity(PATH_A, 1), path_identity(PATH_A, 2)],
        TEST_ONLY_SALT,
    );
    assert_eq!(by_target, again);

    let by_position = assign_ids(
        &[
            path_identity(PATH_A, 1),
            path_identity(PATH_A, 1),
            path_identity(PATH_B, 1),
        ],
        TEST_ONLY_SALT,
    );
    assert_ne!(by_position[0].0, by_position[1].0);
    assert_eq!(by_position[0].1, IdFrom::Position);
    assert_eq!(by_position[2], (id(PATH_B), IdFrom::Identity));
}

#[test]
fn display_number_reads_the_gdi_name() {
    assert_eq!(display_number("\\\\.\\DISPLAY1"), Some(1));
    assert_eq!(display_number("\\\\.\\DISPLAY12"), Some(12));
    assert_eq!(display_number("\\\\.\\display6"), Some(6));
    assert_eq!(display_number("\\\\.\\DISPLAY0"), None);
    assert_eq!(display_number("\\\\.\\DISPLAY"), None);
    assert_eq!(display_number("\\\\.\\DISPLAYx"), None);
    assert_eq!(display_number("DISPLAY1"), None);
    assert_eq!(display_number(""), None);
}

#[test]
fn numbers_rank_monitors_by_their_display_number() {
    // The measured PC: the primary is DISPLAY1, the virtual monitor DISPLAY6.
    assert_eq!(assign_numbers(&[Some(1), Some(6)]), vec![1, 2]);
    assert_eq!(assign_numbers(&[Some(6), Some(1)]), vec![2, 1]);
    // An unreadable number ranks after the readable ones, in list order.
    assert_eq!(assign_numbers(&[Some(70), None]), vec![1, 2]);
    assert_eq!(assign_numbers(&[None, Some(70)]), vec![2, 1]);
    assert_eq!(
        assign_numbers(&[None, Some(3), None, Some(2)]),
        vec![3, 2, 4, 1]
    );
    // Equal numbers keep list order.
    assert_eq!(assign_numbers(&[Some(2), Some(2)]), vec![1, 2]);
    assert_eq!(assign_numbers(&[Some(5), Some(2), Some(2)]), vec![3, 1, 2]);
    assert_eq!(assign_numbers(&[]), Vec::<u32>::new());
}

#[test]
fn numbers_of_a_full_list_are_one_to_the_cap() {
    assert_eq!(MAX_MONITORS, 32);
    // Display numbers far above the count still rank 1..=32.
    let display: Vec<Option<u32>> = (0..MAX_MONITORS as u32)
        .rev()
        .map(|n| Some(100 + n))
        .collect();
    let mut numbers = assign_numbers(&display);
    assert_eq!(numbers[0], MAX_MONITORS as u32);
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=MAX_MONITORS as u32).collect::<Vec<_>>());
    let unknown = assign_numbers(&vec![None; MAX_MONITORS]);
    assert_eq!(unknown, (1..=MAX_MONITORS as u32).collect::<Vec<_>>());
}

#[test]
fn an_id_from_the_device_path_alone_is_stable() {
    let identity = path_identity(PATH_A, 1);
    assert!(identity.from_path);
    let ids = assign_ids(
        &[identity.clone(), path_identity(PATH_B, 2)],
        TEST_ONLY_SALT,
    );
    assert!(id_is_stable(&identity, ids[0].1));
    // Clone mode: several paths, sorted, one stable identity whatever their order.
    let one = Identity::of("\\\\.\\DISPLAY1", &[PATH_B.into(), PATH_A.into()], 1);
    let two = Identity::of(
        "\\\\.\\DISPLAY1",
        &[PATH_A.into(), PATH_B.into(), String::new()],
        1,
    );
    assert_eq!(one.text, two.text);
    assert!(one.from_path);
}

#[test]
fn an_id_from_the_gdi_name_is_not_stable() {
    for paths in [vec![], vec![String::new()]] {
        let identity = Identity::of("\\\\.\\DISPLAY6", &paths, 0);
        assert!(!identity.from_path);
        assert_eq!(identity.text, "gdi:\\\\.\\display6");
        let ids = assign_ids(std::slice::from_ref(&identity), TEST_ONLY_SALT);
        assert_eq!(ids[0].1, IdFrom::Identity);
        assert!(!id_is_stable(&identity, ids[0].1));
    }
}

#[test]
fn an_id_told_apart_from_a_shared_path_is_not_stable() {
    let by_target = [path_identity(PATH_A, 1), path_identity(PATH_A, 2)];
    let ids = assign_ids(&by_target, TEST_ONLY_SALT);
    assert!(ids
        .iter()
        .zip(&by_target)
        .all(|((_, from), identity)| !id_is_stable(identity, *from)));
    let by_position = [path_identity(PATH_A, 1), path_identity(PATH_A, 1)];
    let ids = assign_ids(&by_position, TEST_ONLY_SALT);
    assert!(ids
        .iter()
        .zip(&by_position)
        .all(|((_, from), identity)| *from == IdFrom::Position && !id_is_stable(identity, *from)));
}

#[test]
fn scale_from_dpi() {
    assert_eq!(scale_percent(96), 100);
    assert_eq!(scale_percent(120), 125);
    assert_eq!(scale_percent(144), 150);
    assert_eq!(scale_percent(168), 175);
    assert_eq!(scale_percent(192), 200);
}

#[test]
fn second_monitor_right_at_100_percent() {
    let second = mon("second", Rect::at(3600, 0, 1920, 1080), false, 100);
    assert_eq!((second.rect.width(), second.rect.height()), (1920, 1080));
    assert_eq!(
        bounds(&[primary(), second.clone()]),
        Some(Rect {
            left: 0,
            top: 0,
            right: 5520,
            bottom: 2400
        })
    );
    assert_eq!(ordered(vec![second, primary()]), ["primary", "second"]);
}

#[test]
fn second_monitor_left_at_125_percent_with_negative_x() {
    let second = mon("second", Rect::at(-2560, 0, 2560, 1440), false, 125);
    assert_eq!(
        second.rect,
        Rect {
            left: -2560,
            top: 0,
            right: 0,
            bottom: 1440
        }
    );
    assert_eq!((second.rect.width(), second.rect.height()), (2560, 1440));
    assert_eq!(
        bounds(&[primary(), second.clone()]),
        Some(Rect {
            left: -2560,
            top: 0,
            right: 3600,
            bottom: 2400
        })
    );
    assert_eq!(ordered(vec![primary(), second]), ["second", "primary"]);
}

#[test]
fn second_monitor_above_with_negative_y() {
    let second = mon("second", Rect::at(0, -1080, 1920, 1080), false, 100);
    assert_eq!(
        second.rect,
        Rect {
            left: 0,
            top: -1080,
            right: 1920,
            bottom: 0
        }
    );
    assert_eq!(
        bounds(&[primary(), second.clone()]),
        Some(Rect {
            left: 0,
            top: -1080,
            right: 3600,
            bottom: 2400
        })
    );
    // Same left edge: the upper one first.
    assert_eq!(ordered(vec![primary(), second]), ["second", "primary"]);
}

#[test]
fn rect_maths_saturates_and_never_goes_negative() {
    let r = Rect {
        left: 10,
        top: 10,
        right: 0,
        bottom: 0,
    };
    assert_eq!((r.width(), r.height()), (0, 0));
    let wide = Rect::at(i32::MAX - 1, 0, u32::MAX, 1);
    assert_eq!(wide.right, i32::MAX);
    assert_eq!(bounds(&[]), None);
    assert_eq!(
        Rect::at(-2560, -1080, 10, 20).to_string(),
        "10x20 at (-2560,-1080)"
    );
}

#[test]
fn select_primary_takes_the_primary() {
    let list = vec![
        mon("second", Rect::at(-2560, 0, 2560, 1440), false, 125),
        primary(),
    ];
    match select(&CaptureTarget::Primary, &list, |m| m) {
        Selection::Listed { item, fell_back } => {
            assert_eq!(item.name, "primary");
            assert!(!fell_back);
        }
        other => unreachable!("{other:?}"),
    }
}

#[test]
fn select_a_connected_monitor_takes_it() {
    let list = vec![
        primary(),
        mon("second", Rect::at(3600, 0, 1920, 1080), false, 100),
    ];
    match select(&CaptureTarget::Monitor(id("second")), &list, |m| m) {
        Selection::Listed { item, fell_back } => {
            assert_eq!(item.name, "second");
            assert!(!fell_back);
        }
        other => unreachable!("{other:?}"),
    }
}

#[test]
fn select_a_missing_monitor_falls_back_to_the_primary_and_says_so() {
    let list = vec![primary()];
    match select(&CaptureTarget::Monitor(id("second")), &list, |m| m) {
        Selection::Listed { item, fell_back } => {
            assert!(item.primary);
            assert!(fell_back);
        }
        other => unreachable!("{other:?}"),
    }
    // An id keyed by another salt is another monitor: not found.
    let foreign = MonitorId::derive("primary", b"another pc");
    assert!(matches!(
        select(&CaptureTarget::Monitor(foreign), &list, |m| m),
        Selection::Listed {
            fell_back: true,
            ..
        }
    ));
}

#[test]
fn select_with_no_listed_primary_takes_the_primary_by_handle() {
    let empty: Vec<MonitorInfo> = Vec::new();
    assert_eq!(
        select(&CaptureTarget::Primary, &empty, |m| m),
        Selection::Unlisted { fell_back: false }
    );
    assert_eq!(
        select(&CaptureTarget::Monitor(id("second")), &empty, |m| m),
        Selection::Unlisted { fell_back: true }
    );
}

/// A still's monitor is the one asked for or none: one that is unknown, unplugged or without a
/// stable id is not stood in for by the primary.
#[test]
fn a_stills_monitor_is_never_another_one() {
    let second = mon("second", Rect::at(1920, 0, 1920, 1080), false, 100);
    let both = [primary(), second.clone()];
    let found = |id: &MonitorId, list: &[MonitorInfo]| {
        connected(id.as_str(), list, |m| m).map(|m| m.id.clone())
    };
    assert_eq!(found(&second.id, &both), Some(second.id.clone()));
    assert_eq!(found(&primary().id, &both), Some(primary().id));
    assert_eq!(found(&second.id, &[primary()]), None, "unplugged");
    assert_eq!(found(&id("foreign"), &both), None, "unknown");
    let unstable = MonitorInfo {
        id_stable: false,
        ..second.clone()
    };
    assert_eq!(found(&second.id, &[primary(), unstable]), None);
}

#[test]
fn fingerprint_changes_with_the_layout() {
    let right = vec![
        primary(),
        mon("second", Rect::at(3600, 0, 1920, 1080), false, 100),
    ];
    let left = vec![
        primary(),
        mon("second", Rect::at(-1920, 0, 1920, 1080), false, 100),
    ];
    assert_eq!(fingerprint(&right, &[]), fingerprint(&right.clone(), &[]));
    assert_ne!(fingerprint(&right, &[]), fingerprint(&left, &[]));
}

#[test]
fn fingerprint_changes_with_a_new_warning_on_the_same_list() {
    let list = vec![primary()];
    let quiet = fingerprint(&list, &[]);
    let warned = fingerprint(&list, &["display configuration unreadable".to_owned()]);
    assert_ne!(quiet, warned);
    assert_eq!(
        warned,
        fingerprint(&list, &["display configuration unreadable".to_owned()])
    );
}

#[test]
fn default_target_is_the_primary() {
    assert_eq!(CaptureTarget::default(), CaptureTarget::Primary);
}
