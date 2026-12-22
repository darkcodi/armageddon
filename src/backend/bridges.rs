use super::*;
use crate::providers;
use std::collections::HashSet;
use workspace::{stale, text};
use zeroize::Zeroizing;

pub(super) const SERVICE: &str = "dev.armageddon.bridge";
const OLD_SERVICE: &str = "dev.armageddon-new.bridge";
const LOCKED: &str = "Unlock your OS credential store or replace this token in Settings.";
// Do not let an in-flight migration recreate a token after disconnect.
static TOKEN_MOVE: Mutex<()> = Mutex::new(());

pub(super) fn entry(service: &str, key: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(service, key).map_err(|_| "Unable to open the OS credential store.".into())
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
    let token = Zeroizing::new(old.get_password().map_err(|_| LOCKED)?);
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
    pub(super) fn invalidate(&mut self, id: Id) {
        let events: HashSet<_> = self
            .events
            .iter()
            .filter(|e| e.connection == id)
            .map(|e| e.id)
            .collect();
        for p in &mut self.proposals {
            if matches!(p.change, Change::Action(_) | Change::Read(_))
                && p.events.iter().any(|e| events.contains(e))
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
                c.wire = None;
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
                if !self.demo && c.source.needs_token() {
                    if !secret.is_empty() {
                        if secret.len() > 16384 || secret.chars().any(char::is_control) {
                            return Err("Check the token for extra line breaks".into());
                        }
                        let key = uuid::Uuid::new_v4().to_string();
                        entry(SERVICE, &key)?.set_password(&secret).map_err(|_| {
                            "Cannot save the token. Unlock the OS credential store and retry."
                                .to_string()
                        })?;
                        c.credential = key;
                        c.policies.clear();
                    }
                    if c.credential.is_empty() {
                        return Err("A token is required to connect.".into());
                    }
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
                if on && c.source == Source::Slack && !c.credential.is_empty() {
                    return Err(providers::RECONNECT.into());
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
                for p in &mut self.proposals {
                    if matches!(&p.change,Change::Action(k)|Change::Read(k) if *k==kind)
                        && p.events
                            .first()
                            .and_then(|&event| crate::splunk::event(&self.events, event))
                            .is_some_and(|e| e.connection == id)
                    {
                        if level == Policy::Never {
                            stale(p, "Permission revoked")
                        } else if matches!(p.status, Status::Countdown(_)) {
                            p.status = Status::Pending;
                            p.revision += 1;
                        }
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
        for data in scan.deliveries {
            if data.key.is_empty() {
                continue;
            }
            if let Some(&idx) = keys.get(&data.key) {
                if c.wire.is_some() && self.events[idx].data.target["state"] == data.target["state"]
                {
                    self.events[idx].data = data;
                } else if c.wire.is_some() || stale::replacement(&self.events[idx], &data) {
                    self.next += 1;
                    let event = &mut self.events[idx];
                    if c.wire.is_some() && data.target["deleted"] == true {
                        event.pending = false;
                    }
                    event.data = data;
                    event.revision += 1;
                    event.changed = self.next;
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
                source: c.source,
                connection: id,
                data,
                received: at,
                changed: 0,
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
        let event = |p: &Proposal| p.events.first().and_then(|id| self.event(*id));
        self.proposals.iter().any(|other| {
            other.id != p.id
                && other.status == Status::Unknown
                && other.change == p.change
                && match &p.change {
                    Change::Action(_) => event(p).zip(event(other)).is_some_and(|(a, b)| {
                        a.connection == b.connection
                            && (a.id == b.id
                                || (a.data.target["object"].is_string()
                                    && a.data.target["object"] == b.data.target["object"]))
                    }),
                    Change::Push => {
                        p.payload["origin"] == other.payload["origin"]
                            && p.payload["branch"] == other.payload["branch"]
                    }
                    Change::Tool(_) => p.payload == other.payload && p.body == other.body,
                    _ => false,
                }
        })
    }
    pub(super) fn check_dispatch(&self, p: &Proposal) -> Result<(), String> {
        if !self.stream(p.stream).is_some_and(|s| !s.archived) {
            return Err("Workstream archived".into());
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
        if let Some((_, why)) = self.outdated(p, p.id, None) {
            return Err(providers::outdated(&why));
        }
        if p.events
            .iter()
            .skip(1)
            .any(|id| !self.event(*id).is_some_and(|e| e.links.contains(&p.stream)))
        {
            return Err("Supporting evidence is no longer linked".into());
        }
        let e = p
            .events
            .first()
            .and_then(|id| self.event(*id))
            .filter(|e| e.links.contains(&p.stream))
            .ok_or("Event is no longer linked")?;
        let c = self
            .connection(e.connection)
            .filter(|c| c.enabled && c.revision == p.base && !c.account.is_empty())
            .ok_or("Check the bridge settings and rescan")?;
        if c.wire.is_some() && p.payload["binding"] != self.bridge_binding(p)? {
            return Err(providers::outdated(
                "The approved destination or evidence changed",
            ));
        }
        if c.policies.get(kind) == Some(&Policy::Never)
            || !(if read { &c.reads } else { &c.actions }).contains(kind)
        {
            return Err("This operation is disabled".into());
        }
        Ok(())
    }
    pub(super) fn suggest_action(
        &mut self,
        stream: Id,
        action: Action,
        read: bool,
        force_review: bool,
    ) -> Result<(), String> {
        let e = self.event(action.event).ok_or("Missing action target")?;
        let c = self.connection(e.connection).ok_or("Connection removed")?;
        if !c.enabled
            || !e.links.contains(&stream)
            || !(if read { &c.reads } else { &c.actions }).contains(&action.kind)
        {
            return Ok(());
        }
        let policy = c.policies.get(&action.kind).copied().unwrap_or_default();
        let status = match policy {
            Policy::Never => return Ok(()),
            _ if force_review && !read => Status::Pending,
            Policy::Always => Status::Sending,
            Policy::Countdown(n) if !read => Status::Countdown(now() + n as Time),
            _ => Status::Pending,
        };
        let change = if read {
            Change::Read(action.kind.clone())
        } else {
            Change::Action(action.kind.clone())
        };
        if self.proposals.iter().any(|p| {
            p.change == change
                && p.events.first() == Some(&action.event)
                && p.body == action.body
                && p.stream == stream
                && !matches!(
                    p.status,
                    Status::Rejected | Status::Failed | Status::Superseded | Status::Withdrawn
                )
        }) {
            return Ok(());
        }
        let mut target = format!(
            "{} · {} · {}\n{}\n{}",
            c.name, c.address, c.account, e.data.title, e.data.url
        );
        for detail in [
            &e.data.target["object"],
            &e.data.target["state"]["sha"],
            &e.data.target["v1"]["location"]["ref"],
            &e.data.target["v1"]["fields"]["head_sha"],
            &e.data.target["v1"]["fields"]["status"],
        ] {
            if let Some(value) = detail.as_str() {
                target.push('\n');
                target.push_str(value);
            }
        }
        let mut events = vec![e.id];
        for id in action.depends_on {
            if read
                || events.contains(&id)
                || !self.event(id).is_some_and(|e| e.links.contains(&stream))
            {
                return Err("The supporting evidence changed. Review this action again.".into());
            }
            events.push(id);
        }
        let mut draft = Proposal {
            stream,
            events,
            target,
            base: c.revision,
            body: action.body,
            change,
            status,
            ..Default::default()
        };
        if c.wire.is_some() {
            let binding = self.bridge_binding(&draft)?;
            draft.payload = serde_json::json!({"binding":binding});
        }
        let observed = action.observed.unwrap_or(self.next);
        if let Some((event, why)) = self.outdated(&draft, observed, None) {
            draft.changed_by = Some(event);
            draft.status = Status::Superseded;
            draft.note = why;
        } else if self.unresolved(&draft) {
            draft.status = Status::Pending;
            draft.note = "Resolve the unconfirmed operation for this destination first.".into();
        }
        // Recheck only a change that raced this turn. Repeating an
        // already-obsolete suggestion cannot create another automatic turn.
        let raced = draft.changed_by.is_some_and(|id| {
            self.event(id)
                .is_some_and(|e| e.changed.max(e.id) > observed)
        });
        self.propose(draft);
        if raced {
            self.reconsider(self.proposals.len() - 1);
        }
        Ok(())
    }
}
