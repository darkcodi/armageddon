//! The snapshots alone carry the number of older rows. Exercise the diff,
//! then both subscribers all the way through the local socket.

use super::*;
use armageddon_core::store::Store;
use armageddon_proto::local_api::inbox::MAX_INBOX_ROWS;
use armageddon_proto::local_api::workstreams::{MAX_WORKSTREAMS, WorkstreamList};
use armageddon_proto::local_api::{Inbox, ProposalBrief, Summary};
use armageddond::api::live::{self, Live, Lost};
use armageddond::changes::Changes;

#[test]
fn only_the_topic_whose_count_changed_needs_a_new_snapshot() {
    let store = Store::open_in_memory().unwrap();
    let mut live = Live::default();
    let mut read = |more, others| {
        let mut r = live::read(
            &store,
            &Changes::new(),
            "2026-12-15T12:00:00Z".parse().unwrap(),
            &[],
            false,
            false,
            false,
        );
        r.inbox = Some(Ok((Inbox::new(vec![], more, Summary::default()), vec![])));
        r.workstreams = Some(Ok(WorkstreamList {
            workstreams: vec![],
            more: others,
            done: None,
        }));
        let pushes = live.take(r);
        assert!(
            pushes.inbox.is_empty() && pushes.workstreams.is_empty() && pushes.notices.is_empty()
        );
        assert_eq!(live.inbox().unwrap().more, more);
        assert_eq!(live.workstreams().unwrap().more, others);
        pushes.lost
    };
    let inbox = Lost {
        inbox: true,
        ..Lost::default()
    };
    let streams = Lost {
        workstreams: true,
        ..Lost::default()
    };
    assert_eq!(read(1, 1), Lost::default());
    assert_eq!(read(2, 1), inbox);
    assert_eq!(read(2, 1), Lost::default());
    assert_eq!(read(2, 2), streams);
    assert_eq!(read(2, 2), Lost::default());
    assert_eq!(read(0, 2), inbox);
    assert_eq!(read(0, 0), streams);
}

#[test]
fn byte_shedding_alone_can_change_the_older_count() {
    // Six bytes per character after JSON escaping. Bound the input to one page.
    let wide = "\u{1}".repeat(200);
    let actor = json!({"id":"U".repeat(500),"name":wide,"display_name":wide});
    let links: Vec<_> = (0..10)
        .map(|n| format!("gitlab:mr:{n}-{}", "a".repeat(490)))
        .collect();
    let at = "2026-12-15T10:00:00Z";
    let mut row: ProposalBrief = serde_json::from_value(json!({
        "id":"prop_01JFP000000000000000000001", "created_at":at, "needs_you":true,
        "what":{"type":"suggestion","suggestion":"workstream.start","title":wide,
                "goal":"\u{1}".repeat(500),"links":links,"state":"next"},
        "state":{"state":"pending"},"why_now":wide,"about":actor,
        "cause":{"cause":"asked","by":actor,"at":at},
        "place":{"label":wide,"url":format!("https://x/{}","a".repeat(2000))}
    }))
    .unwrap();
    let rows = (0..MAX_INBOX_ROWS)
        .map(|n| {
            row.id = format!("prop_01JFP0000000000000000{n:05}").parse().unwrap();
            row.clone()
        })
        .collect();
    let mut large = Inbox::new(rows, 0, Summary::default());
    let mut small = large.clone();
    for row in &mut small.rows {
        row.about = None;
        row.place = None;
        row.cause = None;
    }
    small.fit();
    large.fit();
    assert_eq!(small.more, 0);
    assert!(large.more > 0);
    let store = Store::open_in_memory().unwrap();
    let mut live = Live::default();
    for (inbox, reset) in [
        (&small, false),
        (&large, true),
        (&large, false),
        (&small, true),
    ] {
        let mut r = live::read(
            &store,
            &Changes::new(),
            "2026-12-15T12:00:00Z".parse().unwrap(),
            &[],
            true,
            false,
            false,
        );
        r.inbox = Some(Ok((inbox.clone(), vec![])));
        let pushes = live.take(r);
        assert_eq!(pushes.lost.inbox, reset);
        assert_eq!(live.inbox().unwrap().more, inbox.more);
        assert!(pushes.notices.is_empty());
    }
}

// Seed while stopped so filling the two lists generates no pushes or notices.
fn fill(h: &Harness) {
    let mut conn = rusqlite::Connection::open(h.data.join("armageddon.db")).unwrap();
    let tx = conn.transaction().unwrap();
    for n in 0..MAX_INBOX_ROWS {
        tx.execute(
            r#"INSERT INTO proposals(id,created_at,suggestion,state,state_name,state_at,needs_you)
        VALUES (?1,0,'{"suggestion":"workstream.start","title":"Old","state":"next"}',
        '{"state":"pending"}','pending',0,1)"#,
            [format!("prop_01JFP0000000000000000{n:05}")],
        )
        .unwrap();
    }
    for n in 0..MAX_WORKSTREAMS {
        tx.execute(
            "INSERT INTO workstreams(id,title,state,created_at,updated_at)
        VALUES (?1,'Old','next',0,0)",
            [format!("ws_01JFW0000000000000000{n:05}")],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

async fn subscribe(c: &mut Client, topic: &str, more: u64) {
    let answer = c.ok("subscribe", json!({"topic":topic})).await;
    let snap = &answer["snapshot"];
    let (list, cap) = if topic == "inbox" {
        ("rows", MAX_INBOX_ROWS)
    } else {
        ("workstreams", MAX_WORKSTREAMS)
    };
    assert_eq!(snap[list].as_array().unwrap().len(), cap);
    assert_eq!(snap["more"].as_u64().unwrap_or(0), more);
}

async fn recover(c: &mut Client, topic: &str, more: u64) {
    // A handful of ordinary deltas may precede the reset for this transaction.
    for _ in 0..8 {
        let line = c.push().await;
        if line["topic"] == "lagged" {
            assert_eq!(line["data"]["topic"], topic);
            subscribe(c, topic, more).await;
            return;
        }
        assert_eq!(line["topic"], topic);
    }
    panic!("no reset for {topic}");
}

#[tokio::test(flavor = "multi_thread")]
async fn both_clients_recover_at_overflow_and_drain_and_stay_subscribed_between() {
    let (mut h, mut app, _fake) = setup(Options::default()).await;
    notices_at_any_hour(&mut app).await;
    drop(app);
    h.stop().await;
    fill(&h);
    h.restart().await;
    let mut app = h.app().await;
    let mut inbox = [h.client("armctl").await, h.client("armctl").await];
    let mut streams = [h.client("armctl").await, h.client("armctl").await];
    for c in &mut inbox {
        subscribe(c, "inbox", 0).await;
    }
    for c in &mut streams {
        subscribe(c, "workstreams", 0).await;
    }
    let mut notices = h.client("armctl").await;
    let start = notices
        .ok("subscribe", json!({"topic":"notifications"}))
        .await["seq"]
        .as_u64()
        .unwrap();
    let id = propose_with(
        &mut app,
        params("new", false, Some("New"), jiff::Timestamp::now()),
    )
    .await;
    for c in &mut inbox {
        recover(c, "inbox", 1).await;
    }
    for c in &mut streams {
        recover(c, "workstreams", 1).await;
    }
    let notice = notices.push().await;
    assert_eq!(notice["data"]["what"], "arrived");
    assert_eq!(notice["data"]["proposal"]["id"], id);
    let ws = notice["data"]["proposal"]["workstream"]["id"].clone();

    // Two consecutive updates at the same count. A reset after the first
    // would end the subscription before the second could arrive.
    for method in ["focus.start", "focus.stop"] {
        app.ok(method, json!({})).await;
        for c in &mut inbox {
            assert_eq!(c.push().await["data"]["change"], "summary");
        }
    }
    for state in ["waiting", "doing"] {
        app.ok("workstreams.set_state", json!({"id":ws,"state":state}))
            .await;
        for c in &mut streams {
            assert_eq!(c.push().await["data"]["workstream"]["state"], state);
        }
    }
    app.ok("proposals.dismiss", json!({"id":id})).await;
    for c in &mut inbox {
        recover(c, "inbox", 0).await;
    }
    app.ok("workstreams.set_state", json!({"id":ws,"state":"done"}))
        .await;
    for c in &mut streams {
        recover(c, "workstreams", 0).await;
    }
    // Resubscribing and revealing old rows generated no new notices.
    let end = notices
        .ok("subscribe", json!({"topic":"notifications"}))
        .await;
    assert_eq!(end["seq"], start + 1);
    h.stop_now().await;
}
