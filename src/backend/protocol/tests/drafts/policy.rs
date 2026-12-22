//! What the bridge's Actions page allows also holds for what agents propose.
use super::gitlab::{DANA, HEAD, Lab, NEXT, asked, boot};
use super::reasons::push;
use super::*;

pub(super) fn permit(rig: &mut Rig, kind: &str, level: Policy) {
    let id = rig.app.state.connections[0].id;
    rig.command(Command::Policy(id, kind.into(), level));
}

/// The end of a countdown, without waiting for it.
pub(super) fn elapse(rig: &mut Rig, card: Id) {
    assert!(rig.app.change(|s| {
        let p = s.proposals.iter_mut().find(|p| p.id == card).unwrap();
        p.status = Status::Countdown(now());
        Ok(())
    }));
    rig.app.last_tick = now();
}

#[test]
fn an_agents_proposal_follows_the_permission() {
    for role in ["Lead", "Subagent"] {
        let (mut rig, lab, asked) = asked();
        let kind = "change.comment";
        let writes = || lab.lock().unwrap().writes.len();
        let propose = |rig: &mut Rig, level, body| {
            permit(rig, kind, level);
            let turn = rig.begin(role, asked);
            let call = rig.action(kind, body, &[asked]);
            let before = rig.app.state.proposals.len();
            let said = rig.call(&turn, vec![call]).remove(0);
            let cards = &rig.app.state.proposals[before..];
            (cards.first().map(|p| p.id), said)
        };

        let (card, said) = propose(&mut rig, Policy::Ask, "Ask");
        let asks = card.unwrap();
        rig.app.tick();
        assert_eq!(rig.status(asks), Status::Pending, "{role}");
        assert!(said.contains("Nothing has been sent"), "{said}");

        let (card, said) = propose(&mut rig, Policy::Never, "Never");
        assert_eq!(card, None, "{role}");
        assert!(said.contains("refused"), "{said}");
        assert_eq!(writes(), 0);

        let (card, said) = propose(&mut rig, Policy::Always, "Always");
        assert_eq!(rig.status(card.unwrap()), Status::Sending, "{role}");
        assert!(said.contains("without review"), "{said}");
        assert_eq!(rig.sent(card.unwrap()), Status::Sent);
        assert_eq!(writes(), 1);

        let at = now();
        let (card, said) = propose(&mut rig, Policy::Countdown(60), "Countdown");
        let card = card.unwrap();
        let Status::Countdown(due) = rig.status(card) else {
            panic!("{role} {:?}", rig.status(card));
        };
        assert!((at + 60..=now() + 60).contains(&due));
        assert!(said.contains("countdown"), "{said}");
        rig.app.tick();
        assert_eq!(writes(), 1);
        elapse(&mut rig, card);
        assert_eq!(rig.sent(card), Status::Sent);
        assert_eq!(writes(), 2);

        push(&mut rig, "/v1/status", json!({"state": "error"}));
        let (card, said) = propose(&mut rig, Policy::Always, "Away");
        assert_eq!(card, None, "{role}");
        assert!(said.contains("is offline or signed out"), "{said}");
    }
}

/// Nothing is wrong with this draft, so it must not end as outdated. The person decides again.
#[test]
fn a_countdown_that_ends_without_its_bridge_can_still_be_sent() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Countdown(60));
    let card = rig.lead("change.comment", "Looks fine to me", &[asked]);
    push(&mut rig, "/v1/status", json!({"state": "error"}));
    elapse(&mut rig, card);
    rig.app.tick();
    assert_ne!(rig.status(card), Status::Superseded);
    assert!(!rig.card(card).note.is_empty());
    push(&mut rig, "/v1/status", json!({"state": "ok"}));
    rig.app.tick();
    assert!(lab.lock().unwrap().writes.is_empty());
    assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    assert_eq!(lab.lock().unwrap().writes.len(), 1);
}

#[test]
fn a_replacement_waits_at_any_permission() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "object", Policy::Always);
    for level in [Policy::Always, Policy::Countdown(60)] {
        permit(&mut rig, "change.comment", level);
        let writes = lab.lock().unwrap().writes.len();
        let turn = rig.begin("Lead", asked);
        let sha = NEXT.replacen('5', &writes.to_string(), 1);
        lab.lock().unwrap().push(1, &sha);
        rig.scan();
        let first = rig.propose(&turn, "change.comment", "Looks fine to me", &[asked]);
        assert_eq!(rig.status(first), Status::Superseded);
        let second = rig.review("change.comment", "Still looks fine", &[asked]);
        assert_eq!(rig.status(second), Status::Pending);

        // So does one that the agent makes after it looked something up.
        let tasks = &rig.app.state.tasks;
        let review = tasks.iter().find(|t| t.recheck.contains(&first)).unwrap();
        let turn = rig.start(review.id);
        let args = json!({"params": {"event": asked, "body": sha}, "why": "To be sure"});
        rig.call(&turn, vec![("bridge_read__*__object", args)]);
        let read = rig.app.state.proposals.last().unwrap().id;
        assert_eq!(rig.sent(read), Status::Sent, "{}", rig.card(read).note);
        let next = rig.app.state.tasks.last().unwrap().clone();
        assert!(next.bridge_reply.is_some());
        let turn = rig.start(next.id);
        let third = rig.propose(&turn, "change.comment", "Fine after another look", &[asked]);
        assert_eq!(rig.status(third), Status::Pending);

        // So does another turn's for the same merge request, until the person has decided.
        let more = rig.lead("change.comment", "And the tests are fine", &[asked]);
        assert_eq!(rig.status(more), Status::Pending);
        rig.decide(second, false);
        let fourth = rig.lead("change.comment", &format!("Thanks {writes}"), &[asked]);
        assert_ne!(rig.status(fourth), Status::Pending);
        elapse(&mut rig, fourth);
        assert_eq!(rig.sent(fourth), Status::Sent);
        assert_eq!(lab.lock().unwrap().writes.len(), writes + 1);
    }
}

/// GitLab refuses the first one, because it has a commit that the app has not seen. If the next
/// one went out by itself as well, this could go on forever.
#[test]
fn what_replaces_a_refused_action_waits() {
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.comment", Policy::Always);
    lab.lock().unwrap().push(1, NEXT);
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    assert_eq!(rig.sent(first), Status::Superseded);
    let second = rig.review("change.comment", "Still looks fine", &[asked]);
    rig.app.tick();
    assert_eq!(rig.status(second), Status::Pending);
    assert!(lab.lock().unwrap().writes.is_empty());
    assert_eq!(
        rig.approve(second),
        Status::Sent,
        "{}",
        rig.card(second).note
    );
}

#[test]
fn what_replaces_a_withdrawn_draft_waits() {
    let (mut rig, lab, asked) = asked();
    let first = rig.lead("change.comment", "Looks fine to me", &[asked]);
    permit(&mut rig, "change.comment", Policy::Always);
    let turn = rig.begin("Lead", asked);
    let withdraw = json!({"proposal_id": format!("prop_{first:026}"), "reason": "Too short"});
    let second = rig.action("change.comment", "The loop looks fine to me", &[asked]);
    let said = rig.call(&turn, vec![("withdraw_proposal", withdraw), second]);
    assert_eq!(rig.status(first), Status::Withdrawn, "{said:?}");
    let second = rig.app.state.proposals.last().unwrap().id;
    assert_ne!(second, first, "{said:?}");
    assert_eq!(rig.status(second), Status::Pending);
    assert!(said[1].contains("Nothing has been sent"), "{said:?}");
    rig.app.tick();
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn an_approval_waits_until_the_workstream_has_the_newest_commit() {
    for person in [true, false] {
        let (mut rig, lab, _) = asked();
        permit(&mut rig, "change.approve", Policy::Always);
        lab.lock().unwrap().note(DANA, 100, "The loop is fixed");
        lab.lock().unwrap().push(101, NEXT);
        rig.scan();
        let fixed = rig.event("change.commented", "is fixed");
        rig.link(&[fixed]);
        let held = rig.lead("change.approve", "approve", &[fixed]);
        assert_eq!(rig.status(held), Status::Pending);
        assert!(rig.card(held).target.contains(NEXT));
        assert!(
            rig.card(held).note.contains("newest commits"),
            "{}",
            rig.card(held).note
        );
        if person {
            // The person may approve it at any time.
            assert_eq!(rig.approve(held), Status::Sent, "{}", rig.card(held).note);
        } else {
            let commit = rig.event("change.updated", "New commits");
            rig.link(&[commit]);
            rig.decide(held, false);
            let sent = rig.lead("change.approve", "approve", &[fixed]);
            assert_eq!(rig.sent(sent), Status::Sent, "{}", rig.card(sent).note);
        }
        let writes = &lab.lock().unwrap().writes;
        assert!(writes.iter().all(|w| w.1["sha"] == NEXT) && writes.len() == 1);
    }

    // Without new commits, any event of the merge request will do.
    let (mut rig, lab, asked) = asked();
    permit(&mut rig, "change.approve", Policy::Always);
    let sent = rig.lead("change.approve", "approve", &[asked]);
    assert_eq!(rig.sent(sent), Status::Sent, "{}", rig.card(sent).note);
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], HEAD);
}

/// The workstream has one commit, and nothing else of the merge request is known.
#[test]
fn an_approval_waits_for_a_commit_that_only_a_refusal_told() {
    let mut lab = Lab::new();
    lab.mrs[0]["created_at"] = json!(ago(1_000_000));
    lab.push(100, HEAD);
    let (mut rig, lab) = boot(lab);
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    permit(&mut rig, "change.approve", Policy::Always);
    lab.lock().unwrap().push(1, NEXT);
    let first = rig.lead("change.approve", "approve", &[commit]);
    assert_eq!(rig.sent(first), Status::Superseded);
    let second = rig.lead("change.approve", "approve", &[commit]);
    assert!(rig.card(second).target.contains(NEXT));
    assert_eq!(rig.status(second), Status::Pending);
    // Also when the person has decided about what replaces the first one.
    rig.decide(second, false);
    let third = rig.lead("change.approve", "approve", &[commit]);
    assert_eq!(rig.status(third), Status::Pending);
    let note = &rig.card(third).note;
    assert!(note.contains("newest commits"), "{note}");
    rig.app.tick();
    assert!(lab.lock().unwrap().writes.is_empty());
}

#[test]
fn a_push_always_waits() {
    let (mut rig, _, asked) = asked();
    let actions = rig.app.state.connections[0].actions.clone();
    for kind in actions {
        permit(&mut rig, &kind, Policy::Always);
    }
    let folder = tempfile::tempdir().unwrap();
    let folder = folder.path().canonicalize().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("/usr/bin/git")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &folder)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=Zed", "-c", "user.email=zed@example.com"])
            .args(args)
            .current_dir(&folder)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    let remote = "git@example.invalid:pay/api.git";
    git(&["init", "--template=", "-b", "retry"]);
    git(&["remote", "add", "origin", remote]);
    let mut commits = vec![];
    for text in ["one", "two"] {
        std::fs::write(folder.join("loop.rs"), text).unwrap();
        git(&["add", "loop.rs"]);
        git(&["commit", "-m", text]);
        commits.push(git(&["rev-parse", "HEAD"]));
    }
    let folder = folder.display().to_string();
    rig.command(Command::Grant(rig.stream, folder.clone(), true));
    for role in ["Lead", "Subagent"] {
        let turn = rig.begin(role, asked);
        let push = json!({"folder": folder, "remote": remote, "branch": "retry", "base": commits[0],
            "new": commits[1], "author_name": "Zed", "author_email": "zed@example.com",
            "committer_name": "Zed", "committer_email": "zed@example.com", "message": "two",
            "why_now": "It is ready"});
        let said = rig.call(&turn, vec![("propose_git_push", push)]);
        let card = rig.app.state.proposals.last().unwrap();
        assert_eq!(
            (&card.change, &card.status),
            (&Change::Push, &Status::Pending),
            "{said:?}"
        );
    }
}
