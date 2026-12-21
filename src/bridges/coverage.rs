use super::*;

impl Report {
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

pub(super) fn coverage(ui: &Ui, t: &Theme, b: &mut Bridge, x: f32, mut y: f32, w: f32) -> f32 {
    let p = ui.painter();
    let end = x + w;
    let targets = b.settings.targets(b.account);
    let has_scopes = !targets.is_empty();
    let can_scan = b.enabled && has_scopes;
    let now = ui.input(|i| i.time);
    let recent = b.scanned_at.is_some_and(|start| now - start < 2.);
    label(p, x, y + 18., "Last 24 hours", 18., "B", t.text);
    if t.button(
        ui,
        rect(end - 122., y, 122., 37.),
        if recent { "Scanned" } else { "Scan now" },
        if recent { "check" } else { "scan" },
        if can_scan && !recent { "main" } else { "off" },
    ) {
        // A manual scan completes the most recent window only. Historical gaps
        // stay visible and the fixture has no new deliveries to add.
        for target in &targets {
            b.reports.entry(target.clone()).or_default().history[47] = Report::Complete;
        }
        b.scanned_at = Some(now);
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(2));
    }
    if !has_scopes {
        return para(
            p,
            x,
            y + 62.,
            w,
            if b.settings.source == Source::Custom {
                "No coverage to show. Custom bridges don’t run in this preview."
            } else {
                "Choose what to watch in Settings to start scanning."
            },
            15.,
            t.muted,
        );
    }
    let info = if !b.enabled {
        "Resume the bridge to receive events and run scans.".into()
    } else if recent {
        "Scan complete  ·  No new events".into()
    } else {
        let minutes = &b.settings.interval;
        format!(
            "Scanning every {minutes} minute{}",
            if minutes == "1" { "" } else { "s" }
        )
    };
    label(p, x, y + 47., &info, 14., "R", t.muted);
    y += 79.;
    let empty = History::default();
    for target in &targets {
        let scope = b.reports.get(target).unwrap_or(&empty);
        let name = if b.settings.source == Source::Slack {
            samples::channel_name(&b.settings.config, &target.value).unwrap_or(&target.value)
        } else {
            &target.value
        };
        fit(p, x, y + 12., name, w - 250., 15., "M", t.text);
        let latest = scope.history[47];
        let color = if latest == Report::Gap {
            t.muted
        } else {
            latest.style(t).1
        };
        let status = match latest {
            Report::Complete => "Last scan complete",
            Report::Partial => "Last scan partial",
            Report::Failed => "Last scan failed",
            Report::Gap => "Awaiting first scan",
        };
        let left = end - measure(p, status, 14., "M");
        label(p, left, y + 12., status, 14., "M", color);
        right(
            p,
            left - 16.,
            y + 12.,
            &format!("{} events", scope.events),
            14.,
            t.muted,
        );
        let step = w / scope.history.len() as f32;
        for (i, report) in scope.history.iter().enumerate() {
            let r = rect(x + i as f32 * step, y + 34., step, 15.);
            let (state, color) = report.style(t);
            p.rect_filled(r.shrink2(vec2(1., 0.)), 3, color);
            ui.interact(r, ui.scope_id().with((&target.value, i)), Sense::hover())
                .on_hover_text(format!(
                    "{}  ·  {}–{}  ·  {state}",
                    name,
                    window_time(i),
                    window_time(i + 1)
                ));
        }
        y += 78.;
    }
    y -= 7.;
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
            p,
            x + w * i as f32 / 4. - measure(p, text, 13., "R") * offset,
            y,
            text,
            13.,
            "R",
            t.subtle,
        );
    }
    let mut left = x;
    for report in [
        Report::Complete,
        Report::Partial,
        Report::Failed,
        Report::Gap,
    ] {
        let (name, color) = report.style(t);
        p.rect_filled(rect(left, y + 34., 11., 11.), 3, color);
        left += 42. + label(p, left + 18., y + 39., name, 14., "R", t.muted);
    }
    y + 60.
}

// The sample session ends at 10:00.
fn window_time(index: usize) -> String {
    format!("{:02}:{:02}", (10 + index / 2) % 24, index % 2 * 30)
}
