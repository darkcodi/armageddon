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
    let mut inbox = c.h.app().await;
    let mut streams = c.h.app().await;
    inbox.ok("subscribe", json!({"topic":"inbox"})).await;
    streams
        .ok("subscribe", json!({"topic":"workstreams"}))
        .await;
    c.settle().await;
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
