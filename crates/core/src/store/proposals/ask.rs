//! A turn's local evidence. Only projected data goes to the adapter. The numbered sources
//! resolve against this same snapshot, never against model text or a subsequent read.
mod evidence;
mod waits;

use armageddon_proto::local_api::agents::assistant::{AskCitation, AskSelection, MAX_CITATIONS};
use armageddon_proto::local_api::bounds::json_len;
use armageddon_proto::local_api::{ScopeHealth, WorkstreamId};
use armageddon_proto::{ActionKind, Actor, Timestamp};
use rusqlite::{Connection, Transaction};
use serde_json::{Value, json};

use super::{CallError, Kind, checked, from_ns, now_ns, workstreams::read::head};
use crate::store::{Store, StoreError, report};
use crate::token::mask_all;

/// Upper bound on the compact evidence object and the accompanying citation table combined.
pub const MAX_ASK_CONTEXT_BYTES: usize = 32 * 1024;

/// One complete snapshot for the assistant. Treat all strings in the facts as untrusted
/// data. Keep the citation table local to the turn. Neither belongs in diagnostics.
pub struct AskContext {
    facts: Value,
    citations: Vec<AskCitation>,
    kind: Option<ActionKind>,
}

impl AskContext {
    /// Projected JSON object. Every `source` is a zero-based index into [Self::citations].
    pub fn facts(&self) -> &Value {
        &self.facts
    }

    /// Exact local targets in order of first reference.
    pub fn citations(&self) -> &[AskCitation] {
        &self.citations
    }

    /// The selected action's actual kind. Only `change.comment` uses the review walkthrough.
    pub fn kind(&self) -> Option<&ActionKind> {
        self.kind.as_ref()
    }
}

impl Store {
    /// Read the selection and global evidence together, without advancing any read markers.
    pub fn ask_context(
        &self,
        selection: &AskSelection,
        now: jiff::Timestamp,
    ) -> Result<AskContext, CallError> {
        let tx = self.conn.unchecked_transaction()?;
        let result = ask_context_in(&tx, selection, now)?;
        tx.commit()?;
        Ok(result)
    }
}

pub(in crate::store) fn ask_context_in(
    tx: &Transaction<'_>,
    selection: &AskSelection,
    now: jiff::Timestamp,
) -> Result<AskContext, CallError> {
    let asks: i64 = tx.query_row(
        "SELECT count(*) FROM agent_asks WHERE state_name='waiting'",
        [],
        |r| r.get(0),
    )?;
    let mut out = AskContext {
        facts: json!({"as_of":Timestamp::from(now), "selection":[], "waits":[],
          "waiting_agent_asks":asks, "coverage_warnings":[], "events":[], "decisions":[],
          "promises":[], "waiting_on":[], "links":[], "omitted":{}, "text_cut":false}),
        citations: Vec::new(),
        kind: None,
    };
    let now = now_ns(now)?;
    match selection {
        AskSelection::Proposal { id, revision } => evidence::proposal(tx, &mut out, id, *revision)?,
        AskSelection::Workstream { id } => {
            let h = head(tx, id)?.ok_or_else(|| super::not_found("no such workstream"))?;
            let goal: Option<String> = tx.query_row(
                "SELECT goal FROM workstreams WHERE id=?1",
                [id.as_str()],
                |r| r.get(0),
            )?;
            out.add("selection", |c| {
                json!({"source":c.stream(id), "title":h.title,"state":h.state, "goal":goal,
                "updated_at":h.updated_at,"needs_you":h.needs_you,"priority":h.priority})
            });
        }
        AskSelection::None => {}
    }
    waits::collect(tx, &mut out, now)?;
    coverage(tx, &mut out, now)?;
    if let AskSelection::Workstream { id } = selection {
        workstream(tx, &mut out, id, now)?;
    }
    Ok(out)
}

/// Limit individual text fields *before* fitting rows. Never copy arbitrary JSON trees or
/// permit an external field name to introduce a source index. Mask before shortening.
fn sanitize(value: &mut Value, field: &str, cut: &mut bool) {
    match value {
        Value::Array(items) => {
            for item in items {
                sanitize(item, field, cut);
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                sanitize(item, key, cut);
            }
        }
        Value::String(s) => {
            let max = match field {
                "diff" => 3000,
                "text" | "summary" => 700,
                _ => 240,
            };
            let masked = mask_all(s);

            *s = if field == "diff" {
                masked
                    .chars()
                    .filter(|c| *c == '\n' || !armageddon_proto::text::is_escaped(*c))
                    .take(max + 1)
                    .collect()
            } else {
                armageddon_proto::text::cleaned(&masked, max + 1)
            };
            // Cap the serialized cost too. Even a selection full of emoji or quotes must
            // fit with its source and leave space for waits and missing evidence.
            if json_len(s) > max + 2 {
                let mut left = max - '…'.len_utf8();
                let end = s
                    .char_indices()
                    .find(|(_, ch)| {
                        let size = if matches!(ch, '"' | '\\' | '\n') {
                            2
                        } else {
                            ch.len_utf8()
                        };
                        if left < size {
                            return true;
                        }
                        left -= size;
                        false
                    })
                    .map(|(i, _)| i);
                if let Some(end) = end {
                    s.truncate(end);
                    s.push('…');
                    *cut = true;
                }
            }
        }
        _ => {}
    }
}

impl AskContext {
    fn source(&mut self, target: AskCitation) -> usize {
        if let Some(n) = self.citations.iter().position(|x| x == &target) {
            return n;
        }
        let n = self.citations.len();
        self.citations.push(target);
        n
    }

    fn stream(&mut self, id: &WorkstreamId) -> usize {
        self.source(AskCitation::Workstream { id: id.clone() })
    }

    // Flags mean at least one fact was omitted. Never imply a total for unexamined rows.
    fn omit(&mut self, section: &str) {
        self.facts["omitted"][section] = json!(true);
    }

    fn add(&mut self, section: &str, make: impl FnOnce(&mut Self) -> Value) {
        let start = self.citations.len();
        let mut value = make(self);
        let mut cut = false;
        sanitize(&mut value, section, &mut cut);
        // Leave room for all remaining omission flags and array punctuation.
        if self.citations.len() > MAX_CITATIONS
            || json_len(&self.facts) + json_len(&self.citations) + json_len(&value)
                > MAX_ASK_CONTEXT_BYTES - 512
        {
            self.citations.truncate(start);
            self.omit(section);
            return;
        }
        if cut {
            self.facts["text_cut"] = json!(true);
        }
        if let Some(array) = self.facts[section].as_array_mut() {
            array.push(value);
        }
    }
}

fn actor(a: &Actor) -> Value {
    json!({"id":a.id,"name":a.display_name.as_ref().unwrap_or(&a.name),"is_me":a.is_me,"is_bot":a.is_bot})
}

fn coverage(conn: &Connection, out: &mut AskContext, now: i64) -> Result<(), StoreError> {
    let mut outages = conn.prepare_cached(
        "SELECT bridge_id,lag,from_at FROM lapses WHERE until IS NULL AND scope IS NULL
         ORDER BY bridge_id LIMIT 11",
    )?;
    let mut rows = outages.query([])?;
    for i in 0..=10 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 10 {
            out.omit("coverage_warnings");
            break;
        }
        let bridge: String = r.get(0)?;
        let status: String = r.get(1)?;
        let since = from_ns(r.get(2)?);
        out.add(
            "coverage_warnings",
            |_| json!({"bridge":bridge,"status":status,"since":since}),
        );
    }
    let mut stmt = conn.prepare_cached(
        "SELECT b.bridge_id,s.scope,s.interval_seconds,s.declared_at,coalesce(b.watched_since,s.declared_at),
          b.enabled AND b.removing=0 AND NOT EXISTS (SELECT 1 FROM awaiting_hello a WHERE a.bridge_id=b.bridge_id)
         FROM bridges b LEFT JOIN scopes s ON s.bridge_id=b.bridge_id AND b.enabled=1 AND b.removing=0
         ORDER BY b.bridge_id,s.scope LIMIT 65")?;
    let mut rows = stmt.query([])?;
    let mut seen = 0;
    while let Some(r) = rows.next()? {
        if seen == 64 {
            out.omit("coverage_warnings");
            break;
        }
        seen += 1;
        let bridge = checked("bridge id", r.get(0)?)?;
        let scope: Option<String> = r.get(1)?;
        let available: bool = r.get(5)?;
        let Some(scope) = scope.filter(|_| available) else {
            out.add(
                "coverage_warnings",
                |_| json!({"bridge":bridge,"status":"unavailable_or_no_scopes"}),
            );
            continue;
        };
        let place = report::Place {
            scope: checked("scope", scope)?,
            declared: Some(report::Declared {
                interval_seconds: r.get(2)?,
                declared_at: r.get(3)?,
                watched_since: r.get(4)?,
            }),
        };
        let s = report::summary(conn, &bridge, &place, now)?.summary;
        if !matches!(s.health, ScopeHealth::Fresh) || s.complete_until.is_none() {
            out.add("coverage_warnings", |_| {
                json!({"bridge":bridge,"scope":s.scope,"health":s.health,
                 "complete_until":s.complete_until})
            });
        }
    }
    Ok(())
}

fn workstream(
    conn: &Connection,
    out: &mut AskContext,
    id: &WorkstreamId,
    now: i64,
) -> Result<(), StoreError> {
    use super::{IN_INBOX, ROW_COLUMNS, decode, read_row};
    use armageddon_proto::local_api::proposals::WatchFor;

    let decisions = format!(
        "SELECT {ROW_COLUMNS},target FROM proposals WHERE workstream_id=?1
        AND state_name IN {IN_INBOX} ORDER BY seq DESC LIMIT 11"
    );
    let mut stmt = conn.prepare_cached(&decisions)?;
    let mut rows = stmt.query([id.as_str()])?;
    for i in 0..=10 {
        let Some(r) = rows.next()? else {
            break;
        };
        let row = read_row(r)?;
        let Kind::Action {
            bridge,
            kind,
            revision,
        } = row.what
        else {
            out.omit("decisions");
            continue;
        };
        if i == 10 || row.orphaned {
            out.omit("decisions");
            continue;
        }
        let target: Option<String> = r.get(14)?;
        out.add("decisions", |c| {
            json!({"source":c.source(AskCitation::Proposal{id:row.id,revision}),
            "kind":kind,"bridge":bridge,"target":target,"state":row.state.name(),"why":row.why_now})
        });
    }
    evidence::recent(conn, out, id)?;
    let mut stmt = conn.prepare_cached(
        "SELECT to_actor,text,due,created_at FROM commitments
        WHERE workstream_id=?1 AND done_at IS NULL
        ORDER BY created_at DESC,id DESC LIMIT 11",
    )?;
    let mut rows = stmt.query([id.as_str()])?;
    for i in 0..=10 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 10 {
            out.omit("promises");
            break;
        }
        let to: Option<Actor> = decode("actor", r.get(0)?)?;
        let text: String = r.get(1)?;
        let due: Option<String> = r.get(2)?;
        let at = from_ns(r.get(3)?);
        out.add("promises", |c| {
            json!({
                "source":c.stream(id),"to":to.as_ref().map(actor),"text":text,"due":due,"at":at
            })
        });
    }
    let mut stmt = conn.prepare_cached(
        "SELECT watch,expires_at FROM watches
        WHERE workstream_id=?1 AND ended IS NULL AND expires_at>?2 ORDER BY created_at,id LIMIT 11",
    )?;
    let mut rows = stmt.query((id.as_str(), now))?;
    for i in 0..=10 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 10 {
            out.omit("waiting_on");
            break;
        }
        let Some(w) = decode::<WatchFor>("watch", r.get(0)?)? else {
            continue;
        };
        let expires = from_ns(r.get(1)?);
        out.add("waiting_on", |c| {
            json!({"source":c.stream(id),"subject":w.subject,"by":w.by.as_ref().map(actor),
            "kinds":w.kinds,"expires":expires})
        });
    }
    let mut stmt = conn.prepare_cached(
        "SELECT ref FROM workstream_links WHERE workstream_id=?1 ORDER BY n LIMIT 21",
    )?;
    let mut rows = stmt.query([id.as_str()])?;
    for i in 0..=20 {
        let Some(r) = rows.next()? else {
            break;
        };
        if i == 20 {
            out.omit("links");
            break;
        }
        let reference: String = r.get(0)?;
        out.add(
            "links",
            |c| json!({"source":c.stream(id),"recorded_ref":reference}),
        );
    }
    Ok(())
}
