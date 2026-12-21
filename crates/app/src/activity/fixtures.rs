//! The activity golden has only the brief of Marco's reply. Supply the
//! proposal and the events seen by its bridge for the app frame.
use armageddon_proto::{
    PayloadHash,
    local_api::{
        activity::ActivityPage,
        proposals::{Proposal, What},
    },
};
use serde_json::{Value, json};

pub fn read(path: &str) -> Value {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api");
    serde_json::from_slice(&std::fs::read(dir.join(path)).unwrap()).unwrap()
}

pub fn page() -> ActivityPage {
    serde_json::from_value(read("topics/activity.json")["response"]["result"]["snapshot"].take())
        .unwrap()
}

pub fn posted() -> Proposal {
    let mut p = read("methods/proposals.get.json")["response"]["result"].take();
    let mut item =
        read("topics/activity.json")["response"]["result"]["snapshot"]["items"][3]["item"].take();
    let brief = item["proposal"].take();
    let root = &brief["what"]["gist"]["in"];
    let receipt = &brief["state"]["receipt"]["ref"];
    let text = &brief["what"]["gist"]["text"];
    let marco = &item["answered"]["by"];
    let me = json!({"name":"zzz","display_name":"Zed Ward","id":"U0ZED","is_me":true});
    let message = |id: &Value, time: &str, actor: &Value, body: &str| {
        let at = format!("2026-12-15T{time}Z");
        json!({"bridge":"slack","revision":1,"received_at":at,"observed_at":at,"revised_at":at,
            "event":{"id":id,"subject":root,"kind":"message.channel","scope":"channel:C0123",
            "occurred_at":at,"actor":actor,"location":brief["place"],"text":body,"text_format":"plain"}})
    };
    let d = &mut p["action"];
    d["context"] = json!({"events":[
        message(root,"10:30:00",marco,"Is the refund test still flaky on main?"),
        message(receipt,"10:41:02",&me,text.as_str().unwrap()),
        message(&json!("slack:msg:C0123:1734258520.000400"),"10:52:00",marco,"Rebased, green now, thanks")
    ]});
    d["payload"] = brief["what"]["gist"].clone();
    d["preconditions"] = json!({"exists":true});
    d["revisions"][0]["payload"] = d["payload"].clone();
    d["revisions"][0]["preconditions"] = d["preconditions"].clone();
    d["revisions"][0]["at"] = brief["created_at"].clone();
    d["draft"] = Value::Null;
    p["brief"] = brief;
    let mut proposal: Proposal = serde_json::from_value(p).unwrap();
    if let What::Action(a) = &proposal.brief.what {
        let d = proposal.action.as_mut().unwrap();
        d.payload_hash =
            PayloadHash::of(a.kind.as_str(), &d.payload, d.preconditions.as_map()).unwrap();
        d.revisions[0].payload_hash = d.payload_hash;
    }
    proposal
}

/// The PAY-42 move approved at 11:20. The packet's object now says Done.
pub fn transition(guarded: bool, sent: bool) -> (ActivityPage, Proposal) {
    let mut cards: Value =
        serde_json::from_str(include_str!("../../../../fixtures/app/cards.json")).unwrap();
    let mut p = cards["proposals"][4].take();
    let at = "2026-12-15T11:20:00Z";
    let approval = json!({"by":"you","at":at,"revision":1,
        "idempotency_key":"act_01JFK000000000000000000042","deadline":"2026-12-15T11:35:00Z"});
    p["brief"]["state"] = if sent {
        json!({"state":"sent","at":at,"approval":approval,"confirmed":"bridge",
            "receipt":{"ref":"jira:issue:PAY-42"}})
    } else {
        json!({"state":"not_sent","at":at,"approval":approval,"by":"bridge",
            "precondition":"ticket_status","found":"Blocked"})
    };
    p["brief"]["needs_you"] = json!(false);
    let object = &mut p["action"]["context"]["objects"][0];
    object["fetched_at"] = json!("2026-12-15T11:22:00Z");
    object["object"]["fields"]["status"] = json!("Done");
    if !guarded {
        let d = &mut p["action"];
        let hash =
            PayloadHash::of("ticket.transition", &d["payload"], &Default::default()).unwrap();
        d["preconditions"] = json!({});
        d["payload_hash"] = json!(hash);
        d["revisions"][0]["preconditions"] = json!({});
        d["revisions"][0]["payload_hash"] = json!(hash);
    }
    let row = json!({"id":"actv_01JFA000000000000000000042","at":at,
        "workstream_id":p["brief"]["workstream"]["id"],
        "workstream":p["brief"]["workstream"],"item":{"type":"action","proposal":p["brief"]}});
    let mut page = page();
    page.items.insert(0, serde_json::from_value(row).unwrap());
    (page, serde_json::from_value(p).unwrap())
}

/// A git.push in `ProposalState::Unknown` with git's stderr words attached.
#[allow(dead_code)]
pub fn unknown_push(reason: &str) -> (ActivityPage, Proposal) {
    let mut pushes: Value =
        serde_json::from_str(include_str!("../../../../fixtures/app/push.json")).unwrap();
    let approval = pushes["proposals"][2]["brief"]["state"]["approval"].clone();
    let mut p = pushes["proposals"][0].take();
    let at = "2026-12-15T11:31:03Z";
    p["brief"]["state"] = json!({
        "state": "unknown",
        "approval": approval,
        "since": at,
        "reason": reason,
    });
    let row = json!({
        "id": "actv_01JFA000000000000000000120",
        "at": at,
        "workstream": p["brief"]["workstream"],
        "item": {"type": "action", "proposal": p["brief"]},
    });
    let mut page = page();
    page.items.insert(0, serde_json::from_value(row).unwrap());
    (page, serde_json::from_value(p).unwrap())
}
