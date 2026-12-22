use super::*;
use std::{fmt::Write as _, io::Read as _, os::unix::fs::PermissionsExt};

const CHANNEL: &str = "C0PAY00001";
const ME: (&str, &str) = ("U07ZED00001", "zed");
pub(super) const DANA: (&str, &str) = ("U0DANA0001", "dana");
pub(super) const SAM: (&str, &str) = ("U0SAM00001", "sam");

/// #pay-team, in the words of the connector's tools.
pub(super) struct Place {
    pub messages: Vec<Value>,
    pub writes: Vec<Value>,
    /// Holds the program that the bridge runs.
    dir: tempfile::TempDir,
}

/// A message ID that many seconds ago.
pub(super) fn ts(seconds: i64, n: u32) -> String {
    format!("{}.{n:06}", now() - seconds)
}
pub(super) fn post(ts: &str, by: (&str, &str), text: &str, root: Option<&str>) -> Value {
    json!({"ts": ts, "user": by.0, "name": by.1, "text": text, "root": root})
}
fn num(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .unwrap_or_default()
}
fn body(m: &Value) -> String {
    let mut text = format!("> {}\n", m["text"].as_str().unwrap());
    if let Some(reaction) = m["reaction"].as_str() {
        let _ = write!(text, ">\n> Reactions: {reaction} (1)\n");
    }
    text
}
fn from(m: &Value) -> String {
    let [name, user, ts] = ["name", "user", "ts"].map(|k| m[k].as_str().unwrap());
    format!("{name} <x@example.com> ({user})\nTime: 2026-01-02 10:00:00 PST\nMessage TS: {ts}\n")
}

impl Place {
    pub(super) fn new(messages: Vec<Value>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            messages,
            writes: vec![],
            dir: tempfile::tempdir().unwrap(),
        }))
    }

    fn tool(&mut self, tool: &str, i: &Value) -> Option<Value> {
        let page = |name: &str, text: String| json!({name: text, "pagination_info": "There are no more messages available.\n"});
        let is_reply = |m: &Value| m["root"].is_string();
        let between = |m: &&Value, from: &Value, to: &Value| {
            num(from) < num(&m["ts"]) && (to.is_null() || num(&m["ts"]) < num(to))
        };
        let mut newest: Vec<_> = self.messages.iter().collect();
        newest.sort_by(|a, b| b["ts"].as_str().cmp(&a["ts"].as_str()));
        Some(match tool {
            "slack_read_user_profile" => {
                json!({"result": format!("User ID: {}\nUsername: {}\nReal Name: Zed\n", ME.0, ME.1)})
            }
            "slack_read_channel" => {
                let mut out = format!("Channel: #pay-team ({CHANNEL})\n\n");
                let rows = newest
                    .iter()
                    .filter(|m| !is_reply(m) && between(m, &i["oldest"], &i["latest"]));
                for m in rows {
                    let [name, user, ts] = ["name", "user", "ts"].map(|k| m[k].as_str().unwrap());
                    let _ = write!(
                        out,
                        "=== Message from {name} <x@example.com> ({user}) at 2026-01-02 10:00:00 PST === \nMessage TS: {ts}\n{}",
                        body(m)
                    );
                    let replies = self
                        .messages
                        .iter()
                        .filter(|r| r["root"] == m["ts"])
                        .count();
                    if replies > 0 {
                        let _ = writeln!(out, "> Thread: {replies} replies (latest: 2026-01-02)");
                    }
                    out.push('\n');
                }
                page("messages", out)
            }
            "slack_search_public_and_private" => {
                let filters = i["filters"].as_str().unwrap_or_default();
                let rows: Vec<_> = newest
                    .iter()
                    .filter(|m| between(m, &i["after"], &i["before"]))
                    .filter(|m| {
                        if filters.contains("in:<#") {
                            is_reply(m) || !filters.contains("is:thread")
                        } else {
                            i["keywords"].is_array() && m["text"].as_str().unwrap().contains(ME.0)
                        }
                    })
                    .collect();
                let mut out = format!(
                    "# Search Results for: \n\n## Messages ({} results)\n",
                    rows.len()
                );
                for (n, m) in rows.iter().enumerate() {
                    let [name, user, ts] = ["name", "user", "ts"].map(|k| m[k].as_str().unwrap());
                    let link = ts.replace('.', "");
                    let tail = m["root"].as_str().map_or_else(String::new, |root| {
                        format!("?thread_ts={root}&cid={CHANNEL}")
                    });
                    let _ = write!(
                        out,
                        "### Result {} of {}\nChannel: #pay-team (ID: {CHANNEL})\nFrom: {name} <x@example.com> (ID: {user})\n\
                         Time: 2026-01-02 10:00:00 PST\nMessage_ts: {ts}\n\
                         Permalink: [link](https://acme.slack.com/archives/{CHANNEL}/p{link}{tail})\nText: \n{}---\n\n",
                        n + 1,
                        rows.len(),
                        body(m)
                    );
                }
                page("results", out)
            }
            "slack_read_thread" => {
                let root = self.messages.iter().find(|m| m["ts"] == i["message_ts"])?;
                let mut out = format!(
                    "Channel: #pay-team ({CHANNEL})\n\n=== THREAD PARENT MESSAGE ===\nFrom: {}{}\n",
                    from(root),
                    body(root)
                );
                let rows: Vec<_> = self
                    .messages
                    .iter()
                    .filter(|m| m["root"] == root["ts"])
                    .collect();
                let count = rows.len();
                out += &if count == 0 {
                    "No thread messsages\n".into()
                } else {
                    format!("=== THREAD REPLIES ({count} of {count} replies) ===\n\n")
                };
                for (n, m) in rows.into_iter().enumerate() {
                    let n = n + 1;
                    let _ = write!(
                        out,
                        "--- Reply {n} of {count} ---\nFrom: {}{}\n",
                        from(m),
                        body(m)
                    );
                }
                page("messages", out)
            }
            "slack_send_message" => {
                let ts = ts(0, self.messages.len() as u32);
                let link = format!(
                    "https://acme.slack.com/archives/{CHANNEL}/p{}",
                    ts.replace('.', "")
                );
                let text = i["message"].as_str()?;
                self.messages
                    .push(post(&ts, ME, text, i["thread_ts"].as_str()));
                self.writes.push(i.clone());
                json!({"ok": true, "message_link": link})
            }
            "slack_add_reaction" => {
                self.writes.push(i.clone());
                json!({"ok": true})
            }
            _ => return None,
        })
    }
}

/// The program's prompt comes in as the body, and its report goes out.
impl Site for Place {
    fn answer(&mut self, _: &str, _: &str, _: &str, prompt: &Value) -> Option<(u16, Value)> {
        let calls = prompt.as_str()?.split_once(' ')?.1;
        let asked: Value = serde_json::from_str(calls).unwrap();
        let results: Vec<_> = asked["calls"]
            .as_array()?
            .iter()
            .map(|call| {
                let answer = self.tool(call["tool"].as_str().unwrap(), &call["input"]);
                let failed = answer.is_none();
                let text = answer.map_or("thread_not_found".into(), |a| a.to_string());
                json!({"result": {"content": [{"type": "text", "text": text}], "isError": failed}})
            })
            .collect();
        let report = format!("armageddon-slack: {}", json!({"results": results}));
        Some((
            200,
            json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
                "modelUsage": {}, "total_cost_usd": 0, "result": report}),
        ))
    }
}

/// The bridge runs a program. This one is a script that runs this very test, which only passes
/// the prompt on.
#[test]
fn stand_in() {
    let Ok(url) = std::env::var("ARMAGEDDON_TEST_SLACK") else {
        return;
    };
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    let client = reqwest::blocking::Client::builder().no_proxy().build();
    let report = client.unwrap().post(url).body(prompt).send().unwrap();
    std::fs::write(
        std::env::var("ARMAGEDDON_TEST_REPORT").unwrap(),
        report.text().unwrap(),
    )
    .unwrap();
}

/// The settings of a bridge that sees this place.
pub(super) fn settings(rt: &Runtime, place: &Arc<Mutex<Place>>, channels: &[&str]) -> Value {
    let program = place.lock().unwrap().dir.path().join("claude");
    let script = format!(
        "#!/bin/sh\nexport ARMAGEDDON_TEST_SLACK='{}' ARMAGEDDON_TEST_REPORT=\"$0.$$\"\n\
         '{}' --exact backend::protocol::tests::drafts::slack::stand_in > /dev/null && cat \"$0.$$\"\n",
        serve(rt, place),
        std::env::current_exe().unwrap().display(),
    );
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    json!({"channels": channels, "watch_mentions": true, "watch_dms": false, "interval_minutes": 60,
        "claude_path": program})
}

/// Sam starts a thread and Dana asks the person in it. The workstream has her message.
struct Asked {
    rig: Rig,
    place: Arc<Mutex<Place>>,
    root: String,
    asked: Id,
}
fn asked(channels: &[&str]) -> Asked {
    let root = ts(4000, 1);
    let ask = format!("<@{}|zed> can you?", ME.0);
    let place = Place::new(vec![
        post(&root, SAM, "Who takes the release?", None),
        post(&ts(200, 2), DANA, &ask, Some(&root)),
    ]);
    let rt = runtime().unwrap();
    let values = settings(&rt, &place, channels);
    let mut rig = Rig::new(
        rt,
        Source::Slack,
        slack_bridge::SlackBridge::new(),
        values,
        json!({}),
    );
    let asked = rig.event("message.mention", "can you?");
    rig.link(&[asked]);
    Asked {
        rig,
        place,
        root,
        asked,
    }
}

#[test]
fn a_later_post_in_the_thread_does_not_stop_a_reply() {
    // Seen by a scan, not scanned yet, and never seen when only mentions are watched.
    for (channels, scan) in [(&[CHANNEL][..], true), (&[CHANNEL], false), (&[], true)] {
        let Asked {
            mut rig,
            place,
            root,
            asked,
        } = asked(channels);
        let reply = rig.lead("message.reply", "Yes, after lunch", &[asked]);
        let react = rig.lead("message.react", "eyes", &[asked]);
        let plus = post(&ts(100, 3), SAM, "+1", Some(&root));
        place.lock().unwrap().messages.push(plus);
        if scan {
            rig.scan();
        }
        assert_eq!(rig.status(reply), Status::Pending);
        assert_eq!(rig.approve(reply), Status::Sent, "{}", rig.card(reply).note);
        assert_eq!(rig.approve(react), Status::Sent, "{}", rig.card(react).note);
        assert_eq!(place.lock().unwrap().writes.len(), 2);

        // The new draft for the same message is checked again: the person has answered by now.
        rig.scan();
        let second = rig.lead("message.reply", "Yes, for sure", &[asked]);
        assert_eq!(rig.status(second), Status::Pending);
        assert_eq!(rig.approve(second), Status::Superseded);
        assert_eq!(rig.card(second).note, "You already replied in this thread.");
        assert_eq!(place.lock().unwrap().writes.len(), 2);
        assert_eq!(rig.reviews(), [[second]]);
    }
}

#[test]
fn a_reaction_or_a_second_watch_is_not_an_edit() {
    let Asked {
        mut rig,
        place,
        asked,
        ..
    } = asked(&[CHANNEL]);
    let reply = rig.lead("message.reply", "Yes, after lunch", &[asked]);
    let revision = rig.app.state.event(asked).unwrap().revision;
    place.lock().unwrap().messages[1]["reaction"] = json!("eyes");
    // The channel and the mentions both bring the message, each with its own title for the thread.
    for _ in 0..3 {
        rig.scan();
        assert_eq!(rig.status(reply), Status::Pending);
    }
    assert_eq!(rig.app.state.event(asked).unwrap().revision, revision);

    place.lock().unwrap().messages[1]["text"] = json!(format!("<@{}|zed> never mind", ME.0));
    rig.scan();
    assert_eq!(rig.status(reply), Status::Superseded);
    assert_eq!(rig.reviews(), [[reply]]);
}

#[test]
fn a_deleted_message_stops_its_reply() {
    // With Sam's question, which started the thread, and without it.
    for left in [1, 0] {
        let Asked {
            mut rig,
            place,
            asked,
            ..
        } = asked(&[CHANNEL]);
        let reply = rig.lead("message.reply", "Yes, after lunch", &[asked]);
        place.lock().unwrap().messages.truncate(left);
        let status = rig.approve(reply);
        assert_eq!(status, Status::Superseded, "{}", rig.card(reply).note);
        assert_eq!(rig.card(reply).note, "It no longer exists.");
        assert_eq!(rig.reviews(), [[reply]]);
        assert!(place.lock().unwrap().writes.is_empty());
    }
}

/// Dana asks in Slack to move the ticket. The move cites her message.
#[test]
fn a_cited_message_is_checked_only_for_being_deleted() {
    for (reply_first, deleted) in [(true, false), (false, false), (true, true)] {
        let (mut rig, board, ticket) = jira::asked();
        let root = ts(150, 1);
        let ask = post(&root, DANA, "Can you move PAY-42 to review?", None);
        let place = Place::new(vec![ask]);
        let values = settings(&rig.rt, &place, &[CHANNEL]);
        rig.add(
            Source::Slack,
            slack_bridge::SlackBridge::new(),
            values,
            json!({}),
        );
        let asked = rig.event("message.channel", "PAY-42 to review");
        rig.link(&[asked]);
        let moved = rig.lead("ticket.transition", "In Review", &[ticket, asked]);
        let reply = rig.lead("message.reply", "It is in review", &[asked]);
        let plus = post(&ts(100, 2), SAM, "+1", Some(&root));
        place.lock().unwrap().messages.push(plus);
        if deleted {
            place.lock().unwrap().messages.clear();
            assert_eq!(rig.approve(moved), Status::Superseded);
            assert_eq!(rig.card(moved).note, "Something it cites no longer exists.");
            assert_eq!(rig.reviews(), [[moved]]);
            assert!(board.lock().unwrap().writes.is_empty());
            continue;
        }
        let cards = if reply_first {
            [reply, moved]
        } else {
            [moved, reply]
        };
        for card in cards {
            assert_eq!(rig.approve(card), Status::Sent, "{}", rig.card(card).note);
        }
        assert_eq!(board.lock().unwrap().writes.len(), 1);
        assert_eq!(place.lock().unwrap().writes.len(), 1);
        assert!(rig.reviews().is_empty());
    }
}

/// Whichever thread it is proposed for, and also if it only names the channel, a message to the
/// channel lands in the same place.
#[test]
fn what_replaces_a_message_to_the_channel_waits() {
    for by_name in [false, true] {
        let Asked {
            mut rig,
            place,
            asked,
            ..
        } = asked(&[CHANNEL]);
        let turn = rig.begin("Lead", asked);
        let (tool, mut args) = rig.action("message.send", "The release is on", &[asked]);
        if by_name {
            let channel = format!("slack:channel:{CHANNEL}");
            args["payload"] = json!({"item": channel, "body": "The release is on"});
        }
        let said = rig.call(&turn, vec![(tool, args)]);
        let first = rig.app.state.proposals.last().expect(&said[0]).id;
        assert_eq!(rig.card(first).item.is_some(), by_name);
        let turn = rig.begin("Lead", asked);
        let args = json!({"proposal_id": format!("prop_{first:026}"), "reason": "Too early"});
        rig.call(&turn, vec![("withdraw_proposal", args)]);
        assert_eq!(rig.status(first), Status::Withdrawn);

        policy::permit(&mut rig, "message.send", Policy::Always);
        let question = post(&ts(100, 3), DANA, "When is the release?", None);
        place.lock().unwrap().messages.push(question);
        rig.scan();
        let question = rig.event("message.channel", "When is the release?");
        rig.link(&[question]);
        let second = rig.lead("message.send", "The release is at five", &[question]);
        assert_eq!(rig.status(second), Status::Pending, "by name: {by_name}");
        assert_eq!(rig.approve(second), Status::Sent);

        // The person has decided, so the permission counts again.
        let third = rig.lead("message.send", "The release is out", &[asked]);
        assert_eq!(rig.sent(third), Status::Sent, "{}", rig.card(third).note);
    }
}
