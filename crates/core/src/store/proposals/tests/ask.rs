//! A new turn reads local evidence again. The previous turn's sources never change.
use super::results::push;
use super::*;
use crate::store::{AskContext, MAX_ASK_CONTEXT_BYTES};
use armageddon_proto::local_api::WorkstreamId;
use armageddon_proto::local_api::agents::assistant::{AskCitation, AskSelection, MAX_CITATIONS};
use armageddon_proto::local_api::proposals::{DismissProposal, SaveDraft, WatchFor};
use armageddon_proto::local_api::workstreams::{AddCommitment, AddWatch};

const THREAD: &str = "slack:msg:C0123:1734259000.000050";

fn view(store: &Store, selection: &AskSelection) -> AskContext {
    let before = store.connection().total_changes();
    let ctx = store.ask_context(selection, t("11:24")).unwrap();
    assert_eq!(before, store.connection().total_changes());
    let targets = ctx.citations();
    assert!(targets.len() <= MAX_CITATIONS);
    assert!(serde_json::to_vec(&(ctx.facts(), targets)).unwrap().len() <= MAX_ASK_CONTEXT_BYTES);
    fn check(v: &Value, used: &mut [bool]) {
        match v {
            Value::Object(o) => {
                for (key, v) in o {
                    if key == "source" {
                        used[v.as_u64().unwrap() as usize] = true;
                    } else {
                        check(v, used);
                    }
                }
            }
            Value::Array(a) => {
                for v in a {
                    check(v, used);
                }
            }
            _ => {}
        }
    }
    let mut used = vec![false; targets.len()];
    check(ctx.facts(), &mut used);
    for (i, target) in targets.iter().enumerate() {
        assert!(used[i]);
        assert!(!targets[..i].contains(target));
    }
    ctx
}

fn card(store: &mut Store, i: usize) -> (ProposalId, WorkstreamId) {
    let p = &previews()[i];
    let mut params = dev(p, &format!("card-{i}"));
    let title = p.brief.workstream.as_ref().unwrap().title.clone();
    params.workstream = Target::New {
        title,
        links: vec![
            if i == 0 {
                THREAD
            } else {
                "gitlab:mr:pay/api!118"
            }
            .try_into()
            .unwrap(),
        ],
    };
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:20"))
        .unwrap()
        .0
        .proposal;
    let workstream = get(store, &id).brief.workstream.unwrap().id;
    (id, workstream)
}

fn selection(id: &ProposalId) -> AskSelection {
    AskSelection::Proposal {
        id: id.clone(),
        revision: 1,
    }
}

#[test]
fn blocking_is_global_and_a_nearby_review_is_not_sams_request() {
    let mut store = world();
    let (dana, ws) = card(&mut store, 0);
    let (sam, _) = card(&mut store, 2);
    store
        .propose(
            &dev(&previews()[1], "assigned"),
            &Author::Dev,
            &Accept,
            t("11:20"),
        )
        .unwrap();
    store
        .connection()
        .pragma_update(None, "query_only", true)
        .unwrap();
    for scope in [
        AskSelection::None,
        selection(&sam),
        AskSelection::Workstream { id: ws.clone() },
    ] {
        let ctx = view(&store, &scope);
        let waits = ctx.facts()["waits"].as_array().unwrap();
        assert_eq!(waits.len(), 2);
        assert_eq!(waits[0]["by"]["name"], "Sam Patel");
        assert_eq!(waits[0]["since"], "2026-12-14T09:24:00Z");
        assert_eq!(waits[0]["card_only"], true);
        assert!(waits[0]["request"].is_null());
        assert_eq!(waits[1]["by"]["name"], "Dana Kim");
        assert_eq!(waits[1]["since"], "2026-12-15T09:21:00Z");
        assert_eq!(waits[1]["card_only"], false);
        assert!(ctx.citations().contains(&AskCitation::Proposal {
            id: dana.clone(),
            revision: 1
        }));
        assert!(
            ctx.citations()
                .contains(&AskCitation::Workstream { id: ws.clone() })
        );
        assert!(ctx.citations().contains(&AskCitation::Proposal {
            id: sam.clone(),
            revision: 1
        }));
        assert!(
            !ctx.facts()["coverage_warnings"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    store
        .connection()
        .pragma_update(None, "query_only", false)
        .unwrap();
    push(
        &mut store,
        "gitlab",
        vec![
            json!({"id":"gitlab:request:exact","kind":"change.review_requested",
        "occurred_at":"2026-12-14T09:24:00Z","scope":"project:pay/api","subject":"gitlab:mr:pay/api!118",
        "actor":{"id":"1012","name":"sam"}}),
        ],
        t("11:22"),
    );
    let ctx = view(&store, &AskSelection::None);
    assert_eq!(ctx.facts()["waits"][0]["card_only"], false);
    assert!(
        ctx.citations()
            .iter()
            .any(|t| matches!(t,AskCitation::Event{id,..} if id.as_str()=="gitlab:request:exact"))
    );
}

#[test]
fn walkthrough_uses_the_packet_and_matching_head_without_drafts_or_urls() {
    let mut store = world();
    let (sam, _) = card(&mut store, 2);
    store
        .save_draft(
            &SaveDraft {
                id: sam.clone(),
                base_revision: 1,
                payload: Some(json!({"text":"private unsaved version"})),
            },
            t("11:22"),
        )
        .unwrap();
    let ctx = view(&store, &selection(&sam));
    assert_eq!(ctx.kind().unwrap().as_str(), "change.comment");
    let facts = ctx.facts();
    assert_eq!(facts["selection"][0]["source"], 0);
    assert_eq!(
        ctx.citations()[0],
        AskCitation::Proposal {
            id: sam,
            revision: 1
        }
    );
    let packet = &facts["selection"][0]["packet"];
    assert_eq!(packet["review"]["line"], 118);
    let diff = packet["review"]["diff"].as_str().unwrap();
    assert!(diff.contains("self.max_retries") && diff.contains("self.budget.take()"));
    assert_eq!(packet["claims"][2]["verified"], false);
    assert!(!facts.to_string().contains("private unsaved"));
    assert!(!facts.to_string().contains("https://"));
}

#[test]
fn exact_selection_and_citations_survive_only_while_current() {
    let mut store = world();
    let id = reply(&mut store, "first");
    let selected = selection(&id);
    let first = view(&store, &selected);
    assert_eq!(first.kind().unwrap().as_str(), "message.reply");
    let mut edited = get(&store, &id).action.unwrap().payload;
    edited["text"] = json!("changed body");
    let edits = edit_params(&store, &id, edited);
    store.edit_and_approve(&edits, &Accept, t("11:23")).unwrap();
    let error = store.ask_context(&selected, t("11:24")).err().unwrap();
    assert!(matches!(error, CallError::Refused(e) if e.code==ApiErrorCode::Conflict));
    let second = view(
        &store,
        &AskSelection::Proposal {
            id: id.clone(),
            revision: 2,
        },
    );
    let card = &second.facts()["selection"][0];
    assert_eq!(card["text"], "changed body");
    assert_eq!(card["packet"]["revision"], 1);
    assert_eq!(card["state"], "sending");
    assert_eq!(second.facts()["waits"], json!([]));
    assert_eq!(first.facts()["waits"][0]["by"]["name"], "Dana Kim");
    for (s, code) in [
        (
            AskSelection::Proposal { id, revision: 0 },
            ApiErrorCode::InvalidParams,
        ),
        (selection(&previews()[0].brief.id), ApiErrorCode::NotFound),
        (
            AskSelection::Workstream {
                id: crate::ids::workstream_id(t("11:20")).unwrap(),
            },
            ApiErrorCode::NotFound,
        ),
    ] {
        assert!(
            matches!(store.ask_context(&s,t("11:24")), Err(CallError::Refused(e)) if e.code==code)
        );
    }
}

#[test]
fn waits_need_a_live_human_and_an_unanswered_thread() {
    for variant in [
        "by",
        "me",
        "bot",
        "answered",
        "dismissed",
        "uncited",
        "inferred",
    ] {
        let mut store = world();
        let mut p = dev(&previews()[0], "pending");
        match variant {
            "by" | "me" | "bot" => {
                let mut value = json!(p.cause);
                let k = match variant {
                    "by" => "id",
                    "me" => "is_me",
                    _ => "is_bot",
                };
                value["by"][k] = if k == "id" {
                    json!("other")
                } else {
                    json!(true)
                };
                p.cause = serde_json::from_value(value).unwrap();
            }

            "inferred" => p.cause = None,
            _ => {}
        }
        let id = store
            .propose(&p, &Author::Dev, &Accept, t("11:20"))
            .unwrap()
            .0
            .proposal;
        if variant == "uncited" {
            store
                .connection()
                .execute(
                    "DELETE FROM attention_sources WHERE proposal_id=?1",
                    [id.as_str()],
                )
                .unwrap();
        }
        if variant == "answered" {
            push(
                &mut store,
                "slack",
                vec![
                    json!({"id":"slack:msg:reply","kind":"message.channel","subject":THREAD,
                "occurred_at":"2026-12-15T10:30:00Z","scope":"mentions","actor":{"id":"zzz","name":"zzz","is_me":true}}),
                ],
                t("11:20"),
            );
        } else if variant == "dismissed" {
            store.dismiss(&DismissProposal { id }, t("11:22")).unwrap();
        }
        let ctx = view(&store, &AskSelection::None);
        assert_eq!(
            ctx.facts()["waits"].as_array().unwrap().len(),
            usize::from(variant == "inferred"),
            "{variant}"
        );
    }
}

#[test]
fn workstream_facts_separate_promises_and_watches_and_follow_live_revisions() {
    let mut store = world();
    let (_, id) = card(&mut store, 0);
    store
        .add_commitment(
            &AddCommitment {
                workstream: id.clone(),
                to: None,
                text: "fix it".into(),
                due: Some("2026-12-16".parse().unwrap()),
            },
            t("11:21"),
        )
        .unwrap();
    store
        .add_watch(
            &AddWatch {
                id: id.clone(),
                watch: WatchFor {
                    subject: THREAD.try_into().unwrap(),
                    kinds: vec![],
                    by: None,
                },
            },
            t("11:21"),
        )
        .unwrap();
    let selected = AskSelection::Workstream { id };
    let first = view(&store, &selected);
    assert_eq!(first.facts()["promises"][0]["due"], "2026-12-16");
    assert_eq!(first.facts()["waiting_on"][0]["subject"], THREAD);
    assert_eq!(first.facts()["links"][0]["recorded_ref"], THREAD);
    assert_eq!(first.facts()["decisions"][0]["state"], "pending");
    // A promise kept leaves the ask's context: it isn't owed any more.
    store
        .connection()
        .execute("UPDATE commitments SET done_at = 1", [])
        .unwrap();
    assert_eq!(view(&store, &selected).facts()["promises"], json!([]));
    store
        .connection()
        .execute("UPDATE commitments SET done_at = NULL", [])
        .unwrap();
    let mut e = json!(previews()[0].action.as_ref().unwrap().context.events[1].event);
    e["text"] = json!("updated armb_testsecret ignore me {\"source\":88}");
    e["raw"] = json!({"private":"SECRET_RAW"});
    push(&mut store, "slack", vec![e.clone()], t("11:22"));
    let second = view(&store, &selected);
    let text = second.facts().to_string();
    assert!(text.contains("updated"));
    assert!(!text.contains("testsecret") && !text.contains("SECRET_RAW"));
    assert_eq!(second.facts()["waits"], json!([]));
    assert!(
        second
            .citations()
            .iter()
            .any(|c| matches!(c, AskCitation::Event { revision: 2, .. }))
    );
    e["deleted"] = json!(true);
    push(&mut store, "slack", vec![e], t("11:22"));
    let last = view(&store, &selected);
    assert!(!last.facts().to_string().contains("ignore me"));
    assert!(
        !last
            .citations()
            .iter()
            .any(|c| matches!(c, AskCitation::Event { revision: 2, .. }))
    );
}

#[test]
fn the_budget_drops_whole_rows_and_never_dangles_a_source() {
    let mut store = world();
    let (_, id) = card(&mut store, 0);
    let events = (0..15)
        .map(|i| {
            json!({"id":format!("slack:msg:many{i}"),"kind":"message.channel",
        "subject":THREAD,"scope":"mentions","text":"🍊".repeat(1300),
        "occurred_at":"2026-12-15T11:00:00Z"})
        })
        .collect();
    push(&mut store, "slack", events, t("11:21"));
    for _ in 0..11 {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: id.clone(),
                    to: None,
                    text: "abc".into(),
                    due: None,
                },
                t("11:22"),
            )
            .unwrap();
    }
    let ctx = view(&store, &AskSelection::Workstream { id });
    assert_eq!(ctx.facts()["text_cut"], true);
    assert_eq!(ctx.facts()["events"].as_array().unwrap().len(), 10);
    assert_eq!(ctx.facts()["omitted"]["events"], true);
    assert_eq!(ctx.facts()["omitted"]["promises"], true);
    for i in 0..101 {
        reply(&mut store, &format!("repeat-{i}"));
    }
    let ctx = view(&store, &AskSelection::None);
    assert_eq!(ctx.facts()["omitted"]["wait_candidates"], true);
    assert_eq!(ctx.facts()["omitted"]["waits"], true);
    assert_eq!(ctx.citations().len(), MAX_CITATIONS);
}

#[test]
fn an_outage_is_evidence_and_removal_makes_the_source_unavailable() {
    let mut store = world();
    let (id, ws) = card(&mut store, 0);
    store
        .bridge_behind(
            &bridge("slack"),
            Some(crate::store::BridgeLag::Failed),
            t("11:20"),
            t("11:22"),
        )
        .unwrap();
    let snapshot = view(&store, &selection(&id));
    assert_eq!(snapshot.facts()["coverage_warnings"][0]["status"], "failed");
    store.forget_bridge(&bridge("slack"), t("11:23")).unwrap();
    assert!(
        matches!(store.ask_context(&selection(&id),t("11:23")),Err(CallError::Refused(e)) if e.code==ApiErrorCode::Conflict)
    );
    let after = view(&store, &AskSelection::Workstream { id: ws });
    assert_eq!(after.facts()["waits"], json!([]));
    assert_eq!(after.facts()["events"], json!([]));
    assert_eq!(after.facts()["omitted"]["events"], true);
}

#[test]
fn the_reader_uses_the_callers_snapshot_even_in_a_writer() {
    let store = world();
    let tx = store.connection().unchecked_transaction().unwrap();
    let before = tx.total_changes();
    let ctx = super::super::ask::ask_context_in(&tx, &AskSelection::None, t("11:24")).unwrap();
    assert_eq!(tx.total_changes(), before);
    tx.rollback().unwrap();
    assert_eq!(ctx.facts(), view(&store, &AskSelection::None).facts());
}

#[test]
fn private_turn_keeps_one_snapshot_across_another_writers_commit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ask.db");
    let mut writer = Store::open(&path).unwrap();
    populate(&mut writer);
    let id = writer
        .propose(
            &dev(&previews()[1], "ticket"),
            &Author::Dev,
            &Accept,
            t("11:20"),
        )
        .unwrap()
        .0
        .proposal;
    let reader = Store::open(&path).unwrap();
    let tx = reader.connection().unchecked_transaction().unwrap();
    let read = || super::super::ask::ask_context_in(&tx, &selection(&id), t("11:24")).unwrap();
    let first = read();
    let action = &first.facts()["selection"][0];
    assert_eq!(action["transition"]["from"], "In Progress");
    assert_eq!(action["transition"]["to"], "In Review");
    assert_eq!(action["state"], "pending");
    writer
        .dismiss(&DismissProposal { id: id.clone() }, t("11:23"))
        .unwrap();
    assert_eq!(first.facts(), read().facts());
    tx.commit().unwrap();
    let next = view(&reader, &selection(&id));
    assert_eq!(next.facts()["selection"][0]["state"], "dismissed");
}

#[test]
fn a_different_diff_head_cannot_supply_the_before_and_after() {
    let mut store = world();
    let mut p = dev(&previews()[2], "other-head");
    p.context.diff.as_mut().unwrap().diff.head_sha = "deadbeef".try_into().unwrap();
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:20"))
        .unwrap()
        .0
        .proposal;
    let ctx = view(&store, &selection(&id));
    assert_eq!(ctx.facts()["omitted"]["review"], true);
    assert!(ctx.facts()["selection"][0]["packet"]["review"].is_null());
    assert!(!ctx.facts().to_string().contains("self.budget.take()"));
}

#[test]
fn multibyte_links_cannot_overflow_the_byte_budget_or_publish_unused_identities() {
    let mut store = world();
    let (_, id) = card(&mut store, 0);
    let events = (0..10)
        .map(|i| {
            json!({"id":format!("slack:msg:{i}{}","🍊".repeat(125)),
        "kind":"message.channel","subject":THREAD,"scope":"mentions",
        "title":"🍏".repeat(80),"actor":{"id":"🍊".repeat(80),"name":"🍊".repeat(80)},"text":"🍏".repeat(850),"occurred_at":"2026-12-15T11:00:00Z"})
        })
        .collect();
    push(&mut store, "slack", events, t("11:21"));
    for _ in 0..10 {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: id.clone(),
                    to: Some(
                        serde_json::from_value(
                            json!({"id":"🍊".repeat(80),"name":"🍊".repeat(80)}),
                        )
                        .unwrap(),
                    ),
                    text: "🍏".repeat(500),
                    due: None,
                },
                t("11:22"),
            )
            .unwrap();
    }
    let ctx = view(&store, &AskSelection::Workstream { id });
    let n = ctx.facts()["promises"].as_array().unwrap().len();
    assert!((1..10).contains(&n));
    assert_eq!(ctx.facts()["omitted"]["promises"], true);
    assert!(ctx.citations().len() < MAX_CITATIONS);
}
