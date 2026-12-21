use super::*;

impl Capability {
    fn picker(&self, ui: &Ui, t: &Theme, actions: bool, right: f32, y: f32) -> Option<Level> {
        let countdown = match self.level {
            Level::Countdown(n) => n,
            _ => 30,
        };
        let seconds = format!("{countdown} s");
        let countdown_label = if matches!(self.level, Level::Countdown(_)) {
            seconds.as_str()
        } else {
            "Countdown"
        };
        let choices = [
            (Level::Never, "Never", 66.),
            (Level::Ask, "Ask", 54.),
            (Level::Countdown(countdown), countdown_label, 102.),
            (Level::Always, "Always allow", 116.),
        ]
        .into_iter()
        .filter(|(level, _, _)| match level {
            Level::Always => self.kind != "git.push",
            Level::Countdown(_) => actions && self.kind != "git.push",
            _ => true,
        });
        t.segments(ui, self.kind, right, y, self.level, choices)
    }
}

impl BridgePage {
    pub(super) fn permissions(
        &mut self,
        ui: &mut Ui,
        t: &Theme,
        b: &mut Bridge,
        x: f32,
        mut y: f32,
        w: f32,
    ) -> f32 {
        let p = &ui.painter().clone();
        let actions = self.tab == Tab::Actions;
        let rows = if actions {
            &mut b.actions
        } else {
            &mut b.requests
        };
        if rows.is_empty() {
            let message = match (actions, b.account) {
                (true, Some(_)) => {
                    "This bridge is read-only. You can manage what agents read in Requests."
                }
                (true, None) => "No actions declared. Custom bridges don’t run in this preview.",
                _ => "No requests declared. Custom bridges don’t run in this preview.",
            };
            return para(p, x, y + 26., w, message, 15., t.muted);
        }
        for (i, row) in rows.iter_mut().enumerate() {
            if i > 0 {
                t.rule(p, x, y, w);
            }
            let width = label(p, x, y + 34., row.label, 15., "M", t.text);
            if row.sensitive {
                label(p, x + width + 12., y + 34., "Sensitive", 14., "R", t.muted);
            }
            if let Some(choice) = row.picker(ui, t, actions, x + w, y + 15.) {
                self.edit = match choice {
                    Level::Always if actions && row.level != Level::Always => {
                        Some(Edit::Confirm(i))
                    }
                    Level::Countdown(seconds) => Some(Edit::Countdown(i, seconds.to_string())),
                    _ => {
                        row.level = choice;
                        None
                    }
                };
            }
            y += 68.;
            match &mut self.edit {
                Some(Edit::Confirm(id)) if *id == i => {
                    let note = format!(
                        "Allow “{}” as {} without asking you first?",
                        row.label,
                        b.account.unwrap_or_default()
                    );
                    y = para(p, x, y, w, &note, 15., t.ink) + 12.;
                    if t.button(
                        ui,
                        rect(x + w - 178., y, 178., 36.),
                        "Set to Always allow",
                        "",
                        "main",
                    ) {
                        row.level = Level::Always;
                        self.edit = None;
                    }
                    if t.button(ui, rect(x + w - 270., y, 82., 36.), "Cancel", "", "outline") {
                        self.edit = None;
                    }
                    y += 56.;
                }
                Some(Edit::Countdown(id, text)) if *id == i => {
                    t.input(
                        ui,
                        rect(x, y, 86., 45.),
                        &format!("seconds-{i}"),
                        text,
                        "",
                        false,
                    );
                    let seconds = number(text, 3600);
                    label(
                        p,
                        x + 100.,
                        y + 22.,
                        if seconds.is_some() {
                            "seconds to cancel before sending"
                        } else {
                            "Enter 1 to 3,600 seconds"
                        },
                        14.,
                        "R",
                        if seconds.is_some() { t.muted } else { t.orange },
                    );
                    if t.button(
                        ui,
                        rect(x + w - 142., y + 4., 142., 37.),
                        "Set countdown",
                        "",
                        if seconds.is_some() { "main" } else { "off" },
                    ) && let Some(n) = seconds
                    {
                        row.level = Level::Countdown(n);
                        self.edit = None;
                    }
                    if t.button(
                        ui,
                        rect(x + w - 234., y + 4., 82., 37.),
                        "Cancel",
                        "",
                        "outline",
                    ) {
                        self.edit = None;
                    }
                    y += 65.;
                }
                _ => {}
            }
        }
        y
    }
}
