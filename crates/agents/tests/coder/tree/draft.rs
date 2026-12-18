//! A finished Coder job's edits drafted as one git.push card: the person's identity and
//! remote from their own git config as their mirror sees it, the branch rules, the commit,
//! then one proposal through the writer double, across a lost reply and a restart.
#![allow(clippy::panic)]
use super::{
    super::SOURCE,
    host::{World, home},
    *,
};
use armageddon_agents::host::coder::{CoderHost, Fix, Proposed};
use armageddon_proto::requests::FileStatus;

const ORIGIN: &str = "git@gitlab.example:pay/api.git";

/// The person's setup: a global identity, a work identity for the mirror through
/// includeIf, and an origin for the project.
fn person(w: &World) {
    let home = home(&w.repo);
    fs::create_dir_all(&home).unwrap();
    // As people write it: the folder their work repositories are in.
    let src = w.repo.src.parent().unwrap().display();
    fs::write(
        home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Someone Else\n\temail = else@example.com\n\
             [includeIf \"gitdir:{src}/\"]\n\tpath = {}\n",
            home.join("work.inc").display()
        ),
    )
    .unwrap();
    fs::write(
        home.join("work.inc"),
        "[user]\n\tname = Dana Ward\n\temail = dana@example.com\n[committer]\n\temail = dana@work.example\n",
    )
    .unwrap();
    mirror(w, &["config", "remote.origin.url", ORIGIN]);
}

fn mirror(w: &World, args: &[&str]) -> String {
    git(&w.repo.src, args, "")
}

/// One job run to its finish, the editor changing `plain`.
async fn finish(w: &mut World) -> Option<Fix> {
    w.offer().await;
    w.report(b"fixed\n").await;
    w.finished().await;
    assert_eq!(w.outcome(), "unverified");
    w.store.row().fix.clone()
}

fn withheld(fix: Option<Fix>) -> String {
    match fix {
        Some(Fix::Withheld(words)) => words,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_finished_fix_is_committed_in_the_persons_name_and_proposed_once() {
    let mut w = World::new("").await;
    person(&w);
    // The change read arrived a little after the pipeline's: the evidence is the earlier.
    w.store.current.lock().unwrap().evidence.change.received_at =
        "2026-12-15T11:22:30Z".parse().unwrap();
    let Some(Fix::Ready(ready)) = finish(&mut w).await else {
        panic!("no ready fix");
    };
    let head = w.repo.binding().candidate.head.clone();
    // The work identity, the committer's own email, the origin as an ssh:// URL.
    let id = ready.commit.identity();
    assert_eq!(
        (id.author.name(), id.author.email()),
        ("Dana Ward", "dana@example.com")
    );
    assert_eq!(
        (id.committer.name(), id.committer.email()),
        ("Dana Ward", "dana@work.example")
    );
    assert_eq!(
        ready.remote.as_str(),
        "ssh://git@gitlab.example/pay/api.git"
    );
    assert_eq!(ready.branch.as_str(), SOURCE);
    assert_eq!(ready.commit.base, head);
    let e = &w.store.current.lock().unwrap().evidence.clone();
    assert!(e.change.received_at > e.pipeline.received_at);
    assert_eq!(ready.evidence_at, e.pipeline.received_at);
    // Nothing is proposed until the sweep after the finish.
    assert!(w.store.row().drafts.is_empty());
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.failed), (1, false));
    let (proposed, drafts) = {
        let r = w.store.row();
        (r.proposed.clone(), r.drafts.clone())
    };
    let Some(Proposed::Card(_)) = proposed else {
        panic!("{proposed:?}");
    };
    let [draft] = &drafts[..] else {
        panic!("{} drafts", drafts.len());
    };
    let p = &draft.payload;
    assert_eq!(p.remote, ready.remote);
    assert_eq!(p.branch.as_str(), SOURCE);
    assert_eq!((&p.base, &p.new), (&head, &ready.commit.sha));
    assert_eq!(
        (p.author.name.as_str(), p.author.email.as_str()),
        ("Dana Ward", "dana@example.com")
    );
    assert_eq!(p.committer.email, "dana@work.example");
    assert_eq!(p.message, ready.commit.message());
    assert_eq!(p.change, w.repo.binding().candidate.change);
    let [file] = &draft.push.files[..] else {
        panic!("{:?}", draft.push.files);
    };
    assert_eq!(
        (file.path.as_str(), file.status),
        ("plain", FileStatus::Modified)
    );
    let added = file.hunks[0]
        .lines
        .iter()
        .filter(|l| l.old.is_none())
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(added, ["fixed"]);
    assert_eq!(draft.packet.why_now, "The fix for !120's failed pipeline.");
    assert_eq!(draft.pipeline, w.repo.binding().candidate.pipeline);
    assert_eq!(draft.evidence_at, ready.evidence_at);
    // Drafted: a later sweep proposes nothing more.
    assert_eq!(w.host.sweep().await.drafted, 0);
    assert_eq!(w.store.row().drafts.len(), 1);
    // A card: no why at finish or since.
    assert!(w.store.row().unproposed.is_empty());
}

#[tokio::test]
async fn a_lost_reply_or_a_restart_never_proposes_twice() {
    // The reply is lost after the card was made: the pass fails, the next drafts nothing.
    let mut w = World::new("lost draft").await;
    person(&w);
    finish(&mut w).await;
    assert!(w.host.sweep().await.failed);
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.failed), (0, false));
    assert_eq!(w.store.row().drafts.len(), 1);
    // A crash after the finish and before any sweep: the restart drafts it, once.
    let mut w = World::new("").await;
    person(&w);
    finish(&mut w).await;
    let host = CoderHost::new(
        w.store.clone(),
        w.runtime.clone(),
        w.wall.clone(),
        host::config(&w.repo),
    );
    let found = host.recover().await.unwrap();
    assert_eq!((found.discarded, found.swept.drafted), (0, 1));
    assert_eq!(host.sweep().await.drafted, 0);
    assert_eq!(w.store.row().drafts.len(), 1);
    // The writer's refusal is final too.
    let mut w = World::new("refuse draft").await;
    person(&w);
    finish(&mut w).await;
    assert_eq!(w.host.sweep().await.drafted, 1);
    assert!(matches!(w.store.row().proposed, Some(Proposed::Refused(_))));
    assert_eq!(w.host.sweep().await.drafted, 0);
}

#[tokio::test]
async fn a_changed_commit_store_is_never_drafted() {
    let mut w = World::new("").await;
    person(&w);
    finish(&mut w).await;
    fs::write(w.repo.dir().join("commit/objects/extra"), "x").unwrap();
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.undraftable), (0, 1));
    assert!(w.store.row().drafts.is_empty());
    // Refused for good, with why: a later pass neither drafts nor refuses it again.
    assert_eq!(
        w.store.row().unproposed,
        ["The fix's commit couldn't be read back to show its push."]
    );
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.undraftable), (0, 0));
    assert_eq!(w.store.row().unproposed.len(), 1);
}

#[tokio::test]
async fn without_the_persons_identity_there_is_no_fix() {
    // Nothing in any config: git finds no key at all.
    let mut w = World::new("").await;
    mirror(&w, &["config", "--remove-section", "remote.upstream"]);
    assert_eq!(
        withheld(finish(&mut w).await),
        "Your git config has no user.name (or author.name), so the fix can't be committed in your name."
    );
    // Nothing was committed, and nothing is drafted.
    assert!(!w.repo.dir().join("commit").exists());
    assert_eq!(w.host.sweep().await.drafted, 0);
    assert!(w.store.row().drafts.is_empty());
}

#[tokio::test]
async fn a_branch_that_isnt_the_mrs_own_gets_no_fix() {
    type Change = fn(&World);
    let cases: [(&str, Change); 5] = [
        ("This MR's branch is the project's default branch.", |w| {
            mirror(
                w,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{SOURCE}")],
            );
        }),
        (
            "Your repository doesn't say which branch is the project's default.",
            |w| {
                let head = mirror(w, &["rev-parse", "refs/heads/main"]);
                fs::write(w.repo.src.join("HEAD"), format!("{head}\n")).unwrap();
            },
        ),
        (
            "This MR's branch isn't in your repository; it may come from a fork.",
            |w| {
                mirror(w, &["update-ref", "-d", &format!("refs/heads/{SOURCE}")]);
            },
        ),
        (
            "This MR's branch has moved on from the commit the fix was made on.",
            |w| {
                let at = w.repo.parent.clone();
                mirror(w, &["update-ref", &format!("refs/heads/{SOURCE}"), &at]);
            },
        ),
        (
            "Your repository's remote origin is gitlab.example/pay/web, not the project pay/api.",
            |w| {
                mirror(
                    w,
                    &[
                        "config",
                        "remote.origin.url",
                        "git@gitlab.example:pay/web.git",
                    ],
                );
            },
        ),
    ];
    for (words, change) in cases {
        let mut w = World::new("").await;
        person(&w);
        change(&w);
        assert_eq!(withheld(finish(&mut w).await), words);
        assert!(!w.repo.dir().join("commit").exists(), "{words}");
    }
}

#[tokio::test]
async fn a_fix_to_a_file_git_lfs_keeps_gets_no_card_and_says_why() {
    let mut w = World::over(Repo::lfs(), "", |tx, _| super::driver::Script(tx)).await;
    person(&w);
    w.offer().await;
    let (mut p, answer) = w.peer().await;
    fs::write(p.spec.cwd().join("a.bin"), "the whole file\n").unwrap();
    p.report(&answer).await;
    p.leader();
    p.spec.writers_gone();
    w.finished().await;
    assert_eq!(w.outcome(), "unverified");
    assert_eq!(
        withheld(w.store.row().fix.clone()),
        "This fix changes a file Git LFS keeps, which can't be pushed from here."
    );
    // The same words go to the writer with the finish, for the Coder's note.
    assert_eq!(
        w.store.row().unproposed,
        ["This fix changes a file Git LFS keeps, which can't be pushed from here."]
    );
    assert!(!w.repo.dir().join("commit").exists());
    assert_eq!(w.host.sweep().await.drafted, 0);
    assert_eq!(w.store.row().unproposed.len(), 1);
}

#[tokio::test]
async fn a_connected_repository_gone_since_the_finish_refuses_the_draft_and_says_why() {
    let mut w = World::new("").await;
    person(&w);
    finish(&mut w).await;
    fs::rename(&w.repo.src, w.repo.src.with_extension("moved")).unwrap();
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.undraftable), (0, 1));
    assert!(w.store.row().drafts.is_empty());
    assert_eq!(
        w.store.row().unproposed,
        ["Your connected repository or the Coder's setup changed after the fix was made."]
    );
}

/// A Coder that ran and left nothing to commit says so with its finish, in the person's
/// terms; its own report is never repeated as the Coder's word.
#[tokio::test]
async fn a_coder_that_leaves_no_fix_says_why_with_its_finish() {
    type Case = (bool, Option<&'static str>, &'static str);
    let cases: [Case; 5] = [
        (false, Some("unchanged"), "The Coder changed no files."),
        (
            false,
            Some("changed"),
            "The Coder said it changed files, but none changed.",
        ),
        (
            true,
            Some("unchanged"),
            "The Coder changed files but reported no change.",
        ),
        (
            true,
            Some("blocked"),
            "The Coder stopped before finishing the fix.",
        ),
        (true, None, "The Coder ended without reporting what it did."),
    ];
    for (edits, reported, words) in cases {
        let mut w = World::new("").await;
        person(&w);
        w.offer().await;
        let (mut p, answer) = w.peer().await;
        if edits {
            fs::write(p.spec.cwd().join("plain"), "attempt").unwrap();
        }
        let report = match reported {
            Some(change) => answer.replace("\"changed\"", &format!("\"{change}\"")),
            None => "No report, only words.".to_owned(),
        };
        p.report(&report).await;
        p.leader();
        p.spec.writers_gone();
        w.finished().await;
        assert_eq!(w.outcome(), "unverified", "{words}");
        assert_eq!(w.store.row().fix, None, "{words}");
        assert_eq!(w.store.row().unproposed, [words]);
        assert_eq!(w.host.sweep().await.drafted, 0, "{words}");
    }
}

#[tokio::test]
async fn a_private_copy_changed_since_the_finish_refuses_the_draft_and_says_why() {
    let mut w = World::new("").await;
    person(&w);
    finish(&mut w).await;
    fs::write(w.repo.dir().join("stray"), "x").unwrap();
    let swept = w.host.sweep().await;
    assert_eq!((swept.drafted, swept.undraftable), (0, 1));
    assert!(w.store.row().drafts.is_empty());
    assert_eq!(
        w.store.row().unproposed,
        ["The fix's private copy of your repository was changed after the fix was made."]
    );
}
