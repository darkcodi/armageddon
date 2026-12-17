use super::*;
use armageddon_proto::local_api::proposals::{Proposal, What};
use common::fake::ActionAnswer;

impl Case {
    async fn moves() -> Self {
        let mut c = Self::seed().await;
        c.start_with(Config::InjectedMoves).await;
        c.publish_both().await;
        c
    }

    async fn publish_both(&self) {
        hello(&self.h, &self.git, "b1").await;
        hello(&self.h, &self.jira, "b2").await;
    }

    async fn settle(&self) {
        self.trigger().await;
        let first = object(&self.git, MR).await;
        self.outcome("b1", &first, change()).await;
        let second = object(&self.jira, TICKET).await;
        self.outcome("b2", &second, issue()).await;
    }

    async fn card(&self) -> String {
        until("one linked proposal", async || {
            proposals(&self.h) == self.before + 1
        })
        .await;
        database(&self.h)
            .query_row(
                "SELECT id FROM proposals WHERE kind='ticket.transition'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    async fn state(&self, id: &str, want: &str) {
        let mut app = self.h.app().await;
        until(want, async || {
            app.ok("proposals.get", json!({"id":id})).await["brief"]["state"]["state"] == want
        })
        .await;
    }
}

#[tokio::test]
async fn ask_publishes_the_linked_move_and_only_one_reviewed_approval_posts() {
    let c = Case::moves().await;
    c.trigger().await;
    let first = object(&c.git, MR).await;
    c.outcome("b1", &first, change()).await;
    let second = object(&c.jira, TICKET).await;
    // Subscribe after the pipeline and before settling the last read,
    // so the pipeline's own workstream update cannot satisfy the check.
    let mut inbox = c.h.app().await;
    let mut streams = c.h.app().await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;
    streams
        .ok("subscribe", json!({"topic":"workstreams"}))
        .await;
    c.outcome("b2", &second, issue()).await;
    let id = c.card().await;
    let mut app = c.h.app().await;
    let p: Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id":id})).await).unwrap();
    let What::Action(brief) = &p.brief.what else {
        panic!("expected action")
    };
    let hash = p.payload_hash().unwrap().unwrap();
    let approved = json!({"id":id,"revision":brief.revision,"payload_hash":hash});
    let ws = p.brief.workstream.unwrap().id;
    let action = p.action.unwrap();
    assert_eq!(
        action.payload,
        json!({"ticket":TICKET,"to_status":"In Review","comment":"Fix in pay/api!123."})
    );
    assert_eq!(
        json!(action.preconditions),
        json!({"exists":true,"ticket_status":"In Progress"})
    );
    assert_eq!(
        json!(action.packet.provenance),
        json!({"by":"playbook","name":"move-on-fix"})
    );
    let row = inbox
        .push_where("new move", |v| v["data"]["row"]["id"] == id)
        .await;
    assert_eq!(row["data"]["row"]["state"]["state"], "pending");
    streams
        .push_where("linked workstream", |v| {
            v["data"]["workstream"]["id"] == json!(ws)
        })
        .await;
    assert!(c.jira.action_calls().is_empty());
    c.jira.answer_post(ActionAnswer::Json(200,json!({"status":"final","outcome":{
        "type":"action","idempotency_key":"$key","status":"succeeded","at":c.timer.now().to_string()
    }})));
    app.ok("proposals.approve", approved.clone()).await;
    c.state(&id, "sent").await;
    app.err("proposals.approve", approved).await;
    let sent: Value = serde_json::from_slice(&c.jira.action_bodies()[0]).unwrap();
    assert_eq!(sent["kind"], "ticket.transition");
    assert_eq!(sent["payload"], action.payload);
    assert_eq!(sent["preconditions"], json!(action.preconditions));
    c.finish_with(1, 1, 1, 1).await;
}

async fn acquired() -> Case {
    let mut c = Case::running().await;
    c.settle().await;
    c.wait("ready").await;
    assert_eq!(proposals(&c.h), c.before);
    c.start_with(Config::InjectedMoves).await;
    c
}

#[tokio::test]
async fn restored_declarations_wait_for_both_live_hellos_in_either_order_and_never_replay() {
    for git_first in [true, false] {
        let mut c = acquired().await;
        {
            let (first, second) = if git_first {
                ((&c.git, "b1"), (&c.jira, "b2"))
            } else {
                ((&c.jira, "b2"), (&c.git, "b1"))
            };
            hello(&c.h, first.0, first.1).await;
            hello(&c.h, first.0, first.1).await;
            assert_eq!(c.stage().0, "ready");
            assert_eq!(proposals(&c.h), c.before);
            hello(&c.h, second.0, second.1).await;
        }
        let id = c.card().await;
        c.publish_both().await;
        c.start_with(Config::InjectedMoves).await;
        c.publish_both().await;
        c.state(&id, "pending").await;
        c.finish_with(1, 1, 1, 0).await;
    }
}

async fn lose_scope(c: &Case, id: &str) {
    let mut body = declaration(if id == "b1" { &c.git } else { &c.jira }, id);
    body["scopes"][0]["id"] = json!("project:other");
    let (code, reply) = c.h.push(id, "/v1/hello", &body).await;
    assert_eq!(code, 200, "{reply}");
}

#[tokio::test]
async fn losing_permission_or_scope_before_the_second_publication_is_final() {
    for scope in [false, true] {
        let c = acquired().await;
        hello(&c.h, &c.git, "b1").await;
        if scope {
            lose_scope(&c, "b1").await;
        } else {
            c.ask(Some("b2")).await;
            c.ask(None).await;
        }
        c.publish_both().await;
        assert_eq!(c.stage().0, "stale");
        c.finish(1, 1).await;
    }
}

#[tokio::test]
async fn never_at_publication_consumes_the_pair_even_if_later_allowed() {
    let mut c = acquired().await;
    hello(&c.h, &c.jira, "b2").await;
    let mut app = c.h.app().await;
    app.apply_autonomy(
        json!({"op":"set","bridge":"b2","kind":"ticket.transition","level":"never"}),
    )
    .await;
    hello(&c.h, &c.git, "b1").await;
    c.wait("failed").await;
    app.apply_autonomy(json!({"op":"set","bridge":"b2","kind":"ticket.transition","level":"ask"}))
        .await;
    c.start_with(Config::InjectedMoves).await;
    c.publish_both().await;
    assert_eq!(c.stage().0, "failed");
    c.finish(1, 1).await;
}

#[tokio::test]
async fn shutdown_while_either_declaration_is_missing_leaves_the_ready_pair() {
    let mut c = acquired().await;
    hello(&c.h, &c.jira, "b2").await;
    tokio::time::timeout(Duration::from_secs(5), c.h.stop())
        .await
        .unwrap();
    assert_eq!(c.stage().0, "ready");
    c.start().await;
    c.publish_both().await;
    c.finish(1, 1).await;
}

#[tokio::test]
async fn a_full_unpublished_page_cannot_hide_a_ready_pair() {
    let mut c = Case::seed().await;
    // Leave room in the sequence for a bounded prefix of unavailable pairs.
    let at = c.timer.now().to_string();
    let older: Vec<_> = (1..=25)
        .map(|n| {
            json!({
                "id":format!("gitlab:note:before-{n}"),"subject":"gitlab:mr:other/api!1",
                "kind":"change.updated","scope":"project:pay/api","occurred_at":at
            })
        })
        .collect();
    push(&c.h, &older).await;
    c.start().await;
    c.publish_both().await;
    push(&c.h, &[c.pipeline()]).await;
    let first = object(&c.git, MR).await;
    c.outcome("b1", &first, change()).await;
    let second = object(&c.jira, TICKET).await;
    c.outcome("b2", &second, issue()).await;
    c.wait("ready").await;
    c.h.stop().await;
    // Only the final row is real. The preceding page has no published
    // source registration and must never be offered for publication.
    let inserted = rusqlite::Connection::open(c.h.data.join("armageddon.db"))
        .unwrap()
        .execute(
            "WITH RECURSIVE prefix(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM prefix WHERE n<25)
         INSERT INTO fix_intake(seq,gitlab,gitlab_source,gitlab_scope,jira,jira_source,jira_scope,
                    change_ref,ticket,head,opening_seq,ticket_seq,workstream,stage)
         SELECT n,'absent-'||n,gitlab_source,gitlab_scope,jira,jira_source,jira_scope,
                    change_ref,ticket,head,opening_seq,ticket_seq,workstream,'ready'
           FROM fix_intake CROSS JOIN prefix WHERE seq>25",
            [],
        )
        .unwrap();
    assert_eq!(inserted, 25);
    c.start_with(Config::InjectedMoves).await;
    c.publish_both().await;
    let id = c.card().await;
    c.state(&id, "pending").await;
    assert_eq!(
        c.h.daemon()
            .store()
            .call(|s| s.ready_fixes(None, 50))
            .await
            .unwrap()
            .len(),
        25
    );
    c.finish_with(1, 1, 1, 0).await;
}

#[tokio::test]
async fn a_pending_move_losing_investigator_permission_is_retired_without_a_clock_tick() {
    let c = Case::moves().await;
    c.settle().await;
    let id = c.card().await;
    c.state(&id, "pending").await;
    // The ordinary executor must already be asleep. Merely moving time,
    // approving, or pushing another hello could mask a missing wake.
    tokio::time::timeout(
        Duration::from_secs(5),
        c.h.daemon().executor().armed_when(|_| true),
    )
    .await
    .unwrap();
    c.ask(Some("b1")).await;
    assert_eq!(c.stage().0, "stale");
    c.state(&id, "stale").await;
    c.ask(None).await;
    c.state(&id, "stale").await;
    c.finish_with(1, 1, 1, 0).await;
}

#[tokio::test]
async fn losing_a_scope_or_disabling_the_source_retires_the_countdown() {
    for scope in [false, true] {
        let c = Case::moves().await;
        let mut app = c.h.app().await;
        let mut form = app.ok("attention.get", json!({})).await;
        form["outside_hours"] = json!("as_usual");
        app.ok("attention.set", json!({"attention":form})).await;
        app.apply_autonomy(json!({
            "op":"set","bridge":"b2","kind":"ticket.transition","level":"countdown","seconds":600
        }))
        .await;
        let mut notices = c.h.client("armctl").await;
        notices
            .ok("subscribe", json!({"topic":"notifications"}))
            .await;
        c.settle().await;
        let id = c.card().await;
        c.state(&id, "counting_down").await;
        let notice = notices
            .push_where("initial countdown", |p| p["data"]["proposal"]["id"] == id)
            .await;
        assert_eq!(notice["data"]["what"], "countdown_started");
        if scope {
            lose_scope(&c, "b2").await;
        } else {
            app.ok("bridges.set_enabled", json!({"id":"b1","enabled":false}))
                .await;
        }
        c.state(&id, "stale").await;
        c.timer.advance(Duration::from_secs(601));
        c.state(&id, "stale").await;
        c.finish_with(1, 1, 1, 0).await;
    }
}

#[tokio::test]
async fn retiring_the_source_declaration_invalidates_the_pending_move() {
    let c = Case::moves().await;
    c.settle().await;
    let id = c.card().await;
    let mut app = c.h.app().await;
    let replacement = Fake::start().await;
    let mut edit = url("b1", "b1", &replacement.url);
    edit["revision"] = app.ok("autonomy.get", json!({})).await["revision"].clone();
    app.ok("bridges.edit_connection", edit).await;
    c.state(&id, "stale").await;
    assert!(replacement.action_calls().is_empty() && replacement.requests().is_empty());
    c.finish_with(1, 1, 1, 0).await;
}

#[tokio::test]
async fn finishing_the_workstream_retires_its_pending_move_even_with_the_clock_held() {
    let c = Case::moves().await;
    c.settle().await;
    let id = c.card().await;
    let mut app = c.h.app().await;
    let card = app.ok("proposals.get", json!({"id":id})).await;
    let ws = &card["brief"]["workstream"]["id"];
    app.ok("workstreams.set_state", json!({"id":ws,"state":"done"}))
        .await;
    c.state(&id, "stale").await;
    c.finish_with(1, 1, 1, 0).await;
}

#[tokio::test]
async fn a_reviewed_comment_cannot_redirect_or_cross_revocation_while_waiting_to_post() {
    let mut c = Case::moves().await;
    c.settle().await;
    let id = c.card().await;
    let mut app = c.h.app().await;
    let proposal: Proposal =
        serde_json::from_value(app.ok("proposals.get", json!({"id":id})).await).unwrap();
    let action = proposal.action.unwrap();
    let edit = |payload: Value| {
        let hash = armageddon_proto::PayloadHash::of(
            "ticket.transition",
            &payload,
            action.preconditions.as_map(),
        )
        .unwrap();
        json!({"id":id,"base_revision":1,"payload":payload,"payload_hash":hash})
    };
    for (field, value) in [("ticket", "jira:issue:PAY-43"), ("to_status", "Done")] {
        let mut redirected = action.payload.clone();
        redirected[field] = json!(value);
        app.err("proposals.edit_and_approve", edit(redirected))
            .await;
    }
    c.state(&id, "pending").await;
    let permit = c.hold("b2").await;
    let mut reviewed = action.payload.clone();
    reviewed["comment"] = json!("Ready for review.");
    app.ok("proposals.edit_and_approve", edit(reviewed)).await;
    c.ask(Some("b1")).await;
    c.ask(None).await;
    assert_eq!(c.stage().0, "stale");
    drop(permit);
    tokio::time::timeout(Duration::from_secs(5), c.h.daemon().executor().idle())
        .await
        .unwrap();
    assert!(c.jira.action_calls().is_empty());
    c.start_with(Config::InjectedMoves).await;
    c.publish_both().await;
    tokio::time::timeout(Duration::from_secs(5), c.h.daemon().executor().idle())
        .await
        .unwrap();
    c.finish_with(1, 1, 1, 0).await;
}

#[tokio::test]
async fn the_removal_mark_retires_the_move_even_when_cleanup_cannot_finish() {
    let mut c = Case::seed().await;
    let memory = Arc::new(common::api::Gated::new(c.h.secrets.clone()));
    memory
        .refuse_deletes
        .store(true, std::sync::atomic::Ordering::SeqCst);
    c.h.set_secrets(memory.clone());
    c.start_with(Config::InjectedMoves).await;
    c.publish_both().await;
    c.settle().await;
    let id = c.card().await;
    c.h.app()
        .await
        .err("bridges.remove", json!({"id":"b1"}))
        .await;
    assert_ne!(memory.deletes.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert_eq!(c.stage().0, "stale");
    c.state(&id, "stale").await;
    c.finish_with(1, 1, 1, 0).await;
}
