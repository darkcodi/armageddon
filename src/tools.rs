//! Simulated Claude Code defaults. No config files, commands or servers are accessed.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    Ask,
    Allow,
}

struct Permission {
    name: &'static str,
    description: &'static str,
    saved: Mode,
    draft: Mode,
}

impl Permission {
    fn new(name: &'static str, description: &'static str, mode: Mode) -> Self {
        Self {
            name,
            description,
            saved: mode,
            draft: mode,
        }
    }

    fn row(&mut self, ui: &Ui, t: &Theme, x: f32, y: f32, w: f32) {
        let p = ui.painter();
        t.rule(p, x, y, w);
        label(p, x, y + 22., self.name, 15., "M", t.text);
        label(p, x, y + 45., self.description, 14., "R", t.muted);
        let choices = [
            (Mode::Off, "Off", 56.),
            (Mode::Ask, "Ask", 58.),
            (Mode::Allow, "Allow", 68.),
        ];
        if let Some(next) = t.segments(
            ui,
            self.name,
            x + w,
            y + 14.,
            self.draft,
            choices.into_iter(),
        ) {
            self.draft = next;
        }
    }
}

pub struct Tools {
    builtins: [Permission; 5],
    servers: Vec<Permission>,
    refresh_note: &'static str,
}

impl Default for Tools {
    fn default() -> Self {
        use Mode::*;
        Self {
            builtins: [
                Permission::new("Bash", "Run shell commands in the sandbox.", Ask),
                Permission::new("Edit", "Change existing files in writable folders.", Off),
                Permission::new(
                    "Write",
                    "Create or overwrite files in writable folders.",
                    Off,
                ),
                Permission::new("WebSearch", "Search the web for information.", Allow),
                Permission::new("WebFetch", "Read the contents of a public web page.", Ask),
            ],
            servers: vec![
                Permission::new("github", "stdio  ·  mcp-github", Off),
                Permission::new("linear", "http  ·  https://mcp.linear.app", Ask),
            ],
            refresh_note: "",
        }
    }
}

impl Tools {
    pub fn dirty(&self) -> bool {
        self.builtins
            .iter()
            .chain(&self.servers)
            .any(|row| row.saved != row.draft)
    }

    pub fn actions(&mut self, ui: &Ui, t: &Theme, end: f32) {
        let dirty = self.dirty();
        let save = t.button(
            ui,
            rect(end - 130., 16., 130., 36.),
            "Save changes",
            "",
            if dirty { "main" } else { "off" },
        );
        if !dirty {
            return;
        }
        let discard = t.button(ui, rect(end - 224., 16., 84., 36.), "Discard", "", "");
        if save || ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            for row in self.builtins.iter_mut().chain(&mut self.servers) {
                row.saved = row.draft;
            }
        } else if discard {
            for row in self.builtins.iter_mut().chain(&mut self.servers) {
                row.draft = row.saved;
            }
        }
    }

    pub fn show(&mut self, ui: &Ui, t: &Theme, x: f32, mut y: f32, w: f32) -> f32 {
        let p = ui.painter();
        label(p, x, y + 13., "Built-in tools", 17., "B", t.text);
        label(
            p,
            x,
            y + 40.,
            "Read, Grep and Glob are always available.",
            14.,
            "R",
            t.muted,
        );
        y += 64.;
        for row in &mut self.builtins {
            row.row(ui, t, x, y, w);
            y += 66.;
        }

        y += 28.;
        label(p, x, y + 13., "Claude Code MCP servers", 17., "B", t.text);
        label(
            p,
            x,
            y + 40.,
            "Sample servers from ~/.claude.json. Each setting covers all tools on that server.",
            14.,
            "R",
            t.muted,
        );
        let refresh = t.button(
            ui,
            rect(x + w - 107., y - 5., 107., 34.),
            "Refresh",
            "scan",
            "outline",
        );
        if refresh {
            self.refresh_note = if self.servers.iter().any(|s| s.name == "notion") {
                "No changes"
            } else {
                self.servers.push(Permission::new(
                    "notion",
                    "http  ·  https://mcp.notion.com",
                    Mode::Off,
                ));
                "Added notion"
            };
        }
        right(p, x + w - 121., y + 12., self.refresh_note, 14., t.muted);
        y += 64.;
        for row in &mut self.servers {
            row.row(ui, t, x, y, w);
            y += 66.;
        }
        if refresh {
            ui.scroll_to_rect(rect(x, y - 66., w, 82.), None);
        }
        y
    }
}
