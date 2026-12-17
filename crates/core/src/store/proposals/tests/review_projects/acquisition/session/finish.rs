use super::*;
use crate::store::{
    AgentsError, ReviewBatch, ReviewCard, ReviewClaim, ReviewFinished, ReviewResult,
};
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
use armageddon_proto::local_api::proposals::{Claim, Packet, Provenance, Source};

struct Attempt {
    claim: ReviewClaim,
    run: String,
    terminal: SessionRecord,
    batch: ReviewBatch,
}

impl Attempt {
    fn finish(&self, s: &mut Store) -> Result<ReviewFinished, AgentsError> {
        s.finish_review(&self.claim, &self.run, &self.terminal, &self.batch, &Accept)
    }
}

fn started(s: &mut Store, sides: &[&str], held: usize) -> Attempt {
    let id = start(s);
    let q = dispatch(s, id, "object");
    answer(s, &q, object());
    let d = dispatch(s, id, "change.diff");
    answer(
        s,
        &d,
        json!({"base_sha":B,"head_sha":A,"files":[
 {"path":"src/client.rs","status":"modified","diff":"@@ -118 +118 @@\n-old\n+new\n"},
 {"path":"unrelated","status":"added","diff":"@@ -0,0 +1 @@\n+unrelated\n"},
 {"path":"tests/retry.rs","status":"modified","diff":"@@ -12 +12 @@\n-before\n+after\n"}]}),
    );
    assert!(matches!(step(s, id), ReviewStep::Ready(_)));
    let (j, _) = claim(s, id, 1);
    prepared(s, &j);
    let (run, r) = reserve(s, &j, "first");
    s.begin_review(&j.claim, &run, &r, &role(s))
        .unwrap()
        .unwrap();
    let c = j.claim;
    let mut summary = match sides.len() {
        1 => "1 finding".to_string(),
        n => format!("{n} findings"),
    };
    match held {
        0 => (),
        1 => summary.push_str(", 1 nitpick held back"),
        n => summary.push_str(&format!(", {n} nitpicks held back")),
    }
    let terminal = SessionRecord {
        state: SessionState::Done {
            summary: Some(summary.clone()),
        },
        cost_micros: Some(4),
        host: "private terminal summary".into(),
        ..stop(&r)
    };
    let source = |label: &str, note: String| Source {
        bridge: Some(c.key.bridge.clone()),
        r#ref: Some(c.key.change.clone()),
        label: label.into(),
        note: Some(note),
        at: Some(t("11:35").into()),
        url: None,
    };
    let findings=sides.iter().enumerate().map(|(i,&side)|{
 let mut sources=vec![source("src/client.rs:118",if side=="old"{format!("Old side · {B}")}else{format!("New side · {A}")})];
 if i==0{sources.push(source("tests/retry.rs:12",format!("New side · {A}")))}
 ReviewCard{
 comment:serde_json::from_value(json!({"change":MR,"text":format!("Check refill {i}"),"position":{"path":"src/client.rs","side":side,"line":118}})).unwrap(),
 packet:Packet{why_now:"A review was requested".into(),summary:Some(summary.clone()),sources,checked:vec![Claim{text:"Concurrent refill was not reproduced.".into(),verified:false}],risk:None,alternatives:vec![],provenance:Provenance::Agent{role:AgentRole::Reviewer,session:c.session.clone()},prepared_at:t("11:37").into()}
 }
 }).collect();
    let batch = ReviewBatch {
        bridge: c.key.bridge.clone(),
        request: c.trigger.clone(),
        object_read: c.object_read.clone(),
        diff_read: c.diff_read.clone(),
        change: c.key.change.clone(),
        head: c.head.clone(),
        held,
        findings,
    };
    Attempt {
        claim: c,
        run,
        terminal,
        batch,
    }
}

fn charged(s: &mut Store) {
    s.ledger_charge(
        "first",
        &crate::store::LedgerCharge {
            usd: 4,
            at: t("11:37").into(),
            failed: false,
            session_total: Some(4),
            estimated: false,
        },
    )
    .unwrap();
}

#[test]
fn both_sides_get_distinct_cards_and_completed_entries_in_driver_order() {
    let mut s = connected();
    let a = started(&mut s, &["new", "old"], 2);
    charged(&mut s);
    let out = a.finish(&mut s).unwrap();
    assert_eq!(out.result, ReviewResult::Published);
    assert!(out.cleanup);
    assert_eq!(out.saved.unwrap().brief.state, a.terminal.state);
    assert_eq!(out.proposals.len(), 2);
    assert_ne!(out.proposals[0], out.proposals[1]);
    assert_eq!(out.entries.len(), 2);
    assert_eq!(out.entries[1].n, out.entries[0].n + 1);
    assert!(out.executed.effects.is_empty());
    assert_eq!(
        out.executed.workstreams,
        a.claim.workstream.clone().into_iter().collect::<Vec<_>>()
    );
    for (i, id) in out.proposals.iter().enumerate() {
        let card = get(&s, id);
        assert_eq!(card.brief.workstream.map(|w| w.id), a.claim.workstream);
        assert_eq!(card.brief.state, ProposalState::Pending);
        let detail = card.action.unwrap();
        assert_eq!(detail.payload, json!(a.batch.findings[i].comment));
        assert_eq!(detail.packet, a.batch.findings[i].packet);
        assert_eq!(
            json!(detail.preconditions),
            json!({"exists":true,"change_head_sha":A})
        );
        assert_eq!(detail.context.events[0].event.id, a.claim.trigger);
        assert!(detail.context.events[0].event.raw.is_none());
        assert_eq!(json!(detail.context.objects[0].object), object());
        let diff = detail.context.diff.unwrap();
        assert_eq!(diff.fetched_at, t("11:35").into());
        assert_eq!(diff.diff.files.len(), 2 - i);
        assert!(
            diff.diff
                .files
                .iter()
                .all(|f| f.path.as_str() != "unrelated")
        );
        assert!(
            matches!(&out.entries[i].what,EntryWhat::Tool{call:ToolCall::ProposeAction{proposal:Some(p)},outcome:Some(_),..} if p==id)
        );
    }
    let replay = a.finish(&mut s).unwrap();
    assert_eq!(replay.result, ReviewResult::Replay);
    assert_eq!(out.proposals, replay.proposals);
    assert!(
        replay.entries.is_empty() && replay.saved.is_none() && replay.executed.effects.is_empty()
    );
}
