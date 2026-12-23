use super::*;
use crate::domain::{Coverage, Time};
use crate::scans::{Health, Watch, Window};

const SLOTS: usize = 48;
const SLOT_SECS: Time = 1800;
const DAY_SECS: Time = SLOTS as Time * SLOT_SECS;
const RECENT_SCANS: usize = 10;
const SCAN_ROW_HEIGHT: f32 = 28.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    Complete,
    Partial,
    Failed,
    Gap,
}

impl Slot {
    fn style(self, t: &Theme) -> (&'static str, Color32) {
        match self {
            Self::Complete => ("Complete", t.green),
            Self::Partial => (
                "Partial",
                if t.dark { rgb(0xf7c56c) } else { rgb(0xd89319) },
            ),
            Self::Failed => ("Failed", if t.dark { rgb(0xff8387) } else { rgb(0xd14350) }),
            Self::Gap => (
                "No data",
                if t.dark { rgb(0x515357) } else { rgb(0xd6d7d8) },
            ),
        }
    }
}

pub(super) struct ScopeBar {
    pub slots: [Slot; SLOTS],
    pub notes: [Option<String>; SLOTS],
    pub events: usize,
    pub health: Health,
}

/// Partition the last 24 hours ending at `end` into 48 half-hour slots for one watched scope.
pub(super) fn scope_bar(c: &Connection, scope: &str, watch: &Watch, end: Time) -> ScopeBar {
    let origin = end - DAY_SECS;
    let health = c.watch_health(scope, watch, end);
    // The normal delay until the next scheduled scan isn't a gap.
    let until = if c.enabled && health != Health::Fresh {
        end
    } else {
        watch.covered.last().map_or(0, |w| w.to)
    };
    let gaps = watch.gaps(until);
    let mut slots = [Slot::Gap; SLOTS];
    let mut notes: [Option<String>; SLOTS] = std::array::from_fn(|_| None);

    let reports: Vec<&Coverage> = c
        .coverage
        .iter()
        .filter(|r| r.scope == scope && r.at >= origin && r.at <= end)
        .collect();
    let events: usize = reports.iter().map(|r| r.count).sum();

    for i in 0..SLOTS {
        let slot = Window {
            from: origin + i as Time * SLOT_SECS,
            to: origin + (i as Time + 1) as Time * SLOT_SECS,
        };
        let has_covered = watch.covered.iter().any(|&w| overlaps(w, slot));
        let has_gap = gaps.iter().any(|&g| overlaps(g, slot));

        let mut failed: Option<&str> = None;
        let mut partial: Option<&str> = None;
        for r in &reports {
            if !r.partial && r.error.is_none() {
                continue;
            }
            let rw = r.window.unwrap_or(Window {
                from: r.at,
                to: r.at.saturating_add(1),
            });
            let Some(seg) = intersect(rw, slot) else {
                continue;
            };
            // A historical failure or partial scan whose window was later covered is resolved.
            if fully_covered(&watch.covered, seg) {
                continue;
            }
            if r.partial {
                partial = r.error.as_deref().or(partial);
                if partial.is_none() {
                    partial = Some("");
                }
            } else {
                failed = r.error.as_deref().or(failed);
                if failed.is_none() {
                    failed = Some("");
                }
            }
        }

        if let Some(err) = failed {
            slots[i] = Slot::Failed;
            if !err.is_empty() {
                notes[i] = Some(err.to_owned());
            }
        } else if let Some(err) = partial {
            slots[i] = Slot::Partial;
            if !err.is_empty() {
                notes[i] = Some(err.to_owned());
            }
        } else if has_covered && has_gap {
            slots[i] = Slot::Partial;
        } else if has_covered {
            slots[i] = Slot::Complete;
        } else {
            slots[i] = Slot::Gap;
        }
    }

    ScopeBar {
        slots,
        notes,
        events,
        health,
    }
}

fn overlaps(a: Window, b: Window) -> bool {
    a.from < b.to && b.from < a.to
}

fn intersect(a: Window, b: Window) -> Option<Window> {
    let from = a.from.max(b.from);
    let to = a.to.min(b.to);
    (from < to).then_some(Window { from, to })
}

// `covered` is a sorted, disjoint union of covered windows.
fn fully_covered(covered: &[Window], target: Window) -> bool {
    covered
        .iter()
        .any(|w| w.from <= target.from && target.to <= w.to)
}

fn ordered_watches(c: &Connection) -> Vec<(&str, &Watch)> {
    let declared = c
        .wire
        .as_ref()
        .and_then(|w| w.hello.as_ref())
        .map_or(&[][..], |h| &h.scopes[..]);
    let mut watches: Vec<(&str, &Watch)> = c
        .watches
        .iter()
        .map(|(scope, watch)| (scope.as_str(), watch))
        .collect();
    if !declared.is_empty() {
        watches.sort_by_key(|(scope, _)| {
            declared
                .iter()
                .position(|d| d.id.as_str() == *scope)
                .unwrap_or(usize::MAX)
        });
    }
    watches
}

fn scope_label<'a>(c: &'a Connection, scope: &'a str) -> &'a str {
    if let Some(decl) = c
        .wire
        .as_ref()
        .and_then(|w| w.hello.as_ref())
        .and_then(|h| h.scopes.iter().find(|d| d.id.as_str() == scope))
        && !decl.label.is_empty()
    {
        return &decl.label;
    }
    if c.source == Source::Splunk
        && let Some((name, _)) = scope.split_once('=')
        && !name.is_empty()
    {
        return name;
    }
    scope
}

fn scope_status(
    c: &Connection,
    watch: &Watch,
    bar: &ScopeBar,
    t: &Theme,
) -> (&'static str, Color32) {
    if !c.enabled {
        return ("Paused", t.muted);
    }
    if bar.health == Health::Broken {
        return ("Three consecutive failures", Slot::Failed.style(t).1);
    }
    let latest = bar.slots[SLOTS - 1];
    match latest {
        Slot::Failed => ("Last scan failed", Slot::Failed.style(t).1),
        Slot::Partial => ("Last scan partial", Slot::Partial.style(t).1),
        _ if bar.health == Health::Stale => ("Behind schedule", Slot::Partial.style(t).1),
        _ if watch.incomplete() => ("Incomplete", Slot::Partial.style(t).1),
        _ if watch.covered.is_empty() => ("Awaiting first scan", t.muted),
        _ => ("Last scan complete", t.green),
    }
}

fn slot_clock(seconds: Time) -> String {
    chrono::DateTime::from_timestamp(seconds, 0)
        .map(|t| t.with_timezone(&chrono::Local).format("%H:%M").to_string())
        .unwrap_or_default()
}

fn status_note(c: &Connection) -> Option<&str> {
    let s = c.status.trim();
    if s.is_empty()
        || matches!(
            s,
            "Paused"
                | "Ready"
                | "Complete"
                | "Partial"
                | "Catching up"
                | "Scanning…"
                | "Settings saved"
        )
        || s.starts_with("Complete")
        || s.starts_with("Catching up")
    {
        None
    } else {
        Some(s)
    }
}

impl Desktop<'_> {
    pub(super) fn coverage(&mut self, a: &mut Page, c: &Connection) {
        let (p, t) = (a.ui.painter().clone(), a.t);
        let has_scopes = !c.watches.is_empty();
        let can_scan = c.enabled
            && has_scopes
            && c.status != "Scanning…"
            && c.wire.as_ref().is_none_or(|w| w.online);

        label(&p, a.x, a.y + 18., "Last 24 hours", 18., "B", t.text);
        if a.action("Scan now", "scan", if can_scan { "main" } else { "off" }) {
            (self.send)(Command::Scan(c.id));
        }

        if let Some(note) = status_note(c) {
            a.y = para(&p, a.x, a.y + 47., a.w, note, 14., t.orange) + 18.;
        } else if has_scopes {
            let info = if !c.enabled {
                "Resume the bridge to receive events and run scans.".into()
            } else if c.status == "Scanning…" {
                "Scanning now…".into()
            } else {
                let interval = format!(
                    "Scanning every {} minute{}",
                    c.interval,
                    if c.interval == 1 { "" } else { "s" }
                );
                if c.last_scan == 0 {
                    interval
                } else {
                    format!("{interval}  ·  Last scan {}", timestamp(c.last_scan))
                }
            };
            label(&p, a.x, a.y + 47., &info, 14., "R", t.muted);
            a.y += 79.;
        } else {
            a.y += 62.;
        }

        if !has_scopes {
            a.y = para(
                &p,
                a.x,
                a.y,
                a.w,
                "Choose what to watch in Settings to start scanning.",
                15.,
                t.muted,
            ) + 24.;
            return;
        }

        let end = if self.s.demo && c.last_scan > 0 {
            c.last_scan
        } else {
            domain::now().max(c.last_scan)
        };
        let origin = end - DAY_SECS;

        for (scope, watch) in ordered_watches(c) {
            let bar = scope_bar(c, scope, watch, end);
            let name = scope_label(c, scope);
            let (status, color) = scope_status(c, watch, &bar, t);
            let status_left = a.end() - measure(&p, status, 14., "M");
            let events = format!(
                "{} {}",
                bar.events,
                if bar.events == 1 { "event" } else { "events" }
            );
            let events_w = measure(&p, &events, 14., "R");
            let name_w = (status_left - 16. - events_w - 16. - a.x).max(80.);

            fit(&p, a.x, a.y + 12., name, name_w, 15., "M", t.text);
            label(&p, status_left, a.y + 12., status, 14., "M", color);
            right(&p, status_left - 16., a.y + 12., &events, 14., t.muted);

            let step = a.w / SLOTS as f32;
            for (i, &slot) in bar.slots.iter().enumerate() {
                let r = rect(a.x + i as f32 * step, a.y + 34., step, 15.);
                let (state, slot_color) = slot.style(t);
                p.rect_filled(r.shrink2(vec2(1., 0.)), 3, slot_color);
                let from = origin + i as Time * SLOT_SECS;
                let to = from + SLOT_SECS;
                let tip = match bar.notes[i].as_deref() {
                    Some(note) => format!(
                        "{name}  ·  {}–{}  ·  {state}  ·  {note}",
                        slot_clock(from),
                        slot_clock(to)
                    ),
                    None => format!(
                        "{name}  ·  {}–{}  ·  {state}",
                        slot_clock(from),
                        slot_clock(to)
                    ),
                };
                a.ui.interact(r, a.ui.scope_id().with((scope, i)), Sense::hover())
                    .on_hover_text(tip);
            }
            a.y += 78.;
        }

        a.y -= 7.;
        for (i, text) in ["24h ago", "18h ago", "12h ago", "6h ago", "Now"]
            .iter()
            .enumerate()
        {
            let offset = match i {
                0 => 0.,
                4 => 1.,
                _ => 0.5,
            };
            label(
                &p,
                a.x + a.w * i as f32 / 4. - measure(&p, text, 13., "R") * offset,
                a.y,
                text,
                13.,
                "R",
                t.subtle,
            );
        }

        let mut left = a.x;
        for slot in [Slot::Complete, Slot::Partial, Slot::Failed, Slot::Gap] {
            let (name, color) = slot.style(t);
            p.rect_filled(rect(left, a.y + 34., 11., 11.), 3, color);
            left += 42. + label(&p, left + 18., a.y + 39., name, 14., "R", t.muted);
        }
        a.y += 76.;

        a.subhead("Recent scans");
        if c.coverage.is_empty() {
            a.note("No scan history yet.");
        }
        for (i, r) in c.coverage.iter().rev().take(RECENT_SCANS).enumerate() {
            a.rule();
            let row = rect(a.x, a.y, a.w, SCAN_ROW_HEIGHT);
            let mid = a.y + SCAN_ROW_HEIGHT / 2.;
            let name = scope_label(c, &r.scope);
            let at = timestamp(r.at);
            let at_w = measure(&p, &at, 12.5, "R");
            let (state, color) = if let Some(error) = &r.error {
                let status = if r.partial { "Partial" } else { "Failed" };
                let color = if r.partial {
                    Slot::Partial.style(t).1
                } else {
                    Slot::Failed.style(t).1
                };
                (format!("{status} · {error}"), color)
            } else {
                let noun = if r.count == 1 { "event" } else { "events" };
                (format!("Complete · {} {noun}", r.count), t.green)
            };
            p.rect_filled(rect(a.x, mid - 3.5, 7., 7.), 2, color);
            let name_x = a.x + 15.;
            let name_w = (a.w * 0.28).clamp(90., 190.);
            let state_x = name_x + name_w + 12.;
            let state_w = (a.end() - at_w - 12. - state_x).max(60.);
            fit(&p, name_x, mid, name, name_w, 13., "M", t.text);
            fit(&p, state_x, mid, &state, state_w, 13., "R", color);
            right(&p, a.end(), mid, &at, 12.5, t.muted);
            let tip = match r.window {
                Some(w) => format!("{name}  ·  {state}\n{}", scan_range(w)),
                None => format!("{name}  ·  {state}"),
            };
            a.ui.interact(row, a.ui.scope_id().with(("scan", i)), Sense::hover())
                .on_hover_text(tip);
            a.y += SCAN_ROW_HEIGHT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(interval: u32, scopes: &[&str]) -> Connection {
        Connection {
            id: 1,
            source: Source::Splunk,
            name: "Splunk".into(),
            scopes: scopes.iter().map(|s| (*s).into()).collect(),
            interval,
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn scope_bar_classifies_complete_partial_failed_and_gap_slots() {
        let end = 1_700_000_000;
        let origin = end - DAY_SECS;
        let scope = "payments=index=app";
        let mut c = connection(2, &[scope]);
        c.prepare_scans(origin + 120, false);

        for i in 0..SLOTS {
            let from = origin + i as Time * SLOT_SECS;
            let to = from + SLOT_SECS;
            let report = match i {
                12 | 13 => continue, // Gap
                17 => Coverage {
                    at: to,
                    window: Some(Window { from, to }),
                    scope: scope.into(),
                    count: 3,
                    partial: true,
                    error: Some("Result limit reached".into()),
                },
                30 => Coverage {
                    at: to,
                    window: Some(Window { from, to }),
                    scope: scope.into(),
                    count: 0,
                    partial: false,
                    error: Some("Request timed out".into()),
                },
                _ => Coverage {
                    at: to,
                    window: Some(Window { from, to }),
                    scope: scope.into(),
                    count: 1,
                    partial: false,
                    error: None,
                },
            };
            c.record_scans(vec![report], to);
        }

        let watch = &c.watches[scope];
        let bar = scope_bar(&c, scope, watch, end);
        assert_eq!(bar.slots[0], Slot::Complete);
        assert_eq!(bar.slots[12], Slot::Gap);
        assert_eq!(bar.slots[13], Slot::Gap);
        assert_eq!(bar.slots[17], Slot::Partial);
        assert_eq!(bar.notes[17].as_deref(), Some("Result limit reached"));
        assert_eq!(bar.slots[30], Slot::Failed);
        assert_eq!(bar.notes[30].as_deref(), Some("Request timed out"));
        assert_eq!(bar.slots[47], Slot::Complete);
        assert_eq!(bar.events, 47);
    }

    #[test]
    fn scope_bar_resolves_historical_failure_once_window_is_covered() {
        let end = 1_700_000_000;
        let scope = "errors=index=app";
        let mut c = connection(5, &[scope]);
        c.prepare_scans(end - 300, false);
        let window = c.scan_windows(end)[0].1;
        c.record_scans(
            vec![
                Coverage {
                    at: end - 60,
                    window: Some(window),
                    scope: scope.into(),
                    error: Some("Timeout".into()),
                    ..Default::default()
                },
                Coverage {
                    at: end,
                    window: Some(window),
                    scope: scope.into(),
                    count: 4,
                    ..Default::default()
                },
            ],
            end,
        );

        let bar = scope_bar(&c, scope, &c.watches[scope], end);
        assert_eq!(bar.slots[47], Slot::Complete);
        assert_eq!(bar.notes[47], None);
        assert_eq!(bar.slots[46], Slot::Gap);
        assert_eq!(bar.events, 4);
    }

    #[test]
    fn ordered_watches_follows_bridge_hello_scope_order() {
        let hello: armageddon_proto::Hello = serde_json::from_value(serde_json::json!({
            "protocol": "1.0",
            "bridge": {"name": "GitLab", "version": "1"},
            "base_url": "http://127.0.0.1:8888",
            "system": "gitlab",
            "state": "ok",
            "scopes": [
                {"id": "mine", "kind": "author", "label": "My merge requests", "interval_seconds": 300},
                {"id": "reviews", "kind": "reviewer", "label": "Reviews for @alex", "interval_seconds": 300},
                {"id": "project:acme/alpha", "kind": "project", "label": "acme/alpha", "interval_seconds": 300},
                {"id": "project:acme/beta", "kind": "project", "label": "acme/beta", "interval_seconds": 300}
            ],
            "event_kinds": [],
            "action_kinds": [],
            "request_kinds": [{"kind": "scan"}]
        }))
        .unwrap();
        let mut c = Connection {
            id: 1,
            source: Source::Protocol,
            name: "GitLab".into(),
            scopes: vec![
                "mine".into(),
                "project:acme/alpha".into(),
                "project:acme/beta".into(),
                "reviews".into(),
            ],
            interval: 5,
            enabled: true,
            wire: Some(Box::new(domain::Registration {
                mode: domain::BridgeMode::Builtin(Source::GitLab),
                hello: Some(hello),
                online: true,
                ..Default::default()
            })),
            ..Default::default()
        };
        c.prepare_scans(1_700_000_000, false);

        let names: Vec<_> = ordered_watches(&c)
            .into_iter()
            .map(|(scope, _)| scope_label(&c, scope))
            .collect();
        assert_eq!(
            names,
            [
                "My merge requests",
                "Reviews for @alex",
                "acme/alpha",
                "acme/beta"
            ]
        );
    }
}
