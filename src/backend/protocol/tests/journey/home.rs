//! A profile of its own, its coordinator, and the services that it can connect.
use super::*;
use std::collections::BTreeMap;

pub struct Home {
    pub app: Engine,
    rx: Receiver<Update>,
    /// The services run on it.
    _rt: Runtime,
    pub gitlab: Arc<Mutex<World>>,
    pub jira: Arc<Mutex<Jira>>,
    pub slack: Slack,
    /// Where GitLab and Jira are.
    urls: [String; 2],
    dir: tempfile::TempDir,
    /// All that has waited for the person at any time, which is what a notification would tell.
    pub waited: BTreeSet<Id>,
    /// How many batches `sorted` has returned.
    told: usize,
    /// How long the coordinator took for its steps since the last look at them: the longest, all
    /// together, and how many there were.
    pub steps: BTreeMap<String, (Duration, Duration, usize)>,
}

fn open(dir: &std::path::Path) -> (Engine, Receiver<Update>) {
    let (store, state) = open_profile(dir).unwrap();
    let (out, rx) = bounded(64);
    let dir = dir.to_owned();
    let (closing, view) = (Arc::default(), View::default());
    let app = Engine::new(dir, store, state, out, closing, view, Context::default());
    (app, rx)
}

impl Home {
    /// The first start on a computer that has never had a profile.
    pub fn new() -> Self {
        std::fs::create_dir(home().join("armageddon-test-keys")).unwrap();
        let rt = runtime().unwrap();
        let mut world = World::default();
        world.token = Some(GITLAB_TOKEN.into());
        let (gitlab, jira) = (Arc::new(Mutex::new(world)), Arc::<Mutex<Jira>>::default());
        let urls = [
            rt.block_on(World::serve(gitlab.clone())),
            rt.block_on(Jira::serve(jira.clone())),
        ];
        let slack = Slack::default();
        slack.save();
        std::fs::write(home().join("sorts"), "").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (app, rx) = open(dir.path());
        Self {
            app,
            rx,
            _rt: rt,
            gitlab,
            jira,
            slack,
            urls,
            dir,
            waited: BTreeSet::new(),
            told: 0,
            steps: BTreeMap::new(),
        }
    }
    pub fn folder(&self) -> &std::path::Path {
        self.dir.path()
    }
    pub fn state(&self) -> &State {
        &self.app.state
    }

    // ---- What the person does ----

    pub fn send(&mut self, c: Command) {
        self.app.obey(Command::ClearNotice);
        self.timed("a command", |home| home.app.obey(c));
        assert_eq!(self.state().notice, "");
    }
    /// Does what can't be done, and returns what the window says about it.
    pub fn refused(&mut self, c: Command) -> String {
        let before = self.state().clone();
        self.app.obey(Command::ClearNotice);
        self.app.obey(c);
        let mut after = self.state().clone();
        let why = std::mem::take(&mut after.notice);
        after.notice.clone_from(&before.notice);
        assert!(after == before && !why.is_empty(), "{why}");
        why
    }
    pub fn go(&mut self, m: Move) {
        self.send(Command::Setup(m));
    }
    /// The form for a service, filled in with this token.
    pub fn form(&self, source: Source, token: &str, history: Lookback) -> Command {
        let [gitlab, jira] = &self.urls;
        let mut put = match source {
            Source::GitLab => json!({"secrets":{"token":token},"values":{"base_url":gitlab,
                "projects":["pay/api"],"interval_minutes":60,"request_budget_per_min":1200}}),
            Source::Jira => json!({"secrets":{"api_token":token},"values":{"site":jira,
                "email":"zed@example.com","projects":["PAY"],"interval_minutes":60,
                "request_budget_per_min":1200}}),
            Source::Slack => json!({"values":{"channels":[PAYMENTS],"watch_dms":true,
                "watch_mentions":true,"interval_minutes":60}}),
            _ => panic!("There is no {}", source.name()),
        };
        put["base_revision"] = json!("r0");
        Command::ConnectBuiltin {
            source,
            name: source.name().into(),
            previous: None,
            settings: Box::new(serde_json::from_value(put).unwrap()),
            history,
        }
    }
    pub fn connect(&mut self, source: Source, back: Lookback) -> Id {
        let token = match source {
            Source::Jira => JIRA_TOKEN,
            _ => GITLAB_TOKEN,
        };
        let form = self.form(source, token, back);
        self.send(form);
        self.signed_in(source)
    }
    /// All three services, in a profile whose setup was skipped.
    pub fn at_work(back: Lookback, tell: impl FnOnce(&mut Self)) -> (Self, [Id; 3]) {
        let mut home = Self::new();
        tell(&mut home);
        home.go(Move::Skip);
        let ids = SERVICES.map(|source| home.connect(source, back));
        home.imported();
        (home, ids)
    }

    // ---- What happens meanwhile ----

    fn timed(&mut self, what: &str, step: impl FnOnce(&mut Self)) {
        let start = (Instant::now(), at_work());
        step(self);
        let took = match (at_work(), start.1) {
            (Some(now), Some(then)) => now - then,
            _ => start.0.elapsed(),
        };
        let (longest, all, count) = self.steps.entry(what.into()).or_default();
        (*longest, *all, *count) = (took.max(*longest), *all + took, *count + 1);
    }
    /// One round of the coordinator.
    pub fn round(&mut self) {
        if let Ok(m) = self.rx.recv_timeout(Duration::from_millis(20)) {
            self.timed(&kind(&m), |home| home.app.handle(m));
        }
        self.timed("a tick", |home| home.app.tick());
        assert!(!self.app.halted, "{}", self.state().notice);
        let s = self.state();
        assert!(!s.setup.holding || s.sort_at.is_none() && !s.sorting);
        let waiting = self.app.state.waiting();
        self.waited.extend(waiting.iter().map(|item| match item {
            Waiting::Question(m) => m.id,
            Waiting::Subagent(t) => t.id,
            Waiting::Decision(p) => p.id,
        }));
    }
    pub fn until(&mut self, what: &str, done: impl Fn(&State) -> bool) {
        self.until_here(what, |home| done(home.state()));
    }
    pub fn until_here(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(self) {
            if Instant::now() > end {
                let s = self.state();
                let all = s.connections.iter();
                let status: Vec<_> = all
                    .map(|c| (&c.name, &c.status, c.import_summary(now()).state))
                    .collect();
                panic!(
                    "no {what}: {status:?} {:?} {:?} {:?}",
                    s.tasks,
                    s.reviews.last().map(|d| (&d.stage, &d.missing)),
                    self.notes("error")
                );
            }
            self.round();
        }
    }
    pub fn signed_in(&mut self, source: Source) -> Id {
        let ready = |c: &Connection| {
            let wire = c.wire.as_ref().unwrap();
            c.builtin() == Some(source)
                && !c.account.is_empty()
                && protocol::ready(c)
                && wire.settings.is_some()
        };
        self.until(source.name(), |s| s.connections.iter().any(ready));
        self.of(source).id
    }
    pub fn of(&self, source: Source) -> &Connection {
        let mut all = self.state().connections.iter();
        all.find(|c| c.builtin() == Some(source) && c.enabled)
            .unwrap()
    }
    /// Until every import has done all that it can, and the first scans are over.
    pub fn imported(&mut self) {
        self.until("import", |s| {
            s.connections.iter().filter(|c| c.enabled).all(|c| {
                let wire = c.wire.as_ref().unwrap();
                let over = !matches!(
                    c.import_summary(now()).state,
                    Progress::Running(_) | Progress::Waiting
                );
                over && c.history.asked.is_none() && wire.reports.len() == c.scopes.len()
            })
        });
    }
    /// Has the bridges look for what is new, and waits until they have.
    pub fn scan(&mut self) {
        self.until("the bridges", |s| {
            s.connections
                .iter()
                .filter(|c| c.enabled)
                .all(protocol::ready)
        });
        let ids = self.state().connections.iter().filter(|c| c.enabled);
        let ids: Vec<_> = ids.map(|c| c.id).collect();
        for id in ids {
            let last = |s: &State| {
                let wire = s.connection(id).unwrap().wire.as_ref().unwrap();
                let reports = wire.reports.values();
                reports.map(|r| r.scan_id.clone()).collect::<Vec<_>>()
            };
            let before = last(self.state());
            self.send(Command::Scan(id));
            self.until("scan", |s| {
                let now = last(s);
                now.len() == before.len() && now.iter().all(|id| !before.contains(id))
            });
        }
    }
    /// Until no agent and no lookup is at work any more.
    pub fn quiet(&mut self) {
        self.until("rest", |s| {
            s.tasks.iter().all(|t| terminal(&t.status))
                && s.proposals.iter().all(|p| p.status != Status::Sending)
        });
        assert_eq!(self.notes("error"), Vec::<String>::new());
    }
    /// The usual pause before a batch, and the one after the last, is over.
    pub fn later(&mut self) {
        assert!(self.app.change(|s| {
            s.events.iter_mut().for_each(|e| e.received -= 600);
            s.batches.iter_mut().for_each(|b| b.at -= 600);
            Ok(())
        }));
    }
    /// Lets the Sorting Hat sort all that waits. Returns what it was given since the last time: the
    /// events and the guidelines of each batch.
    pub fn sorted(&mut self) -> Vec<(Vec<Id>, Vec<String>)> {
        while self.state().sort_at.is_some() || self.state().sorting {
            self.later();
            self.round();
            self.until("sorting", |s| !s.sorting);
            let failed = |t: &&Task| t.role == "Sort" && t.status == "Failed";
            assert_eq!(self.state().tasks.iter().find(failed), None);
        }
        self.quiet();
        let batches = self.batches().split_off(self.told);
        self.told += batches.len();
        batches
    }
    /// All batches that the Sorting Hat was given so far.
    pub fn batches(&self) -> Vec<(Vec<Id>, Vec<String>)> {
        let row = |text: &String| {
            let row: Value = serde_json::from_str(text).unwrap();
            let ids = serde_json::from_value(row["ids"].clone()).unwrap();
            (ids, serde_json::from_value(row["rules"].clone()).unwrap())
        };
        self.notes("sorted").iter().map(row).collect()
    }

    // ---- The end of the app, and its next start ----

    fn reopen(&mut self) {
        // The old one lets go of the profile first.
        let other = tempfile::tempdir().unwrap();
        (self.app, self.rx) = open(other.path());
        (self.app, self.rx) = open(self.dir.path());
    }
    /// The person closes the window, and opens it again.
    pub fn restart(&mut self) {
        self.app.closing.store(true, Ordering::Release);
        let rx = std::mem::replace(&mut self.rx, crossbeam_channel::never());
        self.app.close(rx);
        self.reopen();
    }
    /// The app is killed, and starts again.
    pub fn crash(&mut self) {
        self.app.closing.store(true, Ordering::Release);
        self.reopen();
    }

    // ---- What came of it ----

    pub fn event(&self, key: &str) -> &Event {
        let mut events = self.state().events.iter();
        events.find(|e| e.data.key == key).unwrap_or_else(|| {
            let keys: Vec<_> = self.state().events.iter().map(|e| &e.data.key).collect();
            panic!("no {key} in {keys:#?}")
        })
    }
    pub fn has(&self, key: &str) -> bool {
        self.state().events.iter().any(|e| e.data.key == key)
    }
    pub fn pending(&self) -> Vec<Id> {
        let events = self.state().events.iter().filter(|e| e.pending);
        events.map(|e| e.id).collect()
    }
    pub fn review(&self) -> &Discovery {
        self.state().reviews.last().unwrap()
    }
    pub fn draft(&self, title: &str) -> &Draft {
        let mut drafts = self.review().drafts.iter();
        drafts.find(|d| d.title == title).unwrap_or_else(|| {
            let titles: Vec<_> = self.review().drafts.iter().map(|d| &d.title).collect();
            panic!("no {title} in {titles:?}, {:?}", self.review().stage)
        })
    }
    /// How often each service was asked for something.
    pub fn calls(&self) -> [usize; 3] {
        let (gitlab, jira) = (self.gitlab.lock().unwrap(), self.jira.lock().unwrap());
        [gitlab.reads.len(), jira.reads.len(), self.slack.calls()]
    }
    pub fn plan(&self, code: &str) {
        let code = code.trim_matches('\n').replace('\n', "\n    ");
        let path = home().join("plan.py");
        std::fs::write(path, format!("{TOOLS}\ndef turn():\n    {code}\n")).unwrap();
    }
    /// Makes or removes a file that tells the stand-in for Claude Code how to be.
    pub fn flag(&self, name: &str, on: bool) {
        let path = home().join(name);
        if on {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }
    /// What an agent has noted under this key, oldest first.
    pub fn notes(&self, key: &str) -> Vec<String> {
        let rows = std::fs::read_to_string(home().join("notes")).unwrap_or_default();
        rows.lines()
            .map(|l| serde_json::from_str::<(String, Value)>(l).unwrap())
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
            .collect()
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        if thread::panicking() {
            let notes = std::fs::read_to_string(home().join("notes")).unwrap_or_default();
            let start = notes.floor_char_boundary(notes.len().saturating_sub(12_000));
            println!("The agents noted:\n{}", notes.get(start..).unwrap());
            println!("The last review: {:#?}", self.state().reviews.last());
        }
    }
}
/// How long this thread has been at work, without the time that other programs took meanwhile. Only
/// Linux says so.
fn at_work() -> Option<Duration> {
    let all = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let nanos = all.split_whitespace().next()?.parse().ok()?;
    Some(Duration::from_nanos(nanos))
}
pub const SERVICES: [Source; 3] = [Source::GitLab, Source::Slack, Source::Jira];

/// What the turns of a review have at hand.
const TOOLS: &str = r##"
task, review = data["task"], data.get("review") or {}
def edit(*operations):
    said = call("review_edit", revision=review["revision"], operations=list(operations))
    if said.startswith("{") and "refused" not in json.loads(said):
        now = json.loads(said)
        review.update(revision=now["revision"], drafts=now["drafts"])
    return said
def named(title): return next(d["draft"] for d in review["drafts"] if d["title"] == title)
def make(c, title=None, **more):
    # A draft of a candidate, for the workstream that has some of it already.
    places = c.get("workstreams")
    if places: more["workstream"] = places[0]["id"]
    if "state" in c: more.update(state=c["state"], state_because=c["state_because"])
    return dict(op="create", title=title or c["title"], candidate=c["candidate"], **more)
"##;

fn kind(m: &Update) -> String {
    match m {
        Update::Claude(..) => "a tool of an agent".into(),
        Update::Wire(m) => {
            let push = serde_json::to_string(&m.push).unwrap_or_default();
            let name = push.split('"').nth(1).unwrap_or_default();
            format!("a bridge: {name}")
        }
        Update::Turn(..) => "the end of a turn".into(),
        Update::Progress(..) => "the progress of a turn".into(),
        Update::Action(..) => "the end of an action".into(),
        Update::Search(..) => "the result of a search".into(),
        Update::Agent(_) => "the sign-in".into(),
    }
}
