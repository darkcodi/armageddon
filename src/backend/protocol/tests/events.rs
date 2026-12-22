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
    let mut s = s.clone();
    let (stream, events) = (
        s.streams[0].id,
        s.events.iter_mut().map(|e| {
            e.pending = true;
            e.id
        }),
    );
    let events = events.collect();
    let sorting = matches!(role, "Sort" | "Hat");
    let stream = if sorting { 0 } else { stream };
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

/// The real bridge for GitLab, asked for the discussion of a merge request.
#[test]
fn an_answer_says_who_wrote_each_comment_on_which_line() {
    const REMARK: &str = "gitlab:note:pay/api!118:908";
    const QUESTION: &str = "gitlab:note:pay/api!118:902";
    let dir = tempfile::tempdir().unwrap();
    let (mut app, rx, env) = engine(dir.path());
    let rt = runtime().unwrap();
    let url = rt.block_on(gitlab::fake_gitlab(Default::default()));
    let time = |text: &str| p::Timestamp::parse(text).unwrap();
    let bridge = Sdk::new(gitlab_bridge::GitLabBridge::new(), env)
        .clock(FakeClock::manual_at(time("2026-12-15T10:00:00Z")));
    let server = rt.block_on(bridge.start()).unwrap();
    let settings = |s: &State| s.connections[0].wire.as_ref().unwrap().settings.clone();
    pump(&mut app, &rx, |s| settings(s).is_some());
    let (id, revision) = (
        app.state.connections[0].id,
        app.state.connections[0].revision,
    );
    let values = json!({"base_url":url,"projects":["pay/api"],"request_budget_per_min":600});
    let put = json!({"base_revision":settings(&app.state).unwrap().revision,
        "values":values,"secrets":{"token":"test-gitlab-token"}});
    app.configure(id, revision, serde_json::from_value(put).unwrap());
    pump(&mut app, &rx, |s| !s.connections[0].scopes.is_empty());
    assert!(app.change(|s| {
        let c = &mut s.connections[0];
        let from = time("2026-12-15T09:50:00Z");
        let scopes = c.scopes.iter().map(|scope| (scope.clone(), from));
        c.wire.as_mut().unwrap().complete.extend(scopes);
        Ok(())
    }));
    pump(&mut app, &rx, |s| {
        s.events.iter().any(|e| e.data.key == REMARK)
    });
    for (role, about) in [("Lead", REMARK), ("Subagent", QUESTION)] {
        let mut event = 0;
        assert!(app.change(|s| {
            let stream = s.streams[0].id;
            let e = s.events.iter_mut().find(|e| e.data.key == about).unwrap();
            e.links = vec![stream];
            event = e.id;
            Ok(())
        }));
        let task = answers::ask(&mut app, &rx, event, "thread", Some(role));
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
        s.command(Command::Create { name, first }).unwrap();
    }
    let archived = s.streams.last_mut().unwrap();
    archived.archived = true;
    let old = archived.id;
    s.events[0].links.push(old);
    let mut merge = s.events[0].clone();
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
        s.command(Command::Create { name, first }).unwrap();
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
        s.command(Command::Create { name, first }).unwrap();
    }
    let ids: Vec<_> = s.streams.iter().map(|w| w.id).collect();
    for (n, e) in s.events.iter_mut().enumerate() {
        // Two items for each one, and twelve more for the first.
        e.links = vec![ids[if n < 12 { 0 } else { n % 250 }]];
    }
    let told = told(&s, "Sort");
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
}
