//! Every place that sends input to Windows says so to the watch for a person at the PC
//! (`afklink_core::person_at_pc`): one that did not would read as a person's hand.

use std::path::{Path, PathBuf};

/// Built for tests only: probes run by hand, fakes, the tests themselves.
const TEST_FILES: [&str; 5] = [
    "click_probe.rs",
    "fake.rs",
    "monitor_live.rs",
    "mouse_probe.rs",
    "tests.rs",
];

/// `FencedDevice`'s one write: only a host that embeds this crate uses it, never the agent.
const EXCEPTION: (&str, &str) = ("platform.rs", "fn write_report(");

fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the crate's sources") {
        let path = entry.expect("an entry").path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if path.is_dir() {
            sources(&path, found);
        } else if name.ends_with(".rs") && !TEST_FILES.contains(&name) {
            found.push(path);
        }
    }
}

/// The calls of `what` in `code`: not a name that ends with it, nor a path's last part.
fn calls(code: &str, what: &str) -> Vec<usize> {
    code.match_indices(what)
        .map(|(at, _)| at)
        .filter(|at| {
            let before = code[..*at].chars().next_back();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == ':')
        })
        .collect()
}

#[test]
fn every_send_to_windows_is_stamped_as_ours() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let (mut stamped, mut excepted) = (0, 0);
    for path in files {
        let text = std::fs::read_to_string(&path).expect("a source file");
        let code: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .map(|l| format!("{l}\n"))
            .collect();
        for at in ["SendInput(", "WriteFile("]
            .iter()
            .flat_map(|w| calls(&code, w))
        {
            let start = calls(&code[..at], "fn ").pop().expect("inside a function");
            let body = &code[start..at];
            if path.ends_with(EXCEPTION.0) && body.starts_with(EXCEPTION.1) {
                excepted += 1;
                continue;
            }
            assert!(
                body.contains("person_at_pc::sending("),
                "{}: a send without `person_at_pc::sending` before it in `{}`",
                path.display(),
                body.lines().next().unwrap_or("")
            );
            stamped += 1;
        }
    }
    // `imp::send`, the activation click, the guard's key (twice), the driver's report.
    assert_eq!((stamped, excepted), (5, 1), "the scan sees the known sends");
}
