//! The made-up services of a journey, besides the GitLab in `lab`: a Jira that reads the searches of
//! its bridge, and a Slack that the stand-in for Claude Code answers from a file. Zed is you.
use super::*;
use std::collections::BTreeMap;

pub const JIRA_TOKEN: &str = "made-up-jira-token";
pub const GITLAB_TOKEN: &str = "made-up-gitlab-token";
pub const PAYMENTS: &str = "C0PAY00001";

/// A made-up Jira. You are Zed, and what is assigned to you is all that you watch.
#[derive(Default)]
pub struct Jira {
    issues: BTreeMap<String, Issue>,
    /// Edits and comments have a number of their own.
    next: usize,
    /// Refuses each call whose path and query have this in them, with this status.
    pub refuses: Option<(String, u16)>,
    pub reads: Vec<String>,
}
struct Issue {
    fields: Value,
    /// In seconds, for the searches.
    created: i64,
    updated: i64,
    edits: Vec<Value>,
    comments: Vec<Value>,
}
fn person(name: &str) -> Value {
    let full = match name {
        "zed" => "Zed Ward",
        "dana" => "Dana Kim",
        "alex" => "Alex Moreau",
        _ => name,
    };
    json!({"accountId":format!("557058:{name}"),"displayName":full,"accountType":"atlassian"})
}
/// Jira's own form of a time.
fn time(at: i64) -> Value {
    let at = jiff::Timestamp::from_second(at).unwrap();
    json!(at.strftime("%Y-%m-%dT%H:%M:%S.000+0000").to_string())
}
fn doc(text: &str) -> Value {
    json!({"type":"doc","version":1,"content":[
        {"type":"paragraph","content":[{"type":"text","text":text}]}]})
}
impl Jira {
    /// An issue that Dana has made for somebody, so many seconds ago.
    pub fn issue(&mut self, key: &str, title: &str, text: &str, whose: &str, seconds: i64) {
        let at = now() - seconds;
        let project = key.split('-').next().unwrap();
        let fields = json!({"summary":title,"status":{"name":"In Progress"},
            "issuetype":{"name":"Task"},"assignee":person(whose),"reporter":person("dana"),
            "creator":person("dana"),"project":{"key":project},"labels":[],
            "created":time(at),"updated":time(at),"description":doc(text)});
        let issue = Issue {
            fields,
            created: at,
            updated: at,
            edits: vec![],
            comments: vec![],
        };
        self.issues.insert(key.into(), issue);
    }
    fn touch(&mut self, key: &str, at: i64) -> (&mut Issue, String) {
        self.next += 1;
        let issue = self.issues.get_mut(key).unwrap();
        issue.updated = issue.updated.max(at);
        issue.fields["updated"] = time(issue.updated);
        (issue, (10_000 + self.next).to_string())
    }
    pub fn comment(&mut self, key: &str, by: &str, seconds: i64, text: &str) -> String {
        let at = now() - seconds;
        let (issue, id) = self.touch(key, at);
        issue.comments.push(
            json!({"id":id,"author":person(by),"created":time(at),"updated":time(at),"body":doc(text)}),
        );
        id
    }
    pub fn close(&mut self, key: &str, by: &str, seconds: i64) {
        let at = now() - seconds;
        let (issue, id) = self.touch(key, at);
        issue.fields["status"] = json!({"name":"Done"});
        issue.edits.push(
            json!({"id":id,"author":person(by),"created":time(at),"items":[
            {"field":"status","fieldId":"status","from":"3","fromString":"In Progress","to":"5","toString":"Done"}]}),
        );
    }
    /// The issues that a search of the bridge names, in the forms that it uses.
    fn search(&self, jql: &str) -> Vec<Value> {
        let jql = jql.split(" ORDER BY ").next().unwrap();
        let ago = |text: &str| -> i64 {
            let minutes = text.strip_prefix('-').unwrap().strip_suffix('m').unwrap();
            now() - 60 * minutes.parse::<i64>().unwrap()
        };
        let holds = |key: &str, issue: &Issue| {
            jql.split(" AND ").all(|part| {
                if part.ends_with("= currentUser()") {
                    issue.fields["assignee"] == person("zed")
                } else if let Some(project) = part.strip_prefix("project = ") {
                    issue.fields["project"]["key"] == project.trim_matches('"')
                } else if let Some(at) = part.strip_prefix("updated >= ") {
                    issue.updated >= ago(at)
                } else if let Some(at) = part.strip_prefix("created < ") {
                    issue.created < ago(at)
                } else if let Some(words) = part.strip_prefix("text ~ ") {
                    let text = format!("{key} {} {:?}", issue.fields, issue.comments);
                    let text = text.to_lowercase();
                    let words = words.trim_matches('"').to_lowercase();
                    words.split_whitespace().all(|word| text.contains(word))
                } else {
                    panic!("An unknown search: {jql}")
                }
            })
        };
        let found = self.issues.iter().filter(|(key, issue)| holds(key, issue));
        found
            .map(|(key, issue)| json!({"key":key,"fields":issue.fields}))
            .collect()
    }
    fn answer(&mut self, path: &str, query: &str) -> (u16, Value) {
        let path = path.trim_start_matches("/rest/api/3/");
        self.reads.push(format!("{path}?{query}"));
        if let Some((part, status)) = &self.refuses
            && self.reads.last().unwrap().contains(part)
        {
            return (*status, json!({}));
        }
        let word = |key: &str| {
            let mut pairs = url::form_urlencoded::parse(query.as_bytes());
            pairs.find(|(k, _)| k == key).map(|(_, v)| v.into_owned())
        };
        if path == "myself" {
            return (200, person("zed"));
        }
        if path == "search/jql" {
            let found = self.search(&word("jql").unwrap());
            return (200, json!({"issues":found,"isLast":true}));
        }
        let mut parts = path.split('/');
        let (kind, key, what) = (parts.next(), parts.next().unwrap_or_default(), parts.next());
        if kind == Some("project") {
            return (200, json!({"key":key}));
        }
        let Some(issue) = self.issues.get(key).filter(|_| kind == Some("issue")) else {
            return (404, json!({}));
        };
        let answer = match what {
            None => json!({"key":key,"fields":issue.fields}),
            Some("changelog") => {
                json!({"startAt":0,"total":issue.edits.len(),"values":issue.edits})
            }
            Some("comment") => {
                let newest: Vec<_> = issue.comments.iter().rev().collect();
                json!({"startAt":0,"total":newest.len(),"comments":newest})
            }
            Some(_) => return (404, json!({})),
        };
        (200, answer)
    }
    pub async fn serve(jira: Arc<Mutex<Self>>) -> String {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let login = STANDARD.encode(format!("zed@example.com:{JIRA_TOKEN}"));
        let login = format!("Basic {login}");
        serve(move |method, path, query, said, _| {
            assert_eq!(method, "GET", "nothing here writes to Jira");
            if said != login {
                return (401, json!({}));
            }
            jira.lock().unwrap().answer(path, query)
        })
        .await
    }
}

/// Claude Code, as far as the Slack bridge and the check of the sign-in need it. The rest is for
/// the agent. A file in the home says what is wrong with it.
pub const FRONT: &str = r####"#!/usr/bin/env python3
import json, os, pathlib, re, sys, time
home, args = pathlib.Path.home(), sys.argv[1:]
if args[:2] == ["auth", "status"]:
    on = not (home / "signed-out").exists()
    print(json.dumps(dict(loggedIn=on)))
    sys.exit(0 if on else 1)
if "--version" in args: sys.exit(print("2.1.354 (Claude Code)"))
if args[0] != "-p" or "--input-format" in args or "--json-schema" in args:
    os.execv(home / "agent", ["agent", *args])
def report(**row): sys.exit(print(json.dumps(dict(dict(num_turns=0, modelUsage={}), **row))))
if (home / "signed-out").exists(): report(is_error=True, result="Not logged in · Please run /login")
command = sys.stdin.read()
assert command.startswith("/armageddon-slack ")
slack = json.loads((home / "slack.json").read_text())
people, rooms, messages = slack["people"], slack["rooms"], slack["messages"]
ME = "U07ZZZ0WARD"
def seconds(m): return float(m["ts"])
def who(m): return "%s (ID: %s)" % (people[m["user"]], m["user"])
def link(m):
    url = "https://acme.slack.com/archives/%s/p%s" % (m["channel"], m["ts"].replace(".", ""))
    return url + ("?thread_ts=%s&cid=%s" % (m["root"], m["channel"]) if m["root"] else "")
def quoted(m): return "".join("> %s\n" % line for line in m["text"].split("\n"))
def page(rows, input, most):
    start, limit = int(input.get("cursor", "c0")[1:]), min(int(input.get("limit", most)), most)
    end = start + limit
    return rows[start:end], ("use cursor: `c%d`\n" % end if end < len(rows) else "There are no more messages available.\n")
def reply(**row): return dict(result=dict(content=json.dumps(row)))
def refused(why): return dict(result=dict(content=why, isError=True))
def shown(m, top):
    return "%s\nFrom: %s (%s)\nMessage TS: %s\n%s\n" % (top, people[m["user"]], m["user"], m["ts"], quoted(m))
def profile(input): return reply(result="User ID: %s\nUsername: zzz\nReal Name: Zed Ward\n" % ME)
def head(id): return "Channel: %s (%s)\n\n" % (rooms[id], id)
def channel(input):
    id = input["channel_id"]
    if id not in rooms: return refused("channel_not_found")
    low, high = float(input.get("oldest", 0)), float(input["latest"])
    rows = [m for m in messages if m["channel"] == id and not m["root"] and low < seconds(m) < high]
    rows, more = page(sorted(rows, key=seconds, reverse=True), input, 100)
    text = "".join("=== Message from %s (%s) at 2026-01-01 00:00:00 UTC ===\nMessage TS: %s\n%s\n"
        % (people[m["user"]], m["user"], m["ts"], quoted(m)) for m in rows)
    return reply(messages=head(id) + text, pagination_info=more)
def thread(input):
    id, ts = input["channel_id"], input["message_ts"]
    first = [m for m in messages if m["channel"] == id and m["ts"] == ts]
    if not first: return refused("thread_not_found")
    rows = sorted((m for m in messages if m["channel"] == id and m["root"] == ts), key=seconds)
    text = shown(first[0], "=== THREAD PARENT MESSAGE ===")
    text += "".join(shown(m, "--- Reply %d of %d ---" % (i, len(rows))) for i, m in enumerate(rows, 1))
    return reply(messages=head(id) + text, pagination_info="There are no more messages in this thread.\n")
def search(input):
    low, high = float(input.get("after", 0)), float(input.get("before", 1e12))
    kinds, filters = input.get("channel_types", ""), input.get("filters", "")
    words = [w.strip('"').lower() for w in input.get("keywords", [])]
    room = re.search(r"in:<#(\w+)>", filters)
    def fits(m):
        dm = m["channel"].startswith("D")
        text = m["text"].lower()
        return (low < seconds(m) < high and (not kinds or dm == ("im" in kinds.split(",")))
            and (not room or m["channel"] == room[1]) and ("is:thread" not in filters or m["root"])
            and all((w[:-1] if w.startswith("<@") else w) in text for w in words))
    rows, more = page(sorted(filter(fits, messages), key=seconds, reverse=True), input, 20)
    text = "# Search Results for: \n\n## Messages (%d results)\n" % len(rows)
    for i, m in enumerate(rows, 1):
        text += "### Result %d of %d\nChannel: %s (ID: %s)\n" % (i, len(rows), rooms[m["channel"]], m["channel"])
        if m["channel"].startswith("D"): text += "Participants: Zed Ward (ID: %s), %s\n" % (ME, who(m))
        text += "From: %s\nMessage_ts: %s\nPermalink: [link](%s)\nText: \n%s\n---\n\n" % (who(m), m["ts"], link(m), quoted(m))
    return reply(results=text, pagination_info=more)
tools = dict(slack_read_user_profile=profile, slack_read_channel=channel, slack_read_thread=thread,
    slack_search_public_and_private=search)
calls = json.loads(command.split(" ", 1)[1])["calls"]
while (home / "slack-hangs").exists(): time.sleep(0.02)
with open(home / "slack-calls", "a") as f:
    for c in calls: f.write(json.dumps(c) + "\n")
if (home / "slack-off").exists(): answer = dict(connected=False, message="claude.ai Slack needs you to sign in again.")
else: answer = dict(results=[tools[c["tool"]](c["input"]) for c in calls])
report(result="armageddon-slack: " + json.dumps(answer))
"####;

/// What is said in Slack. It writes the file that `FRONT` answers from.
#[derive(Default)]
pub struct Slack {
    messages: Vec<Value>,
}
impl Slack {
    /// Says something in a room, so many seconds ago, and returns how the bridge calls it.
    pub fn say(&mut self, room: &str, who: &str, seconds: i64, text: &str) -> String {
        self.add(room, who, seconds, text, None)
    }
    /// The same in the thread of a message that `say` has returned.
    pub fn reply(&mut self, to: &str, who: &str, seconds: i64, text: &str) -> String {
        let (room, root) = to
            .strip_prefix("slack:msg:")
            .unwrap()
            .split_once(':')
            .unwrap();
        self.add(room, who, seconds, text, Some(root))
    }
    /// The same words again and again.
    pub fn say_all(&mut self, all: &[(&str, i64)], text: &str) {
        for (room, seconds) in all {
            self.note(room, "dana", *seconds, text, None);
        }
        self.save();
    }
    fn add(&mut self, room: &str, who: &str, s: i64, text: &str, root: Option<&str>) -> String {
        let key = self.note(room, who, s, text, root);
        self.save();
        key
    }
    fn note(&mut self, room: &str, who: &str, s: i64, text: &str, root: Option<&str>) -> String {
        let user = match who {
            "zed" => "U07ZZZ0WARD",
            "dana" => "U0DANA0001",
            "alex" => "U0ALEX0001",
            "john" => "U0JOHN0001",
            _ => panic!("nobody is called {who}"),
        };
        // No two messages have the same time.
        let ts = format!("{}.{:06}", now() - s, self.messages.len() + 100);
        self.messages.push(
            json!({"channel":room,"ts":ts,"root":root.unwrap_or_default(),"user":user,"text":text}),
        );
        format!("slack:msg:{room}:{ts}")
    }
    pub fn save(&self) {
        let all = json!({"messages":self.messages,
            "people":{"U07ZZZ0WARD":"Zed Ward","U0DANA0001":"Dana Kim","U0ALEX0001":"Alex Moreau",
                "U0JOHN0001":"John Smith"},
            "rooms":{PAYMENTS:"#payments","C0AUTH0001":"#auth","D0DANA0001":"DM","D0ALEX0001":"DM"}});
        // A bridge can be reading it.
        let path = home().join("slack.json");
        std::fs::write(path.with_extension("new"), all.to_string()).unwrap();
        std::fs::rename(path.with_extension("new"), path).unwrap();
    }
    /// The calls that its bridge has made so far.
    pub fn calls(&self) -> usize {
        let calls = std::fs::read_to_string(home().join("slack-calls"));
        calls.unwrap_or_default().lines().count()
    }
}
