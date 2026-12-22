//! What came over from v0.3.0, in the window with its real coordinator.
use super::start::Window;
use crate::backend::import::{shown, tests::v03};

/// Which of these texts are on the page beside the sidebar, from the top.
fn column(w: &mut Window, texts: &[&str]) -> Vec<String> {
    let mut labels = w.frame(vec![]);
    labels.retain(|(s, at)| at.x > 264. && texts.contains(&s.as_str()));
    labels.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
    labels.into_iter().map(|(s, _)| s).collect()
}

#[test]
fn the_first_window_after_the_upgrade_has_the_old_workspace() {
    let dir = tempfile::tempdir().unwrap();
    v03(&dir.path().join("armageddon.db"), "");
    let mut w = Window::open(dir.path(), None);
    // It opens the first workstream that isn't done, with all that was said.
    w.wait("What is the smallest fix?");
    w.wait("Goal: Round partial refunds half to even, per currency.");
    // Its card says enough about a draft that was still open.
    w.wait("Still open in v0.3.0. Ask Lead to prepare it again.");
    let labels = w.frame(vec![]);
    assert!(!labels.iter().any(|(s, _)| s.contains("never sent")));
    assert!(w.shows("Checkout latency"));
    w.wait("Imported from v0.3.0. Resume your bridges in Settings when you’re ready.");
    let old = shown(&dir.path().join("armageddon-v0.3.db"));
    w.wait(&format!("The old data stays in {old}."));
    w.press("Dismiss");
    w.gone("Dismiss");
    w.press("Settings");
    w.wait("Slack");
    assert!(!w.shows("Import from v0.3.0"));
}

#[test]
fn a_used_workspace_offers_the_import_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = Window::open(dir.path(), None);
    w.press("Settings");
    w.wait("Custom bridge");
    assert!(!w.shows("Import from v0.3.0"));
    drop(w);
    // An older build of this version had left it there without a word.
    v03(&dir.path().join("armageddon-v0.3.db"), "");
    crate::backend::import::tests::used(dir.path());
    let mut w = Window::open(dir.path(), None);
    w.press("Settings");
    w.wait("Workstreams, events, decisions and bridges");
    assert!(!w.shows("Dismiss") && !w.shows("Notes"));
    w.press("Import from v0.3.0");
    w.wait("Imported from v0.3.0.");
    w.wait("Notes");
    assert!(!w.shows("Import from v0.3.0"));
    w.press("Dismiss");
    w.gone("Dismiss");

    // What came over isn't news. The lists stay in the order of time.
    w.press("Events");
    w.wait("v2.31.0 reached prod");
    assert_eq!(
        column(&mut w, &["Found here", "v2.31.0 reached prod"]),
        [
            "Found here",
            "Found here",
            "Found here",
            "v2.31.0 reached prod"
        ]
    );
    w.press("Proposals");
    w.wait("Reviewed");
    let row = "Rejected here   ·   Found here";
    let rows = column(
        &mut w,
        &["Reviewed", row, "Start subagent", "Record a promise"],
    );
    assert_eq!(
        rows,
        ["Reviewed", row, "Record a promise", "Start subagent"]
    );
}
