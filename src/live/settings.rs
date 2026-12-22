use super::*;

#[derive(Clone, PartialEq)]
pub(super) struct ToolEdit {
    agents: bool,
    budget: String,
    edit: Policy,
    permissions: BTreeMap<String, Policy>,
}

const BUILTINS: [(&str, &str); 4] = [
    (
        "Write",
        "Add new files to a proposed Git commit. Requires Edit and file selection.",
    ),
    (
        "Bash",
        "Run a command on selected files without network access. Requires Linux and bubblewrap.",
    ),
    (
        "WebFetch",
        "Fetch a reviewed HTTPS address and share the result with Claude Code.",
    ),
    (
        "WebSearch",
        "Send a reviewed query to Brave Search. Requires BRAVE_SEARCH_API_KEY.",
    ),
];

fn ask_switch(a: &Page, name: &str, policy: &mut Policy) {
    if let Some(level) = a.t.segments(
        a.ui,
        name,
        a.end(),
        a.y + 9.,
        *policy,
        [(Policy::Never, "Off", 65.), (Policy::Ask, "Ask", 65.)].into_iter(),
    ) {
        *policy = level;
    }
}

impl ToolEdit {
    fn from(s: &Settings) -> Self {
        let mut permissions = s.tools.clone();
        for (name, _) in BUILTINS {
            permissions.entry(name.into()).or_insert(Policy::Never);
        }
        permissions.remove("Edit");
        Self {
            permissions,
            agents: s.agents,
            budget: s.budget_usd.to_string(),
            edit: s.tools.get("Edit").copied().unwrap_or(Policy::Never),
        }
    }
}

impl Desktop<'_> {
    pub(super) fn workspace(&mut self, a: &mut Page, id: Id) {
        let Some(s) = self.s.stream(id) else {
            a.note("Workstream unavailable.");
            return;
        };
        if s.archived {
            a.heading("Archived", "This workstream is read-only.");
            return;
        }
        a.heading(
            "Workstream settings",
            if self.s.demo {
                "Demo mode saves paths for this session without accessing your files."
            } else {
                "Connect a local Git repository to prepare changes for review."
            },
        );
        a.field(
            "Repository folder",
            &mut self.v.folder,
            "/absolute/path/to/repository",
            46.,
        );
        let changed = self.v.folder.trim() != s.folder;
        if a.action(
            "Save folder",
            "",
            primary(changed && self.v.pending.is_none()),
        ) {
            let folder = self.v.folder.trim().to_owned();
            self.v.pending = Some(Pending::Folder(id, folder.clone()));
            (self.send)(Command::Folder(id, folder));
        }
        if changed {
            fit(
                a.ui.painter(),
                a.x,
                a.y + 18.,
                "Changing the folder clears selected files.",
                a.w - 164.,
                14.,
                "R",
                a.t.muted,
            );
        }
        a.y += 64.;
        if !s.folder.is_empty() && !changed {
            a.note(if self.s.demo {
                "Use up to 32 paths relative to the repository, one per line."
            } else {
                "When Edit is enabled, Coder can send the contents of these files to Claude Code. Use up to 32 tracked paths relative to the repository, one per line. Exclude secrets."
            });
            a.y += 18.;
            a.field("Files for Coder", &mut self.v.files, "src/main.rs", 105.);
            let paths: Vec<String> = self
                .v
                .files
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if a.action("Save file selection", "", primary(paths != s.files)) {
                (self.send)(Command::Files(id, paths));
            }
            a.y += 64.;
        }
        a.rule();
        a.y += 28.;
        a.subhead("Archive");
        a.note("Stop active tasks and close pending decisions. You can still read the conversation and its linked events.");
        a.y += 17.;
        if self.v.confirm {
            if a.action("Confirm archive", "Archive", "main") {
                (self.send)(Command::Archive(id));
                self.v.go(Chat(id));
            }
            if a.t.button(a.ui, rect(a.x, a.y, 89., 37.), "Cancel", "", "") {
                self.v.confirm = false;
            }
        } else if a.action("Archive workstream", "Archive", "outline") {
            self.v.confirm = true;
        }
        a.y += 54.;
    }

    pub(super) fn tools(&mut self, a: &mut Page) {
        let p = a.ui.painter().clone();
        let t = a.t;
        let current = ToolEdit::from(&self.s.settings);
        let mut draft = self.v.tools.clone().unwrap_or_else(|| current.clone());
        for (name, level) in &current.permissions {
            draft.permissions.entry(name.clone()).or_insert(*level);
        }
        a.heading(
            "MCP & Tools",
            "Set defaults for the Sorting Hat, Leads and delegated tasks.",
        );
        a.subhead("Claude Code");
        if self.s.demo {
            a.note("Demo mode simulates sorting and replies locally. It never starts Claude Code, uses tools or spends the budget.");
        } else {
            a.note("Requires a signed-in Claude Code CLI on your PATH. Enabling it starts queued turns and automatic sorting while this window is open. Each turn can run for up to five minutes.");
            a.y += 14.;
            a.note("Claude receives workstream names, recent messages, event details and links, guidelines and permitted tool results. Events can include private messages and logs. Claude Code saves and resumes a separate Lead transcript for each workstream. Review watched sources before enabling.");
        }
        a.y += 24.;
        label(
            &p,
            a.x,
            a.y + 18.,
            "Automatic analysis and replies",
            16.,
            "M",
            t.text,
        );
        if let Some(value) = t.segments(
            a.ui,
            "agents",
            a.end(),
            a.y,
            draft.agents,
            [(false, "Off", 65.), (true, "On", 65.)].into_iter(),
        ) {
            draft.agents = value;
        }
        a.y += 56.;
        label(
            &p,
            a.x,
            a.y + 23.,
            "Budget per turn  ·  USD",
            16.,
            "M",
            t.text,
        );
        t.input(
            a.ui,
            rect(a.end() - 136., a.y, 136., 46.),
            "budget",
            &mut draft.budget,
            "1.00",
            false,
        );
        a.y += 59.;
        let budget = draft
            .budget
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|b| (0.01..=50.).contains(b));
        if budget.is_none() {
            a.note("Enter a budget between $0.01 and $50.");
            a.y += 12.;
        }
        a.rule();
        a.y += 22.;
        label(&p, a.x, a.y + 18., "Edit", 16., "M", t.text);
        if let Some(value) = t.segments(
            a.ui,
            "edit",
            a.end(),
            a.y,
            draft.edit,
            [
                (Policy::Never, "Off", 65.),
                (Policy::Ask, "Ask", 65.),
                (Policy::Always, "Allow", 80.),
            ]
            .into_iter(),
        ) {
            draft.edit = value;
        }
        a.y += 51.;
        a.note("Ask requires approval before sharing selected files with Claude Code. Allow shares them on each Coder turn. Every push requires a separate review of the diff and destination.");
        a.y += 28.;
        a.rule();
        a.y += 22.;
        if a.action("Refresh", "scan", "outline") {
            (self.send)(Command::Discover);
        }
        a.subhead("MCP servers");
        a.note(if self.s.demo {
            "Refresh adds a sample server without reading your configuration."
        } else {
            "Refresh reads names from ~/.claude.json without starting any servers. Ask lets agents propose calls. Approving a call runs the local stdio server with your user permissions. Only approve trusted servers."
        });
        a.y += 15.;
        for (name, policy) in &mut draft.permissions {
            let Some(server) = name.strip_prefix("mcp:") else {
                continue;
            };
            a.rule();
            icon(&p, "plug", pos2(a.x + 13., a.y + 28.), 19., t.muted);
            fit(
                &p,
                a.x + 38.,
                a.y + 28.,
                server,
                a.w - 195.,
                15.,
                "M",
                t.ink,
            );
            ask_switch(a, name, policy);
            a.y += 56.;
        }
        a.y += 20.;
        a.subhead("Other tools");
        a.note("Ask requires approval for each operation. Agents receive the results of approved calls.");
        a.y += 17.;
        for (name, detail) in BUILTINS {
            a.rule();
            label(&p, a.x, a.y + 24., name, 16., "M", t.text);
            if let Some(policy) = draft.permissions.get_mut(name) {
                if name == "Bash" && !cfg!(target_os = "linux") {
                    right(&p, a.end(), a.y + 28., "Linux only", 14., t.subtle);
                } else {
                    ask_switch(a, name, policy);
                }
            }
            a.y = para(&p, a.x, a.y + 42., a.w - 158., detail, 14., t.muted) + 17.;
        }
        self.v.tools = (draft != current).then_some(draft);
    }

    pub(super) fn tool_actions(&mut self, bar: &Ui, t: &Theme, right: f32) {
        let dirty = self.v.tools.is_some();
        let budget = self
            .v
            .tools
            .as_ref()
            .and_then(|e| e.budget.trim().parse::<f64>().ok())
            .filter(|b| (0.01..=50.).contains(b));
        let save = t.button(
            bar,
            rect(right - 142., 16., 142., 37.),
            "Save changes",
            "",
            primary(dirty && budget.is_some()),
        );
        let shortcut = bar.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        if (save || shortcut)
            && let Some(budget_usd) = budget
            && let Some(draft) = &mut self.v.tools
        {
            let mut settings = self.s.settings.clone();
            settings.agents = draft.agents;
            settings.budget_usd = budget_usd;
            settings.tools.insert("Edit".into(), draft.edit);
            settings.tools.extend(draft.permissions.clone());
            draft.budget = budget_usd.to_string();
            (self.send)(Command::Configure(settings));
        }
        let discard = dirty && t.button(bar, rect(right - 235., 16., 88., 37.), "Discard", "", "");
        if discard {
            self.v.tools = None;
        }
    }

    pub(super) fn guidelines(&mut self, a: &mut Page) {
        if a.action("New guideline", "plus", "outline") {
            self.v.rule = TextEditState::default();
            self.v.go(Guideline(0));
        }
        a.heading(
            "Guidelines",
            "Guide event sorting and how Leads work. Guidelines are optional.",
        );
        if self.s.guidelines.is_empty() {
            a.note("No guidelines yet.");
        }
        let (p, t) = (a.ui.painter().clone(), a.t);
        for g in &self.s.guidelines {
            let text = paragraph(&p, &g.text, a.w - 110., 16., t.ink);
            let height = text.size().y + 54.;
            a.rule();
            if t.hit(
                a.ui,
                rect(a.x - 9., a.y + 2., a.w + 18., height - 4.),
                &format!("guideline-{}", g.id),
            ) {
                self.v.rule = TextEditState {
                    revision: g.revision,
                    body: g.text.clone(),
                };
                self.v.go(Guideline(g.id));
            }
            icon(&p, "Guideline", pos2(a.x + 12., a.y + 39.), 20., t.muted);
            p.galley(pos2(a.x + 41., a.y + 27.), text, t.ink);
            icon(&p, "edit", pos2(a.end() - 13., a.y + 39.), 17., t.muted);
            a.y += height;
        }
    }

    pub(super) fn guideline(&mut self, a: &mut Page, id: Id) {
        if a.back("Guidelines") {
            self.v.go(Guidelines);
        }
        a.heading(
            if id == 0 {
                "New guideline"
            } else {
                "Edit guideline"
            },
            "Describe when the instruction applies and what the agent should do.",
        );
        let edit = &mut self.v.rule;
        a.field("Instruction", &mut edit.body, "When…", 170.);
        let save = a.action(
            "Save guideline",
            "",
            primary(!edit.body.trim().is_empty() && self.v.pending.is_none()),
        );
        let remove = id != 0
            && a.t.button(
                a.ui,
                rect(a.x, a.y, 152., 37.),
                if self.v.confirm {
                    "Confirm removal"
                } else {
                    "Remove"
                },
                "",
                "",
            );
        if save || (remove && self.v.confirm) {
            self.v.pending = Some(Pending::Rule(
                id,
                if id == 0 { self.s.next } else { edit.revision },
            ));
            (self.send)(Command::Guideline {
                id,
                revision: edit.revision,
                text: save.then(|| edit.body.trim().to_owned()),
            });
        } else if remove {
            self.v.confirm = true;
        }
        a.y += 50.;
    }
}
