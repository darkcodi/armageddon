use armageddon_proto::local_api::bounds::{MAX_PAGE_BYTES, json_len};
use armageddon_proto::local_api::search::{
    MAX_SEARCH_BYTES, SearchHits, SearchQuery as Query, Section,
};
use armageddon_proto::{BridgeId, Event, PerItem, Timestamp};
use rusqlite::params;
use serde_json::{Value, json};

use crate::store::{CallError, SearchReader, Store};

fn at(h: u8) -> Timestamp {
    Timestamp::parse(&format!("2026-12-15T{h:02}:00:00Z")).unwrap()
}

fn query(text: &str) -> Query {
    Query {
        text: text.to_owned(),
        ..Query::default()
    }
}

fn message(n: u32, h: u8, text: &str) -> Value {
    json!({"id":format!("chat:msg:{n}"),"kind":"message.channel","occurred_at":at(h),
        "scope":"general", "subject":format!("chat:msg:{n}"), "text":text,
        "actor":{"id":"U1","name":"dana","display_name":"Dana García"}})
}

fn add(store: &mut Store, bridge: &str, item: Value) {
    let event: Event = serde_json::from_value(item).unwrap();
    let (answer, _) = store
        .ingest_events(
            &BridgeId::try_from(bridge).unwrap(),
            &[PerItem::Valid(event)],
            at(16).as_jiff(),
        )
        .unwrap();
    assert!(answer.rejected.is_empty(), "{answer:?}");
}

fn refused(result: Result<SearchHits, CallError>, path: &str) {
    let CallError::Refused(error) = result.unwrap_err() else {
        panic!("store error")
    };
    assert_eq!(error.details.path.as_deref(), Some(path));
}

#[test]
fn exact_original_highlights_cannot_be_forged() {
    let mut store = Store::open_in_memory().unwrap();
    let mut event = message(
        1,
        10,
        &format!(
            "[FAKE] {{fake}} <b>phony</b> {} Café PAY-42 {}",
            "x".repeat(600),
            "z".repeat(500)
        ),
    );
    event["title"] = json!("Deploy");
    event["location"] = json!({"label":"#Shipping"});
    event["subject_title"] = json!("Release");
    event["raw"] = json!({"token":"omitted"});
    add(&mut store, "chat", event);
    let hits = store
        .search_query(&query("cafe pay-42 garcia shipping deploy release"))
        .unwrap();
    let hit = &hits.events[0];
    assert!(hit.item.event.raw.is_none());
    let text = hit.item.event.text.as_ref().unwrap().as_str();
    assert!(text.contains("Café PAY-42") && text.chars().count() == 300);
    let mut matched = hit.matched.clone();
    matched.sort();
    assert_eq!(
        matched,
        ["Café", "Deploy", "García", "PAY-42", "Release", "Shipping"]
    );
}

#[test]
fn hostile_syntax_and_all_words() {
    let mut store = Store::open_in_memory().unwrap();
    add(&mut store, "chat", message(1, 10, "deploy near"));
    for text in [
        "*",
        "deploy OR missing",
        "deploy\0missing",
        "deploy\" OR 1=1 --",
        "NEAR(deploy absent)",
        "deploy absent",
    ] {
        assert_eq!(
            store.search_query(&query(text)).unwrap(),
            SearchHits::default(),
            "{text}"
        );
    }
    assert_eq!(
        store.search_query(&query("deploy*")).unwrap().events.len(),
        1
    );
    refused(store.search_query(&query("   ")), "text");
    refused(store.search_query(&query(&"a".repeat(201))), "text");
}

#[test]
fn newest_people_by_bridge_and_actor_with_half_open_filters() {
    let mut store = Store::open_in_memory().unwrap();
    add(&mut store, "a", message(1, 8, "morning"));
    let mut newer = message(2, 9, "morning");
    newer["actor"]["name"] = json!("İpek");
    newer["actor"]["display_name"] = json!("New García");
    add(&mut store, "a", newer);
    add(&mut store, "b", message(3, 9, "morning"));
    let hits = store.search_query(&query("garcía")).unwrap();
    assert_eq!(hits.people.len(), 2);
    assert_eq!(hits.people[0].bridge.as_str(), "b");
    assert_eq!(hits.people[1].actor.name, "İpek");
    assert_eq!(hits.people[1].last_seen, at(9));
    assert_eq!(
        store
            .search_query(&query("i\u{307}pek NEW"))
            .unwrap()
            .people[0]
            .matched,
        ["İpek", "New"]
    );
    assert_eq!(store.search_query(&query("dana")).unwrap().people.len(), 1);
    let mut q = query("dana");
    q.bridge = Some(BridgeId::try_from("a").unwrap());
    q.from = Some(at(8));
    q.to = Some(at(9));
    let hits = store.search_query(&q).unwrap();
    assert_eq!(hits.people[0].last_seen, at(8));
    assert_eq!(hits.events.len(), 1);
    q.to = q.from;
    refused(store.search_query(&q), "to");
}

#[test]
fn count_ties_and_scoped_cursors() {
    let mut store = Store::open_in_memory().unwrap();
    for n in 1..=7 {
        add(&mut store, "a", message(n, 10, "match"));
    }
    let mut q = query("match");
    let palette = store.search_query(&q).unwrap();
    assert_eq!(palette.events.len(), 5);
    assert_eq!(palette.more, [Section::Events]);
    assert!(palette.next.is_none());
    q.section = Some(Section::Events);
    q.limit = Some(2);
    let first = store.search_query(&q).unwrap();
    assert_eq!(first.events[0].item.event.id.as_str(), "chat:msg:7");
    q.before = first.next;
    assert!(q.before.is_some());
    for bad in [
        Query {
            text: "other".into(),
            ..q.clone()
        },
        Query {
            section: Some(Section::Refs),
            ..q.clone()
        },
        Query {
            section: None,
            ..q.clone()
        },
        Query {
            bridge: Some(BridgeId::try_from("a").unwrap()),
            ..q.clone()
        },
        Query {
            from: Some(at(8)),
            ..q.clone()
        },
        Query {
            to: Some(at(12)),
            ..q.clone()
        },
        Query {
            before: Some("bogus".try_into().unwrap()),
            ..q.clone()
        },
    ] {
        refused(store.search_query(&bad), "before");
    }
    q.limit = Some(5);
    let rest = store.search_query(&q).unwrap();
    assert_eq!(rest.events.len(), 5);
    assert_eq!(rest.events[0].item.event.id.as_str(), "chat:msg:5");
    assert!(rest.more.is_empty() && rest.next.is_none());
    let mut gone = message(6, 10, "match");
    gone["deleted"] = json!(true);
    add(&mut store, "a", gone);
    refused(store.search_query(&q), "before");
}

#[test]
fn byte_limit_resumes_after_the_last_retained_hit() {
    let mut store = Store::open_in_memory().unwrap();
    let context = vec![json!({"text":"c".repeat(8192)}); 20];
    for n in 1..=80 {
        let mut event = message(n, 10, "match");
        event["context"] = json!(context);
        add(&mut store, "a", event);
    }
    let mut q = query("match");
    q.limit = Some(200);
    let palette = store.search_query(&q).unwrap();
    assert!(json_len(&palette) <= MAX_SEARCH_BYTES && palette.events.len() < 20);
    assert_eq!(palette.more, [Section::Events]);
    q.section = Some(Section::Events);
    let mut first = store.search_query(&q).unwrap();
    assert!(json_len(&first) <= MAX_PAGE_BYTES && first.events.len() < 80);
    q.before = first.next.take();
    assert!(q.before.is_some());
    let rest = store.search_query(&q).unwrap();
    assert!(rest.next.is_none());
    let ids = first
        .events
        .iter()
        .chain(&rest.events)
        .map(|h| h.item.event.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        (1..=80)
            .rev()
            .map(|n| format!("chat:msg:{n}"))
            .collect::<Vec<_>>()
    );

    // Now let the same rows fit exactly without the cursor. Reserving
    // the cursor alone must be enough to shed one more row.
    let extra = MAX_PAGE_BYTES - json_len(&first);
    assert!(extra < 200_000);
    first.events[0]
        .item
        .event
        .actor
        .as_mut()
        .unwrap()
        .name
        .push_str(&"x".repeat(extra));
    assert_eq!(json_len(&first), MAX_PAGE_BYTES);
    let n = first.events.len();
    first.more.clear();
    q.before = None;
    let mut page = super::pages::Page::new(&q).unwrap();
    for i in 0..n {
        assert!(page.take(i).unwrap());
    }
    page.more = true;
    page.finish(&mut first, Section::Events, false).unwrap();
    assert_eq!(first.events.len(), n - 1);
    assert!(first.next.is_some() && json_len(&first) <= MAX_PAGE_BYTES);
}

#[test]
fn open_reader_cannot_write_and_does_not_block_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    assert!(SearchReader::open(&path).is_err());
    let mut store = Store::open(&path).unwrap();
    add(&mut store, "a", message(1, 10, "match"));
    let reader = SearchReader::open(&path).unwrap();
    assert!(reader.conn.execute("DELETE FROM events", []).is_err());
    let snapshot = reader.conn.unchecked_transaction().unwrap();
    let mut stmt = snapshot.prepare("SELECT id FROM events").unwrap();
    let mut rows = stmt.query([]).unwrap();
    assert!(rows.next().unwrap().is_some());
    add(&mut store, "a", message(2, 10, "match"));
    assert!(rows.next().unwrap().is_none());
    drop(rows);
    drop(stmt);
    snapshot.commit().unwrap();
    assert_eq!(
        reader.search_query(&query("match")).unwrap().events.len(),
        2
    );
}

const WS: &str = "ws_01JFW0000000000000000PAY42";

fn board(store: &Store) {
    store.conn.execute_batch(r##"
        BEGIN;
        INSERT INTO workstreams(id,title,state,created_at,updated_at) VALUES
          ('ws_01JFW0000000000000000PAY42','Rounding','doing',0,2),
          ('ws_01JFW0000000000000000PAY43','Rounding newer','next',0,3);
        INSERT INTO workstream_links(workstream_id,ref,n) VALUES ('ws_01JFW0000000000000000PAY42','jira:issue:PAY-42',0);
        INSERT INTO proposals(id,workstream_id,created_at,about,place,bridge_id,kind,revision,
          state,state_name,state_at,needs_you,target) VALUES
          ('prop_01JFP000000000000000000001','ws_01JFW0000000000000000PAY42',1,
           '{"id":"1","name":"Al","display_name":"Dana"}','{"label":"#ops"}',
           'jira','test.echo',1,'{"state":"pending"}','pending',1,1,'jira:issue:PAY-42'),
          ('prop_01JFP000000000000000000002',NULL,2,NULL,NULL,'jira','test.echo',1,
           '{"state":"rejected","at":"2026-12-15T09:00:00Z"}','rejected',2,0,NULL);
        INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at)
          SELECT id,1,'{"nested":["Refund"]}','{}','','{}','{}','{}',created_at FROM proposals;
        COMMIT;
    "##).unwrap();
}

#[test]
fn board_and_decisions_prefer_needs_you_and_include_decided_rows() {
    let store = Store::open_in_memory().unwrap();
    board(&store);
    let hits = store.search_query(&query("rounding")).unwrap();
    assert_eq!(hits.workstreams.len(), 2);
    assert_eq!(hits.workstreams[0].item.id.as_str(), WS);
    assert_eq!(hits.workstreams[0].item.needs_you, 1);
    let hits = store.search_query(&query("rounding pay-42")).unwrap();
    assert_eq!(hits.workstreams.len(), 1);
    assert!(hits.refs.is_empty()); // a link alone has no bridge
    let hits = store.search_query(&query("refund")).unwrap();
    assert_eq!(hits.decisions.len(), 2);
    assert!(hits.decisions[0].item.needs_you);
    assert!(!hits.decisions[1].item.needs_you);
    let hits = store
        .search_query(&query("refund ops rounding dana pay-42"))
        .unwrap();
    assert_eq!(hits.decisions.len(), 1);
    assert!(
        store
            .search_query(&query("nested"))
            .unwrap()
            .decisions
            .is_empty()
    );
    let mut q = query("rounding");
    q.bridge = Some(BridgeId::try_from("jira").unwrap());
    assert_eq!(store.search_query(&q).unwrap().workstreams.len(), 1);
    q.bridge = Some(BridgeId::try_from("other").unwrap());
    assert_eq!(store.search_query(&q).unwrap(), SearchHits::default());
}

#[test]
fn refs_are_exact_or_terminal_linked_first_and_only_current() {
    let mut store = Store::open_in_memory().unwrap();
    board(&store);
    let mut event = message(1, 10, "abc");
    event["refs"] = json!([
        "jira:issue:PAY-42",
        "aaa:issue:PAY-42",
        "jira:issue:XPAY-42",
        "gitlab:mr:pay/api!118"
    ]);
    event["url"] = json!("https://example.org/message");
    add(&mut store, "a", event);
    let hits = store.search_query(&query("pay-42")).unwrap();
    assert_eq!(hits.refs.len(), 2);
    assert_eq!(hits.refs[0].workstream.as_ref().unwrap().id.as_str(), WS);
    assert_eq!(hits.refs[0].matched, ["PAY-42"]);
    assert!(hits.refs[0].link.is_none());
    assert_eq!(store.search_query(&query("!118")).unwrap().refs.len(), 1);
    assert!(store.search_query(&query("pay")).unwrap().refs.is_empty());
    assert_eq!(
        store
            .search_query(&query("Jira:issue:pay-42"))
            .unwrap()
            .refs
            .len(),
        1
    );
    add(&mut store, "a", message(1, 10, "updated"));
    assert!(store.search_query(&query("!118")).unwrap().refs.is_empty());
    let mut tombstone = message(1, 10, "updated");
    tombstone["deleted"] = json!(true);
    add(&mut store, "a", tombstone);
    for s in ["msg:1", "updated", "dana"] {
        let result = store.search_query(&query(s)).unwrap();
        assert!(result.people.is_empty() && result.events.is_empty() && result.refs.is_empty());
    }
}

#[test]
fn objects_with_a_valid_result_supply_their_own_link() {
    let mut store = Store::open_in_memory().unwrap();
    board(&store);
    for (id, valid) in [("jira", true), ("other", false)] {
        store.conn.execute("INSERT INTO requests(request_id,bridge_id,kind,params,deadline,state,created_at,
            finished_at,result,result_valid,result_problem) VALUES (?1,?1,'object','{}',3,'completed',1,2,?2,?3,?4)",
            params![id,json!({"ref":"jira:issue:PAY-42","title":"Refund","url":"https://example.org/42"}).to_string(),valid,(!valid).then_some("invalid")]).unwrap();
    }
    let mut event = message(1, 10, "link");
    event["subject"] = json!("jira:issue:PAY-42");
    add(&mut store, "jira", event);
    let hits = store.search_query(&query("PAY-42")).unwrap();
    assert_eq!(hits.refs.len(), 1);
    let r = &hits.refs[0];
    assert_eq!(r.bridge.as_str(), "jira");
    assert_eq!(r.title.as_deref(), Some("Refund"));
    assert!(r.link.is_some());
    assert_eq!(r.workstream.as_ref().unwrap().id.as_str(), WS);
}

#[test]
fn every_section_pages_distinct_matches() {
    let mut store = Store::open_in_memory().unwrap();
    board(&store);
    for id in ["one", "two"] {
        let mut event = message(1, 10, "Rounding refund");
        event["subject"] = json!(format!("{id}:issue:PAY-42"));
        add(&mut store, id, event);
    }
    for (section, text) in [
        (Section::Events, "refund"),
        (Section::Refs, "pay-42"),
        (Section::People, "garcía"),
        (Section::Workstreams, "rounding"),
        (Section::Decisions, "refund"),
    ] {
        let mut q = query(text);
        q.section = Some(section);
        q.limit = Some(1);
        let first = store.search_query(&q).unwrap();
        assert_eq!(first.more, [section]);
        q.before = first.next.clone();
        assert!(q.before.is_some());
        let last = store.search_query(&q).unwrap();
        assert!(last.next.is_none() && last.more.is_empty());
        let mut combined = first;
        combined.more.clear();
        combined.next = None;
        assert_ne!(combined, last);
        combined.events.extend(last.events);
        combined.workstreams.extend(last.workstreams);
        combined.people.extend(last.people);
        combined.decisions.extend(last.decisions);
        combined.refs.extend(last.refs);
        q.limit = None;
        q.before = None;
        assert_eq!(store.search_query(&q).unwrap(), combined);
    }
}

#[test]
fn clipping_a_title_releases_the_full_source_buffer() {
    let mut store = Store::open_in_memory().unwrap();
    let mut event = message(1, 10, "match");
    event["title"] = json!("a".repeat(65536));
    add(&mut store, "chat", event);
    let hits = store.search_query(&query("match")).unwrap();
    let title = hits.events[0].item.event.title.as_ref().unwrap();
    assert_eq!(title.chars().count(), 200);
    assert!(title.capacity() < 1024);
}

#[test]
fn a_change_of_actor_on_the_same_event_invalidates_a_people_cursor() {
    let mut store = Store::open_in_memory().unwrap();
    for n in 1..=2 {
        let mut event = message(n, 10, "match");
        event["actor"]["id"] = json!(format!("U{n}"));
        add(&mut store, "chat", event);
    }
    let mut q = query("dana");
    q.section = Some(Section::People);
    q.limit = Some(1);
    q.before = store.search_query(&q).unwrap().next;
    assert!(q.before.is_some());
    let mut event = message(2, 10, "match");
    event["actor"]["id"] = json!("U3");
    add(&mut store, "chat", event);
    refused(store.search_query(&q), "before");
}

#[test]
fn all_terms_are_required_even_past_the_display_limit() {
    let mut store = Store::open_in_memory().unwrap();
    let words = (0..24)
        .map(|n| format!("w{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    let mut event = message(1, 10, &words);
    event["actor"]["name"] = json!(words);
    add(&mut store, "chat", event);
    let hits = store.search_query(&query(&words)).unwrap();
    assert_eq!(hits.people[0].matched.len(), 20);
    assert_eq!(hits.events[0].matched.len(), 20);
    assert_eq!(
        store
            .search_query(&query(&format!("{words} absent")))
            .unwrap(),
        SearchHits::default()
    );
}

#[test]
fn a_control_in_the_source_does_not_move_a_real_highlight() {
    let mut store = Store::open_in_memory().unwrap();
    add(
        &mut store,
        "chat",
        message(1, 10, "\0 [fake] Écho\0 [other]"),
    );
    assert_eq!(
        store.search_query(&query("echo")).unwrap().events[0].matched,
        ["Écho"]
    );
}

#[test]
fn retained_objects_use_their_recorded_bridge_and_honor_time_filters() {
    let store = Store::open_in_memory().unwrap();
    board(&store);
    store.conn.execute_batch(r#"
       INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at)
          VALUES ('prop_01JFP000000000000000000001',2,'{}','{}','','{}',
              '{"objects":[{"bridge":"bb","fetched_at":"1970-01-01T00:00:00.000000004Z",
                  "object":{"ref":"test:issue:P-52","title":"Revision"}}]}','{}',4);
       INSERT INTO agent_sessions(id,kind,capability,cwd,claude_session_id,model,state,state_name,started_at,ran_ms,host)
          VALUES ('session','subagent','read_only','','','','{"state":"working"}','working',0,0,'{}');
       INSERT INTO agent_runs(session_seq,n,run_id,started_at) VALUES(1,1,'run',0);
       INSERT INTO agent_fetched(session_seq,run_seq,ref,kind,object,bytes,at)
          VALUES (1,1,'test:issue:P-52','object',
              '{"bridge":"aa","fetched_at":"1970-01-01T00:00:00.000000005Z",
                "object":{"ref":"test:issue:P-52","title":"Fetched"}}',128,5);
    "#).unwrap();
    let mut q = query("P-52");
    let hits = store.search_query(&q).unwrap();
    assert_eq!(hits.refs.len(), 2);
    assert_eq!(hits.refs[0].title.as_deref(), Some("Fetched"));
    assert_eq!(hits.refs[1].title.as_deref(), Some("Revision"));
    q.from = Some(crate::store::time::from_ns(4));
    q.to = Some(crate::store::time::from_ns(5));
    assert_eq!(store.search_query(&q).unwrap().refs, [hits.refs[1].clone()]);
    q.bridge = Some(BridgeId::try_from("aa").unwrap());
    assert!(store.search_query(&q).unwrap().refs.is_empty());
}

#[test]
fn events_search_and_search_page_sanitize_nul_bytes() {
    use crate::store::SearchQuery;
    use crate::store::search::fts_query;

    let mut store = Store::open_in_memory().unwrap();
    add(&mut store, "chat", message(1, 10, "deploy near"));
    assert_eq!(fts_query("\0"), None);
    assert_eq!(
        fts_query("deploy\0missing").as_deref(),
        Some("\"deploy\" \"missing\"")
    );
    assert_eq!(fts_query("deploy\0").as_deref(), Some("\"deploy\""));
    for text in ["deploy\0missing", "\0", "foo\0bar\0baz"] {
        assert!(
            store.search(&SearchQuery::new(text)).unwrap().is_empty(),
            "search({text:?})"
        );
        assert!(
            store
                .search_page(&SearchQuery::new(text))
                .unwrap()
                .0
                .is_empty(),
            "search_page({text:?})"
        );
    }
    assert_eq!(
        store.search(&SearchQuery::new("deploy\0")).unwrap().len(),
        1
    );
}
