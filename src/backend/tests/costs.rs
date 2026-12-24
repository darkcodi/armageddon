//! What the agents cost, as Claude Code reports it.
use super::failures::{CLAUDE, ask, claude_will, submit};
use super::*;
use serde_json::json;

fn near(cost: f64, expected: f64) {
    assert!((cost - expected).abs() < 1e-9, "{cost} is not {expected}");
}

#[test]
fn each_dollar_counts_once_and_where_it_was_spent() {
    if !in_slack_fixture(
        "backend::tests::costs::each_dollar_counts_once_and_where_it_was_spent",
        "single",
        CLAUDE,
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let backend = reopen_slack(dir.path(), "Release");
    let view = wait_for(&backend, |s| s.events.len() == 1);
    let lead = view.streams[0].id;

    // Sorting that hits a limit, and sorting with an answer that can't be used.
    let refused = json!({"text":"","routing":[{"event":999,"links":[],"propose":"",
        "proposal_key":"","reason":"No such event"}]});
    for (n, result) in [
        json!({"result":"You've hit your limit","total_cost_usd":0.02}),
        json!({"is_error":false,"structured_output":refused,"total_cost_usd":0.03}),
        json!({"is_error":false,"total_cost_usd":0.05}),
    ]
    .into_iter()
    .enumerate()
    {
        claude_will(&json!({"exit":0,"result":result}));
        submit(&backend, Command::Sort);
        let s = wait_for(&backend, |s| {
            s.tasks.len() == n + 1 && s.tasks.iter().all(|t| terminal(&t.status))
        });
        assert_eq!(s.tasks[n].status, "Failed");
    }

    // Each total includes the turns before, also that of a turn that fails.
    for (stream, fails, total) in [
        (lead, false, 0.5),
        (lead, false, 0.75),
        (lead, true, 1.),
        (0, false, 0.1),
        (lead, false, 1.25),
        (0, false, 0.15),
    ] {
        claude_will(
            &json!({"exit":0,"result":{"is_error":fails,"result":"Hello",
            "total_cost_usd":total}}),
        );
        let s = ask(&backend, stream, &format!("Up to {total}"));
        let status = if fails { "Failed" } else { "Completed" };
        assert_eq!(s.tasks.last().unwrap().status, status);
    }
    drop(backend);

    let (_backend, s) = Backend::open(Context::default(), dir.path()).unwrap();
    near(s.spent(lead), 1.25);
    near(s.spent(0), 0.02 + 0.03 + 0.05 + 0.15);
}
