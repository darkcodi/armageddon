use super::*;
use crate::providers;
use armageddon_proto as p;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use workspace::{stale, text};
use zeroize::Zeroizing;

pub(super) const SERVICE: &str = "dev.armageddon.bridge";
const OLD_SERVICE: &str = "dev.armageddon-new.bridge";
const V03_SERVICE: &str = "armageddon";
const LOCKED: &str = "Unlock your OS credential store or replace this token in Settings.";
const OUTSIDE: &str = "Not linked to this workstream.";
pub(super) const SENT_BEFORE: &str = "The same was already sent.";
// Do not let an in-flight migration recreate a token after disconnect.
static TOKEN_MOVE: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(super) use super::tests::Entry;
#[cfg(not(test))]
pub(super) use keyring::Entry;

/// The note of an action that waits, with what the person has to know in any case.
pub(super) fn note(outside: bool, note: &str, again: bool) -> String {
    let rest = note.replace(OUTSIDE, "").replace(SENT_BEFORE, "");
    let before = if outside { OUTSIDE } else { "" };
    let after = if again { SENT_BEFORE } else { "" };
    let notes = [before, rest.trim(), after].into_iter();
    let notes: Vec<_> = notes.filter(|note| !note.is_empty()).collect();
    notes.join(" ")
}

pub(super) fn entry(service: &str, key: &str) -> Result<Entry, String> {
    Entry::new(service, key).map_err(|_| "Unable to open the OS credential store.".into())
}

pub(super) fn forget(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Ok(());
    }
    let _guard = TOKEN_MOVE.lock().map_err(|_| LOCKED)?;
    let mut failed = false;
    for service in [OLD_SERVICE, SERVICE, super::protocol::PROVIDER_SERVICE] {
        if !matches!(
            entry(service, key)?.delete_credential(),
            Ok(()) | Err(keyring::Error::NoEntry)
        ) {
            failed = true;
        }
    }
    if failed {
        return Err(
            "Connection removed, but the OS credential store could not delete the token.".into(),
        );
    }
    Ok(())
}

/// What v0.3.0 kept in one keyring item for a bridge.
#[derive(Deserialize)]
struct V03Item {
    token: p::Secret,
    #[serde(default)]
    env: BTreeMap<String, p::Secret>,
}
fn v03_item(v03: &V03) -> Result<V03Item, String> {
    const GONE: &str = "Its credentials from v0.3.0 are gone. Connect this bridge again.";
    let item = match entry(V03_SERVICE, &v03.key)?.get_password() {
        Ok(item) => Zeroizing::new(item),
        Err(keyring::Error::NoEntry) => return Err(GONE.into()),
        Err(_) => return Err(LOCKED.into()),
    };
    serde_json::from_str(&item).map_err(|_| GONE.into())
}
/// Adds the secret variables that v0.3.0 started a bridge's program with. Only
/// the keyring keeps them.
pub(super) fn with_variables(c: &Connection) -> Result<Connection, String> {
    let mut c = c.clone();
    if let Some(v03) = c.wire.as_mut().and_then(|w| w.v03.as_mut())
        && v03.env.values().any(Option::is_none)
    {
        let secret = v03_item(v03)?.env;
        for (name, value) in &mut v03.env {
            let known = || secret.get(name).map(|v| v.expose().to_owned());
            *value = value.take().or_else(known);
        }
    }
    Ok(c)
}
/// Deletes what v0.3.0 had stored for a bridge that is disconnected.
pub(super) fn forget_v03(root: &std::path::Path, c: &Connection) -> Result<(), String> {
    let old = c.wire.iter().flat_map(|w| [&w.v03, &w.replaced]).flatten();
    for v03 in old {
        let file = std::fs::remove_file(root.join(&v03.folder).join("secrets.json"));
        let item = entry(V03_SERVICE, &v03.key)?.delete_credential();
        if !matches!(item, Ok(()) | Err(keyring::Error::NoEntry))
            || file.is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound)
        {
            return Err("Connection removed, but its credentials from v0.3.0 remain.".into());
        }
    }
    Ok(())
}

pub(super) fn secret(c: &Connection) -> Result<Zeroizing<String>, String> {
    if !c.source.needs_token() {
        return Ok(Zeroizing::new(String::new()));
    }
    let _guard = TOKEN_MOVE.lock().map_err(|_| LOCKED)?;
    let current = entry(SERVICE, &c.credential)?;
    match current.get_password() {
        Ok(token) => return Ok(Zeroizing::new(token)),
        Err(keyring::Error::NoEntry) => {}
        Err(_) => return Err(LOCKED.into()),
    }
    // Migrate on demand, including explicit profiles and previously paused
    // connections. Never remove the original before confirming the new copy.
    let old = entry(OLD_SERVICE, &c.credential)?;
    let v03 = c
        .wire
        .as_ref()
        .and_then(|w| Some((w.mode, w.v03.as_ref()?)));
    let token = match (old.get_password(), v03) {
        (Ok(token), _) => Zeroizing::new(token),
        // A bridge that runs on its own knows only the token it was given. The
        // others are told theirs when they start.
        (Err(keyring::Error::NoEntry), Some((BridgeMode::Url, v03))) => {
            Zeroizing::new(v03_item(v03)?.token.expose().to_owned())
        }
        (Err(keyring::Error::NoEntry), Some(_)) => super::protocol::token()?,
        (Err(_), _) => return Err(LOCKED.into()),
    };
    current.set_password(&token).map_err(|_| LOCKED)?;
    let saved = Zeroizing::new(current.get_password().map_err(|_| LOCKED)?);
    if saved != token {
        return Err("Could not verify the migrated bridge token.".into());
    }
    // If cleanup fails, disconnect or rotation retries both services.
    let _ = old.delete_credential();
    Ok(token)
}

pub(super) const SCANNING: &str = "Scanning…";
fn check(c: &Connection) -> Result<(), String> {
    text(&c.name, 128)?;
    text(&c.address, 2048)?;
    if !(1..=60).contains(&c.interval) {
        return Err("Scan interval must be 1–60 minutes".into());
    }
    if !Source::BUILT_INS.contains(&c.source) {
        return Err("Unsupported bridge".into());
    }
    let address = url::Url::parse(&c.address).map_err(|_| "Enter an HTTPS URL")?;
    if address.scheme() != "https"
        || !address.username().is_empty()
        || address.password().is_some()
        || address.host().is_none()
        || address.query().is_some()
        || address.fragment().is_some()
    {
        return Err(
            "Use an HTTPS address without embedded credentials, queries or fragments.".into(),
        );
    }
    if c.source == Source::Slack {
        if c.scopes.is_empty() && !c.mentions && !c.dms {
            return Err("Choose mentions, direct messages or a Slack channel.".into());
        }
        if c.scopes.iter().any(|s| !providers::is_conversation_id(s)) {
            return Err("Enter channel IDs from Slack channel details.".into());
        }
    }
    let mut unique = HashSet::new();
    for scope in &c.scopes {
        let key = if c.source == Source::Splunk {
            scope
                .split_once('=')
                .ok_or("Use name=query for each Splunk scope")?
                .0
        } else {
            scope.as_str()
        };
        if scope.len() > 4224
            || key.trim().is_empty()
            || key.starts_with('@')
            || !unique.insert(key)
        {
            return Err("Use distinct, non-empty watch names.".into());
        }
    }
    Ok(())
}
impl State {
    // A direct connection has no SDK state. Keep its settings and credential
    // until the user confirms the replacement. Never run it or reuse approvals.
    pub(super) fn pause_direct_connections(&mut self) {
        let mut paused = Vec::new();
        for c in &mut self.connections {
            if c.wire.is_none() {
                // One that the person had paused doesn't ask to be reconnected.
                if c.enabled || c.status != "Paused" {
                    c.status = "Reconnect to start this bridge".into();
                }
                if c.enabled {
                    c.enabled = false;
                    c.revision += 1;
                }
                c.policies.clear();
                paused.push(c.id);
            }
        }
        for id in paused {
            self.invalidate(id);
        }
    }
    pub(super) fn invalidate(&mut self, id: Id) {
        let events: HashSet<_> = self
            .events
            .iter()
            .filter(|e| e.connection == id)
            .map(|e| e.id)
            .collect();
        for p in &mut self.proposals {
            if matches!(p.change, Change::Action(_) | Change::Read(_))
                && (p.events.iter().any(|e| events.contains(e))
                    || p.item.as_ref().is_some_and(|i| i.connection == id))
            {
                stale(p, "Connection changed")
            }
        }
    }
    pub(super) fn bridge(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Connect { connection, secret } => {
                let mut c = *connection;
                let secret = Zeroizing::new(secret);
                if c.source == Source::Protocol {
                    return self.register(c, secret);
                }
                if !self.demo || c.wire.is_some() {
                    return Err("Use a managed bridge connection.".into());
                }
                if c.source == Source::Slack {
                    c.address = providers::SLACK_MCP.into();
                    c.username.clear();
                    if !secret.is_empty() {
                        return Err("Slack uses your Claude Code connection.".into());
                    }
                }
                check(&c)?;
                c.account.clear();
                c.last_scan = 0;
                c.coverage.clear();
                c.watches.clear();
                let mut resumed = false;
                c.credential.clear();
                c.policies.clear();
                if c.id != 0 {
                    let old = self.connection(c.id).ok_or("Connection removed")?;
                    if old.revision != c.revision
                        || old.address != c.address
                        || old.username != c.username
                        || old.source != c.source
                    {
                        return Err(
                            "Identity or version changed. Add a new connection instead.".into()
                        );
                    }
                    c.account.clone_from(&old.account);
                    c.credential.clone_from(&old.credential);
                    c.policies.clone_from(&old.policies);
                    resumed = !old.enabled && c.enabled;
                    c.coverage.clone_from(&old.coverage);
                    c.watches.clone_from(&old.watches);
                }
                c.prepare_scans(now(), resumed);
                (c.actions, c.reads) = providers::capabilities(c.source);
                c.status = if c.enabled { "Ready" } else { "Paused" }.into();
                c.revision += 1;
                if c.id == 0 {
                    c.id = self.id();
                    self.connections.push(c);
                } else {
                    self.invalidate(c.id);
                    let i = self
                        .connections
                        .iter()
                        .position(|old| old.id == c.id)
                        .ok_or("Connection removed")?;
                    self.connections[i] = c;
                }
            }
            Command::Enable(id, on) => {
                let c = self
                    .connections
                    .iter_mut()
                    .find(|c| c.id == id)
                    .ok_or("Connection removed")?;
                if on && !self.demo && c.wire.is_none() {
                    return Err("Reconnect this bridge in Settings.".into());
                }
                c.prepare_scans(now(), on && !c.enabled);
                c.enabled = on;
                if let Some(w) = &mut c.wire {
                    w.online = false;
                    w.settings = None;
                }
                c.revision += 1;
                c.last_scan = 0;
                c.status = if on { "Ready" } else { "Paused" }.into();
                self.invalidate(id);
            }
            Command::Policy(id, kind, level) => {
                let c = self
                    .connections
                    .iter_mut()
                    .find(|c| c.id == id)
                    .ok_or("Connection removed")?;
                if !(c.actions.contains(&kind) || c.reads.contains(&kind))
                    || matches!(level,Policy::Countdown(n) if !(1..=3600).contains(&n)||c.reads.contains(&kind))
                {
                    return Err("Unsupported permission".into());
                }
                c.policies.insert(kind.clone(), level);
                for i in 0..self.proposals.len() {
                    let p = &self.proposals[i];
                    let open = matches!(p.status, Status::Pending | Status::Countdown(_));
                    let same = matches!(&p.change,Change::Action(k)|Change::Read(k) if *k==kind);
                    if !open || !same || self.carrier(p) != Some(id) {
                        continue;
                    }
                    let p = &mut self.proposals[i];
                    if level == Policy::Never {
                        stale(p, "Permission revoked")
                    } else if p.status != Status::Pending {
                        p.status = Status::Pending;
                        p.revision += 1;
                    }
                }
            }
            Command::Disconnect(id) => {
                self.invalidate(id);
                self.connections.retain(|c| c.id != id);
            }
            Command::Scan(id) => {
                let c = self
                    .connections
                    .iter_mut()
                    .find(|c| c.id == id && c.enabled)
                    .ok_or("Resume this bridge before scanning")?;
                if c.status != SCANNING {
                    c.last_scan = 0;
                }
            }
            _ => return Err("Unsupported bridge command".into()),
        }
        Ok(())
    }
    pub(super) fn scanned(&mut self, id: Id, rev: u64, at: Time, result: Result<Scan, String>) {
        let Some(c) = self
            .connections
            .iter_mut()
            .find(|c| c.id == id && c.revision == rev && c.enabled)
        else {
            return;
        };
        let result = result.and_then(|scan| {
            if !c.account.is_empty() && c.account != scan.account {
                return Err("Account changed. Reconnect separately.".into());
            }
            Ok(scan)
        });
        let scan = match result {
            Ok(scan) => scan,
            Err(e) => {
                // Credential, identity and transport failures can happen
                // before a provider returns any per-watch reports.
                let reports = c
                    .scan_windows(at)
                    .into_iter()
                    .map(|(scope, window)| Coverage {
                        scope: scope.into(),
                        at,
                        window: Some(window),
                        error: Some(e.clone()),
                        ..Default::default()
                    })
                    .collect();
                c.record_scans(reports, at);
                c.status = format!("Failed · {e}");
                return;
            }
        };
        c.account = scan.account;
        if c.wire.is_none() || !scan.coverage.is_empty() {
            c.record_scans(scan.coverage, at);
        }
        let mut keys: HashMap<_, _> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| e.connection == id)
            .map(|(idx, e)| (e.data.key.clone(), idx))
            .collect();
        let mut arrivals = vec![];
        let mut added = 0;
        for mut data in scan.deliveries {
            if data.key.is_empty() {
                continue;
            }
            if let Some(&idx) = keys.get(&data.key) {
                stale::keep_place(&self.events[idx].data, &mut data);
                // An answer to a lookup belongs to the agent that asked. Once a scan finds the
                // same item, it is sorted like any other.
                let e = &self.events[idx];
                let first_scan = e.data.target["requested"] == true
                    && data.target["requested"] != true
                    && data.target["own"] != true
                    && data.target["deleted"] != true
                    && e.links.is_empty()
                    && e.removed_links.is_empty()
                    && !self
                        .batches
                        .iter()
                        .any(|b| b.decisions.iter().any(|d| d.event == e.id))
                    && !c.is_history(&data);
                if first_scan {
                    self.events[idx].pending = true;
                }
                let event = &mut self.events[idx];
                if stale::edited(event, &data) {
                    self.next += 1;
                    if data.target["deleted"] == true {
                        event.pending = false;
                    }
                    stale::refresh(event, data, &mut self.next);
                    event.revision += 1;
                    event.changed = self.next;
                    arrivals.push(idx);
                } else if stale::refresh(event, data, &mut self.next) {
                    arrivals.push(idx);
                }
                continue;
            }
            keys.insert(data.key.clone(), self.events.len());
            arrivals.push(self.events.len());
            self.next += 1;
            let pending = self.next > self.intake_cursor.unwrap_or_default()
                && !c.is_history(&data)
                && data.target["own"] != true
                && data.target["deleted"] != true
                && data.target["requested"] != true;
            self.events.push(Event {
                id: self.next,
                source: c.builtin().unwrap_or(c.source),
                connection: id,
                data,
                received: at,
                changed: 0,
                moved: [None, None],
                pending,
                revision: 1,
                links: vec![],
                removed_links: vec![],
            });
            added += 1;
        }
        let state = if c.scan_due(at) {
            "Catching up"
        } else if c.watches.values().all(|w| !w.incomplete()) {
            "Complete"
        } else if c.watches.values().all(|w| w.failed()) {
            "Failed"
        } else {
            "Partial"
        };
        if c.wire.is_none() {
            c.status = format!("{state} · {added} new");
        }
        if !arrivals.is_empty() {
            self.intake_cursor = Some(self.next);
            self.review_changes(Some(&arrivals));
        }
    }
    // A rewritten message or a second delivery for the same thread must
    // not bypass the hold on a write whose outcome is still unknown.
    fn unresolved(&self, p: &Proposal) -> bool {
        let event = |p: &Proposal| p.target_event().and_then(|id| self.event(id));
        self.proposals.iter().any(|other| {
            other.id != p.id
                && other.status == Status::Unknown
                && other.change == p.change
                && match &p.change {
                    Change::Action(_) => {
                        let place = self.place(p);
                        place.is_some() && place == self.place(other)
                            || event(p).zip(event(other)).is_some_and(|(a, b)| {
                                a.connection == b.connection
                                    && (a.id == b.id
                                        || (a.data.target["object"].is_string()
                                            && a.data.target["object"] == b.data.target["object"]))
                            })
                    }
                    Change::Push => code::branch(p) == code::branch(other),
                    Change::Tool(_) => p.payload == other.payload && p.body == other.body,
                    _ => false,
                }
        })
    }
    pub(super) fn check_dispatch(&self, p: &Proposal) -> Result<(), String> {
        if !self.stream(p.stream).is_some_and(|s| !s.archived) {
            return Err("Workstream archived".into());
        }
        // The card names v0.3.0's destination. From here it could go somewhere else.
        if p.imported() {
            return Err("This came from v0.3.0. Ask Lead to prepare it again.".into());
        }
        if self.unresolved(p) {
            return Err("Resolve the unconfirmed operation for this destination first.".into());
        }
        if let Change::Tool(key) = &p.change {
            if web::obsolete(p) {
                return Err(web::CHANGED.into());
            }
            return ((key.starts_with("mcp:")
                || matches!(key.as_str(), "Bash" | "WebFetch" | "WebSearch"))
                && self.settings.tools.get(key) == Some(&Policy::Ask))
            .then_some(())
            .ok_or("Tool access revoked".into());
        }
        if matches!(p.change, Change::Push) {
            if let Some(a) = p.payload.get("commit_request") {
                return self
                    .stream(p.stream)
                    .filter(|w| {
                        !w.archived
                            && w.folders
                                .iter()
                                .any(|f| Some(f.as_str()) == a["folder"].as_str())
                    })
                    .map(|_| ())
                    .ok_or("Folder access revoked".into());
            }
            if code::adds_files(p) && self.settings.tools.get("Write") != Some(&Policy::Ask) {
                return Err("Adding files is disabled".into());
            }
            if !matches!(
                self.settings.tools.get("Edit"),
                Some(Policy::Always | Policy::Ask)
            ) {
                return Err("Editing is disabled".into());
            }
            return Ok(());
        }
        let (kind, read) = match &p.change {
            Change::Read(k) => (k, true),
            Change::Action(k) => (k, false),
            _ => return Err("Invalid operation".into()),
        };
        if let Some(new) = self.outdated(p, p.id) {
            return Err(providers::outdated(&new.why));
        }
        let target = p.target_event();
        if p.events.iter().any(|id| {
            Some(*id) != target
                && !p.unlinked.contains(id)
                && !self.event(*id).is_some_and(|e| e.links.contains(&p.stream))
        }) {
            return Err("Supporting evidence is no longer linked".into());
        }
        let c = self
            .carrier(p)
            .and_then(|id| self.connection(id))
            .filter(|c| c.enabled && c.revision == p.base && !c.account.is_empty())
            .ok_or("Check the bridge settings and rescan")?;
        // What was outside when it was drafted has the person's own approval.
        if !p.outside && self.outside(p, c) {
            return Err("Event is no longer linked".into());
        }
        // Linking and sorting raise the revision of an event. Edits were looked for above.
        let bound = |mut binding: serde_json::Value| {
            for e in binding["evidence"].as_array_mut().into_iter().flatten() {
                if let Some(revision) = e.get_mut(1) {
                    revision.take();
                }
            }
            binding
        };
        if c.wire.is_some() && bound(p.payload["binding"].clone()) != bound(self.bridge_binding(p)?)
        {
            return Err(providers::outdated(undelivered::CHANGED));
        }
        if c.policies.get(kind) == Some(&Policy::Never)
            || !(if read { &c.reads } else { &c.actions }).contains(kind)
        {
            return Err("This operation is disabled".into());
        }
        self.away(p).map_or(Ok(()), |(_, why)| Err(why))
    }
    /// Why a bridge doesn't offer this to agents.
    pub(super) fn withheld(c: &Connection, change: &Change) -> Option<String> {
        let (kind, offered) = match change {
            Change::Read(k) => (k, &c.reads),
            Change::Action(k) => (k, &c.actions),
            _ => return Some("Unsupported bridge operation".into()),
        };
        if !c.enabled {
            Some(format!(
                "{} is paused. The person can resume it in Settings.",
                c.name
            ))
        } else if !offered.contains(kind) {
            Some(format!("{} doesn't offer {kind}.", c.name))
        } else {
            (c.policies.get(kind) == Some(&Policy::Never))
                .then(|| format!("The person has turned {kind} off for {}.", c.name))
        }
    }
    pub(super) fn outline(&self, stream: Id, a: &Action, read: bool) -> Proposal {
        let target = a.aim.item.is_none().then_some(a.event);
        let events: Vec<_> = target.into_iter().chain(a.depends_on.clone()).collect();
        let mut payload = serde_json::json!({"binding":{"basis":self.basis(a, &events)}});
        if a.aim.item.is_some() || a.aim.reply.is_some() {
            // For `date_drafts`. An earlier build that saves the draft keeps only its payload.
            payload["aim"] = serde_json::json!([a.aim.item, a.aim.reply]);
        }
        Proposal {
            stream,
            payload,
            events,
            item: a.aim.item.clone(),
            reply: a.aim.reply.clone(),
            requester: a.aim.requester,
            body: a.body.clone(),
            change: if read {
                Change::Read(a.kind.clone())
            } else {
                Change::Action(a.kind.clone())
            },
            ..Default::default()
        }
    }
    // An agent waits for its own answer, so another agent can look up the same thing.
    pub(super) fn same_agent(&self, a: Option<Id>, b: Option<Id>) -> bool {
        let task = |id: Option<Id>| self.tasks.iter().find(|t| Some(t.id) == id);
        let sub = |id| task(id).filter(|t| t.role == "Subagent");
        match (sub(a), sub(b)) {
            (Some(x), Some(y)) => {
                x.id == y.id
                    || x.session
                        .as_ref()
                        .is_some_and(|x| y.session.as_ref().is_some_and(|y| x.id == y.id))
            }
            (x, y) => x.is_none() && y.is_none(),
        }
    }
    /// Why an agent doesn't get the same lookup or draft again. True if this was sent before and
    /// the person has written since, maybe to have it done once more.
    pub(super) fn repeats(&self, row: &Proposal, observed: Id) -> Result<bool, String> {
        let (kind, read) = match &row.change {
            Change::Read(k) => (k.as_str(), true),
            Change::Action(k) => (k.as_str(), false),
            _ => return Ok(false),
        };
        let Some(place) = self.place(row) else {
            return Ok(false);
        };
        // A text repeats itself in the same words. Another action does when it makes the same
        // change to the same state, so a new commit can be approved again.
        let text = kind.ends_with(".comment") || matches!(kind, "message.reply" | "message.send");
        let binding = self.bridge_binding(row).unwrap_or_default();
        let on_event = |p: &Proposal| {
            p.target_event()
                .is_some_and(|e| row.target_event() == Some(e))
        };
        let same = |p: &&Proposal| {
            let before = &p.payload["binding"]["hash"];
            p.stream == row.stream
                && p.change == row.change
                && (on_event(p) || self.place(p).as_ref() == Some(&place))
                && if read || text || !before.is_string() || !binding.is_object() {
                    p.body == row.body
                        && p.reply.as_ref().map(|r| &r.id) == row.reply.as_ref().map(|r| &r.id)
                } else {
                    *before == binding["hash"]
                }
        };
        let news = |p: &Proposal| {
            let commits = self.commit(p).zip(self.commit(row));
            commits.is_some_and(|((_, before), (_, now))| before != now)
                || self.events.iter().any(|e| {
                    stale::changed(e) > p.id
                        && e.data.target["own"] != true
                        && self.goes(kind, e) == place
                })
        };
        let mut before = self.proposals.iter().rev().filter(same);
        let sent = |p: &Proposal| !read && p.status == Status::Sent && (on_event(p) || !news(p));
        let asked = |p: &Proposal| {
            let sent = p.payload["wire"]["answered"].as_u64().unwrap_or(p.id);
            self.messages.iter().any(|m| {
                m.stream == row.stream && m.author == "You" && m.id > sent && m.id <= observed
            })
        };
        let blocks = |p: &&Proposal| match p.status {
            Status::Pending | Status::Countdown(_) | Status::Approved | Status::Sending => {
                !read || self.same_agent(p.requester, row.requester)
            }
            Status::Sent => sent(p) && !asked(p),
            Status::Unknown => !read,
            _ => false,
        };
        let Some(p) = before.clone().find(blocks) else {
            // With a standing permission, nothing else would stop an agent that looks again
            // after every answer. The person's word and news start it over.
            let mut messages = self.messages.iter().rev();
            let start = messages
                .find(|m| m.stream == row.stream && matches!(m.author.as_str(), "You" | "Wake"));
            let start = start.map_or(0, |m| m.id);
            let again = before.clone().take_while(|p| p.id > start);
            let again = again.filter(|p| self.same_agent(p.requester, row.requester));
            let again = again.take_while(|p| self.holds(p));
            if read && again.take(5).count() == 5 {
                return Err("You have looked this up 5 times in a row. Work with the last answer. If you are waiting for a change, tell the person and end your turn.".into());
            }
            return Ok(before.any(sent));
        };
        let id = claude::proposal_id(p.id);
        Err(match (read, &p.status) {
            (true, Status::Pending) => format!(
                "The same lookup, {id}, is waiting for the person's approval. Its answer arrives as a new message."
            ),
            (true, _) => format!(
                "The same lookup, {id}, is still running. Its answer arrives as a new message."
            ),
            (_, Status::Pending | Status::Countdown(_)) => format!(
                "The same draft, {id}, is already waiting. Withdraw it first to replace it."
            ),
            (_, Status::Unknown) => format!(
                "The same action, {id}, was sent, but nobody knows yet whether it arrived. The person has to check that first."
            ),
            (_, Status::Sent) => format!(
                "The same action, {id}, was already sent. Propose something only if it adds to that."
            ),
            _ => format!("The same action, {id}, is being sent."),
        })
    }
    pub(super) fn suggest_action(
        &mut self,
        stream: Id,
        action: Action,
        read: bool,
        force_review: bool,
    ) -> Result<(), String> {
        let mut draft = self.outline(stream, &action, read);
        let id = self.carrier(&draft).ok_or("Missing action target")?;
        let c = self.connection(id).ok_or("Connection removed")?;
        let observed = action.observed.unwrap_or(self.next);
        let again = match self.repeats(&draft, observed) {
            Ok(again) if Self::withheld(c, &draft.change).is_none() => again,
            _ => return Ok(()),
        };
        let target = draft.target_event().and_then(|id| self.event(id));
        draft.outside = self.outside(&draft, c);
        // Whatever the permission says, an agent can't write to the rest of the world alone, and
        // not the same twice.
        let in_review = force_review;
        let force_review = force_review || draft.outside || again;
        draft.status = match c.policies.get(&action.kind).copied().unwrap_or_default() {
            _ if force_review && !read => Status::Pending,
            Policy::Always => Status::Sending,
            Policy::Countdown(n) if !read => Status::Countdown(now() + n as Time),
            _ => Status::Pending,
        };
        let evidence = &draft.events[usize::from(target.is_some())..];
        if read && !evidence.is_empty()
            || evidence.iter().enumerate().any(|(i, id)| {
                self.event(*id).is_none()
                    || Some(*id) == draft.target_event()
                    || evidence[..i].contains(id)
            })
        {
            return Err("The supporting evidence changed. Review this action again.".into());
        }
        draft.unlinked = draft
            .events
            .iter()
            .copied()
            .filter(|id| !self.event(*id).is_some_and(|e| e.links.contains(&stream)))
            .collect();
        draft.base = c.revision;
        draft.target = self.target_text(c, &draft);
        // What replaces an outdated or withdrawn draft waits, whichever turn proposes it.
        draft.recheck = self.replaced(&draft);
        if !draft.recheck.is_empty() || !read && self.only_refused(&draft, &action) {
            draft.status = Status::Pending;
        }
        if c.wire.is_some() {
            draft.payload["binding"] = self.bridge_binding(&draft)?;
        }
        let away = self.away(&draft);
        if read && let Some((_, why)) = away {
            return Err(why);
        }
        let newer = self
            .behind(&draft)
            .or_else(|| self.outdated(&draft, observed));
        let unseen = self.unseen(&draft, &action);
        // Without another turn, an agent that was not refused never hears of this.
        let mut reconsider = false;
        if let Some(new) = newer {
            // Recheck only a change that raced this turn. Repeating an
            // already-obsolete suggestion cannot create another automatic turn.
            let raced = |id| self.event(id).is_some_and(|e| stale::changed(e) > observed);
            reconsider = new.told.is_some() || new.event.is_some_and(raced);
            draft.changed_by = new.event;
            // The agent hears of it now, after whatever it was told in the meantime.
            let at = self.next;
            draft.told.extend(new.told.map(|told| Told { at, ..told }));
            draft.status = Status::Superseded;
            draft.note = new.why;
        } else if matches!(unseen, Some(told::Unseen::Yet | told::Unseen::New)) {
            reconsider = !in_review;
            draft.status = Status::Superseded;
            draft.note = told::UNSEEN.into();
        } else if self.unresolved(&draft) {
            draft.status = Status::Pending;
            draft.note = "Resolve the unconfirmed operation for this destination first.".into();
        } else if unseen.is_some() {
            draft.status = Status::Pending;
            draft.note = told::UNSEEN.into();
        } else if draft.status != Status::Pending
            && let Some((c, _)) = away
        {
            // It would fail now, and must not go out by itself whenever the bridge is back.
            draft.status = Status::Pending;
            draft.note = format!("{} was unavailable. Review before sending.", c.name);
        }
        if draft.status == Status::Pending && !read {
            draft.note = note(draft.outside, &draft.note, again);
        }
        self.propose(draft);
        if reconsider {
            self.reconsider(self.proposals.len() - 1);
        }
        Ok(())
    }
}
