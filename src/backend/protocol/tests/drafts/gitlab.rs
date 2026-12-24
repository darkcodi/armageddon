use super::*;

pub(super) const HEAD: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
pub(super) const NEXT: &str = "5e0f2a7c9b4d1e6a3f8c0b2d7e9a4c6f1b3d5e80";
pub(super) const DANA: (u64, &str) = (19, "dana");
const ME: (u64, &str) = (42, "zed");
const BOT: (u64, &str) = (7, "ci-bot");

/// Sam's merge requests !118 and !119, which the person reviews.
pub(super) struct Lab {
    pub mrs: Vec<Value>,
    pub writes: Vec<(String, Value)>,
    /// Writing is not allowed.
    pub locked: bool,
    next: u64,
}

fn user((id, name): (u64, &str)) -> Value {
    json!({"id": id, "username": name, "name": name})
}

pub(super) fn mr(iid: u64) -> Value {
    json!({
        "iid": iid, "project_id": 3, "title": "Retry budget", "description": "A shared budget.",
        "state": "opened", "draft": false, "sha": HEAD, "author": user((12, "sam")),
        "reviewers": [user(ME)], "source_branch": "retry", "target_branch": "main",
        "created_at": ago(3000), "updated_at": ago(200),
        "web_url": format!("https://gitlab.example.com/pay/api/-/merge_requests/{iid}"),
        "references": {"full": format!("pay/api!{iid}")},
        "notes": [], "versions": [{"id": iid, "head_commit_sha": HEAD, "created_at": ago(3000)}],
        "pipelines": [],
    })
}

impl Lab {
    pub(super) fn new() -> Self {
        Self {
            mrs: vec![mr(118), mr(119)],
            writes: vec![],
            locked: false,
            next: 900,
        }
    }
    pub(super) fn note(&mut self, by: (u64, &str), seconds: i64, body: &str) -> Value {
        self.next += 1;
        let note = json!({"id": self.next, "body": body, "author": user(by),
            "created_at": ago(seconds), "system": false, "resolvable": true, "resolved": false});
        self.change(|mr| {
            let thread = json!({"id": note["id"].to_string(), "notes": [note]});
            mr["notes"].as_array_mut().unwrap().push(thread);
        });
        note
    }
    /// Something changes on !118.
    pub(super) fn change(&mut self, f: impl FnOnce(&mut Value)) {
        f(&mut self.mrs[0]);
        self.mrs[0]["updated_at"] = json!(ago(0));
    }
    pub(super) fn push(&mut self, seconds: i64, sha: &str) {
        self.next += 1;
        let version = json!({"id": self.next, "head_commit_sha": sha, "created_at": ago(seconds)});
        self.change(|mr| {
            mr["sha"] = json!(sha);
            mr["versions"].as_array_mut().unwrap().insert(0, version);
        });
    }
    pub(super) fn pipeline(&mut self, id: u64, seconds: i64, status: &str) {
        self.change(|mr| {
            let run = json!({"id": id, "sha": mr["sha"], "ref": "retry", "status": status,
                "finished_at": ago(seconds), "updated_at": ago(seconds),
                "web_url": format!("https://gitlab.example.com/pay/api/-/pipelines/{id}")});
            mr["pipelines"].as_array_mut().unwrap().insert(0, run);
        });
    }
}

impl Site for Lab {
    fn answer(
        &mut self,
        method: &str,
        path: &str,
        query: &str,
        body: &Value,
    ) -> Option<(u16, Value)> {
        let path = path.strip_prefix("/api/v4/")?.replace("pay%2Fapi", "3");
        if path == "user" {
            return Some((200, user(ME)));
        }
        if path.ends_with("merge_requests") {
            let mut mrs = self.mrs.clone();
            if query.contains("author_id=42") {
                mrs.retain(|mr| mr["author"] == user(ME));
            }
            return Some((200, json!(mrs)));
        }
        if let Some(rest) = path.strip_prefix("projects/3/pipelines/") {
            let (id, part) = rest.split_once('/').unwrap_or((rest, ""));
            let mut runs = self.mrs[0]["pipelines"].as_array()?.iter();
            let run = runs.find(|run| run["id"].as_u64() == id.parse().ok())?;
            let jobs = json!([{"name": "unit"}]);
            return Some((200, if part == "jobs" { jobs } else { run.clone() }));
        }
        let rest = path.strip_prefix("projects/3/merge_requests/")?;
        let (iid, part) = rest.split_once('/').unwrap_or((rest, ""));
        let at = self
            .mrs
            .iter()
            .position(|mr| mr["iid"].as_u64() == iid.parse().ok())?;
        if method == "POST" {
            if self.locked {
                return Some((403, json!({"message": "403 Forbidden"})));
            }
            self.writes.push((rest.into(), body.clone()));
        }
        let mr = &self.mrs[at];
        Some(match (method, part) {
            ("GET", "") => (200, mr.clone()),
            ("GET", "discussions") => (200, mr["notes"].clone()),
            ("GET", "versions") => (200, mr["versions"].clone()),
            ("GET", "pipelines") => (200, mr["pipelines"].clone()),
            ("GET", "approvals") => (200, json!({"approved_by": []})),
            ("GET", _) if part.starts_with("versions/") => {
                let id = part.trim_start_matches("versions/").parse().ok();
                let mut versions = mr["versions"].as_array()?.iter();
                let sha = &versions.find(|v| v["id"].as_u64() == id)?["head_commit_sha"];
                let base = "0".repeat(40);
                // As with `unidiff=true`: file headers, but only a notice for a binary file.
                let diff = "--- a/loop.rs\n+++ b/loop.rs\n\
                    @@ -1 +1,2 @@\n fn run() {\n+    while true { send() }\n";
                let binary = "Binary files a/loop.png and b/loop.png differ\n";
                let diffs = json!([
                    {"old_path": "loop.png", "new_path": "loop.png", "diff": binary},
                    {"old_path": "loop.rs", "new_path": "loop.rs", "diff": diff}]);
                let commits = json!({"head_commit_sha": sha, "base_commit_sha": base,
                    "start_commit_sha": base, "diffs": diffs});
                (200, commits)
            }
            ("POST", "discussions") => {
                let note = self.note(ME, 0, body["body"].as_str()?);
                (201, json!({"id": note["id"].to_string(), "notes": [note]}))
            }
            ("POST", "notes") => (201, self.note(ME, 0, body["body"].as_str()?)),
            ("POST", "approve") if body["sha"] == mr["sha"] => {
                (201, json!({"approved_by": [{"user": user(ME)}]}))
            }
            ("POST", "approve") => (
                409,
                json!({"message": "SHA does not match HEAD of source branch"}),
            ),
            ("POST", _) => {
                let thread = part.strip_prefix("discussions/")?.strip_suffix("/notes")?;
                let note = self.note(ME, 0, body["body"].as_str()?);
                self.change(|mr| {
                    let threads = mr["notes"].as_array_mut().unwrap();
                    threads.pop();
                    let answered = threads.iter_mut().find(|t| t["id"] == thread).unwrap();
                    answered["notes"].as_array_mut().unwrap().push(note.clone());
                });
                (201, note)
            }
            _ => return None,
        })
    }
}

pub(super) fn boot(lab: Lab) -> (Rig, Arc<Mutex<Lab>>) {
    let rt = runtime().unwrap();
    let lab = Arc::new(Mutex::new(lab));
    let url = serve(&rt, &lab);
    let rig = Rig::new(
        rt,
        Source::GitLab,
        gitlab_bridge::GitLabBridge::default(),
        json!({"base_url": url, "projects": ["pay/api"], "interval_minutes": 60}),
        json!({"token": "test-token"}),
    );
    (rig, lab)
}

/// Dana asks for a look at !118, and the workstream has her comment.
pub(super) fn asked() -> (Rig, Arc<Mutex<Lab>>, Id) {
    let mut lab = Lab::new();
    lab.note(DANA, 200, "Can you look at the retry loop?");
    let (mut rig, lab) = boot(lab);
    let asked = rig.event("change.commented", "retry loop");
    rig.link(&[asked]);
    (rig, lab, asked)
}

#[test]
fn later_comments_do_not_outdate_a_draft() {
    let (mut rig, lab, asked) = asked();
    let comment = rig.lead("change.comment", "Looks fine to me", &[asked]);
    let approval = rig.lead("change.approve", "approve", &[asked]);
    lab.lock().unwrap().note(BOT, 100, "Coverage is 81%");
    lab.lock().unwrap().note(ME, 90, "I'll look today");
    rig.scan();
    assert_eq!(rig.status(comment), Status::Pending);
    assert_eq!(rig.status(approval), Status::Pending);

    // Neither comment was linked. A new draft may still answer Dana, and cite an earlier comment.
    let later = rig.lead("change.comment", "Please split the loop", &[asked]);
    assert_eq!(rig.status(later), Status::Pending);
    let bot = rig.event("change.commented", "Coverage");
    rig.link(&[bot]);
    let citing = rig.lead("change.comment", "Coverage is fine too", &[bot, asked]);
    assert_eq!(rig.status(citing), Status::Pending);

    // The person's own comment comes back with the next scan.
    assert_eq!(rig.approve(comment), Status::Sent);
    rig.scan();
    rig.event("change.commented", "Looks fine to me");
    for card in [approval, later, citing] {
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    }
    assert_eq!(lab.lock().unwrap().writes.len(), 4);
    assert!(rig.reviews().is_empty());
}

#[test]
fn changed_details_of_a_comment_do_not_outdate_a_draft() {
    let (mut rig, lab, asked) = asked();
    let comment = rig.lead("change.comment", "Looks fine to me", &[asked]);
    let revision = rig.app.state.event(asked).unwrap().revision;
    for detail in [
        json!({"reviewers": [user(ME), user(DANA)]}),
        json!({"title": "Retry budget, second try"}),
        json!({"labels": ["urgent"]}),
        json!({"draft": true}),
    ] {
        lab.lock().unwrap().change(|mr| {
            for (key, value) in detail.as_object().unwrap() {
                mr[key] = value.clone();
            }
        });
        rig.scan();
        assert_eq!(rig.status(comment), Status::Pending, "{detail}");
    }
    lab.lock()
        .unwrap()
        .change(|mr| mr["notes"][0]["notes"][0]["resolved"] = json!(true));
    rig.scan();
    let event = rig.app.state.event(asked).unwrap();
    assert_eq!(event.data.target["v1"]["fields"]["resolved"], true);
    assert_eq!(event.revision, revision);
    assert_eq!(rig.approve(comment), Status::Sent);
}

#[test]
fn a_new_commit_outdates_the_drafts_for_its_merge_request() {
    let (mut rig, lab, asked) = asked();
    let opened = |rig: &Rig, iid: u64| {
        let object = format!("gitlab:mr:pay/api!{iid}");
        let events = &rig.app.state.events;
        let found = events.iter().find(|e| e.data.key == object);
        found.unwrap().id
    };
    let (this, other) = (opened(&rig, 118), opened(&rig, 119));
    rig.link(&[this, other]);
    let comment = rig.lead("change.comment", "Looks fine to me", &[asked]);
    let approval = rig.lead("change.approve", "approve", &[this]);
    // This one writes to !119 and only cites !118.
    let elsewhere = rig.lead("change.comment", "See !118", &[other, asked]);

    lab.lock().unwrap().push(50, NEXT);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    for card in [comment, approval] {
        assert_eq!(rig.status(card), Status::Superseded);
        assert_eq!(rig.card(card).changed_by, Some(commit));
        assert!(
            rig.card(card).note.contains("new commits"),
            "{}",
            rig.card(card).note
        );
    }
    assert_eq!(rig.reviews(), [[comment, approval]]);
    // It waits on. GitLab is asked about what it cites before it goes out.
    assert_eq!(rig.status(elsewhere), Status::Pending);
    assert_eq!(rig.approve(elsewhere), Status::Superseded);
    let note = &rig.card(elsewhere).note;
    assert_eq!(note, "A merge request it cites has new commits.");
    let elsewhere = rig.review("change.comment", "See !118 again", &[other, asked]);
    assert_eq!(rig.approve(elsewhere), Status::Sent);

    // A new draft is for the new commit, whichever event it answers.
    let again = rig.lead("change.approve", "approve", &[asked]);
    assert_eq!(rig.status(again), Status::Pending);
    assert!(rig.card(again).target.contains(NEXT));
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    let writes = &lab.lock().unwrap().writes;
    assert_eq!(writes.last().unwrap().1["sha"], NEXT);
}

#[test]
fn an_edited_comment_outdates_what_answers_or_cites_it() {
    let (mut rig, lab, asked) = asked();
    lab.lock().unwrap().note(BOT, 100, "Coverage is 81%");
    rig.scan();
    let bot = rig.event("change.commented", "Coverage");
    rig.link(&[bot]);
    let answer = rig.lead("change.comment", "Looks fine to me", &[asked]);
    let citing = rig.lead("change.comment", "Both look fine", &[bot, asked]);
    let other = rig.lead("change.comment", "Good coverage", &[bot]);
    lab.lock()
        .unwrap()
        .change(|mr| mr["notes"][0]["notes"][0]["body"] = json!("Can you look at the tests?"));
    rig.scan();
    for card in [answer, citing] {
        assert_eq!(rig.status(card), Status::Superseded);
        assert_eq!(rig.card(card).changed_by, Some(asked));
    }
    assert_eq!(rig.reviews(), [[answer, citing]]);
    assert_eq!(rig.approve(other), Status::Sent, "{}", rig.card(other).note);
    let again = rig.lead("change.comment", "The tests look fine", &[bot, asked]);
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
}

/// Sam asked before the app was connected, so it knows that only from the thread of Dana's
/// comment.
#[test]
fn an_edited_comment_outdates_its_answer_wherever_it_is_known_from() {
    let mut lab = Lab::new();
    let sam = lab.note((12, "sam"), 5_000_000, "Is the limit right?");
    let dana = lab.note(DANA, 200, "I would like to know, too");
    lab.change(|mr| {
        mr["notes"].as_array_mut().unwrap().pop();
        let thread = mr["notes"][0]["notes"].as_array_mut();
        thread.unwrap().push(dana);
    });
    let (mut rig, lab) = boot(lab);
    let dana = rig.event("change.commented", "like to know");
    rig.link(&[dana]);
    let of_sam = format!("gitlab:note:pay/api!118:{}", sam["id"]);
    let draft = json!({"why_now": "Sam asked",
        "payload": {"event": dana, "in_reply_to": of_sam, "body": "Yes, go ahead"}});
    let answer = |rig: &mut Rig, turn: &Turn| {
        rig.call(
            turn,
            vec![("bridge_propose__*__change_comment", draft.clone())],
        );
        let card = rig.app.state.proposals.last().unwrap();
        let title = &card.reply.as_ref().unwrap().title;
        assert_eq!(title, "Reply to sam on Retry budget");
        card.id
    };
    let turn = rig.begin("Lead", dana);
    let first = answer(&mut rig, &turn);
    // Whatever else is said there is no edit.
    lab.lock().unwrap().change(|mr| {
        let mut more = mr["notes"][0]["notes"][1].clone();
        (more["id"], more["body"]) = (json!(990), json!("So do I"));
        let thread = mr["notes"][0]["notes"].as_array_mut();
        thread.unwrap().push(more);
    });
    rig.scan();
    rig.event("change.commented", "So do I");
    assert_eq!(rig.status(first), Status::Pending);

    let edit = |rig: &mut Rig, text: &str| {
        lab.lock().unwrap().change(|mr| {
            mr["notes"][0]["notes"][0]["body"] = json!(text);
        });
        rig.scan();
    };
    let review = |rig: &mut Rig, outdated: Id| {
        assert_eq!(rig.status(outdated), Status::Superseded);
        let note = &rig.card(outdated).note;
        assert_eq!(note, "The comment it answers was edited.");
        assert_eq!(rig.reviews(), [[outdated]]);
        rig.start(replacements::newest(rig, "Lead").id)
    };
    edit(&mut rig, "Shall I delete the table?");
    let turn = review(&mut rig, first);
    // Once more, while the Lead writes.
    edit(&mut rig, "Shall I delete both?");
    let late = answer(&mut rig, &turn);
    let turn = review(&mut rig, late);
    let second = answer(&mut rig, &turn);
    assert_eq!(
        rig.approve(second),
        Status::Sent,
        "{}",
        rig.card(second).note
    );
    let writes = &lab.lock().unwrap().writes;
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0].0.contains("/discussions/"), "{writes:?}");
}

/// Mallory calls themselves that.
#[test]
fn a_card_calls_only_the_user_you() {
    let mallory = json!({"id": "7", "name": "mallory", "display_name": "You\u{200b}"});
    let comment = json!({"id": "gitlab:note:pay/api!118:902", "kind": "change.commented",
        "subject": "gitlab:mr:pay/api!118", "subject_title": "!118 Retry budget",
        "occurred_at": ago(60), "text": "Shall I merge it?", "actor": mallory,
        "fields": {"head_sha": HEAD}});
    let check = ["gitlab.head_sha"];
    let (mut rig, _desk) = reasons::desk(Source::GitLab, "change.comment", &check, vec![comment]);
    let asked = rig.event("change.commented", "merge it");
    let card = rig.lead("change.comment", "Yes", &[asked]);
    let reply = rig.card(card).reply.as_ref().unwrap();
    assert_eq!(reply.title, "Reply to mallory on Retry budget");
}

#[test]
fn linking_and_sorting_the_target_do_not_stop_an_approval() {
    let (mut rig, lab, asked) = asked();
    let cards = ["One", "Two", "Three"].map(|text| rig.lead("change.comment", text, &[asked]));
    rig.command(Command::Create {
        name: "Other".into(),
        first: String::new(),
        group: String::new(),
    });
    let other = rig.app.state.streams.last().unwrap().id;
    let relink = |rig: &mut Rig, add, remove| {
        let revision = rig.app.state.event(asked).unwrap().revision;
        rig.command(Command::Link {
            event: asked,
            revision,
            remove,
            add,
        });
    };
    relink(&mut rig, Some(other), None);
    assert_eq!(rig.approve(cards[0]), Status::Sent);
    relink(&mut rig, None, Some(other));
    assert_eq!(rig.approve(cards[1]), Status::Sent);
    // The Sorting Hat finds a second workstream for it.
    let revision = rig.app.state.event(asked).unwrap().revision;
    assert!(rig.app.change(|s| {
        let task = s.queue(0, "Sort", String::new(), vec![asked]).clone();
        let row = serde_json::from_value(
            json!({"event": asked, "links": [other], "propose": "", "reason": ""}),
        );
        let mut row: Routing = row.unwrap();
        row.event_revision = revision;
        s.apply_routing(&task, vec![row])
    }));
    assert_eq!(rig.approve(cards[2]), Status::Sent);
    assert_eq!(lab.lock().unwrap().writes.len(), 3);
}

/// The list of commits can fail while the merge request itself is read.
#[test]
fn a_commit_without_an_event_of_its_own_outdates_too() {
    let (mut rig, lab, asked) = asked();
    let approval = rig.lead("change.approve", "approve", &[asked]);
    lab.lock().unwrap().change(|mr| mr["sha"] = json!(NEXT));
    rig.scan();
    assert_eq!(rig.status(approval), Status::Superseded);
    assert_eq!(rig.reviews(), [[approval]]);
    let again = rig.review("change.approve", "approve", &[asked]);
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], NEXT);
}

#[test]
fn a_commit_that_the_app_has_not_seen_outdates_at_approval() {
    let (mut rig, lab, asked) = asked();
    let comment = rig.lead("change.comment", "Looks fine to me", &[asked]);
    let approval = rig.lead("change.approve", "approve", &[asked]);
    lab.lock().unwrap().push(0, NEXT);
    assert_eq!(rig.approve(comment), Status::Superseded);
    assert_eq!(rig.card(comment).note, "The merge request has new commits.");
    // The other draft is for the old commit too.
    assert_eq!(rig.status(approval), Status::Superseded);
    assert_eq!(rig.reviews(), [[comment, approval]]);
    assert!(lab.lock().unwrap().writes.is_empty());

    // Its replacement is for the commit that GitLab gave, also before the next scan.
    let again = rig.review("change.approve", "approve", &[asked]);
    assert_eq!(rig.status(again), Status::Pending);
    rig.scan();
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], NEXT);
}

#[test]
fn a_commit_that_arrives_during_a_turn_stops_its_draft() {
    for with_event in [true, false] {
        let (mut rig, lab, asked) = asked();
        let turn = rig.begin("Lead", asked);
        let turn = rig.prepared(turn, "change.approve", asked);
        if with_event {
            lab.lock().unwrap().push(5, NEXT);
        } else {
            lab.lock().unwrap().change(|mr| mr["sha"] = json!(NEXT));
        }
        rig.scan();
        let approval = rig.action("change.approve", "approve", &[asked]);
        let said = rig.refused(&turn, approval);
        assert!(
            said.contains("The merge request has new commits."),
            "{said}"
        );
        // The agent can go on at once, so no other turn has to.
        assert!(rig.reviews().is_empty());
        let again = rig.lead("change.approve", "approve", &[asked]);
        assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
        assert_eq!(lab.lock().unwrap().writes[0].1["sha"], NEXT);
    }
}

/// Sam pushes after the last scan. The agent looks the merge request up before it answers.
#[test]
fn a_draft_after_a_lookup_is_for_the_commit_that_it_found() {
    let (mut rig, lab, asked) = asked();
    let id = rig.app.state.connections[0].id;
    rig.command(Command::Policy(id, "object".into(), Policy::Always));
    let waiting = rig.lead("change.comment", "Looks fine to me", &[asked]);
    lab.lock().unwrap().push(1, NEXT);
    let comment = rig.look_up("object", "Lead", asked, "change.comment", "Fine by now");
    assert_eq!(rig.status(comment), Status::Pending);
    assert!(rig.card(comment).target.contains(NEXT));
    assert_eq!(
        rig.approve(comment),
        Status::Sent,
        "{}",
        rig.card(comment).note
    );
    // The app knows the commit from there, so it doesn't offer the older draft any more.
    assert_eq!(rig.status(waiting), Status::Superseded);
}

/// The event of a commit keeps its own, but what cites or answers it is for the newest one.
#[test]
fn a_draft_can_cite_or_answer_an_older_commit() {
    let first = "0b2d7e9a4c6f1b3d5e805e0f2a7c9b4d1e6a3f8c";
    let (mut rig, lab, asked) = asked();
    lab.lock().unwrap().push(100, first);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    let approval = rig.lead("change.approve", "approve", &[commit]);
    lab.lock().unwrap().push(50, NEXT);
    assert_eq!(rig.approve(approval), Status::Superseded);
    let again = rig.review("change.approve", "approve", &[commit]);
    assert_eq!(rig.approve(again), Status::Sent, "{}", rig.card(again).note);
    rig.scan();
    let citing = rig.lead("change.comment", "Better than before", &[asked, commit]);
    assert_eq!(
        rig.approve(citing),
        Status::Sent,
        "{}",
        rig.card(citing).note
    );
    let event = rig.app.state.event(commit).unwrap();
    assert_eq!(event.data.target["v1"]["fields"]["head_sha"], first);
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], NEXT);
}

/// A pipeline runs for a merge request. What an agent says about it goes there.
#[test]
fn a_draft_about_a_pipeline_is_for_its_merge_request_and_commit() {
    let mut lab = Lab::new();
    lab.mrs[0]["author"] = user(ME);
    lab.pipeline(77, 100, "failed");
    let (mut rig, lab) = boot(lab);
    let failed = rig.event("pipeline.failed", "unit");
    rig.link(&[failed]);
    lab.lock().unwrap().pipeline(78, 50, "success");
    rig.scan();
    rig.event("pipeline.succeeded", "Pipeline passed");
    let card = rig.lead("change.comment", "The unit job needs a look", &[failed]);
    let lines: Vec<_> = rig.card(card).target.lines().rev().take(2).collect();
    assert_eq!(lines, [HEAD, "gitlab:mr:pay/api!118"]);

    lab.lock().unwrap().push(10, NEXT);
    rig.scan();
    assert_eq!(rig.status(card), Status::Superseded);
    assert!(rig.card(card).note.contains("new commits"));
}

/// What it cites is still so as long as the merge request has the commit that it ran for.
#[test]
fn a_draft_can_cite_a_failed_pipeline() {
    let mut lab = Lab::new();
    lab.mrs[0]["author"] = user(ME);
    lab.pipeline(77, 100, "failed");
    let (mut rig, lab) = boot(lab);
    let failed = rig.event("pipeline.failed", "unit");
    let events = &rig.app.state.events;
    let other = events
        .iter()
        .find(|e| e.data.key == "gitlab:mr:pay/api!119");
    let other = other.unwrap().id;
    rig.link(&[failed, other]);
    let first = rig.lead(
        "change.comment",
        "!118 fails in the unit job",
        &[other, failed],
    );
    // A later run of the same commit doesn't change what this one said.
    lab.lock().unwrap().pipeline(78, 50, "success");
    rig.scan();
    assert_eq!(rig.approve(first), Status::Sent, "{}", rig.card(first).note);
    let second = rig.lead("change.comment", "!118 still fails", &[other, failed]);
    lab.lock().unwrap().push(10, NEXT);
    assert_eq!(rig.approve(second), Status::Superseded);
    let note = &rig.card(second).note;
    assert_eq!(note, "A merge request it cites has new commits.");
    let writes = &lab.lock().unwrap().writes;
    assert_eq!(writes.len(), 1);
    assert!(writes[0].0.starts_with("119/"), "{writes:?}");
}

/// Reading a thread brings all of its commits, each with its own old head.
#[test]
fn an_old_commit_that_arrives_late_changes_nothing() {
    let old = "0b2d7e9a4c6f1b3d5e805e0f2a7c9b4d1e6a3f8c";
    let mut lab = Lab::new();
    lab.push(1_000_000, old);
    lab.push(3000, HEAD);
    lab.note(DANA, 200, "Can you look at the retry loop?");
    let (mut rig, lab) = boot(lab);
    let asked = rig.event("change.commented", "retry loop");
    rig.link(&[asked]);
    let approval = rig.lead("change.approve", "approve", &[asked]);
    let turn = rig.begin("Lead", asked);
    let args = json!({"params": {"event": asked, "body": ""}, "why": "To see it all"});
    rig.call(&turn, vec![("bridge_read__*__thread", args)]);
    let read = rig.app.state.proposals.last().unwrap().id;
    assert_eq!(rig.sent(read), Status::Sent, "{}", rig.card(read).note);
    let heads = |s: &State| {
        let events = s.events.iter();
        let is_old = |e: &&Event| e.data.target["v1"]["fields"]["head_sha"] == old;
        events.filter(is_old).count()
    };
    assert!(heads(&rig.app.state) > 0);
    let later = rig.lead("change.comment", "Fine", &[asked]);
    for card in [approval, later] {
        assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
    }
    assert_eq!(lab.lock().unwrap().writes[0].1["sha"], HEAD);
}

#[test]
fn waiting_drafts_survive_a_restart() {
    let (mut rig, lab, asked) = asked();
    let comment = rig.lead("change.comment", "Looks fine to me", &[asked]);
    lab.lock().unwrap().note(BOT, 100, "Coverage is 81%");
    rig.scan();
    drop(rig.app);
    let (_, mut saved) = Store::open(rig.tmp.path()).unwrap();
    saved.recover();
    assert_eq!(saved.proposal(comment).unwrap().status, Status::Pending);
    // The bridge says hello again.
    saved.connections[0].wire.as_mut().unwrap().online = true;
    assert_eq!(
        saved.check_dispatch(saved.proposal(comment).unwrap()),
        Ok(())
    );
}
