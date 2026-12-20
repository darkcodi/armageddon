//! The current hello's scopes, scan reports in (SPEC §8.3, §11.1, §11.2), and coverage out
//! (§8.6, §11.3).

use std::collections::BTreeSet;

use armageddon_proto::scans::{LastReport, ScopeCoverage};
use armageddon_proto::{
    BridgeId, CoverageResponse, ErrorCode, ErrorDetail, Hello, PerItem, PushResponse, Rejection,
    RequestKind, ScanId, ScanReport, ScanStatus, ScopeId, Timestamp,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::lapses;
use super::time::{from_ns, seconds, to_ns};
use super::{Store, StoreError, now_ns};
use crate::coverage::{self, Health, HealthInput, Interval, Span};
use crate::effects::Executed;

/// How far ahead of the daemon's clock a window may end before it is clamped (SPEC §11.2).
pub const CLAMP_AHEAD_SECONDS: u64 = 5 * 60;

/// The answer to a batch of scan reports, and which reports were clamped (SPEC §11.2), for the
/// daemon to log as warnings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScansReceipt {
    pub response: PushResponse,
    /// The indexes, in the batch, of the reports whose `window.to` was clamped to now.
    pub clamped: Vec<u32>,
    /// Activity's lapses the reports opened or ended: a scope failing, or fresh again.
    pub executed: Executed,
}

/// One scope's coverage (SPEC §11.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Coverage {
    pub scope: ScopeId,
    /// From the bridge's current hello; `None` too when the hello no longer declares it.
    pub interval_seconds: Option<u32>,
    pub health: Health,
    /// The largest `window.to` among its `complete` reports (SPEC §8.6).
    pub complete_until: Option<Timestamp>,
    /// The latest report to arrive.
    pub last_report: Option<LastReport>,
    /// The union of its `complete` windows, sorted and disjoint, inside the range asked for.
    pub covered: Vec<Span>,
    /// What the union of complete windows misses in the requested range. For a declared,
    /// fresh scope, gaps stop at `complete_until` and there are none before the first
    /// complete report arrives. Stale, broken and archived scopes use the whole range.
    /// Without a range, only gaps between complete windows are included.
    pub gaps: Vec<Span>,
    /// Events that arrived after a `complete` report covering them (SPEC §10.4).
    pub late: u64,
}

fn status_str(status: ScanStatus) -> &'static str {
    match status {
        ScanStatus::Complete => "complete",
        ScanStatus::Partial => "partial",
        ScanStatus::Failed => "failed",
    }
}

pub(super) fn status_of(text: &str) -> Result<ScanStatus, StoreError> {
    match text {
        "complete" => Ok(ScanStatus::Complete),
        "partial" => Ok(ScanStatus::Partial),
        "failed" => Ok(ScanStatus::Failed),
        other => Err(StoreError::decode("scan status", other)),
    }
}

/// `at` in nanoseconds, saturating at the ends of what the store holds.
pub(super) fn saturating_ns(at: Timestamp) -> i64 {
    to_ns(at).unwrap_or(if at.as_jiff() < jiff::Timestamp::UNIX_EPOCH {
        i64::MIN
    } else {
        i64::MAX
    })
}

/// The union of `scope`'s `complete` windows.
pub(super) fn complete_coverage(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &ScopeId,
) -> Result<Vec<Interval>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT window_from, window_to FROM scan_reports
         WHERE bridge_id = ?1 AND scope = ?2 AND status = 'complete'",
    )?;
    let windows = stmt
        .query_map(params![bridge.as_str(), scope.as_str()], |row| {
            Ok(Interval::new(row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(coverage::merge(windows))
}

/// The largest `window.to` among `scope`'s `complete` reports (SPEC §8.6), an empty window's
/// included.
pub(super) fn complete_until(
    conn: &Connection,
    bridge: &BridgeId,
    scope: &ScopeId,
) -> Result<Option<i64>, StoreError> {
    Ok(conn
        .prepare_cached(
            "SELECT max(window_to) FROM scan_reports
             WHERE bridge_id = ?1 AND scope = ?2 AND status = 'complete'",
        )?
        .query_row(params![bridge.as_str(), scope.as_str()], |row| row.get(0))?)
}

/// A bridge's current hello as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredHello {
    pub bridge: BridgeId,
    pub hello: Hello,
    pub received_at: jiff::Timestamp,
}

/// A declared scope's watch: its interval, its declaration, and its bridge's last turn-on.
pub(super) const SCOPE_WATCH: &str =
    "SELECT s.interval_seconds, s.declared_at, coalesce(b.watched_since, s.declared_at)
     FROM scopes s LEFT JOIN bridges b ON b.bridge_id = s.bridge_id
     WHERE s.bridge_id = ?1 AND s.scope = ?2";

impl Store {
    /// Keeps `hello` as `bridge`'s current one, with its scopes: a scope keeps the time it was
    /// first declared for as long as each hello declares it. The caller has checked the hello
    /// ([`Hello::check`]). Each scope's health is kept again (its interval may have changed),
    /// and a scope the hello no longer declares ends its lapse, unwatched.
    /// A change of system or account ends the previous sender’s authority in
    /// the same transaction. The first declaration establishes the baseline.
    pub fn set_hello(
        &mut self,
        bridge: &BridgeId,
        hello: &Hello,
        now: jiff::Timestamp,
    ) -> Result<Executed, StoreError> {
        let at = now;
        let now = now_ns(now)?;
        let json = serde_json::to_string(hello).map_err(|e| StoreError::decode("hello", e))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut out = Executed::default();
        // A missing row is the first declaration. A row with NULL account
        // is an established sender whose account is unspecified.
        // Labels, URLs and receipt times do not identify a sender.
        let previous: Option<(String, Option<String>)> = tx
            .prepare_cached(
                "SELECT json_extract(hello, '$.system'), json_extract(hello, '$.account.id')
                 FROM hellos WHERE bridge_id = ?1
                 UNION ALL SELECT system, account FROM awaiting_hello WHERE bridge_id = ?1",
            )?
            .query_row([bridge.as_str()], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        if let Some((system, account)) = previous
            && (system != hello.system.as_str()
                || account.as_deref() != hello.account.as_ref().map(|a| a.id.as_str()))
        {
            super::proposals::sender_changed(&tx, bridge, at, &mut out)?;
        }
        tx.prepare_cached(
            "INSERT INTO hellos (bridge_id, hello, received_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (bridge_id) DO UPDATE SET hello = excluded.hello,
               received_at = excluded.received_at",
        )?
        .execute(params![bridge.as_str(), json, now])?;
        tx.prepare_cached("DELETE FROM awaiting_hello WHERE bridge_id = ?1")?
            .execute([bridge.as_str()])?;
        let declared_action_kinds: BTreeSet<&str> = hello
            .action_kinds
            .iter()
            .map(|decl| decl.kind.as_str())
            .collect();
        super::proposals::action_kinds_removed(
            &tx,
            bridge,
            &hello.system,
            &declared_action_kinds,
            at,
            &mut out,
        )?;
        let mut declared = BTreeSet::new();
        for scope in hello.scopes.iter() {
            declared.insert(scope.id.as_str());
            tx.prepare_cached(
                "INSERT INTO scopes (bridge_id, scope, label, kind, interval_seconds, declared_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (bridge_id, scope) DO UPDATE SET label = excluded.label,
                   kind = excluded.kind, interval_seconds = excluded.interval_seconds",
            )?
            .execute(params![
                bridge.as_str(),
                scope.id.as_str(),
                scope.label,
                scope.kind,
                scope.interval_seconds,
                now
            ])?;
        }
        let gone: Vec<String> = tx
            .prepare_cached("SELECT scope FROM scopes WHERE bridge_id = ?1")?
            .query_map([bridge.as_str()], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?
            .into_iter()
            .filter(|scope| !declared.contains(scope.as_str()))
            .collect();
        for scope in gone {
            super::briefings::close_watches(&tx, bridge, Some(&scope), now)?;
            tx.prepare_cached("DELETE FROM scopes WHERE bridge_id = ?1 AND scope = ?2")?
                .execute(params![bridge.as_str(), scope])?;
            lapses::dropped(&tx, bridge, &scope, at, &mut out)?;
        }
        super::briefings::open_watches(&tx, bridge)?;
        lapses::sync_bridge(&tx, bridge, at, &mut out)?;
        tx.commit()?;
        Ok(out)
    }

    /// Takes a batch of scan reports from `bridge` (SPEC §8.3). A report is rejected by its
    /// index when it is invalid, fails [`ScanReport::check`], or names a scope the current hello
    /// doesn't declare. A window ending more than 5 minutes after `now` ends at `now` instead
    /// (SPEC §11.2). A `scan_id` already stored is accepted and not stored again: the first copy
    /// wins. Each scope with a report newly stored has its health kept: its lapse opens when it
    /// is failing, and ends when it is fresh again.
    pub fn ingest_scans(
        &mut self,
        bridge: &BridgeId,
        items: &[PerItem<ScanReport>],
        now: jiff::Timestamp,
    ) -> Result<ScansReceipt, StoreError> {
        let at = now;
        let now = now_ns(now)?;
        let limit = now.saturating_add(seconds(CLAMP_AHEAD_SECONDS));
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let declared: BTreeSet<String> = tx
            .prepare_cached("SELECT scope FROM scopes WHERE bridge_id = ?1")?
            .query_map([bridge.as_str()], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut receipt = ScansReceipt::default();
        let mut touched = BTreeSet::new();
        for (index, item) in (0u32..).zip(items) {
            let report = match item {
                PerItem::Valid(report) => report,
                invalid => {
                    receipt
                        .response
                        .rejected
                        .extend(Rejection::of(index, invalid));
                    continue;
                }
            };
            let times = match check(report, &declared) {
                Ok(times) => times,
                Err(error) => {
                    receipt.response.rejected.push(Rejection {
                        index,
                        id: None,
                        error,
                    });
                    continue;
                }
            };
            let [mut from, mut to, started_at, finished_at] = times;
            let clamped = to > limit;
            if clamped {
                to = now;
                from = from.min(now);
            }
            let json =
                serde_json::to_string(report).map_err(|e| StoreError::decode("report", e))?;
            let inserted = tx
                .prepare_cached(
                    "INSERT INTO scan_reports
                       (bridge_id, scan_id, run_id, scope, window_from, window_to, status, events,
                        started_at, finished_at, received_at, clamped, request_id, report)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
                     ON CONFLICT (bridge_id, scan_id) DO NOTHING",
                )?
                .execute(params![
                    bridge.as_str(),
                    report.scan_id.as_str(),
                    report.run_id.as_ref().map(|r| r.as_str()),
                    report.scope.as_str(),
                    from,
                    to,
                    status_str(report.status),
                    report.events,
                    started_at,
                    finished_at,
                    now,
                    clamped,
                    report.request_id.as_ref().map(|r| r.as_str()),
                    json,
                ])?;
            if inserted == 1 {
                touched.insert(report.scope.as_str().to_owned());
                if clamped {
                    receipt.clamped.push(index);
                }
            }
            receipt.response.accepted = receipt.response.accepted.saturating_add(1);
        }
        for scope in touched {
            lapses::sync_scope(&tx, bridge, &scope, at, &mut receipt.executed)?;
        }
        tx.commit()?;
        Ok(receipt)
    }

    /// The coverage of one scope of `bridge`, inside `range` if given.
    pub fn coverage(
        &self,
        bridge: &BridgeId,
        scope: &ScopeId,
        range: Option<Span>,
        now: jiff::Timestamp,
    ) -> Result<Coverage, StoreError> {
        let now = now_ns(now)?;
        let declared: Option<(Option<u32>, i64, i64)> = self
            .conn
            .prepare_cached(SCOPE_WATCH)?
            .query_row(params![bridge.as_str(), scope.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })
            .optional()?;
        let (interval_seconds, declared_at, watched_since) = declared.unwrap_or((None, now, now));

        let merged = complete_coverage(&self.conn, bridge, scope)?;
        let complete_until = complete_until(&self.conn, bridge, scope)?;

        let mut latest = Vec::with_capacity(3);
        let mut last_report = None;
        let mut stmt = self.conn.prepare_cached(
            "SELECT scan_id, status, received_at FROM scan_reports
             WHERE bridge_id = ?1 AND scope = ?2 ORDER BY seq DESC LIMIT 3",
        )?;
        let mut rows = stmt.query(params![bridge.as_str(), scope.as_str()])?;
        while let Some(row) = rows.next()? {
            let status = status_of(&row.get::<_, String>(1)?)?;
            if last_report.is_none() {
                let scan_id: String = row.get(0)?;
                last_report = Some(LastReport {
                    scan_id: ScanId::try_from(scan_id)
                        .map_err(|e| StoreError::decode("scan id", e))?,
                    status,
                    received_at: from_ns(row.get(2)?),
                });
            }
            latest.push(status);
        }

        let late: i64 = self
            .conn
            .prepare_cached(
                "SELECT count(*) FROM events WHERE bridge_id = ?1 AND scope = ?2 AND late = 1",
            )?
            .query_row(params![bridge.as_str(), scope.as_str()], |row| row.get(0))?;
        let late = u64::try_from(late).unwrap_or(0);

        let range = match range {
            Some(span) => Some(Interval::new(
                saturating_ns(span.from),
                saturating_ns(span.to),
            )),
            None => merged
                .first()
                .zip(merged.last())
                .map(|(first, last)| Interval::new(first.from, last.to)),
        };
        let health = coverage::health(HealthInput {
            latest: &latest,
            interval_seconds,
            complete_until,
            declared_at,
            watched_since,
            now,
        });
        // Health alone cannot distinguish an archived scope from a fresh one with no
        // interval. Only a scope in the current hello can still be fresh.
        let fresh = declared.is_some() && health == Health::Fresh;
        let (covered, gaps) = match range {
            Some(range) => (
                coverage::clip(&merged, range),
                coverage::scope_gaps(&merged, range, fresh, complete_until),
            ),
            None => (Vec::new(), Vec::new()),
        };

        Ok(Coverage {
            scope: scope.clone(),
            interval_seconds,
            health,
            complete_until: complete_until.map(from_ns),
            last_report,
            covered: covered.into_iter().map(Span::from).collect(),
            gaps: gaps.into_iter().map(Span::from).collect(),
            late,
        })
    }

    /// The coverage of every scope the bridge's current hello declares, by scope id.
    pub fn coverage_all(
        &self,
        bridge: &BridgeId,
        now: jiff::Timestamp,
    ) -> Result<Vec<Coverage>, StoreError> {
        self.declared_scopes(bridge)?
            .iter()
            .map(|scope| self.coverage(bridge, scope, None, now))
            .collect()
    }

    /// `GET /v1/coverage` (SPEC §8.6), for the scopes of the current hello.
    pub fn coverage_response(&self, bridge: &BridgeId) -> Result<CoverageResponse, StoreError> {
        let mut scopes = Vec::new();
        for scope in self.declared_scopes(bridge)? {
            let complete_until = complete_until(&self.conn, bridge, &scope)?;
            let last: Option<(String, String, i64)> = self
                .conn
                .prepare_cached(
                    "SELECT scan_id, status, received_at FROM scan_reports
                     WHERE bridge_id = ?1 AND scope = ?2 ORDER BY seq DESC LIMIT 1",
                )?
                .query_row(params![bridge.as_str(), scope.as_str()], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .optional()?;
            let last_report = match last {
                Some((scan_id, status, received_at)) => Some(LastReport {
                    scan_id: ScanId::try_from(scan_id)
                        .map_err(|e| StoreError::decode("scan id", e))?,
                    status: status_of(&status)?,
                    received_at: from_ns(received_at),
                }),
                None => None,
            };
            scopes.push(ScopeCoverage {
                scope,
                complete_until: complete_until.map(from_ns),
                last_report,
            });
        }
        Ok(CoverageResponse { scopes })
    }

    /// Every bridge's current hello, with when it was received: what the daemon calls a bridge
    /// by after a restart, before the bridge says hello again.
    pub fn hellos(&self) -> Result<Vec<StoredHello>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT bridge_id, hello, received_at FROM hellos ORDER BY bridge_id",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let bridge: String = row.get(0)?;
            let hello: String = row.get(1)?;
            out.push(StoredHello {
                bridge: BridgeId::try_from(bridge).map_err(|e| StoreError::decode("hello", e))?,
                hello: serde_json::from_str(&hello).map_err(|e| StoreError::decode("hello", e))?,
                received_at: from_ns(row.get(2)?).as_jiff(),
            });
        }
        Ok(out)
    }

    /// Whether `bridge` has a hello on record: none means its pushes get `hello_required`
    /// (SPEC §7.4). Kept across restarts. Removal or a change of endpoint,
    /// command or credentials requires another hello.
    pub fn has_hello(&self, bridge: &BridgeId) -> Result<bool, StoreError> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM hellos WHERE bridge_id = ?1")?
            .exists([bridge.as_str()])?)
    }

    /// Every enabled, non-removing bridge that currently has a stored `Hello`.
    pub fn live_hellos(&self) -> Result<Vec<(BridgeId, Hello)>, StoreError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT h.bridge_id, h.hello
             FROM hellos h
             JOIN bridges b ON b.bridge_id = h.bridge_id
             WHERE b.enabled = 1 AND b.removing = 0
             ORDER BY b.created_at ASC, b.bridge_id ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let bridge: String = row.get(0)?;
            let hello: String = row.get(1)?;
            out.push((
                BridgeId::try_from(bridge).map_err(|e| StoreError::decode("hello", e))?,
                serde_json::from_str(&hello).map_err(|e| StoreError::decode("hello", e))?,
            ));
        }
        Ok(out)
    }

    /// Whether a request of `kind` on `bridge` is sensitive: either the bridge's current `Hello`
    /// marks `kind` as `sensitive: true`, or `bridge` is in `agent_investigator_ask`.
    pub fn is_sensitive_request(
        &self,
        bridge: &BridgeId,
        kind: &RequestKind,
    ) -> Result<bool, StoreError> {
        if self
            .conn
            .prepare_cached("SELECT 1 FROM agent_investigator_ask WHERE bridge_id = ?1")?
            .exists([bridge.as_str()])?
        {
            return Ok(true);
        }
        let hello_json: Option<String> = self
            .conn
            .prepare_cached("SELECT hello FROM hellos WHERE bridge_id = ?1")?
            .query_row([bridge.as_str()], |row| row.get(0))
            .optional()?;
        let Some(hello_json) = hello_json else {
            return Ok(false);
        };
        let hello: Hello =
            serde_json::from_str(&hello_json).map_err(|e| StoreError::decode("hello", e))?;
        Ok(hello
            .request_kinds
            .iter()
            .any(|decl| decl.kind == *kind && decl.sensitive))
    }

    fn declared_scopes(&self, bridge: &BridgeId) -> Result<Vec<ScopeId>, StoreError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT scope FROM scopes WHERE bridge_id = ?1 ORDER BY scope")?;
        let mut rows = stmt.query([bridge.as_str()])?;
        let mut scopes = Vec::new();
        while let Some(row) = rows.next()? {
            let scope: String = row.get(0)?;
            scopes.push(ScopeId::try_from(scope).map_err(|e| StoreError::decode("scope", e))?);
        }
        Ok(scopes)
    }
}

/// The report's times in nanoseconds (window from and to, started, finished), or why it is
/// rejected.
fn check(report: &ScanReport, declared: &BTreeSet<String>) -> Result<[i64; 4], ErrorDetail> {
    let problems = report.check();
    if let Some(first) = problems.first() {
        let message = problems
            .iter()
            .map(|p| p.message.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        return Err(ErrorDetail::new(ErrorCode::InvalidField, message)
            .with_field(first.path.clone())
            .with_problems(problems));
    }
    if !declared.contains(report.scope.as_str()) {
        return Err(ErrorDetail::new(
            ErrorCode::InvalidField,
            format!("{} is not a scope of the current hello", report.scope),
        )
        .with_field("scope"));
    }
    let ns = |at: Timestamp, field: &str| {
        to_ns(at).ok_or_else(|| {
            ErrorDetail::new(
                ErrorCode::InvalidField,
                format!("{at} is outside 1677 to 2262"),
            )
            .with_field(field)
        })
    };
    Ok([
        ns(report.window.from(), "window.from")?,
        ns(report.window.to(), "window.to")?,
        ns(report.started_at, "started_at")?,
        ns(report.finished_at, "finished_at")?,
    ])
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::agents::settings::PutAgentSettings;
    use armageddon_proto::{BridgeId, Hello, LoopbackUrl, RequestKind, Timestamp};
    use serde_json::json;

    use crate::store::{Mode, Registration, Store};

    fn ts(hm: &str) -> Timestamp {
        format!("2026-12-15T{hm}:00Z").parse().unwrap()
    }

    fn reg(store: &mut Store, id: &str, created: &str, enabled: bool, removing: bool) -> BridgeId {
        let bridge = BridgeId::try_from(id).unwrap();
        store
            .insert_bridge(&Registration {
                id: bridge.clone(),
                name: id.into(),
                created_at: ts(created),
                enabled,
                removing,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19902").unwrap()),
            })
            .unwrap();
        bridge
    }

    fn hello(system: &str, sensitive_plain: bool) -> Hello {
        serde_json::from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": format!("{system}-bridge"), "version": "1.0.0"},
            "base_url": "http://127.0.0.1:19902",
            "system": system,
            "state": "ok",
            "account": {"id": "acct-1", "display": "Acct 1"},
            "scopes": [],
            "event_kinds": [],
            "action_kinds": [],
            "request_kinds": [
                {
                    "kind": "query.secret",
                    "description": "Sensitive lookup",
                    "sensitive": true,
                    "payload_schema": {"type": "object"}
                },
                {
                    "kind": "query.plain",
                    "description": "Plain lookup",
                    "sensitive": sensitive_plain,
                    "payload_schema": {"type": "object"}
                }
            ]
        }))
        .unwrap()
    }

    #[test]
    fn live_hellos_and_is_sensitive_request() {
        let mut store = Store::open_in_memory().unwrap();
        let b_live = reg(&mut store, "alpha", "09:00", true, false);
        let b_ask = reg(&mut store, "beta", "09:01", true, false);
        let b_disabled = reg(&mut store, "gamma", "09:02", false, false);
        let b_removing = reg(&mut store, "delta", "09:03", true, true);
        let b_no_hello = reg(&mut store, "epsilon", "09:04", true, false);

        store
            .set_hello(&b_live, &hello("alpha", false), ts("09:10").as_jiff())
            .unwrap();
        store
            .set_hello(&b_ask, &hello("beta", false), ts("09:10").as_jiff())
            .unwrap();
        store
            .set_hello(&b_disabled, &hello("gamma", false), ts("09:10").as_jiff())
            .unwrap();
        store
            .set_hello(&b_removing, &hello("delta", false), ts("09:10").as_jiff())
            .unwrap();

        // Only enabled, non-removing bridges with a hello are returned, in created_at order.
        let live: Vec<_> = store
            .live_hellos()
            .unwrap()
            .into_iter()
            .map(|(b, _)| b)
            .collect();
        assert_eq!(live, vec![b_live.clone(), b_ask.clone()]);

        // Add `beta` to `agent_investigator_ask`.
        let mut settings = store.agent_settings().unwrap();
        settings.investigator_ask.push(b_ask.clone());
        store
            .put_agent_settings(&PutAgentSettings { settings })
            .unwrap();

        let k_secret: RequestKind = "query.secret".parse().unwrap();
        let k_plain: RequestKind = "query.plain".parse().unwrap();
        let k_other: RequestKind = "query.other".parse().unwrap();

        assert!(store.is_sensitive_request(&b_live, &k_secret).unwrap());
        assert!(!store.is_sensitive_request(&b_live, &k_plain).unwrap());
        assert!(!store.is_sensitive_request(&b_live, &k_other).unwrap());

        // Listed in agent_investigator_ask => sensitive even for non-sensitive kinds.
        assert!(store.is_sensitive_request(&b_ask, &k_plain).unwrap());
        assert!(store.is_sensitive_request(&b_ask, &k_other).unwrap());

        // No hello and not in agent_investigator_ask => false.
        assert!(!store.is_sensitive_request(&b_no_hello, &k_plain).unwrap());
    }
}
