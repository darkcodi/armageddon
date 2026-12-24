//! The real coordinator, hook, tool server and GitLab bridge, with a made-up GitLab and a
//! stand-in for Claude Code. Each test runs in a process of its own with an empty home.
use super::*;
use std::collections::BTreeMap;

pub(super) const SHA: &str = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";

/// Does with a tool call what Claude Code does: the hook, then the allow rules or a permission
/// question, then the tool server. The test's `turn` decides what the agent calls.
pub(super) const CLAUDE: &str = r##"#!/usr/bin/env python3
import json, os, pathlib, shlex, subprocess, sys, time, traceback
home, args = pathlib.Path.home(), sys.argv
def arg(name): return args[args.index(name) + 1]
def send(**row): print(json.dumps(row), flush=True)
def note(key, value):
    with open(home / "notes", "a") as f: f.write(json.dumps([key, value]) + "\n")
def slow(role):
    note("began", role)
    while (home / ("slow-" + role)).exists() and not (home / "go").exists(): time.sleep(0.02)
    note("ended", role)
if "--input-format" not in args:
    # The sorter. It finds no place for anything, unless `sort.py` does. Most tests do without it.
    if not (home / "sorts").exists(): sys.exit(3)
    if "--version" in args: sys.exit(print("2.1.354 (Claude Code)"))
    data = json.loads(sys.stdin.read())
    ids = [e["id"] for e in data["events"]]
    note("sorted", dict(ids=ids, rules=[g["text"] for g in data["guidelines"]]))
    slow("Sort")
    rows = [dict(event=i, links=[], reason="No match", proposal_key="", propose="", group="") for i in ids]
    if (home / "sort.py").exists(): exec((home / "sort.py").read_text())
    sys.exit(send(type="result", subtype="success", is_error=False, structured_output=dict(text="", routing=rows)))
sid = arg("--resume" if "--resume" in args else "--session-id")
message = json.loads(sys.stdin.readline())["message"]["content"]
if message == "/compact":
    for subtype in ("init", "compact_boundary"): send(type="system", subtype=subtype, session_id=sid)
    sys.exit(send(type="result", subtype="success", session_id=sid, is_error=False))
data = json.loads(message.splitlines()[-2])
role, first = data["role"], "bridge_results" not in data

# The test program runs the real hook and relay in place of the installed one.
def helper(argv, **env):
    env.update(HOME=str(home), PATH=os.environ["PATH"], ARMAGEDDON_TEST_HELPER=json.dumps(argv))
    return subprocess.Popen([argv[0], "--exact", "backend::claude::tests::helper_process", "--nocapture"],
        env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def rows(lines): return (json.loads(line[line.index("{"):]) for line in lines if "{" in line)
settings = arg("--settings")
settings = json.loads(settings if settings.startswith("{") else pathlib.Path(settings).read_text())
hook = shlex.split(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"])
allow = settings["permissions"]["allow"]
def refused(name, input):
    p = helper(hook)
    out, _ = p.communicate(json.dumps(dict(session_id=sid, hook_event_name="PreToolUse", tool_name=name, tool_input=input, cwd=os.getcwd())))
    if p.returncode: return "the hook failed"
    for row in rows(out.splitlines()):
        answer = row["hookSpecificOutput"]
        if answer["permissionDecision"] == "deny": return answer["permissionDecisionReason"]
server = json.loads(pathlib.Path(arg("--mcp-config")).read_text())["mcpServers"]["armageddon"]
relay = helper([server["command"], *server["args"]], **server["env"])
count = dict(rpc=0, asked=0)
def rpc(method, **params):
    count["rpc"] += 1
    print(json.dumps(dict(jsonrpc="2.0", id=count["rpc"], method=method, params=params)), file=relay.stdin, flush=True)
    return next(rows(relay.stdout))
rpc("initialize", protocolVersion="2025-06-18", capabilities={}, clientInfo=dict(name="stand-in", version="1"))
tools = {t["name"]: t for t in rpc("tools/list")["result"]["tools"]}
send(type="system", subtype="init", session_id=sid, model="stand-in")

def call(name, /, **input):
    rule = "mcp__armageddon__" + name
    why = refused(rule, input)
    if why: return "refused: " + why
    if rule not in allow:
        count["asked"] += 1
        send(type="control_request", request_id="ask-%d" % count["asked"], request=dict(
            subtype="can_use_tool", tool_name=rule, tool_use_id="use-%d" % count["asked"], input=input))
        answer = json.loads(sys.stdin.readline())["response"]["response"]
        if answer["behavior"] != "allow": return "refused: " + answer["message"]
    answer = rpc("tools/call", name=name, arguments=input)
    if "error" in answer: return "refused: " + answer["error"]["message"]
    text = " ".join(c["text"] for c in answer["result"]["content"])
    rows = text.split("\n")
    if len(rows) > 4 and rows[2].startswith("<<<DATA"): text = "\n".join(rows[3:-1])
    if not answer["result"].get("isError"): return text
    return "refused: " + (json.loads(text) if text.startswith('"') else text)
def tool(prefix, bridge, kind):
    name = "%s__connection_%d__%s" % (prefix, bridge, kind.replace(".", "_"))
    return next((t for t in tools if t.replace("-", "_") == name), name)
def read(bridge, kind, **params): return call(tool("bridge_read", bridge, kind), params=params, why="To answer")
def draft(bridge, kind, **payload): return call(tool("bridge_propose", bridge, kind), payload=payload, why_now="Asked")
def propose(bridge, kind, sources, **payload):
    return call("propose_action", bridge="connection-%d" % bridge, kind=kind, payload=payload, why_now="Asked", sources=sources)
def event(id): return next(e for e in data["events"] if e["id"] == id)
def answers(): return [row["answer"] for row in data["bridge_results"]]
def answered(): return answers()[-1]

said = "Done"
try:
    if (home / "plan.py").exists():
        exec((home / "plan.py").read_text())
        said = turn() or said
except Exception:
    note("error", traceback.format_exc())
send(type="result", subtype="success", session_id=sid, is_error=False, num_turns=1, result=said, usage=dict(output_tokens=1))
relay.stdin.close()
relay.wait()
"##;

/// Runs the test in its own process. False there, where there is nothing left to do.
pub(super) fn child(test: &str) -> bool {
    crate::backend::tests::isolated_cli(&format!("backend::protocol::tests::{test}"), CLAUDE, "")
}
pub(super) fn home() -> PathBuf {
    std::env::var_os("HOME").unwrap().into()
}
pub(super) fn ago(seconds: i64) -> String {
    let at = jiff::Timestamp::from_second(now() - seconds).unwrap();
    at.to_string()
}

/// What is left of a card after a restart.
pub(super) fn reloaded(p: &Proposal) -> Proposal {
    serde_json::from_str(&serde_json::to_string(p).unwrap()).unwrap()
}

/// An event as a bridge sends it.
pub(super) fn occurrence(id: &str, kind: &str, subject: &str, more: Value) -> Value {
    let mut e = json!({"id":id,"kind":kind,"subject":subject,"occurred_at":ago(0)});
    let more = more.as_object().cloned().unwrap_or_default();
    e.as_object_mut().unwrap().extend(more);
    e
}
/// A Jira issue that was just assigned to you.
pub(super) fn ticket(key: &str, title: &str) -> Value {
    let item = format!("jira:issue:{key}");
    occurrence(
        &item,
        "ticket.assigned",
        &item,
        json!({"title":title,"subject_title":format!("{key} {title}"),
            "url":format!("https://jira.example.com/browse/{key}"),"fields":{"status":"In Progress"}}),
    )
}
/// A Slack message in #payments that starts its own thread.
pub(super) fn message(number: u32, text: &str) -> Value {
    let id = format!("slack:msg:C0PAY00001:17973288{number:02}.000100");
    occurrence(
        &id,
        "message.channel",
        &id,
        json!({"text":text,"actor":{"id":"U0DANA0001","name":"dana","display_name":"Dana Kim"},
            "location":{"ref":"slack:channel:C0PAY00001","label":"#payments"}}),
    )
}

/// A made-up GitLab. You are Zed, user 42.
#[derive(Default)]
pub(super) struct World {
    mrs: BTreeMap<u64, Value>,
    pub notes: BTreeMap<u64, Vec<Value>>,
    pipelines: BTreeMap<u64, Value>,
    /// The only one that it lets in. Without it, any is good.
    pub token: Option<String>,
    /// Refuses each call whose path and query have this in them, with this status.
    pub refuses: Option<(String, u16)>,
    pub reads: Vec<String>,
    pub posts: Vec<(String, Value)>,
}
fn person(id: u64) -> Value {
    let (name, full) = match id {
        12 => ("sam", "Sam Patel"),
        19 => ("dana", "Dana Kim"),
        _ => ("zzz", "Zed Ward"),
    };
    json!({"id":id,"username":name,"name":full})
}
impl World {
    /// A merge request of Sam's that you review, with a comment by Dana.
    pub fn review() -> Self {
        let mut w = Self::default();
        w.mr(118, 12, &[42], "Retry budget for the payment client", 30);
        w.note(118, 902, 19, 60, "Why not reuse the old budget? See PAY-42");
        w
    }
    pub fn mr(&mut self, iid: u64, author: u64, reviewers: &[u64], title: &str, updated: i64) {
        let reviewers: Vec<_> = reviewers.iter().map(|id| person(*id)).collect();
        self.mrs.insert(
            iid,
            json!({"iid":iid,"project_id":3,"title":title,"description":"A shared budget.",
                "state":"opened","created_at":ago(updated + 90_000),"updated_at":ago(updated),
                "author":person(author),"reviewers":reviewers,"source_branch":"work",
                "target_branch":"main","draft":false,"sha":SHA,
                "web_url":format!("https://gitlab.example.com/pay/api/-/merge_requests/{iid}"),
                "references":{"full":format!("pay/api!{iid}")}}),
        );
    }
    /// A comment that starts a thread.
    pub fn note(&mut self, iid: u64, id: u64, by: u64, seconds: i64, body: &str) {
        self.reply(iid, id, id, by, seconds, body);
    }
    /// A comment in the thread that the comment `to` started.
    pub fn reply(&mut self, iid: u64, id: u64, to: u64, by: u64, seconds: i64, body: &str) {
        self.notes.entry(iid).or_default().push(
            json!({"id":id,"thread":to,"body":body,"author":person(by),"created_at":ago(seconds),
                "system":false,"resolvable":true,"resolved":false}),
        );
        if let Some(mr) = self.mrs.get_mut(&iid)
            && mr["updated_at"].as_str() < Some(ago(seconds).as_str())
        {
            mr["updated_at"] = json!(ago(seconds));
        }
    }
    pub fn describe(&mut self, iid: u64, text: &str, opened: i64) {
        let mr = self.mrs.get_mut(&iid).unwrap();
        mr["description"] = json!(text);
        mr["created_at"] = json!(ago(opened));
    }
    pub fn merge(&mut self, iid: u64, seconds: i64) {
        let mr = self.mrs.get_mut(&iid).unwrap();
        mr["state"] = json!("merged");
        mr["merge_user"] = person(42);
        mr["merged_at"] = json!(ago(seconds));
        if mr["updated_at"].as_str() < mr["merged_at"].as_str() {
            mr["updated_at"] = mr["merged_at"].clone();
        }
    }
    pub fn commit(&mut self, iid: u64, sha: &str) {
        self.mrs.get_mut(&iid).unwrap()["sha"] = json!(sha);
    }
    pub fn pipeline(&mut self, iid: u64, id: u64, status: &str) {
        self.pipelines.insert(
            iid,
            json!({"id":id,"status":status,"ref":"work","sha":SHA,"updated_at":ago(40),
                "finished_at":ago(40),
                "web_url":format!("https://gitlab.example.com/pay/api/-/pipelines/{id}")}),
        );
    }
    fn answer(&mut self, method: &str, path: &str, query: &str, body: &str) -> (u16, Value) {
        let path = path.trim_start_matches("/api/v4/");
        if method == "POST" {
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            self.posts.push((path.into(), body.clone()));
            let id = 9000 + self.posts.len();
            return if path.ends_with("/approve") {
                (201, json!({"approved_by":[{"user":person(42)}]}))
            } else {
                (
                    201,
                    json!({"id":id,"body":body["body"],"author":person(42),"created_at":ago(0),"system":false}),
                )
            };
        }
        if method == "PUT" {
            let body: Value = serde_json::from_str(body).unwrap_or_default();
            self.posts.push((path.into(), body.clone()));
            let mut parts = path.split('/').skip(3);
            let iid = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let thread = parts.nth(1).and_then(|s| s.strip_prefix('d')?.parse().ok());
            for n in self.notes.get_mut(&iid).into_iter().flatten() {
                if n["thread"].as_u64() == thread {
                    n["resolved"] = body["resolved"].clone();
                }
            }
            return (
                200,
                json!({"id":format!("d{}", thread.unwrap_or(0)),"notes":[]}),
            );
        }
        self.reads.push(format!("{path}?{query}"));
        if let Some((part, status)) = &self.refuses
            && self.reads.last().unwrap().contains(part)
        {
            return (*status, json!({}));
        }
        let word = |key: &str| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.to_lowercase())
        };
        if path == "user" {
            return (200, person(42));
        }
        if path.ends_with("merge_requests") {
            let words = word("search").unwrap_or_default();
            let bound = |key: &str| word(key).map(|at| at.to_uppercase());
            let (after, before) = (bound("updated_after"), bound("created_before"));
            let state = word("state");
            let time = |m: &Value, key: &str| -> jiff::Timestamp {
                m[key].as_str().unwrap().parse().unwrap()
            };
            let at = |bound: &Option<String>| -> Option<jiff::Timestamp> {
                bound.as_ref().map(|at| at.parse().unwrap())
            };
            let (after, before) = (at(&after), at(&before));
            let rows: Vec<_> = self
                .mrs
                .values()
                .filter(|m| {
                    let title = m["title"].as_str().unwrap().to_lowercase();
                    (word("author_id").is_none() || m["author"]["id"] == 42)
                        && (word("reviewer_id").is_none()
                            || m["reviewers"].as_array().unwrap().contains(&person(42)))
                        && (title.contains(&words)
                            || m["description"]
                                .as_str()
                                .unwrap()
                                .to_lowercase()
                                .contains(&words))
                        && after.is_none_or(|at| time(m, "updated_at") >= at)
                        && before.is_none_or(|at| time(m, "created_at") <= at)
                        && state.as_ref().is_none_or(|state| m["state"] == *state)
                })
                .collect();
            return (200, json!(rows));
        }
        let parts: Vec<_> = path.split('/').skip(2).collect();
        let id = parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        let page = word("page").and_then(|p| p.parse().ok()).unwrap_or(1);
        const BASE: &str = "0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e";
        let found = match (parts.first().copied(), parts.get(2).copied(), parts.len()) {
            (Some("merge_requests"), None, _) => self.mrs.get(&id).cloned(),
            (Some("merge_requests"), Some("approvals"), _) => {
                Some(json!({"approved_by":[],"approvals_required":1}))
            }
            (Some("merge_requests"), Some("discussions"), _) => {
                let mut threads = BTreeMap::<u64, Vec<&Value>>::new();
                for n in self.notes.get(&id).into_iter().flatten() {
                    threads
                        .entry(n["thread"].as_u64().unwrap())
                        .or_default()
                        .push(n);
                }
                Some(
                    threads
                        .into_iter()
                        .skip((page - 1) * 100)
                        .take(100)
                        .map(|(id, notes)| json!({"id":format!("d{id}"),"notes":notes}))
                        .collect(),
                )
            }
            (Some("merge_requests"), Some("versions"), 4) => Some(
                json!({"head_commit_sha":SHA,"base_commit_sha":BASE,"start_commit_sha":BASE,
                    "diffs":[{"old_path":"src/client.rs","new_path":"src/client.rs",
                        "diff":"--- a/src/client.rs\n+++ b/src/client.rs\n@@ -1 +1 @@\n-old\n+new\n"}]}),
            ),
            (Some("merge_requests"), Some("versions"), _) => {
                Some(json!([{"id":12,"head_commit_sha":SHA,"created_at":ago(90_000)}]))
            }
            (Some("merge_requests"), Some("pipelines"), _) => {
                Some(self.pipelines.get(&id).into_iter().cloned().collect())
            }
            (Some("pipelines"), None, _) => {
                self.pipelines.values().find(|p| p["id"] == id).cloned()
            }
            (Some("pipelines"), Some("jobs"), _) => Some(json!([{"name":"test_proration"}])),
            _ => None,
        };
        found.map_or((404, json!({})), |v| (200, v))
    }
    pub async fn serve(world: Arc<Mutex<Self>>) -> String {
        serve(move |method, path, query, login, body| {
            let mut world = world.lock().unwrap();
            let token = world.token.as_ref();
            if token.is_some_and(|token| login != format!("Bearer {token}")) {
                return (401, json!({"message":"401 Unauthorized"}));
            }
            world.answer(method, path, query, body)
        })
        .await
    }
}
/// A made-up service on a port of its own: from the method, path, query, login and body to the
/// status and the answer.
pub(super) async fn serve(
    answer: impl Fn(&str, &str, &str, &str, &str) -> (u16, Value) + Clone + Send + Sync + 'static,
) -> String {
    use axum::http::{HeaderMap, Method, StatusCode, Uri};
    let app = axum::Router::new().fallback(
        move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
            let login = headers.get("authorization").and_then(|v| v.to_str().ok());
            let query = uri.query().unwrap_or_default();
            let login = login.unwrap_or_default();
            let (code, answer) = answer(method.as_str(), uri.path(), query, login, &body);
            async move { (StatusCode::from_u16(code).unwrap(), answer.to_string()) }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

pub(super) type Seen = Arc<Mutex<Vec<(&'static str, Value)>>>;
/// A bridge with the declarations and checks of the real one. It keeps what it is asked to do.
struct Recorder<B, F> {
    real: B,
    answer: F,
    seen: Seen,
}
impl<B: Bridge, F: Fn(&p::RequestCall) -> Answered + Send + Sync + 'static> Bridge
    for Recorder<B, F>
{
    fn describe(&self) -> Describe {
        self.real.describe()
    }
    fn check_payload(&self, action: &p::ActionRequest) -> Vec<p::error::Problem> {
        self.real.check_payload(action)
    }
    fn check_params(&self, call: &p::RequestCall) -> Vec<p::error::Problem> {
        self.real.check_params(call)
    }
    async fn configure(&self, _: &Settings, _: &Ctx) -> Configured {
        Configured::ok()
            .account(serde_json::from_value(json!({"id":"zed"})).unwrap())
            .scope(serde_json::from_value(json!({"id":"all","kind":"all","label":"All"})).unwrap())
    }
    async fn act(&self, a: &p::ActionRequest, _: &Ctx) -> Acted {
        let row = json!({"kind":a.kind,"payload":a.payload,"checks":a.preconditions});
        self.seen.lock().unwrap().push(("act", row));
        Acted::succeeded(p::Receipt::default())
    }
    async fn request(&self, call: &p::RequestCall, _: &Ctx) -> Answered {
        let row = json!({"kind":call.kind,"params":call.params});
        self.seen.lock().unwrap().push(("request", row));
        (self.answer)(call)
    }
}

pub(super) struct Lab {
    pub app: Engine,
    rx: Receiver<Update>,
    rt: Runtime,
    pub world: Arc<Mutex<World>>,
    pub gitlab: Id,
    pub stream: Id,
    bridges: HashMap<Id, armageddon_bridge::sdk::Running>,
    dir: tempfile::TempDir,
}
impl Lab {
    pub fn new(world: World) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (mut app, rx, env) = engine(dir.path());
        let rt = runtime().unwrap();
        let world = Arc::new(Mutex::new(world));
        let url = rt.block_on(World::serve(world.clone()));
        let gitlab = app.state.connections[0].id;
        app.change(|s| {
            let c = &mut s.connections[0];
            c.name = "Team GitLab".into();
            c.address = "https://gitlab.example.com".into();
            c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(Source::GitLab);
            Ok(())
        });
        let bridge = Sdk::new(gitlab_bridge::GitLabBridge::new(), env).start();
        let bridge = rt.block_on(bridge).unwrap();
        let mut lab = Self {
            stream: app.state.streams[0].id,
            app,
            rx,
            rt,
            world,
            gitlab,
            bridges: [(gitlab, bridge)].into(),
            dir,
        };
        let c = lab.ready(gitlab);
        let base = c.wire.unwrap().settings.unwrap().revision;
        let put = json!({"base_revision":base,"secrets":{"token":"test-gitlab-token"},"values":{
            "base_url":url,"projects":["pay/api"],"request_budget_per_min":1200,"interval_minutes":60}});
        lab.app
            .configure(gitlab, c.revision, serde_json::from_value(put).unwrap());
        lab.until("the first scans", |s| {
            let c = &s.connections[0];
            let w = c.wire.as_ref().unwrap();
            c.account == "42" && w.settings.is_some() && w.reports.len() == 3
        });
        lab
    }
    /// Connects a recording bridge that announces itself as `real` does.
    pub fn join(
        &mut self,
        source: Source,
        real: impl Bridge,
        answer: impl Fn(&p::RequestCall) -> Answered + Send + Sync + 'static,
    ) -> (Id, Seen) {
        let name = source.name().to_lowercase();
        let state = Arc::make_mut(&mut self.app.state);
        let env = add_bridge(state, &mut self.app.protocol, self.dir.path(), &name);
        let c = state.connections.last_mut().unwrap();
        let id = c.id;
        c.name = format!("Team {}", source.name());
        c.wire.as_mut().unwrap().mode = BridgeMode::Builtin(source);
        let seen = Seen::default();
        let bridge = Recorder {
            real,
            answer,
            seen: seen.clone(),
        };
        let bridge = self.rt.block_on(Sdk::new(bridge, env).start()).unwrap();
        self.bridges.insert(id, bridge);
        self.ready(id);
        (id, seen)
    }
    fn ready(&mut self, id: Id) -> Connection {
        self.until("a bridge", |s| {
            let w = s.connection(id).unwrap().wire.as_ref().unwrap();
            w.online && w.settings.is_some()
        });
        self.app.state.connection(id).unwrap().clone()
    }
    /// Events that a bridge finds by itself.
    pub fn push(&mut self, connection: Id, mut events: Vec<Value>) {
        let keys: Vec<_> = events.iter().map(|e| e["id"].clone()).collect();
        let scopes = &self.app.state.connection(connection).unwrap().scopes;
        for e in &mut events {
            e["scope"] = json!(scopes[0]);
        }
        let events = events
            .into_iter()
            .map(|e| serde_json::from_value(e).unwrap())
            .collect();
        let ctx = self.bridges[&connection].ctx().clone();
        self.rt.block_on(ctx.push_events(events)).unwrap();
        self.until("pushed events", |s| {
            keys.iter()
                .all(|k| s.events.iter().any(|e| *k == json!(e.data.key)))
        });
    }
    /// Events that a bridge finds while the app does something else. None of them is handled yet.
    pub fn flood(&mut self, connection: Id, mut events: Vec<Value>) {
        let scopes = &self.app.state.connection(connection).unwrap().scopes;
        for e in &mut events {
            e["scope"] = json!(scopes[0]);
        }
        let ctx = self.bridges[&connection].ctx().clone();
        self.rt.spawn(async move {
            for e in events {
                let e = serde_json::from_value(e).unwrap();
                ctx.push_events(vec![e]).await.unwrap();
            }
        });
    }
    pub fn restart(&mut self) {
        reopen(&mut self.app, self.dir.path());
    }
    /// Runs the app until something has happened, whatever else is still going on.
    pub fn run_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            assert!(
                Instant::now() < end,
                "no {what}: {:?}",
                self.app.state.tasks
            );
            self.app.tick();
            if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.app.handle(m);
            }
        }
    }
    /// Handles what comes in for a moment, whatever it is.
    pub fn turn(&mut self) {
        if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(20)) {
            self.app.handle(m);
        }
    }
    /// Handles what comes in without starting any work.
    pub fn until(&mut self, what: &str, done: impl Fn(&State) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&self.app.state) {
            let Ok(m) = self.rx.recv_deadline(end) else {
                panic!("no {what}: {:?}", self.app.state.connections);
            };
            self.app.handle(m);
        }
    }
    /// Runs the app until nothing is left to do. Returns each card that appeared, in order.
    /// `decide` answers it as the person, or leaves it waiting.
    pub fn settle(&mut self, decide: impl Fn(&Proposal) -> Option<bool>) -> Vec<Proposal> {
        let end = Instant::now() + Duration::from_secs(90);
        let first = self.app.state.next;
        let mut cards: Vec<Proposal> = vec![];
        loop {
            self.app.tick();
            let waiting = self.app.state.proposals.iter();
            let waiting: Vec<_> = waiting
                .filter(|p| p.id > first && p.status == Status::Pending)
                .filter(|p| !cards.iter().any(|c| c.id == p.id))
                .cloned()
                .collect();
            for p in waiting {
                if let Some(ok) = decide(&p) {
                    self.decide(&p, ok);
                }
                cards.push(p);
            }
            let s = &self.app.state;
            let busy = s.tasks.iter().any(|t| !terminal(&t.status))
                || s.proposals.iter().any(|p| p.status == Status::Sending);
            if !busy && self.rx.is_empty() {
                assert_eq!(self.notes("error"), Vec::<String>::new());
                return cards;
            }
            assert!(
                Instant::now() < end,
                "still busy: {:?} {:?}",
                s.tasks,
                s.proposals
            );
            if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(20)) {
                self.app.handle(m);
            }
        }
    }
    pub fn decide(&mut self, p: &Proposal, ok: bool) {
        let done = self.app.change(|s| s.decide(p.id, p.revision, ok));
        assert!(done, "{}", self.app.state.notice);
    }
    pub fn event(&self, key: &str) -> Event {
        let events = &self.app.state.events;
        let found = events.iter().find(|e| e.data.key.starts_with(key));
        found
            .unwrap_or_else(|| {
                let keys: Vec<_> = events.iter().map(|e| &e.data.key).collect();
                panic!("no {key} in {keys:?}")
            })
            .clone()
    }
    /// Links an event as the Sorting Hat would, without waking the Lead.
    pub fn link(&mut self, key: &str) -> Id {
        let (id, stream) = (self.event(key).id, self.stream);
        assert!(self.app.change(|s| {
            let e = s.events.iter_mut().find(|e| e.id == id).unwrap();
            e.links.push(stream);
            e.pending = false;
            Ok(())
        }));
        id
    }
    pub fn permit(&mut self, connection: Id, kind: &str, policy: Policy) {
        let done = self
            .app
            .change(|s| s.command(Command::Policy(connection, kind.into(), policy)));
        assert!(done, "{}", self.app.state.notice);
    }
    pub fn permit_lookups(&mut self, policy: Policy) {
        for c in self.app.state.connections.clone().iter() {
            for kind in &c.reads {
                self.permit(c.id, kind, policy);
            }
        }
    }
    /// What the agent does in each of its turns, as the body of a Python function.
    pub fn plan(&self, code: &str) {
        let code = code.trim_matches('\n').replace('\n', "\n    ");
        std::fs::write(home().join("plan.py"), format!("def turn():\n    {code}\n")).unwrap();
    }
    pub fn say(&mut self, text: &str) {
        let (stream, text) = (self.stream, text.to_owned());
        let send = Command::Send {
            stream,
            text,
            events: vec![],
        };
        assert!(
            self.app.change(|s| s.command(send)),
            "{}",
            self.app.state.notice
        );
    }
    /// A turn of the Lead that nobody asked for.
    pub fn wake(&mut self, event: Id) {
        let stream = self.stream;
        assert!(self.app.change(|s| {
            s.wake(stream, vec![event]);
            Ok(())
        }));
    }
    /// What the agent noted under this key, oldest first.
    pub fn notes(&self, key: &str) -> Vec<String> {
        let rows = std::fs::read_to_string(home().join("notes")).unwrap_or_default();
        rows.lines()
            .map(|l| serde_json::from_str::<(String, Value)>(l).unwrap())
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect()
    }
    pub fn last(&self, key: &str) -> String {
        self.notes(key).pop().unwrap_or_default()
    }
}
impl Drop for Lab {
    fn drop(&mut self) {
        for (_, b) in self.bridges.drain() {
            self.rt.block_on(b.stop(Duration::from_millis(100)));
        }
    }
}
