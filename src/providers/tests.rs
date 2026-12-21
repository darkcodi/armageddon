//! Offline provider contracts. Build real requests and intercept before transport.
use super::*;
use reqwest::blocking::Request;
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, atomic::Ordering},
};

const TOKEN: &str = "synthetic-test-token";
const WHEN: &str = "2026-10-17T09:45:00Z";
fn scan_time() -> Time {
    timestamp(WHEN).unwrap() + 1
}
fn config(source: Source, scopes: &[&str]) -> Connection {
    let mut c = Connection {
        source,
        address: match source {
            Source::Sentry => "https://example.test/team",
            Source::Slack => "https://slack.com",
            _ => "https://example.test",
        }
        .into(),
        username: "user@example.test".into(),
        scopes: scopes.iter().map(|s| s.to_string()).collect(),
        enabled: true,
        interval: 5,
        ..Default::default()
    };
    c.prepare_scans(
        if source == Source::Slack {
            13
        } else {
            scan_time()
        },
        false,
    );
    c
}
fn api(c: &Connection) -> Api<'_> {
    let mut api = Api::new(c, TOKEN, None).unwrap();
    api.http.mock = Some(Box::new(|_| panic!("unexpected request")));
    api
}
fn reply(data: Value) -> Result<Reply, Failure> {
    Ok(Reply {
        headers: Default::default(),
        data,
    })
}
fn action(kind: &str, body: &str) -> Action {
    Action {
        kind: kind.into(),
        body: body.into(),
        ..Default::default()
    }
}
fn body(request: &Request) -> Value {
    serde_json::from_slice(request.body().unwrap().as_bytes().unwrap()).unwrap()
}

fn mr() -> Value {
    json!({"iid":4,"project_id":20,"title":"Shipping",
        "web_url":"https://example.test/group/sub/project/-/merge_requests/4","references":{"full":"group/sub/project!4"},
        "updated_at":WHEN,"state":"opened","sha":"abc","user_notes_count":2})
}
fn gitlab_api(c: &Connection) -> Api<'_> {
    let mut api = api(c);
    api.http.mock = Some(Box::new(|r| {
        assert_eq!(r.headers()["private-token"], TOKEN);
        assert_eq!(r.method(), Method::GET);
        match r.url().path() {
            "/api/v4/user" => reply(json!({"id":123})),
            "/api/v4/merge_requests" => reply(json!([])),
            "/api/v4/projects/group%2Fsub%2Fproject/merge_requests" => reply(json!([mr()])),
            "/api/v4/projects/20/merge_requests/4/notes" => reply(json!([
                {"id":70,"author":{"id":123,"username":"sam"},"body":"same text","updated_at":WHEN},
                {"id":71,"author":{"id":124,"username":"pat"},"body":"same text","updated_at":WHEN}
            ])),
            "/api/v4/projects/20/merge_requests/4/discussions" => {
                reply(json!([{"notes":[{"body":"Thread context"}]}]))
            }
            other => panic!("Unexpected path {other}"),
        }
    }));
    api
}

#[test]
fn gitlab_scopes_preserve_repeated_reports_and_replay_keys() {
    let c = config(Source::GitLab, &["group/sub/project"]);
    let mut api = gitlab_api(&c);
    let scan = api.scan(scan_time()).unwrap();
    assert_eq!(scan.account, "123");
    assert_eq!(scan.coverage.len(), 3);
    assert!(scan.coverage.iter().all(|r| r.error.is_none()));
    assert_eq!(scan.deliveries.len(), 2);
    let first = &scan.deliveries[0];
    assert_eq!(first.target["own"], true);
    assert_eq!(scan.deliveries[1].target["own"], false);
    assert_ne!(first.key, scan.deliveries[1].key);
    assert_eq!(api.scan(scan_time()).unwrap().deliveries[0].key, first.key);
    assert!(
        api.context(first, &action("thread", ""))
            .unwrap()
            .contains("Thread context")
    );
}

#[test]
fn gitlab_stale_target_never_submitted_and_lost_acknowledgment_is_unknown() {
    let c = config(Source::GitLab, &["group/sub/project"]);
    let mut api = gitlab_api(&c);
    let event = api.scan(scan_time()).unwrap().deliveries.remove(1);
    let comment = action("change.comment", "Reviewed reply");
    api.http.mock = Some(Box::new(|r| {
        assert_eq!(r.method(), Method::GET);
        let mut current = mr();
        current["sha"] = json!("def");
        reply(current)
    }));
    assert!(
        api.dispatch(&event, &comment)
            .unwrap_err()
            .contains("changed")
    );
    let writes = Rc::new(Cell::new(0));
    let count = writes.clone();
    api.http.mock = Some(Box::new(move |r| {
        if r.method() == Method::GET {
            if r.url().path().ends_with("/notes/71") {
                return reply(json!({"id":71,"updated_at":WHEN}));
            }
            return reply(mr());
        }
        count.set(count.get() + 1);
        assert_eq!(r.url().path(), "/api/v4/projects/20/merge_requests/4/notes");
        assert_eq!(body(&r), json!({"body":"Reviewed reply"}));
        Err(Failure::Unconfirmed("Timed out".into()))
    }));
    assert!(
        api.dispatch(&event, &comment)
            .unwrap_err()
            .starts_with("Unknown:")
    );
    assert_eq!(writes.get(), 1);
    api.http.mock = Some(Box::new(|r| {
        if r.method() == Method::GET {
            if r.url().path().ends_with("/notes/71") {
                return reply(json!({"id":71,"updated_at":WHEN}));
            }
            return reply(mr());
        }
        assert_eq!(
            r.url().path(),
            "/api/v4/projects/20/merge_requests/4/approve"
        );
        assert_eq!(body(&r), json!({"sha":"abc"}));
        reply(json!({"approved":true}))
    }));
    api.dispatch(&event, &action("change.approve", "approve"))
        .unwrap();
}

#[test]
fn cancel_between_check_and_submission() {
    let c = config(Source::GitLab, &["group/sub/project"]);
    let event = gitlab_api(&c)
        .scan(scan_time())
        .unwrap()
        .deliveries
        .remove(1);
    let flag = Arc::new(AtomicBool::new(false));
    let mut api = Api::new(&c, TOKEN, Some(&flag)).unwrap();
    let cancelled = flag.clone();
    api.http.mock = Some(Box::new(move |r| {
        assert_eq!(r.method(), Method::GET);
        cancelled.store(true, Ordering::Release);
        reply(mr())
    }));
    assert!(
        api.dispatch(&event, &action("change.comment", "Hello"))
            .unwrap_err()
            .contains("cancelled")
    );
}

#[test]
fn slack_targets_the_parent_but_reacts_to_the_specific_message() {
    let c = config(Source::Slack, &["C01234567"]);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        assert_eq!(r.headers()["authorization"], format!("Bearer {TOKEN}"));
        match r.url().path() {
            "/api/auth.test" => reply(
                json!({"ok":true,"team_id":"T001","user_id":"U001","url":"https://team.slack.com/"}),
            ),
            "/api/conversations.history" | "/api/conversations.replies" => {
                reply(json!({"ok":true,"messages":[
                    {"thread_ts":"10.100000","ts":"12.200000","text":"<@U001> question","user":"U002"}
                ]}))
            }
            "/api/chat.postMessage" => {
                assert_eq!(
                    body(&r),
                    json!({"channel":"C01234567","thread_ts":"10.100000","text":"Exact reply","unfurl_links":false,"unfurl_media":false})
                );
                reply(json!({"ok":true,"ts":"13.100001"}))
            }
            "/api/reactions.add" => {
                assert_eq!(
                    body(&r),
                    json!({"channel":"C01234567","timestamp":"12.200000","name":"eyes"})
                );
                reply(json!({"ok":true}))
            }
            _ => panic!(),
        }
    }));
    let mut scan = api.scan(13).unwrap();
    assert_eq!(scan.account, "T001/U001");
    let e = scan.deliveries.remove(0);
    assert!(e.urgent);
    api.dispatch(&e, &action("message.reply", "Exact reply"))
        .unwrap();
    api.dispatch(&e, &action("message.react", "eyes")).unwrap();
}

#[test]
fn jira_basic_auth_and_structured_comments() {
    let c = config(Source::Jira, &["PAY"]);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        assert!(
            r.headers()["authorization"]
                .to_str()
                .unwrap()
                .starts_with("Basic ")
        );
        let issue = json!({"key":"PAY-7","id":"807","fields":{"summary":"Problem","updated":"2026-10-17T09:45:00.000+0000","status":{"name":"Open","id":"1"}}});
        match r.url().path() {
            "/rest/api/3/myself" => reply(json!({"accountId":"me"})),
            "/rest/api/3/search/jql" => reply(json!({"issues":[issue],"isLast":true})),
            "/rest/api/3/issue/807" => reply(issue),
            "/rest/api/3/issue/807/comment" => {
                let b = body(&r);
                assert_eq!(b["body"]["type"], "doc");
                assert_eq!(b["body"]["content"][1]["content"][0]["text"], "second");
                reply(json!({"id":"53"}))
            }
            _ => panic!(),
        }
    }));
    let scan = api.scan(scan_time()).unwrap();
    assert_eq!(scan.deliveries.len(), 1);
    assert_eq!(scan.coverage.len(), 3);
    api.dispatch(
        &scan.deliveries[0],
        &action("ticket.comment", "first\nsecond"),
    )
    .unwrap();
}

#[test]
fn sentry_follows_cursors_without_reusing_untrusted_urls() {
    let c = config(Source::Sentry, &["store"]);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        assert_eq!(r.url().host_str(), Some("example.test"));
        let issue = json!({"id":"43","lastSeen":WHEN,"shortId":"PAY-1","status":"unresolved","title":"Failure"});
        match r.url().path() {
            "/api/0/users/me/" => reply(json!({"id":"67"})),
            "/api/0/projects/team/store/" => reply(json!({"id":"5"})),
            "/api/0/organizations/team/issues/" => {
                if !r.url().query_pairs().any(|(k, _)| k == "project") {
                    return reply(json!([]));
                }
                if r.url()
                    .query_pairs()
                    .any(|(k, v)| k == "cursor" && v == "0:20:0")
                {
                    return reply(json!([issue]));
                }
                let mut response = reply(json!([]))?;
                response.headers.insert(
                    "link",
                    r#"<https://other.test/>; rel="next"; results="true"; cursor="0:20:0""#
                        .parse()
                        .unwrap(),
                );
                Ok(response)
            }
            "/api/0/organizations/team/issues/43/" => {
                if r.method() == Method::PUT {
                    assert_eq!(body(&r), json!({"status":"resolved"}));
                }
                reply(issue)
            }
            _ => panic!(),
        }
    }));
    let scan = api.scan(scan_time()).unwrap();
    assert_eq!(scan.deliveries.len(), 1);
    api.dispatch(
        &scan.deliveries[0],
        &action("ticket.transition", "resolved"),
    )
    .unwrap();
}

#[test]
fn splunk_watch_limits_and_read_only_query_enforcement() {
    let c = config(Source::Splunk, &["checkout=index=app status=500"]);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| match r.url().path() {
        "/services/authentication/current-context" => {
            reply(json!({"entry":[{"content":{"username":"reader"}}]}))
        }
        "/services/search/jobs" => {
            let form = url::form_urlencoded::parse(r.body().unwrap().as_bytes().unwrap())
                .collect::<Vec<_>>();
            assert!(
                form.iter()
                    .any(|(k, v)| k == "search" && v == "search index=app status=500")
            );
            assert!(
                form.iter()
                    .any(|(k, v)| k == "earliest_time" && v == &(scan_time() - 86400).to_string())
            );
            reply(
                json!({"results":[{"_time":WHEN,"_raw":"one record","_bkt":"10","_cd":"1:20","index":"app","host":"web01","source":"app.log","sourcetype":"payments"}]}),
            )
        }
        _ => panic!(),
    }));
    let scan = api.scan(scan_time()).unwrap();
    let e = &scan.deliveries[0];
    assert_eq!(e.body, "one record");
    assert_eq!(e.target["index"], "app");
    assert_eq!(e.target["host"], "web01");
    assert_eq!(e.target["source"], "app.log");
    assert_eq!(e.target["sourcetype"], "payments");
    assert!(capabilities(Source::Splunk).0.is_empty());
    api.http.mock = Some(Box::new(|_| panic!("unsafe SPL reached transport")));
    for spl in [
        "index=x | outputlookup bad",
        "index=* |stats count | sendemail x",
        "index=x [|delete]",
        "index=x `macro`",
        "index=x earliest=-1y",
        "index=x | map search=hidden",
    ] {
        assert!(api.context(e, &action("search", spl)).is_err());
    }
}

#[test]
fn refuses_invalid_origin_identity_and_incomplete_pages() {
    let mut c = config(Source::Slack, &["C01234567"]);
    for addr in [
        "http://slack.com",
        "https://slack.com.example.test",
        "https://user:token@slack.com/",
    ] {
        c.address = addr.into();
        assert!(Api::new(&c, TOKEN, None).is_err());
    }
    let mut c = config(Source::GitLab, &[]);
    c.account = "42".into();
    assert!(gitlab_api(&c).scan(scan_time()).is_err());
    c.account = "123".into();
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        if r.url().path().ends_with("/user") {
            return reply(json!({"id":123}));
        }
        if r.url().query_pairs().any(|(k, v)| k == "page" && v == "2") {
            return Err(Failure::Refused("Rate limited".into()));
        }
        let mut event = mr();
        event["user_notes_count"] = json!(0);
        let mut response = reply(json!([event]))?;
        response.headers.insert("x-next-page", "2".parse().unwrap());
        Ok(response)
    }));
    let scan = api.scan(scan_time()).unwrap();
    assert_eq!(scan.deliveries.len(), 1);
    assert!(
        scan.coverage
            .iter()
            .all(|r| r.error.as_deref() == Some("Rate limited"))
    );
}

#[test]
fn gitlab_note_edit_blocks_submission_and_context_prunes_private_metadata() {
    let c = config(Source::GitLab, &["group/sub/project"]);
    let mut api = gitlab_api(&c);
    let event = api.scan(scan_time()).unwrap().deliveries.remove(1);
    api.http.mock = Some(Box::new(|r| {
        assert_eq!(r.method(), Method::GET);
        match r.url().path() {
            "/api/v4/projects/20/merge_requests/4" => reply(mr()),
            "/api/v4/projects/20/merge_requests/4/notes/71" => {
                reply(json!({"id":71,"updated_at":"2026-10-17T10:10:00Z"}))
            }
            "/api/v4/projects/20/merge_requests/4/discussions" => reply(
                json!([{"body":TOKEN,"author":{"name":"Sam","email":"private@example.test"}}]),
            ),
            _ => panic!(),
        }
    }));
    assert!(
        api.dispatch(&event, &action("change.comment", "reply"))
            .unwrap_err()
            .contains("changed")
    );
    let context = api.context(&event, &action("thread", "")).unwrap();
    assert!(context.contains("Sam"));
    assert!(!context.contains("private@example.test"));
    assert!(!context.contains(TOKEN));
}

#[test]
fn saturated_splunk_watch_recovers_all_rows_and_does_not_rescan_healthy_neighbors() {
    let mut c = config(Source::Splunk, &["burst=index=burst", "quiet=index=quiet"]);
    let end = scan_time();
    let start = end - 86400;
    let mut delivered = std::collections::HashSet::new();
    for (attempt, (from, to)) in [(start, end), (start, start + 43200), (start + 43200, end)]
        .into_iter()
        .enumerate()
    {
        let mut api = api(&c);
        api.http.mock = Some(Box::new(move |r| {
            if r.url().path().ends_with("current-context") {
                return reply(json!({"entry":[{"content":{"username":"reader"}}]}));
            }
            let body = r.body().unwrap().as_bytes().unwrap();
            let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(body).collect();
            if form["search"].contains("quiet") {
                assert_eq!(attempt, 0);
                return reply(json!({"results":[]}));
            }
            assert_eq!(form["earliest_time"], from.to_string());
            assert_eq!(form["latest_time"], to.to_string());
            let results: Vec<_> = (0..800)
                .filter(|i| (from..to).contains(&(start + i * 108)))
                .take(501)
                .map(
                    |i| json!({"_time":iso(start+i*108).unwrap(),"_bkt":"42", "_cd":i.to_string()}),
                )
                .collect();
            reply(json!({"results":results}))
        }));
        let scan = api.scan(end).unwrap();
        assert_eq!(scan.coverage.len(), if attempt == 0 { 2 } else { 1 });
        assert_eq!(scan.coverage[0].partial, attempt == 0);
        delivered.extend(scan.deliveries.into_iter().map(|d| d.key));
        c.record_scans(scan.coverage, end);
        assert_eq!(c.scan_due(end), attempt != 2);
        if attempt == 0 {
            assert!(c.watches["burst=index=burst"].covered.is_empty());
            c = serde_json::from_str(&serde_json::to_string(&c).unwrap()).unwrap();
        }
    }
    assert_eq!(delivered.len(), 800);
    assert_eq!(
        c.watches["burst=index=burst"].covered,
        [Window {
            from: start,
            to: end
        }]
    );
}

#[test]
fn slack_channel_pagination_retries_with_a_tighter_upper_bound_and_filters_boundary() {
    let mut c = config(Source::Slack, &["C12"]);
    for end in [12, 6] {
        let mut api = api(&c);
        api.http.mock = Some(Box::new(move |r| {
            if r.url().path().ends_with("auth.test") {
                return reply(json!({"ok":true,"team_id":"T1","user_id":"U1"}));
            }
            let args: std::collections::HashMap<_, _> = r.url().query_pairs().collect();
            assert_eq!(args["oldest"], "0");
            assert_eq!(args["latest"], end.to_string());
            reply(json!({"ok":true, "has_more":end==12, "messages":[
                {"ts":"5.9900","text":"in range"}, {"ts":"6.0000","text":"at boundary"}
            ]}))
        }));
        let scan = api.scan(12).unwrap();
        assert_eq!(scan.deliveries.len(), if end == 12 { 2 } else { 1 });
        assert_eq!(scan.coverage[0].partial, end == 12);
        c.record_scans(scan.coverage, 12);
    }
    assert_eq!(c.scan_windows(12), [("C12", Window { from: 6, to: 12 })]);
}

#[test]
fn size_limits_shrink_windows_but_rate_limits_wait_for_the_normal_interval() {
    let mut c = config(Source::GitLab, &[]);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        if r.url().path().ends_with("/user") {
            return reply(json!({"id":123}));
        }
        let args: std::collections::HashMap<_, _> = r.url().query_pairs().collect();
        assert_eq!(args["updated_before"], iso(scan_time()).unwrap());
        if args.contains_key("reviewer_id") {
            Err(Failure::Refused("Rate limited".into()))
        } else {
            Err(Failure::Unconfirmed(http::TOO_LARGE.into()))
        }
    }));
    let at = scan_time();
    let scan = api.scan(at).unwrap();
    c.record_scans(scan.coverage, at);
    assert_eq!(
        c.scan_windows(at),
        [(
            "@mine",
            Window {
                from: at - 86400,
                to: at - 43200
            }
        )]
    );
    assert!(c.scan_windows(at + 300).contains(&(
        "@review",
        Window {
            from: at - 86400,
            to: at
        }
    )));
}

#[test]
fn slack_search_reaches_a_split_window_beyond_five_newer_pages() {
    let mut c = config(Source::Slack, &[]);
    c.mentions = true;
    c.prepare_scans(80, false);
    let mut api = api(&c);
    api.http.mock = Some(Box::new(|r| {
        if r.url().path().ends_with("auth.test") {
            return reply(json!({"ok":true,"team_id":"T1","user_id":"U1"}));
        }
        let args: std::collections::HashMap<_, _> = r.url().query_pairs().collect();
        assert!(args["query"].contains("before:"));
        let page = args["page"].parse::<i64>().unwrap();
        reply(
            json!({"ok":true,"messages":{"paging":{"pages":10},"matches":[
                {"ts":format!("{}.100", 110 - 10*page),"text":"mention","channel":{"id":"C1"}}
            ]}}),
        )
    }));
    let scan = api.scan(40).unwrap();
    assert_eq!(
        scan.deliveries.iter().map(|d| d.at).collect::<Vec<_>>(),
        [10, 20, 30]
    );
    assert!(scan.coverage[0].error.is_none());
}

#[test]
fn later_gitlab_updates_do_not_hide_notes_from_an_earlier_split_window() {
    let mut c = config(Source::GitLab, &["group/sub/project"]);
    let end = scan_time();
    let from = end - 86400;
    c.record_scans(
        vec![Coverage {
            scope: "group/sub/project".into(),
            window: Some(Window {
                from,
                to: from + 43200,
            }),
            at: end,
            ..Default::default()
        }],
        end,
    );
    let mut api = api(&c);
    api.http.mock = Some(Box::new(move |r| match r.url().path() {
        "/api/v4/user" => reply(json!({"id":123})),
        "/api/v4/merge_requests" => reply(json!([])),
        "/api/v4/projects/group%2Fsub%2Fproject/merge_requests" => reply(json!([mr()])),
        "/api/v4/projects/20/merge_requests/4/notes" => reply(json!([
            {"id":70,"author":{"id":123},"body":"early note","updated_at":iso(from+1).unwrap()}
        ])),
        _ => panic!(),
    }));
    let scan = api.scan(end).unwrap();
    assert_eq!(scan.deliveries.len(), 2);
    assert_eq!(scan.deliveries[0].at, from + 1);
}

#[test]
fn slack_preflight_rejects_intervening_activity_or_incomplete_threads_before_write() {
    let c = config(Source::Slack, &["C1"]);
    let mut api = api(&c);
    let root = json!({"ts":"10.100000","user":"U2","text":"Question"});
    api.http.mock = Some(Box::new({
        let root = root.clone();
        move |r| {
            if r.url().path().ends_with("auth.test") {
                reply(json!({"ok":true,"team_id":"T","user_id":"U1"}))
            } else {
                reply(json!({"ok":true,"messages":[root]}))
            }
        }
    }));
    let e = api.scan(13).unwrap().deliveries.remove(0);
    for (messages, more, expected) in [
        (
            json!([root,{"ts":"10.100001","user":"U1"}]),
            false,
            "already replied",
        ),
        (
            json!([root,{"ts":"10.100001","user":"U3"}]),
            false,
            "thread changed",
        ),
        (
            json!([root,{"ts":"10.010000","user":"U3","edited":{"ts":"10.100001"}}]),
            false,
            "thread changed",
        ),
        (json!([]), false, "no longer exists"),
        (json!([root]), true, "incomplete"),
    ] {
        api.http.mock = Some(Box::new(move |r| {
            assert_eq!(r.method(), Method::GET);
            assert_eq!(r.url().path(), "/api/conversations.replies");
            reply(json!({"ok":true,"messages":messages,"has_more":more}))
        }));
        let err = api
            .dispatch(&e, &action("message.reply", "Investigating"))
            .unwrap_err();
        assert!(err.contains(expected), "{err}");
        assert_eq!(err.starts_with(OUTDATED), !more);
    }
}
