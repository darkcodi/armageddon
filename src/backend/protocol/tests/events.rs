//! What the agents learn of an event. The events are those of the real bridges, read from the
//! fake services of the bridges' own tests, on their way through the coordinator.
use super::*;
use armageddon_bridge::testing::FakeClock;

#[path = "../../../../bridges/gitlab/tests/common/mod.rs"]
mod gitlab;
#[path = "../../../../bridges/jira/tests/common/mod.rs"]
mod jira;
#[path = "../../../../bridges/sentry/tests/common/mod.rs"]
mod sentry;
#[path = "../../../../bridges/slack/tests/common/mod.rs"]
mod slack;
#[path = "../../../../bridges/splunk/tests/common/mod.rs"]
mod splunk;

/// What a scan of this scope brings, as the bridge sends it.
fn scan(source: Source, scope: &str) -> Vec<Value> {
    runtime().unwrap().block_on(async {
        match source {
            Source::GitLab => {
                let session = gitlab::session(&Default::default()).await;
                let found = gitlab_bridge::scan::scan(&session, scope, gitlab::window()).await;
                let events = gitlab::complete(found.into_scanned());
                events.iter().map(gitlab::json_of).collect()
            }
            Source::Jira => {
                let session = jira::session(&Default::default()).await;
                let (window, now) = (jira::window(), jira::now());
                let found = jira_bridge::scan::scan(&session, scope, window, now).await;
                let events = jira::complete(found.into_scanned());
                events.iter().map(jira::json_of).collect()
            }
            Source::Sentry => {
                let session = sentry::session(&Default::default()).await;
                let found = sentry_bridge::scan::scan(&session, scope, sentry::window()).await;
                let events = sentry::complete(found.into_scanned());
                events.iter().map(sentry::json_of).collect()
            }
            _ => {
                // Dana replies in a thread that Sam started and I have answered.
                let text = "thanks, PAY-42 is ready";
                let root = Some(slack::ROOT);
                let hit = slack::hit(slack::CHANNEL, slack::dana(), slack::DANA, root, text);
                let fake = slack::Fake::new();
                fake.answer(1, 1, &slack::history(""));
                fake.answer(1, 2, &slack::search(&[hit], None));
                fake.answer(2, 1, &slack::thread());
                slack::values(&fake.scan(scope).await.found.events)
            }
        }
    })
}
/// A workspace that has received these events over one connection. All belong to its workstream.
fn received(scope: &str, events: &[Value]) -> State {
    let dir = tempfile::tempdir().unwrap();
    let (app, _, _) = engine(dir.path());
    let mut s = (*app.state).clone();
    let id = s.connections[0].id;
    let hello = json!({
        "protocol":"1.0","bridge":{"name":"Test","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"test","account":{"id":"me"},"state":"ok",
        "scopes":[{"id":scope,"kind":"scope","label":scope}],
        "event_kinds":[],"action_kinds":[{"kind":"test.echo","label":"Test"}],
        "request_kinds":[{"kind":"test.ping"},{"kind":"object"}]
    });
    for (path, push) in [
        ("/v1/hello", hello),
        ("/v1/events", json!({"events":events})),
    ] {
        let bytes = serde_json::to_vec(&push).unwrap();
        ingest::apply(&mut s, id, ingest::decode(path, &bytes, 1234).unwrap()).unwrap();
    }
    assert_eq!(s.events.len(), events.len());
    let stream = s.streams[0].id;
    for e in &mut s.events {
        e.links.push(stream);
    }
    s
}
/// What an agent is told in a turn about all events.
fn told(s: &State, role: &str) -> Value {
    told_of(s, role, s.events.iter().map(|e| e.id).collect())
}
fn told_of(s: &State, role: &str, events: Vec<Id>) -> Value {
    let mut s = s.clone();
    for e in &mut s.events {
        e.pending = events.contains(&e.id);
    }
    let sorting = matches!(role, "Sort" | "Hat");
    let stream = if sorting { 0 } else { s.streams[0].id };
    let task = s.queue(stream, role, "Look".into(), events).clone();
    let bytes = crate::runtime::context(&s.input(&task), None, None).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
/// The row of one event in it.
fn row<'a>(s: &State, told: &'a Value, key: &str) -> &'a Value {
    let e = s.events.iter().find(|e| e.data.key == key).unwrap();
    let mut rows = told["events"].as_array().unwrap().iter();
    rows.find(|r| r["id"] == e.id).unwrap()
}
/// Compares only the given parts. `null` stands for a part that must not be there.
fn assert_parts(row: &Value, parts: Value) {
    for (key, part) in parts.as_object().unwrap() {
        assert_eq!(
            row.get(key).unwrap_or(&Value::Null),
            part,
            "{key} in {row:#}"
        );
    }
}
fn dana() -> Value {
    json!({"id":"19","name":"dana","display_name":"Dana Kim"})
}

#[test]
fn the_sorting_hat_learns_who_did_what_to_which_item() {
    let changes = "!118 Retry budget for the payment client";
    let me = json!({"id":"42","name":"zzz","display_name":"Zed Ward","is_me":true});
    let bridges = [
        (
            Source::GitLab,
            "reviews",
            vec![
                (
                    "gitlab:note:pay/api!118:902",
                    json!({"actor":dana(),"kind":"change.commented","subject_title":changes,
                        "refs":["jira:issue:PAY-42"]}),
                ),
                (
                    "gitlab:note:pay/api!118:903",
                    json!({"actor":me,"body":"Sure, looking now"}),
                ),
                (
                    "gitlab:note:pay/api!118:905",
                    json!({"actor":dana(),"kind":"change.approved"}),
                ),
                (
                    "gitlab:version:pay/api!118:12",
                    json!({"actor":null,"title":"New commits","subject_title":changes,
                        "subject":"gitlab:mr:pay/api!118"}),
                ),
            ],
        ),
        (
            Source::GitLab,
            "mine",
            vec![
                (
                    "gitlab:state:pay/api!121:merged",
                    json!({"actor":dana(),"title":"Merged",
                        "subject_title":"!121 Remove the old retry flag"}),
                ),
                (
                    "gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z",
                    json!({"title":"Pipeline failed: lint, test_proration",
                        "subject_title":"Pipeline #77 of !120 Billing: move to minor units",
                        "refs":["gitlab:mr:pay/api!120",
                            "gitlab:commit:pay/api@c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018"]}),
                ),
            ],
        ),
        (
            Source::Slack,
            "channel:C0PAY00001",
            vec![(
                "slack:msg:C0PAY00001:1797328750.000300",
                json!({"actor":{"id":"U0DANA0001","name":"dana"},
                    "subject_title":"#pay-team: Who takes the release?"}),
            )],
        ),
        (
            Source::Jira,
            "watching",
            vec![(
                "jira:changelog:CHK-311:40280",
                json!({"actor":{"id":"557058:priya","name":"Priya Nair"},
                    "title":"In Progress → In Review",
                    "subject_title":"CHK-311 3DS challenge times out under load"}),
            )],
        ),
        (
            Source::Sentry,
            "project:payments-api",
            vec![(
                "sentry:activity:4002:9004",
                json!({"title":"Regressed in api@1.4.2","subject":"sentry:issue:4002",
                    "subject_title":"PAYMENTS-API-0F KeyError: 'amount'"}),
            )],
        ),
    ];
    for (source, scope, expected) in bridges {
        let s = received(scope, &scan(source, scope));
        for role in ["Sort", "Hat"] {
            let told = told(&s, role);
            for (key, parts) in &expected {
                let row = row(&s, &told, key);
                assert_parts(row, parts.clone());
                // The rest is for the Lead. Here it would only cost time.
                assert_parts(row, json!({"context":null,"fields":null,"raw":null}));
            }
        }
    }
}

#[test]
fn a_lead_and_a_subagent_get_a_remark_with_its_place_and_what_came_before_it() {
    let gitlab = received("reviews", &scan(Source::GitLab, "reviews"));
    let jira = received("assigned", &scan(Source::Jira, "assigned"));
    let sentry = received("assigned", &scan(Source::Sentry, "assigned"));
    let slack = received(
        "channel:C0PAY00001",
        &scan(Source::Slack, "channel:C0PAY00001"),
    );
    for role in ["Lead", "Subagent"] {
        let all = told(&gitlab, role);
        let remark = row(&gitlab, &all, "gitlab:note:pay/api!118:908");
        assert_parts(
            remark,
            json!({
                "ref":"gitlab:note:pay/api!118:908","kind":"change.commented",
                "subject":"gitlab:mr:pay/api!118","body":"nit: call it `budget`","actor":dana(),
                "occurred_at":"2026-12-15T09:56:00Z","context":null,
                "url":"https://gitlab.example.com/pay/api/-/merge_requests/118#note_908",
                "location":{"label":"pay/api","ref":"gitlab:project:pay/api"}
            }),
        );
        assert_parts(
            &remark["fields"],
            json!({"path":"src/client.rs","line":118,"resolved":false,"source_branch":"retry-budget",
                "head_sha":"a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e","reviewers":["zzz"]}),
        );

        // One comment at a time, as they wake the Lead.
        let alone = |s: &State, key: &str| {
            let mut s = s.clone();
            s.events.retain(|e| e.data.key == key);
            let all = told(&s, role);
            row(&s, &all, key)["context"].clone()
        };
        assert_eq!(
            alone(&gitlab, "gitlab:note:pay/api!118:903"),
            json!([{"ref":"gitlab:note:pay/api!118:902","actor":dana(),
                "occurred_at":"2026-12-15T09:52:00Z",
                "text":"@zzz can you look at PAY-42 before the release?"}])
        );
        let texts = |context: Value| -> Vec<[String; 2]> {
            let entries = context.as_array().unwrap().iter();
            entries
                .map(|c| [&c["actor"]["name"], &c["text"]].map(|v| v.as_str().unwrap().to_owned()))
                .collect()
        };
        assert_eq!(
            texts(alone(&jira, "jira:comment:PAY-42:10288")),
            [
                ["Dana Kim", "Partial refunds round half up."],
                ["Dana Kim", "Finance confirmed half to even."],
                [
                    "Dana Kim",
                    "@Zed Ward can you check the rounding in the MR?"
                ],
            ]
        );
        assert_eq!(
            texts(alone(&sentry, "sentry:comment:4002:9005")),
            [["dana", "Seen once, watching"]]
        );
        assert_eq!(
            texts(alone(&slack, "slack:msg:C0PAY00001:1797328750.000300")),
            [
                ["sam", "Who takes the release?"],
                ["zzz", "I can, after lunch"],
            ]
        );
    }
}

/// The coordinator with a real bridge that has these settings and reads what came since 09:50.
fn start<B: Bridge>(
    dir: &std::path::Path,
    rt: &Runtime,
    bridge: B,
    values: Value,
    secrets: Value,
) -> (Engine, Receiver<Update>, armageddon_bridge::sdk::Running) {
    let (mut app, rx, env) = engine(dir);
    let time = |text: &str| p::Timestamp::parse(text).unwrap();
    let bridge = Sdk::new(bridge, env).clock(FakeClock::manual_at(time("2026-12-15T10:00:00Z")));
    let server = rt.block_on(bridge.start()).unwrap();
    let settings = |s: &State| s.connections[0].wire.as_ref().unwrap().settings.clone();
    pump(&mut app, &rx, |s| settings(s).is_some());
    let (id, revision) = (
        app.state.connections[0].id,
        app.state.connections[0].revision,
    );
    let put = json!({"base_revision":settings(&app.state).unwrap().revision,
        "values":values,"secrets":secrets});
    app.configure(id, revision, serde_json::from_value(put).unwrap());
    pump(&mut app, &rx, |s| !s.connections[0].scopes.is_empty());
    assert!(app.change(|s| {
        let c = &mut s.connections[0];
        let from = time("2026-12-15T09:50:00Z");
        let scopes = c.scopes.iter().map(|scope| (scope.clone(), from));
        c.wire.as_mut().unwrap().complete.extend(scopes);
        Ok(())
    }));
    (app, rx, server)
}
/// Links the event with this key to the workstream, once the bridge has found it.
fn linked(app: &mut Engine, rx: &Receiver<Update>, key: &str) -> Id {
    pump(app, rx, |s| s.events.iter().any(|e| e.data.key == key));
    let mut event = 0;
    assert!(app.change(|s| {
        let stream = s.streams[0].id;
        let e = s.events.iter_mut().find(|e| e.data.key == key).unwrap();
        e.links = vec![stream];
        event = e.id;
        Ok(())
    }));
    event
}

/// The real bridge for GitLab, asked for the discussion of a merge request.
#[test]
fn an_answer_says_who_wrote_each_comment_on_which_line() {
    const REMARK: &str = "gitlab:note:pay/api!118:908";
    const QUESTION: &str = "gitlab:note:pay/api!118:902";
    let dir = tempfile::tempdir().unwrap();
    let rt = runtime().unwrap();
    let url = rt.block_on(gitlab::fake_gitlab(Default::default()));
    let (mut app, rx, server) = start(
        dir.path(),
        &rt,
        gitlab_bridge::GitLabBridge::new(),
        json!({"base_url":url,"projects":["pay/api"],"request_budget_per_min":600}),
        json!({"token":"test-gitlab-token"}),
    );
    for (role, about) in [("Lead", REMARK), ("Subagent", QUESTION)] {
        let event = linked(&mut app, &rx, about);
        let task = answers::ask(&mut app, &rx, event, ("thread", ""), Some(role));
        let answer = answers::answer(&app.state, &task);
        let rows = answer["events"].as_array().unwrap();
        let find = |key: &str| rows.iter().find(|r| r["ref"] == key).unwrap();
        let remark = find(REMARK);
        assert_parts(
            remark,
            json!({"actor":dana(),"body":"nit: call it `budget`",
                "subject_title":"!118 Retry budget for the payment client"}),
        );
        assert_parts(
            &remark["fields"],
            json!({"path":"src/client.rs","line":118,"resolved":false}),
        );
        // Which comment the reply belongs to. Its text is not repeated.
        let reply = find("gitlab:note:pay/api!118:903");
        assert_eq!(reply["context"], json!([{"ref":QUESTION}]));
        assert_eq!(reply["actor"]["is_me"], true);
        // The events were already in the workspace, and most of them came later than this one.
        let times: Vec<_> = rows.iter().map(|r| r["at"].as_i64().unwrap()).collect();
        assert!(times.is_sorted(), "{times:?}");
    }
    rt.block_on(server.stop(Duration::from_millis(100)));
}

/// How the chat begins an answer of the real bridges.
#[test]
fn the_chat_says_what_a_search_found_and_a_discussion_is_about_only_once() {
    let rt = runtime().unwrap();
    let begin = |app: &mut Engine, rx: &Receiver<Update>, event, read| {
        let task = answers::ask(app, rx, event, read, Some("Lead"));
        crate::event::digest(&app.state.input(&task).answers[0].text)
    };

    let dir = tempfile::tempdir().unwrap();
    let url = rt.block_on(splunk::fake_splunk(Default::default()));
    let (mut app, rx, server) = start(
        dir.path(),
        &rt,
        splunk_bridge::SplunkBridge::new(),
        json!({"base_url":url,"queries":[{"name":"gw-errors","query":splunk::GW_ERRORS}]}),
        json!({"token":splunk::SPLUNK_TOKEN}),
    );
    pump(&mut app, &rx, |s| !s.events.is_empty());
    let line = app.state.events[0].data.key.clone();
    let event = linked(&mut app, &rx, &line);
    let lines = [
        r#"{"level":"ERROR","msg":"too early"}"#,
        r#"{"level":"ERROR","msg":"kvserver timeout"}"#,
        r#"{"level":"ERROR","msg":"withdrawal stuck","source":"gw/src/withdrawals.rs:130"}"#,
        r#"{"level":"ERROR","msg":"node proxy 502"}"#,
    ];
    let found = begin(&mut app, &rx, event, ("search", splunk::GW_ERRORS));
    assert_eq!(found, lines.join("\n"));
    rt.block_on(server.stop(Duration::from_millis(100)));

    let dir = tempfile::tempdir().unwrap();
    let url = rt.block_on(sentry::fake_sentry(Default::default()));
    let (mut app, rx, server) = start(
        dir.path(),
        &rt,
        sentry_bridge::SentryBridge::new(),
        json!({"base_url":url,"organization":"acme","projects":["payments-api"],
            "request_budget_per_min":600}),
        json!({"token":sentry::SENTRY_TOKEN}),
    );
    let event = linked(&mut app, &rx, "sentry:activity:4002:9004");
    let discussion = begin(&mut app, &rx, event, ("thread", ""));
    let lines: Vec<_> = discussion.lines().collect();
    assert_eq!(
        lines,
        [
            "PAYMENTS-API-0F KeyError: 'amount'",
            "Dana Kim  ·  Seen once, watching",
            "You  ·  Resolved",
            "Dana Kim  ·  Assigned to zward",
            "Regressed in api@1.4.2",
            "… 1 more",
        ]
    );
    let found = begin(&mut app, &rx, event, ("search", "TimeoutError"));
    assert_eq!(found, "PAYMENTS-API-1A TimeoutError: read timed out");
    rt.block_on(server.stop(Duration::from_millis(100)));
}

/// The card on which the person decides about something that happened to an item.
#[test]
fn a_card_names_the_item_that_a_short_title_leaves_out() {
    let mut s = received("mine", &scan(Source::GitLab, "mine"));
    let stream = s.streams[0].id;
    let merged = "gitlab:state:pay/api!121:merged";
    let event = s.events.iter().find(|e| e.data.key == merged).unwrap().id;
    let read = Action {
        kind: "object".into(),
        event,
        ..Default::default()
    };
    s.suggest_action(stream, read, true, true).unwrap();
    let target = &s.proposals.last().unwrap().target;
    for part in ["Merged", "!121 Remove the old retry flag"] {
        assert!(target.contains(part), "{target}");
    }
}

#[test]
fn the_sorting_hat_knows_the_items_of_each_workstream() {
    let mut s = received("mine", &scan(Source::GitLab, "mine"));
    for name in ["Empty", "Old"] {
        let (name, first) = (name.into(), String::new());
        s.command(Command::Create {
            name,
            first,
            group: String::new(),
        })
        .unwrap();
    }
    let archived = s.streams.last_mut().unwrap();
    archived.archived = true;
    let old = archived.id;
    s.events[0].links.push(old);
    let mut merge = s.events[0].clone();
    merge.id = s.id();
    merge.links.clear();
    merge.data.target["v1"]["subject"] = json!("gitlab:mr:pay/api!999");
    s.events.push(merge);
    for role in ["Sort", "Hat"] {
        let told = told(&s, role);
        let streams = told["streams"].as_array().unwrap();
        assert_eq!(streams.len(), 2, "{streams:#?}");
        assert_eq!(
            streams[0]["items"],
            json!([
                {"title":"Pipeline #77 of !120 Billing: move to minor units",
                    "ref":"gitlab:pipeline:pay/api#77","refs":["gitlab:mr:pay/api!120",
                    "gitlab:commit:pay/api@c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018"]},
                {"title":"!121 Remove the old retry flag","ref":"gitlab:mr:pay/api!121"},
                {"title":"!120 Billing: move to minor units","ref":"gitlab:mr:pay/api!120",
                    "refs":["jira:issue:PAY-7"]},
            ])
        );
        assert!(streams[1].get("items").is_none());
    }
    // A Lead has its own workstream only, and its events in full.
    assert!(told(&s, "Lead")["streams"][0].get("items").is_none());
}

/// The events of the real bridges with these keys, as if all came from one, and as many messages
/// in a channel after them.
fn busy(keys: &[&str], messages: usize) -> Vec<Value> {
    let found = [
        (Source::Jira, "assigned"),
        (Source::GitLab, "reviews"),
        (Source::GitLab, "mine"),
    ]
    .map(|(source, scope)| scan(source, scope))
    .concat();
    let find = |key: &&str| found.iter().find(|e| e["id"] == **key).unwrap().clone();
    let message = |n: usize| {
        let id = format!("slack:msg:C0PAY00001:17973288{n:02}.000100");
        json!({"id":id,"kind":"message.channel","subject":id,"text":format!("message {n}"),
            "subject_title":format!("#pay-team: message {n}"),"occurred_at":"2026-12-15T09:58:00Z"})
    };
    let mut events: Vec<_> = keys
        .iter()
        .map(find)
        .chain((0..messages).map(message))
        .collect();
    for e in &mut events {
        e["scope"] = json!("room");
    }
    events
}
/// The items of the first workstream when only the last of these events is new.
fn items_for_the_last(events: &[Value], role: &str) -> Vec<String> {
    let mut s = received("room", events);
    let new = s.events.last_mut().unwrap();
    new.links.clear();
    let id = new.id;
    let told = told_of(&s, role, vec![id]);
    assert_eq!(told["events"].as_array().unwrap().len(), 1);
    let items = told["streams"][0]["items"].as_array().unwrap().iter();
    items
        .map(|item| item["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn the_sorting_hat_sees_what_a_new_event_is_about_in_a_busy_workstream() {
    const TICKET: &str = "jira:issue:PAY-42";
    const CHANGE: &str = "gitlab:mr:pay/api!118"; // names the ticket
    let [on_ticket, on_change] = ["jira:comment:PAY-42:10260", "gitlab:note:pay/api!118:902"];
    let more_on_ticket = "jira:comment:PAY-42:10288";
    let then = |mut events: Vec<Value>, key: &str| {
        events.extend(busy(&[key], 0));
        events
    };
    for role in ["Sort", "Hat"] {
        // The ticket itself, then what names it, then the latest messages.
        let items = items_for_the_last(
            &then(busy(&[on_ticket, on_change], 12), more_on_ticket),
            role,
        );
        assert_eq!(items[..2], [TICKET, CHANGE]);
        assert_eq!(items.len(), 8);
        assert!(
            items[2].contains("1797328811") && items[7].contains("1797328806"),
            "{items:?}"
        );
        // Only the merge request for it has been there so far, or only the ticket that it names.
        let items = items_for_the_last(&then(busy(&[on_change], 12), more_on_ticket), role);
        assert_eq!(items[0], CHANGE);
        let items = items_for_the_last(&then(busy(&[on_ticket], 12), on_change), role);
        assert_eq!(items[0], TICKET);
    }
}

/// Each run of a pipeline is an item that names its merge request.
#[test]
fn many_pipelines_do_not_hide_their_merge_request() {
    let [change, pipeline] = [
        "gitlab:mr:pay/api!120",
        "gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z",
    ];
    let mut events = busy(&[change], 0);
    let run = &busy(&[pipeline], 0)[0];
    for n in 80..90 {
        let mut run = run.clone();
        run["id"] = json!(format!("gitlab:pipeline:pay/api#{n}:2026-12-15T09:58:30Z"));
        run["subject"] = json!(format!("gitlab:pipeline:pay/api#{n}"));
        events.push(run);
    }
    let items = items_for_the_last(&events, "Sort");
    assert_eq!(items[..2], [change, "gitlab:pipeline:pay/api#88"]);
}

/// Nothing is linked to a new workstream yet. What the person wrote says what belongs there.
#[test]
fn the_sorting_hat_knows_what_a_workstream_was_started_for() {
    let mut s = received("mine", &scan(Source::GitLab, "mine"));
    for (name, first) in [
        (
            "Refunds",
            "PAY-42 is off by a cent.\nIt may be the rounding.",
        ),
        ("Quiet", ""),
        ("Long", &"Budget ".repeat(1000)),
    ] {
        let (name, first) = (name.into(), first.into());
        s.command(Command::Create {
            name,
            first,
            group: String::new(),
        })
        .unwrap();
    }
    let [first, refunds, quiet, _] = [0, 1, 2, 3].map(|n| s.streams[n].id);
    // Neither a later message nor one that the person didn't write.
    s.message(refunds, "You", "Any news?".into(), vec![], None);
    s.message(quiet, "Wake", "New events".into(), vec![], None);
    s.message(quiet, "You", "Thanks".into(), vec![], None);
    for role in ["Sort", "Hat"] {
        let told = told(&s, role);
        let streams = told["streams"].as_array().unwrap();
        assert_eq!(
            streams[1],
            json!({"id":refunds,"name":"Refunds",
                "about":"PAY-42 is off by a cent. It may be the rounding."})
        );
        assert_eq!(streams[2], json!({"id":quiet,"name":"Quiet"}));
        let long = streams[3]["about"].as_str().unwrap();
        assert!(
            long.starts_with("Budget Budget") && long.len() < 210,
            "{long}"
        );
        assert_eq!(streams[0]["id"], first);
        assert!(streams[0].get("about").is_none());
    }
}

#[test]
fn every_workstream_shows_its_latest_item_before_others_show_more() {
    let event = |n: usize| {
        json!({"id":format!("echo:note:{n}"),"kind":"change.commented","scope":"room",
            "subject":format!("echo:mr:{n}"),"subject_title":format!("!{n} {}", "Budget ".repeat(8)),
            "refs":[format!("echo:issue:{n}")],"occurred_at":"2026-12-15T09:52:00Z","text":"Done"})
    };
    let events: Vec<_> = (0..500).map(event).collect();
    let mut s = received("room", &events);
    for n in 1..250 {
        let (name, first) = (format!("Stream {n}"), String::new());
        s.command(Command::Create {
            name,
            first,
            group: String::new(),
        })
        .unwrap();
    }
    let ids: Vec<_> = s.streams.iter().map(|w| w.id).collect();
    for (n, e) in s.events.iter_mut().enumerate() {
        // Two items for each one, and twelve more for the first.
        e.links = vec![ids[if n < 12 { 0 } else { n % 250 }]];
    }
    let new = s.id();
    let mut e = s.events[0].clone();
    (e.id, e.links) = (new, vec![]);
    e.data.target["v1"]["subject"] = json!("echo:mr:new");
    e.data.target["v1"]["refs"] = json!([]);
    s.events.push(e);
    let told = told_of(&s, "Sort", vec![new]);
    let streams = told["streams"].as_array().unwrap();
    assert_eq!(streams.len(), 250);
    let mut size = 0;
    for (n, stream) in streams.iter().enumerate() {
        let items = stream["items"].as_array().unwrap();
        assert_eq!(items[0]["ref"], format!("echo:mr:{}", 250 + n));
        assert!((1..=8).contains(&items.len()));
        size += stream["items"].to_string().len();
    }
    assert!((40 * 1024..50 * 1024).contains(&size), "{size}");

    // What the new event names comes before that, even in a workstream that was quiet for long.
    let v1 = &mut s.events.last_mut().unwrap().data.target["v1"];
    v1["refs"] = json!(
        (3..9)
            .map(|n| format!("echo:issue:{n}"))
            .collect::<Vec<_>>()
    );
    let told = told_of(&s, "Sort", vec![new]);
    let items = told["streams"][0]["items"].as_array().unwrap().iter();
    let refs: Vec<_> = items.map(|item| item["ref"].as_str().unwrap()).collect();
    let named: Vec<_> = (3..9).rev().map(|n| format!("echo:mr:{n}")).collect();
    assert_eq!(refs[..6], named);
}

/// A suggested workstream has events, but no links yet.
#[test]
fn the_sorting_hat_sees_what_a_new_event_is_about_in_a_suggestion() {
    let mut events = busy(&["jira:comment:PAY-42:10260"], 5);
    events.extend(busy(&["jira:comment:PAY-42:10288"], 0));
    let mut s = received("room", &events);
    for e in &mut s.events {
        e.links.clear();
    }
    let ids: Vec<_> = s.events.iter().map(|e| e.id).collect();
    let (new, suggested) = ids.split_last().unwrap();
    s.proposals.push(Proposal {
        id: 900,
        change: Change::Create,
        body: "Refunds".into(),
        events: suggested.to_vec(),
        ..Default::default()
    });
    let told = told_of(&s, "Sort", vec![*new]);
    let snippets = &told["pending_streams"][0]["snippets"];
    let snippets: Vec<_> = snippets
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert_eq!(snippets.len(), 3);
    assert!(
        snippets[0].contains("PAY-42 Refund rounding"),
        "{snippets:?}"
    );
    assert!(snippets[1].contains("message 4"), "{snippets:?}");
}
