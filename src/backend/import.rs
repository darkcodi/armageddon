//! Brings over what v0.3.0 had, once. Its database is only read, away from the
//! window and the writer. The rows become a small workspace with IDs from 1 on,
//! which `State::import` adds to the open one in a single commit.
use super::{store::V03_BACKUP, workspace::current, *};
use armageddon_agents::mcp::catalogue::{PinSet, ProposePromise};
use armageddon_proto as p;
use rusqlite::{Connection as Database, OpenFlags, OptionalExtension, params, types::ValueRef};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
};

// Enough to look things up. Whatever is older stays in the old database.
const EVENTS: usize = 10_000;
const EVENT_BYTES: i64 = 32 << 20;
const MESSAGES: usize = 10_000;
const DECISIONS: usize = 5_000;
const SECOND: i64 = 1_000_000_000;
const OPEN: &str = "Still open in v0.3.0. Ask Lead to prepare it again.";

/// The bridge and its ID of an event.
type Key = (String, String);

/// What the old workspace had, with IDs of its own.
pub(super) struct Import {
    state: State,
    /// Old bridges that the open workspace already has, by its ID and account.
    same: Vec<(Id, Id, String)>,
    notice: String,
}

/// A decision and the events it was about, its target first.
struct Decision {
    at: i64,
    about: Vec<Key>,
    row: Proposal,
    /// What a Lead reads about it, to prepare it again. The window has the card.
    draft: String,
}

enum Item {
    Said(Message),
    Decided(Box<Decision>),
}

struct Reader<'a> {
    db: Database,
    root: &'a Path,
    here: &'a [Connection],
    s: State,
    same: Vec<(Id, Id, String)>,
    bridges: HashMap<String, (Id, Source)>,
    streams: HashMap<String, Id>,
    events: HashMap<Key, Id>,
    unread: BTreeSet<&'static str>,
    left: Vec<String>,
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn n(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn parsed(v: &Value) -> Value {
    serde_json::from_str(s(v)).unwrap_or_default()
}
fn clip(text: &str, max: usize) -> String {
    let mut text = text.to_owned();
    text.truncate(text.floor_char_boundary(max));
    text
}
pub(crate) fn shown(path: &Path) -> String {
    let home = crate::runtime::cli::home().ok();
    home.and_then(|home| path.strip_prefix(home).ok())
        .map_or_else(
            || path.display().to_string(),
            |path| format!("~/{}", path.display()),
        )
}

fn open(path: &Path) -> Result<Database, String> {
    let unreadable = || String::from("Unreadable database");
    let mut file = url::Url::from_file_path(path).map_err(|()| unreadable())?;
    // Even a reader would leave files beside a database with a journal.
    let journal = path.with_file_name(format!("{V03_BACKUP}-wal"));
    file.set_query(Some(if journal.metadata().is_ok_and(|m| m.len() > 0) {
        "mode=ro"
    } else {
        "mode=ro&immutable=1"
    }));
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
    let db = Database::open_with_flags(file.as_str(), flags).map_err(|_| unreadable())?;
    let id: i32 = db
        .pragma_query_value(None, "application_id", |row| row.get(0))
        .map_err(|_| unreadable())?;
    (id == store::ARM3).then_some(db).ok_or_else(unreadable)
}

/// `here` is what the open workspace has connected.
pub(super) fn read(dir: &Path, here: &[Connection]) -> Result<Import, String> {
    let path = dir.join(V03_BACKUP);
    let failed = || {
        format!(
            "The data of v0.3.0 could not be read. It stays in {}.",
            shown(&path)
        )
    };
    let mut r = Reader {
        db: open(&path).map_err(|_| failed())?,
        root: &dir.join("bridges"),
        here,
        s: State::default(),
        same: vec![],
        bridges: HashMap::new(),
        streams: HashMap::new(),
        events: HashMap::new(),
        unread: BTreeSet::new(),
        left: vec![],
    };
    r.bridges();
    r.workstreams();
    let mut decisions = r.decisions();
    decisions.extend(r.suggested());
    r.events(decisions.iter().flat_map(|d| d.about.iter().cloned()));
    r.history(decisions);
    r.guidelines();
    if r.s.next == 0 && !r.unread.is_empty() {
        return Err(failed());
    }
    let mut notice = String::from("Imported from v0.3.0.");
    if r.s.next == 0 {
        notice = "There was nothing to import from v0.3.0.".into();
    }
    if !r.s.connections.is_empty() {
        notice.push_str(" Resume your bridges in Settings when you’re ready.");
    }
    notice.push_str(&format!(" The old data stays in {}.", shown(&path)));
    if !r.left.is_empty() {
        notice.push_str(&format!(" Left out: {}.", r.left.join(", ")));
    }
    if !r.unread.is_empty() {
        let names: Vec<_> = r.unread.into_iter().collect();
        notice.push_str(&format!(" Could not be read: {}.", names.join(", ")));
    }
    Ok(Import {
        state: r.s,
        same: r.same,
        notice,
    })
}

/// An empty workspace starts with what v0.3.0 had. Otherwise it's only offered.
pub(super) fn first(dir: &Path, s: &mut State) {
    let path = dir.join(V03_BACKUP);
    if s.imported || path.is_symlink() || !path.is_file() {
        return;
    }
    s.old = Old::Found;
    if s.next != 0 || !s.drafts.is_empty() {
        return;
    }
    if let Err(e) = read(dir, &[]).and_then(|old| s.import(old)) {
        s.notice = e;
    } else if s.next == 0 {
        s.notice.clear();
    }
}

impl Engine {
    pub(super) fn import(&mut self) {
        let Some(dir) = self.sessions.parent().map(Path::to_owned) else {
            return;
        };
        let here = self.state.connections.clone();
        if self.state.old != Old::Found {
            return;
        }
        if self.change(|s| {
            s.notice.clear();
            s.old = Old::Reading;
            Ok(())
        }) {
            // No task or proposal has ID 0.
            self.start(0, true, move |_, _| {
                Update::Import(Box::new(read(&dir, &here)))
            });
        }
    }
}

impl Reader<'_> {
    /// Rows by column. A table that can't be read doesn't keep the others back.
    fn rows(&mut self, what: &'static str, sql: &str) -> Vec<Value> {
        let read = || -> rusqlite::Result<Vec<Value>> {
            let mut q = self.db.prepare(sql)?;
            let names: Vec<String> = q.column_names().map(Into::into).collect();
            q.query_map([], |row| {
                let mut out = Map::new();
                for (i, name) in names.iter().enumerate() {
                    let value = match row.get_ref(i)? {
                        ValueRef::Integer(n) => json!(n),
                        ValueRef::Text(text) => json!(String::from_utf8_lossy(text)),
                        _ => Value::Null,
                    };
                    out.insert(name.clone(), value);
                }
                Ok(Value::Object(out))
            })?
            .collect()
        };
        let rows = read();
        rows.unwrap_or_else(|_| {
            self.unread.insert(what);
            vec![]
        })
    }

    /// Builds after v0.3.0 had one list of guidelines for rules and all others.
    fn later(&self) -> bool {
        let sql = "SELECT 1 FROM sqlite_master WHERE type='table' AND name='guidelines'";
        let found = self.db.query_row(sql, [], |_| Ok(()));
        found.is_ok()
    }

    /// The bridges come over paused. They keep their ID's folder and so their
    /// settings and the record of what they did. Only what was forbidden stays
    /// as it was. Everything else asks again.
    fn bridges(&mut self) {
        let mut env: HashMap<String, BTreeMap<String, Option<String>>> = HashMap::new();
        for row in self.rows("bridges", "SELECT bridge_id, name, value FROM bridge_env") {
            env.entry(s(&row["bridge_id"]).into()).or_default().insert(
                s(&row["name"]).into(),
                row["value"].as_str().map(Into::into),
            );
        }
        let never = self.rows(
            "bridges",
            "SELECT bridge_id, kind FROM autonomy_levels WHERE level='never'
             UNION SELECT bridge_id, kind FROM autonomy_request_levels WHERE level='never'",
        );
        // Nothing here stands for these. Such a rule is still a guideline.
        let mut places = self.rows("bridges", "SELECT bridge_id FROM autonomy_overrides");
        if !self.later() {
            places.extend(self.rows(
                "bridges",
                "SELECT does->>'$.bridge' AS bridge_id FROM rules
                 WHERE enabled=1 AND removed=0 AND does->>'$.does' IN ('never','ask')",
            ));
        }
        let scanned = self.rows(
            "bridges",
            "SELECT bridge_id, scope, max(window_to) AS at FROM scan_reports
             WHERE status='complete' GROUP BY bridge_id, scope",
        );
        for b in self.rows(
            "bridges",
            "SELECT b.*, h.hello FROM bridges b LEFT JOIN hellos h USING(bridge_id)
             ORDER BY b.created_at, b.bridge_id",
        ) {
            let old = s(&b["bridge_id"]);
            let id = self.s.id();
            let builtin = Source::BUILT_INS
                .into_iter()
                .find(|source| source.name().eq_ignore_ascii_case(s(&b["builtin"])));
            let mode = match (s(&b["mode"]), builtin) {
                ("url", _) => BridgeMode::Url,
                ("command", _) => BridgeMode::Command,
                (_, Some(source)) => BridgeMode::Builtin(source),
                _ => continue,
            };
            if b["removing"] == 1 || p::BridgeId::try_from(old).is_err() {
                let source = builtin.unwrap_or(Source::Archived);
                self.bridges.insert(old.into(), (id, source));
                continue;
            }
            let args: Vec<String> = serde_json::from_str(s(&b["args"])).unwrap_or_default();
            let words = std::iter::once(s(&b["path"])).chain(args.iter().map(String::as_str));
            let address = match mode {
                BridgeMode::Builtin(source) => source.name().to_owned(),
                BridgeMode::Url => s(&b["url"]).to_owned(),
                BridgeMode::Command => shlex::try_join(words).unwrap_or_default(),
            };
            let slot = b["keyring_generation"].as_str();
            let v03 = V03 {
                folder: old.into(),
                key: slot.map_or_else(|| format!("bridge/{old}"), |g| format!("bridge-key/{g}")),
                env: env.remove(old).unwrap_or_default(),
                cwd: b["cwd"].as_str().map(Into::into),
                paused: b["enabled"] == 0,
            };
            self.s.connections.push(Connection {
                id,
                name: s(&b["name"]).into(),
                source: Source::Protocol,
                address,
                // Its token is made or found again when it's resumed.
                credential: uuid::Uuid::new_v4().to_string(),
                enabled: true,
                interval: 5,
                revision: 1,
                wire: Some(Box::new(Registration {
                    mode,
                    v03: Some(Box::new(v03)),
                    ..Default::default()
                })),
                ..Default::default()
            });
            if let Some(hello) = b["hello"].as_str() {
                protocol::remembered(&mut self.s, id, hello);
            }
            let Some(c) = self.s.connections.last_mut() else {
                continue;
            };
            c.enabled = false;
            c.status = "Paused".into();
            let its = |row: &&Value| s(&row["bridge_id"]) == old;
            if let Some(w) = &mut c.wire {
                w.online = false;
                let until = |row: &Value| {
                    let at = jiff::Timestamp::from_nanosecond(n(&row["at"]).into()).ok()?;
                    Some((s(&row["scope"]).to_owned(), at.into()))
                };
                w.complete = scanned.iter().filter(its).filter_map(until).collect();
                // Its last hello may not name its places, or be gone.
                if c.scopes.is_empty() {
                    c.scopes = w.complete.keys().cloned().collect();
                }
            }
            c.policies = never
                .iter()
                .filter(its)
                .map(|row| (s(&row["kind"]).to_owned(), Policy::Never))
                .collect();
            // A second one for the same account stays on its own, as it was.
            let free = |other: &&Connection| self.same.iter().all(|(_, id, _)| *id != other.id);
            let mut here = self.here.iter().filter(free);
            if let Some(other) = here.find(|other| same(self.root, c, other)) {
                self.same.push((id, other.id, other.account.clone()));
            }
            let source = builtin.unwrap_or(Source::Protocol);
            self.bridges.insert(old.into(), (id, source));
        }
        let mut kept = self.s.connections.iter();
        if kept.any(|c| places.iter().any(|row| s(&row["bridge_id"]) == c.folder())) {
            self.left.push("permissions for single places".into());
        }
    }

    fn workstreams(&mut self) {
        for w in self.rows(
            "workstreams",
            "SELECT id, title, state FROM workstreams ORDER BY created_at, id",
        ) {
            let id = self.s.id();
            self.streams.insert(s(&w["id"]).into(), id);
            self.s.streams.push(Workspace {
                id,
                name: s(&w["title"]).into(),
                archived: matches!(s(&w["state"]), "done" | "archived"),
                ..Default::default()
            });
        }
        let mut refused = vec![];
        for row in self.rows(
            "folders",
            "SELECT workstream_id, path FROM workstream_folders ORDER BY added_at, path",
        ) {
            let Some(w) = self.stream(&row).filter(|w| !w.archived) else {
                continue;
            };
            match workspace::folder(s(&row["path"])) {
                Ok(path) if w.folders.contains(&path) => {}
                Ok(path) => w.folders.push(path),
                Err(_) => refused.push(s(&row["path"]).to_owned()),
            }
        }
        match refused.as_slice() {
            [] => {}
            [path] => self.left.push(format!("access to {path}")),
            all => self.left.push(format!("access to {} folders", all.len())),
        }
        for row in self.rows(
            "promises",
            "SELECT workstream_id, to_json, text, due_date FROM commitments
             WHERE done_at IS NULL ORDER BY created_at, id",
        ) {
            let to = person(&parsed(&row["to_json"]));
            let promise = json!(ProposePromise {
                to: (!to.is_empty()).then_some(to),
                text: s(&row["text"]).into(),
                due: row["due_date"].as_str().map(Into::into),
            });
            if let Some(w) = self.stream(&row) {
                w.promises.push(promise);
            }
        }
        // Pins have no end here. Those that had one were for a moment.
        for row in self.rows(
            "pins",
            "SELECT s.workstream_id, p.key, p.title, p.blocks FROM pins p
             JOIN agent_sessions s ON s.id=p.session
             WHERE p.kind='agent' AND p.gone IS NULL AND p.until IS NULL
             ORDER BY p.updated_at, p.seq",
        ) {
            let pin =
                json!({"key":row["key"],"title":row["title"],"blocks":parsed(&row["blocks"])});
            if let Ok(pin) = serde_json::from_value::<PinSet>(pin)
                && let Some(w) = self.stream(&row)
            {
                w.pins.insert(pin.key.to_string(), json!(pin));
            }
        }
    }

    fn stream(&mut self, row: &Value) -> Option<&mut Workspace> {
        let id = self.streams.get(s(&row["workstream_id"]))?;
        self.s.streams.iter_mut().find(|w| w.id == *id)
    }

    /// Decisions are history. An open one can't be approved here, because its
    /// checks were v0.3.0's.
    fn decisions(&mut self) -> Vec<Decision> {
        // The person's own words have no context. The draft that they changed does.
        let sql = format!(
            "SELECT p.created_at, p.workstream_id, p.bridge_id, p.kind, p.suggestion, p.state,
                 p.about, p.place, p.target, r.payload,
                 (SELECT json_group_array(json_array(e.value->>'$.bridge',
                      e.value->>'$.event.id', e.value->>'$.event.subject'))
                  FROM json_each((SELECT d.context FROM revisions d
                      WHERE d.proposal_id=p.id AND d.n<=p.revision AND d.context IS NOT NULL
                      ORDER BY d.n DESC LIMIT 1), '$.events') e) AS events
             FROM proposals p LEFT JOIN revisions r ON r.proposal_id=p.id AND r.n=p.revision
             ORDER BY p.seq DESC LIMIT {}",
            DECISIONS + 1
        );
        let mut rows = self.rows("decisions", &sql);
        if rows.len() > DECISIONS {
            rows.truncate(DECISIONS);
            self.left.push("older decisions".into());
        }
        let mut out = vec![];
        for row in rows.iter().rev() {
            let id = self.streams.get(s(&row["workstream_id"])).copied();
            let state = parsed(&row["state"]);
            let Some((status, note)) = outcome(&state) else {
                continue;
            };
            // Without its workstream only an unconfirmed action still matters.
            if id.is_none() && status != Status::Unknown {
                continue;
            }
            let mut decision = Decision {
                at: n(&row["created_at"]),
                about: vec![],
                row: Proposal {
                    stream: id.unwrap_or_default(),
                    status,
                    note,
                    ..Default::default()
                },
                draft: String::new(),
            };
            let suggested = parsed(&row["suggestion"]);
            let (kind, what) = if row["suggestion"].is_null() {
                self.action(&mut decision, row, &state["approval"]);
                (&row["kind"], &row["payload"])
            } else if suggestion(&mut decision.row, &suggested) {
                (&suggested["suggestion"], &row["suggestion"])
            } else {
                continue;
            };
            if decision.row.note == OPEN {
                let marked = "Draft from v0.3.0, never sent";
                let (to, shown) = (s(&row["target"]), &decision.row.target);
                let draft = [marked, s(kind), to, shown, s(what)].join("\n");
                decision.draft = clip(&draft, 16_384);
            }
            out.push(decision);
        }
        out
    }

    fn action(&self, d: &mut Decision, row: &Value, approval: &Value) {
        let (kind, bridge) = (s(&row["kind"]), s(&row["bridge_id"]));
        let (payload, target) = (parsed(&row["payload"]), s(&row["target"]));
        let events = parsed(&row["events"]);
        let (mut about, more): (Vec<_>, Vec<_>) = events
            .as_array()
            .into_iter()
            .flatten()
            .partition(|e| e[0] == *bridge && (e[1] == *target || e[2] == *target));
        about.extend(more);
        d.about = about
            .into_iter()
            .take(25)
            .map(|e| (s(&e[0]).to_owned(), s(&e[1]).to_owned()))
            .collect();
        let id = self.bridges.get(bridge).map(|b| b.0);
        let c = id.and_then(|id| self.s.connection(id));
        let name = c.map_or(bridge, |c| &c.name);
        let place = parsed(&row["place"]);
        if kind == "git.push" {
            let (remote, branch) = (s(&payload["remote"]), s(&payload["branch"]));
            let (base, new) = (s(&payload["base"]), s(&payload["new"]));
            d.row.change = Change::Push;
            d.row.target = format!("{remote} · {branch} · {base} → {new}");
            d.row.body = clip(s(&payload["message"]), 16_384);
            d.row.payload["origin"] = json!(remote);
            d.row.payload["branch"] = json!(branch);
            return;
        }
        d.row.change = Change::Action(kind.into());
        d.row.body = clip(&body(kind, &payload), 16_384);
        let label = place["label"].as_str().unwrap_or(target);
        d.row.target = [
            format!("{name} · {label}"),
            person(&parsed(&row["about"])),
            clip(s(&place["url"]), 2048),
        ]
        .into_iter()
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
        d.row.item = id.map(|connection| crate::domain::Item {
            connection,
            id: target.into(),
            title: label.into(),
            url: clip(s(&place["url"]), 2048),
        });
        if d.row.status == Status::Unknown
            && let Some(c) = c
        {
            // The bridge knows by this key what became of it. The empty action
            // can't be sent.
            let at = s(&approval["at"]).parse::<jiff::Timestamp>();
            d.row.payload["wire"] = json!({"bridge":c.id,"key":approval["idempotency_key"],
                "started":at.map_or(0, |at| at.as_second()),"action":{}});
        }
    }

    /// Workstreams that the Sorting Hat had suggested. Creating one is local,
    /// so an open suggestion stays open.
    fn suggested(&mut self) -> Vec<Decision> {
        let mut about: HashMap<String, Vec<Key>> = HashMap::new();
        for row in self.rows(
            "decisions",
            "SELECT * FROM workstream_proposal_events ORDER BY linked_at, rowid",
        ) {
            about
                .entry(s(&row["proposal_id"]).into())
                .or_default()
                .push(key(&row));
        }
        let sql = format!(
            "SELECT id, title, goal, state, resolved_workstream_id, created_at
             FROM workstream_proposals ORDER BY created_at DESC, id LIMIT {DECISIONS}"
        );
        let mut out = vec![];
        for row in self.rows("decisions", &sql) {
            let id = self.streams.get(s(&row["resolved_workstream_id"])).copied();
            let into = id.and_then(|id| self.s.stream(id));
            let (status, note) = match (s(&row["state"]), into) {
                ("pending", _) if row["goal"].is_string() => {
                    (Status::Pending, format!("Goal: {}", s(&row["goal"])))
                }
                ("pending", _) => (Status::Pending, String::new()),
                ("discarded", _) => (Status::Rejected, String::new()),
                ("merged", Some(w)) => (Status::Approved, format!("Merged into “{}”.", w.name)),
                ("approved", Some(_)) => (Status::Approved, String::new()),
                _ => continue,
            };
            out.push(Decision {
                at: n(&row["created_at"]),
                about: about.remove(s(&row["id"])).unwrap_or_default(),
                row: Proposal {
                    stream: id.unwrap_or_default(),
                    body: clip(s(&row["title"]), 200),
                    status,
                    note,
                    ..Default::default()
                },
                draft: String::new(),
            });
        }
        out
    }

    fn events(&mut self, about: impl Iterator<Item = Key>) {
        let mut links: HashMap<Key, Vec<Id>> = HashMap::new();
        for row in self.rows(
            "events",
            "SELECT * FROM workstream_events ORDER BY linked_at, workstream_id",
        ) {
            if let Some(&id) = self.streams.get(s(&row["workstream_id"])) {
                links.entry(key(&row)).or_default().push(id);
            }
        }
        let needed = links.keys().cloned().chain(about).collect();
        if self.load(&needed, links).is_err() {
            self.unread.insert("events");
        }
    }

    /// The newest events, after those that something here refers to. Deleted ones
    /// and answers to an agent's own lookups only come if they are needed.
    fn load(
        &mut self,
        needed: &HashSet<Key>,
        mut links: HashMap<Key, Vec<Id>>,
    ) -> rusqlite::Result<()> {
        let mut first = vec![];
        let mut one = self
            .db
            .prepare("SELECT rowid, octet_length(event) FROM events WHERE bridge_id=? AND id=?")?;
        for (bridge, id) in needed {
            let row = one.query_row(params![bridge, id], |r| Ok((r.get(0)?, r.get(1)?)));
            first.extend(row.optional()?);
        }
        first.sort_unstable_by(|a, b| b.cmp(a));
        let mut newest = self.db.prepare(
            "SELECT e.rowid, octet_length(e.event) FROM events e
             LEFT JOIN requests r ON r.request_id=e.request_id
             WHERE e.deleted=0 AND (e.request_id IS NULL OR r.kind='scan')
             ORDER BY e.rowid DESC",
        )?;
        let newest = newest.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut chosen = BTreeSet::new();
        let mut bytes = 0;
        for row in first.into_iter().map(Ok).chain(newest) {
            let (rowid, size): (i64, i64) = row?;
            if chosen.contains(&rowid) {
                continue;
            }
            bytes += size;
            if chosen.len() == EVENTS || bytes > EVENT_BYTES {
                self.left.push("older events".into());
                break;
            }
            chosen.insert(rowid);
        }
        let mut one = self.db.prepare(
            "SELECT e.bridge_id, e.id, e.deleted, e.received_at, e.event, r.kind FROM events e
             LEFT JOIN requests r ON r.request_id=e.request_id WHERE e.rowid=?",
        )?;
        for rowid in chosen {
            let (key, deleted, received, text, request): (Key, bool, i64, String, Option<String>) =
                one.query_row([rowid], |r| {
                    let key = (r.get(0)?, r.get(1)?);
                    Ok((key, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                })?;
            let Ok(mut event) = serde_json::from_str::<p::Event>(&text) else {
                self.unread.insert("some events");
                continue;
            };
            event.deleted |= deleted;
            let scan = event.request_id.clone();
            let scan = scan.filter(|_| request.as_deref() == Some("scan"));
            let (connection, source) = *self
                .bridges
                .entry(key.0.clone())
                .or_insert_with(|| (self.s.id(), Source::Archived));
            let id = self.s.id();
            self.s.events.push(Event {
                id,
                connection,
                source,
                data: protocol::delivery(event, scan.as_ref()),
                received: received / SECOND,
                revision: 1,
                links: links.remove(&key).unwrap_or_default(),
                ..Default::default()
            });
            self.events.insert(key, id);
        }
        Ok(())
    }

    /// Chats with Leads, notes and decisions in the order they happened.
    fn history(&mut self, decisions: Vec<Decision>) {
        let mut said: Vec<(i64, Id, &str, String)> = vec![];
        for row in self.rows("notes", "SELECT workstream_id, text, at FROM notes") {
            if let Some(&id) = self.streams.get(s(&row["workstream_id"])) {
                said.push((n(&row["at"]), id, "Note", s(&row["text"]).into()));
            }
        }
        let sql = format!(
            "SELECT s.workstream_id, e.session_seq, e.at, e.entry FROM agent_entries e
             JOIN agent_sessions s ON s.seq=e.session_seq
             WHERE s.kind='lead' AND e.entry->>'entry' NOT IN ('tool','diff','ask','subagent_spawned')
             ORDER BY e.at DESC, e.session_seq DESC, e.n DESC LIMIT {}",
            2 * MESSAGES
        );
        // A question that still waited is history too, because the agent that asked is gone.
        let asked = format!(
            "SELECT s.workstream_id, a.session_seq, a.asked_at AS at, a.what, a.ended_at,
                 coalesce(a.answer->>'$.text',
                     a.what->>('$.choices['||(a.answer->>'$.index')||'].title')) AS answer
             FROM agent_asks a JOIN agent_sessions s ON s.seq=a.session_seq
             WHERE s.kind='lead' AND a.kind='question' AND a.state_name IN ('waiting','answered')
             ORDER BY a.asked_at DESC, a.seq DESC LIMIT {MESSAGES}"
        );
        let mut rows = self.rows("questions", &asked);
        rows.extend(self.rows("chats", &sql));
        rows.reverse();
        rows.sort_by_key(|row| n(&row["at"]));
        // What Lead wrote in one go is one message, up to the next draft, question or turn.
        let mut open: BTreeMap<i64, (i64, Id, &str, String)> = BTreeMap::new();
        for row in &rows {
            let Some(&id) = self.streams.get(s(&row["workstream_id"])) else {
                continue;
            };
            let entry = parsed(&row["entry"]);
            let (session, at, text) = (n(&row["session_seq"]), n(&row["at"]), s(&entry["text"]));
            if entry["entry"] == "words" {
                let words = open
                    .entry(session)
                    .or_insert((at, id, "Lead", String::new()));
                if !words.3.is_empty() {
                    words.3.push_str("\n\n");
                }
                words.3.push_str(text);
                continue;
            }
            said.extend(open.remove(&session));
            if entry["entry"] == "you" {
                said.push((at, id, "You", text.into()));
            }
            let what = parsed(&row["what"]);
            if let Some(question) = what["question"].as_str() {
                let choices = what["choices"].as_array().into_iter().flatten();
                let lines = std::iter::once(question).chain(choices.map(|c| s(&c["title"])));
                let text = lines.collect::<Vec<_>>().join("\n• ");
                said.push((at, id, "Lead", text));
            }
            if let Some(answer) = row["answer"].as_str() {
                said.push((n(&row["ended_at"]), id, "You", answer.into()));
            }
        }
        said.extend(open.into_values());
        said.sort_by_key(|(at, ..)| *at);
        if said.len() > MESSAGES {
            said.drain(..said.len() - MESSAGES);
            self.left.push("older messages".into());
        }
        let said = said.into_iter().map(|(at, stream, author, text)| {
            let message = Message {
                stream,
                at: at / SECOND,
                author: author.into(),
                text: clip(&text, 32_768),
                ..Default::default()
            };
            (at, Item::Said(message))
        });
        let decided = decisions
            .into_iter()
            .map(|d| (d.at, Item::Decided(d.into())));
        let mut log: Vec<_> = said.chain(decided).collect();
        log.sort_by_key(|(at, _)| *at);
        for (_, item) in log {
            match item {
                Item::Said(message) => {
                    let id = self.s.id();
                    self.s.messages.push(Message { id, ..message });
                }
                Item::Decided(d) => self.decided(*d),
            }
        }
        // A Lead gets the end of the chat. What was still open belongs there.
        let open = |m: &Message| m.proposal.is_some() && !m.text.is_empty();
        let (open, rest): (Vec<_>, Vec<_>) = self.s.messages.drain(..).partition(open);
        self.s.messages.extend(rest);
        for message in open {
            let id = self.s.id();
            self.s.messages.push(Message { id, ..message });
        }
        // The last thing in the chat, so that the next Lead can't miss it.
        for row in self.rows(
            "goals",
            "SELECT id AS workstream_id, goal, updated_at FROM workstreams
             WHERE goal IS NOT NULL ORDER BY created_at, id",
        ) {
            if let Some(&stream) = self.streams.get(s(&row["workstream_id"])) {
                let id = self.s.id();
                self.s.messages.push(Message {
                    id,
                    stream,
                    at: n(&row["updated_at"]) / SECOND,
                    author: "Note".into(),
                    text: format!("Goal: {}", s(&row["goal"])),
                    ..Default::default()
                });
            }
        }
    }

    fn decided(&mut self, d: Decision) {
        let (at, mut row) = (d.at / SECOND, d.row);
        for key in &d.about {
            if let Some(&id) = self.events.get(key)
                && !row.events.contains(&id)
            {
                row.events.push(id);
            }
        }
        let open = row.status == Status::Pending;
        row.payload["v03"] = true.into();
        if let Some(e) = row.events.first().and_then(|&id| self.s.event(id)) {
            // The first event stands for the target, if it is about that.
            row.item = row.item.filter(|item| {
                let its = e.data.key == item.id || e.data.target["object"] == item.id;
                e.connection != item.connection || !its
            });
            if row.change == Change::Create {
                row.target = crate::event::headline(e);
            }
        }
        let id = self.s.id();
        if row.stream != 0 && row.change != Change::Create || open {
            let message = self.s.id();
            self.s.messages.push(Message {
                id: message,
                stream: row.stream,
                at: if open { now() } else { at },
                author: "Proposal".into(),
                text: d.draft,
                proposal: Some(id),
                ..Default::default()
            });
        }
        self.s.proposals.push(Proposal {
            id,
            at,
            revision: 1,
            ..row
        });
    }

    fn guidelines(&mut self) {
        let sql = if self.later() {
            "SELECT scope='categorizer' AS sorting, name, text FROM guidelines
             WHERE enabled=1 ORDER BY created_at, id"
        } else {
            "SELECT 0 AS sorting, name, prompt AS text FROM playbooks WHERE enabled=1
             UNION ALL SELECT 0, '', name FROM rules WHERE enabled=1 AND removed=0
             UNION ALL SELECT 0, '', text FROM memories WHERE removed=0
             UNION ALL SELECT 1, '', categorizer_notes FROM agent_settings"
        };
        for row in self.rows("guidelines", sql) {
            let (name, text) = (s(&row["name"]).trim(), s(&row["text"]).trim());
            let text = [name, text].join("\n");
            if !text.trim().is_empty() {
                let id = self.s.id();
                self.s.guidelines.push(Guideline {
                    id,
                    revision: 1,
                    sorting: Some(row["sorting"] == 1),
                    text: clip(text.trim(), 16_384),
                });
            }
        }
    }
}

fn key(row: &Value) -> Key {
    (s(&row["bridge_id"]).into(), s(&row["event_id"]).into())
}

fn person(actor: &Value) -> String {
    let name = actor["display_name"].as_str().or(actor["name"].as_str());
    clip(name.unwrap_or_default(), 128)
}

// An account's ID alone doesn't tell two servers apart.
fn same(root: &Path, a: &Connection, b: &Connection) -> bool {
    let mode = |c: &Connection| c.wire.as_ref().map(|w| w.mode);
    if a.account.is_empty() || a.account != b.account || mode(a) != mode(b) {
        return false;
    }
    match mode(a) {
        Some(BridgeMode::Builtin(source)) => {
            let site = |c: &Connection| site(&root.join(c.folder()), source);
            site(a).is_some_and(|here| Some(here) == site(b))
        }
        Some(BridgeMode::Command) => shlex::split(&a.address) == shlex::split(&b.address),
        _ => a.address == b.address,
    }
}

fn site(dir: &Path, source: Source) -> Option<Vec<String>> {
    let keys: &[&str] = match source {
        Source::Slack => &[],
        Source::Jira => &["site"],
        Source::Sentry => &["base_url", "organization"],
        _ => &["base_url"],
    };
    let saved: Value = match std::fs::read(dir.join("settings.json")) {
        Ok(saved) => serde_json::from_slice(&saved).ok()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Null,
        Err(_) => return None,
    };
    let schema = providers::schema(source).ok()?;
    let value = |key: &&str| {
        let value = saved["values"][*key].as_str();
        let value = value.or(schema["properties"][*key]["default"].as_str())?;
        Some(value.trim_end_matches('/').to_owned())
    };
    keys.iter().map(value).collect()
}

fn outcome(state: &Value) -> Option<(Status, String)> {
    let superseded = |why: &str| (Status::Superseded, why.into());
    Some(match s(&state["state"]) {
        "sent" => match s(&state["receipt"]["url"]) {
            "" => (Status::Sent, String::new()),
            url => (Status::Sent, format!("Confirmed · {}", clip(url, 2048))),
        },
        "failed" => (Status::Failed, clip(s(&state["error"]["message"]), 1024)),
        "unknown" | "sending" => (
            Status::Unknown,
            "Interrupted. Check the destination before taking further action.".into(),
        ),
        "accepted" => (Status::Approved, String::new()),
        "rejected" => (Status::Rejected, clip(s(&state["reason"]), 1024)),
        "dismissed" => (Status::Rejected, "Dismissed".into()),
        "hidden" => (Status::Rejected, "Hidden by a rule".into()),
        "withdrawn" => (Status::Withdrawn, String::new()),
        "pending" | "counting_down" | "deferred" => superseded(OPEN),
        "not_sent" => superseded("Not sent, because something had changed."),
        "expired" => superseded("Not sent in time."),
        "stale" => superseded("Outdated before you decided."),
        _ => return None,
    })
}

fn body(kind: &str, payload: &Value) -> String {
    match kind {
        "message.send" | "message.reply" | "ticket.comment" | "change.comment" => {
            s(&payload["text"]).into()
        }
        "message.react" => s(&payload["emoji"]).into(),
        "ticket.assign" => s(&payload["assignee"]).into(),
        "ticket.transition" => [s(&payload["to_status"]), s(&payload["comment"])]
            .join("\n")
            .trim_end()
            .into(),
        "change.approve" => "approve".into(),
        _ => serde_json::to_string_pretty(payload).unwrap_or_default(),
    }
}

/// Later builds dropped the other kinds, and nothing here stands for them.
fn suggestion(row: &mut Proposal, a: &Value) -> bool {
    let line = |keys: &[&str]| {
        let words = keys.iter().map(|key| s(&a[*key])).collect::<Vec<_>>();
        clip(words.join("\n").trim_end(), 16_384)
    };
    (row.change, row.target, row.body) = match s(&a["suggestion"]) {
        "workstream.add_folder" => (
            Change::AddFolder,
            "Grant access to this local folder".into(),
            line(&["path", "reason"]),
        ),
        "subagent.launch" => (
            Change::Delegate,
            line(&["title"]),
            line(&["capability", "task", "why"]),
        ),
        "promise.add" => (Change::Promise, person(&a["to"]), line(&["text", "due"])),
        _ => return false,
    };
    true
}

impl State {
    /// Adds what v0.3.0 had. Everything here stays as it is, and nothing that
    /// comes in waits to be sorted or wakes an agent.
    pub(super) fn import(&mut self, old: Import) -> Result<(), String> {
        current(!self.imported)?;
        let Import {
            state: mut s,
            same,
            notice,
        } = old;
        let base = self.next;
        // A bridge may have gone while the old data was read.
        let same: HashMap<Id, Id> = same
            .into_iter()
            .filter(|(_, id, account)| self.connection(*id).is_some_and(|c| c.account == *account))
            .map(|(old, id, _)| (old, id))
            .collect();
        let bridge = |id: Id| same.get(&id).copied().unwrap_or(base + id);
        for mut c in s.connections.drain(..) {
            let Some(id) = same.get(&c.id) else {
                c.id += base;
                self.connections.push(c);
                continue;
            };
            // Its credentials go when the connection that is here already does.
            let here = self.connections.iter_mut().find(|here| here.id == *id);
            if let (Some(w), Some(old)) = (here.and_then(|here| here.wire.as_mut()), c.wire) {
                w.replaced = old.v03;
            }
        }
        for mut w in s.streams.drain(..) {
            w.id += base;
            // Lead could only read in these folders. What is off here stays off.
            for tool in ["Edit", "Write", "Bash"] {
                let on = matches!(
                    self.settings.tools.get(tool),
                    Some(Policy::Always | Policy::Ask)
                );
                if on && !w.folders.is_empty() {
                    w.overrides.insert(tool.into(), Policy::Ask);
                }
            }
            self.streams.push(w);
        }

        // The same item under the same bridge is one event. It only gets the
        // links it had.
        let known: HashMap<(Id, &str), Id> = self
            .events
            .iter()
            .filter(|e| same.values().any(|id| *id == e.connection))
            .map(|e| ((e.connection, e.data.key.as_str()), e.id))
            .collect();
        let (mut ids, mut linked, mut added) = (HashMap::new(), vec![], vec![]);
        for mut e in s.events.drain(..) {
            e.connection = bridge(e.connection);
            e.links.iter_mut().for_each(|id| *id += base);
            if let Some(&id) = known.get(&(e.connection, e.data.key.as_str())) {
                ids.insert(e.id, id);
                linked.push((id, e.links));
            } else {
                e.id += base;
                added.push(e);
            }
        }
        for (id, links) in linked.into_iter().filter(|(_, links)| !links.is_empty()) {
            if let Ok(i) = self.events.binary_search_by_key(&id, |e| e.id) {
                self.events[i].links.extend(links);
                self.events[i].pending = false;
            }
            self.detach_from_suggestion(id);
        }
        for field in [stale::COMMIT, stale::STATUS] {
            let read = |e: &&Event| stale::known(e, field, Id::MAX).is_some();
            let read = self.events.iter().filter(read).map(stale::topic);
            let told = self.proposals.iter().flat_map(|p| &p.told);
            let told = told.filter(|t| t.field == field && !t.value.is_empty());
            let here: HashSet<_> = read.chain(told.map(|t| t.about.clone())).collect();
            for e in &mut added {
                if here.contains(&stale::topic(e)) {
                    stale::older(e, field);
                }
            }
        }
        self.events.extend(added);
        let event = |id: &mut Id| *id = ids.get(id).copied().unwrap_or(base + *id);

        let mut taken: HashSet<Id> = self
            .proposals
            .iter()
            .filter(|p| p.pending_stream_key().is_some())
            .flat_map(|p| p.events.iter().copied())
            .collect();
        for mut p in s.proposals.drain(..) {
            p.id += base;
            if p.stream != 0 {
                p.stream += base;
            }
            p.events.iter_mut().for_each(event);
            if let Some(id) = p.payload.pointer_mut("/wire/bridge") {
                *id = json!(bridge(id.as_u64().unwrap_or_default()));
            }
            if let Some(item) = &mut p.item {
                item.connection = bridge(item.connection);
            }
            // An open suggestion can only take what nothing else has.
            if p.pending_stream_key().is_some() {
                p.events.retain(|id| {
                    self.event(*id).is_some_and(|e| e.links.is_empty()) && taken.insert(*id)
                });
                if p.events.is_empty() {
                    workspace::stale(&mut p, "Its events are assigned already.");
                }
            }
            self.proposals.push(p);
        }
        for mut m in s.messages.drain(..) {
            m.id += base;
            if m.stream != 0 {
                m.stream += base;
            }
            if let Some(id) = &mut m.proposal {
                *id += base;
                let row = self.proposals.binary_search_by_key(id, |p| p.id);
                m.events = row.map_or(vec![], |i| self.proposals[i].events.clone());
            }
            self.messages.push(m);
        }
        for mut g in s.guidelines.drain(..) {
            let known = |old: &Guideline| old.sorting == g.sorting && old.text == g.text;
            if !self.guidelines.iter().any(known) {
                g.id += base;
                self.guidelines.push(g);
            }
        }
        self.next = base + s.next;
        self.intake_cursor = Some(self.next);
        self.imported = true;
        self.old = Old::None;
        self.notice = notice;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
