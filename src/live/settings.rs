use super::*;

#[derive(Clone, PartialEq)]
pub(super) struct ToolEdit {
    permissions: BTreeMap<String, Policy>,
    models: BTreeMap<String, String>,
    limits: BTreeMap<String, String>,
    concurrency: usize,
    children: usize,
}

const BUILTINS: [(&str, &str); 3] = [
    (
        "Bash",
        "Run commands in Claude Code’s required sandbox. Commands can change granted folders.",
    ),
    (
        "WebFetch",
        "Use Claude Code to fetch and summarize an approved public HTTPS page.",
    ),
    (
        "WebSearch",
        "Search the web through Claude Code using an approved query.",
    ),
];

fn ask_switch(a: &Page, name: &str, policy: &mut Policy) {
    if let Some(level) = a.t.segments(
        a.ui,
        name,
        a.end(),
        a.y + 9.,
        *policy,
        [
            (Policy::Never, "Off", 65.),
            (Policy::Ask, "Ask", 65.),
            (Policy::Always, "Allow", 80.),
        ]
        .into_iter(),
    ) {
        *policy = level;
    }
}

fn role_switch(a: &Page, name: &str, draft: &mut ToolEdit) {
    let current = draft.permissions.get(name).copied();
    if let Some(value) = a.t.segments(
        a.ui,
        name,
        a.end(),
        a.y + 6.,
        current,
        [
            (None, "Role", 60.),
            (Some(Policy::Never), "Off", 54.),
            (Some(Policy::Ask), "Ask", 56.),
            (Some(Policy::Always), "Allow", 72.),
        ]
        .into_iter(),
    ) {
        if let Some(level) = value {
            draft.permissions.insert(name.into(), level);
        } else {
            draft.permissions.remove(name);
        }
    }
}

impl ToolEdit {
    fn amounts(&self) -> Option<BTreeMap<String, f64>> {
        self.limits
            .iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .map(|(key, v)| {
                let value = v.trim().parse::<f64>().ok()?;
                let max = if key.to_lowercase().ends_with("daily") {
                    100000.
                } else {
                    50.
                };
                (0.01..=max).contains(&value).then(|| (key.clone(), value))
            })
            .collect()
    }

    fn from(s: &Settings) -> Self {
        let mut permissions = s.tools.clone();
        for name in ["WebFetch", "WebSearch"] {
            permissions.entry(name.into()).or_insert(Policy::Never);
        }
        permissions.entry("Read".into()).or_insert(Policy::Always);

        Self {
            permissions,
            models: s.models.clone(),
            limits: [
                "Daily",
                "Lead",
                "Lead daily",
                "Subagent",
                "Subagent daily",
                "Sort",
                "Sort daily",
            ]
            .into_iter()
            .map(|key| {
                (
                    key.into(),
                    s.limits
                        .get(key)
                        .map(ToString::to_string)
                        .unwrap_or_default(),
                )
            })
            .collect(),
            concurrency: s.concurrency,
            children: s.children,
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
                "Grant access to working folders and set permissions for this workstream."
            },
        );
        a.subhead("Local folders");
        a.note("Granted folders include local and uncommitted files. Edit, Write and Bash can change them directly. Git pushes still require review.");
        a.y += 16.;
        for folder in &s.folders {
            fit(
                a.ui.painter(),
                a.x,
                a.y + 18.,
                folder,
                a.w - 120.,
                15.,
                "M",
                a.t.text,
            );
            if a.action("Revoke", "", "outline") {
                (self.send)(Command::Grant(id, folder.clone(), false));
            }
            a.y += 48.;
        }
        a.field(
            "Folder path",
            &mut self.v.folder,
            "/absolute/path/to/repository",
            46.,
        );
        let folder = self.v.folder.trim().to_string();
        if a.action(
            "Grant folder access",
            "",
            primary(!folder.is_empty() && !s.folders.contains(&folder)),
        ) {
            (self.send)(Command::Grant(id, folder, true));
        }
        a.y += 54.;
        if !s.files.is_empty() && s.folders.is_empty() {
            a.note("Only copies of your previous Git selection are shared until you grant a folder. Clear the selection to use live sessions without granting a folder.");
            a.y += 14.;
            if a.action("Clear file selection", "", "outline") {
                (self.send)(Command::Files(id, vec![]));
            }
            a.y += 54.;
        }
        a.subhead("Tool permissions");
        a.note("Default follows MCP & Tools. Changing access stops affected sessions.");
        a.y += 12.;
        let mut permissions = ToolEdit::from(&self.s.settings).permissions;
        for name in ["Edit", "Write", "Bash"] {
            permissions.entry(name.into()).or_insert(Policy::Never);
        }
        for (key, level) in permissions {
            let name = key.strip_prefix("mcp:").unwrap_or(&key);
            let inherited = if matches!(key.as_str(), "Edit" | "Write" | "Bash")
                && !self.s.settings.tools.contains_key(&key)
            {
                "Role"
            } else {
                match level {
                    Policy::Always => "Allow",
                    Policy::Ask => "Ask",
                    _ => "Off",
                }
            };
            fit(
                a.ui.painter(),
                a.x,
                a.y + 18.,
                name,
                a.w - 320.,
                15.,
                "M",
                a.t.text,
            );
            let default = format!("Default · {inherited}");
            if let Some(policy) = a.t.segments(
                a.ui,
                &key,
                a.end(),
                a.y,
                s.overrides.get(&key).copied(),
                [
                    (None, default.as_str(), 116.),
                    (Some(Policy::Never), "Off", 52.),
                    (Some(Policy::Ask), "Ask", 56.),
                    (Some(Policy::Always), "Allow", 68.),
                ]
                .into_iter(),
            ) {
                (self.send)(Command::Override(id, key, policy));
            }
            a.y += 48.;
        }
        a.y += 14.;
        if !s.pins.is_empty() || !s.promises.is_empty() {
            a.subhead("Pins and promises");
            for item in s.pins.values().chain(&s.promises) {
                a.note(&item.to_string());
                a.y += 12.;
            }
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
            if name.starts_with("mcp:") {
                draft.permissions.entry(name.clone()).or_insert(*level);
            }
        }
        a.heading(
            "MCP & Tools",
            "Set permissions for Leads and delegated tasks.",
        );
        a.subhead("Claude Code file tools");
        for (key, name, help) in [
            (
                "Read",
                "Read, Grep, Glob",
                "Inspect local files, including outside granted write folders. Credential and app data paths are blocked.",
            ),
            (
                "Edit",
                "Edit",
                "Leads and subagents with write access can edit real files in granted folders.",
            ),
        ] {
            label(&p, a.x, a.y + 24., name, 16., "M", t.text);
            if key == "Edit" {
                role_switch(a, key, &mut draft);
            } else {
                let policy = draft
                    .permissions
                    .entry(key.into())
                    .or_insert(Policy::Always);
                if let Some(value) = t.segments(
                    a.ui,
                    key,
                    a.end(),
                    a.y,
                    *policy,
                    [
                        (Policy::Never, "Off", 65.),
                        (Policy::Ask, "Ask", 65.),
                        (Policy::Always, "Allow", 80.),
                    ]
                    .into_iter(),
                ) {
                    *policy = value;
                }
            }
            a.y += 52.;
            a.note(help);
            a.y += 20.;
        }
        a.note("Role enables Edit, Write and Bash only for subagents assigned to change files. Each call needs approval. Ask also enables the tool for Leads.");
        a.y += 15.;
        label(&p, a.x, a.y + 24., "Write", 16., "M", t.text);
        role_switch(a, "Write", &mut draft);
        a.y += 54.;
        a.note(
            "Create or replace files in granted folders. Read-only subagents cannot use Edit or Write.",
        );
        a.y += 24.;
        a.rule();
        a.y += 22.;
        if a.action("Refresh", "scan", "outline") {
            (self.send)(Command::Discover);
        }
        a.subhead("MCP servers");
        a.note(if self.s.demo {
            "Refresh adds a sample server without reading your configuration."
        } else {
            "Refresh reads server names from your Claude profile. Enabled servers start with each session and may run with your user permissions. Ask reviews each tool call. Enable only trusted servers."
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
                a.w - 279.,
                15.,
                "M",
                t.ink,
            );
            ask_switch(a, name, policy);
            a.y += 56.;
        }
        a.y += 20.;
        a.subhead("Other Claude Code tools");
        a.note("Ask requires approval for each operation. Agents receive the results of approved calls.");
        a.y += 17.;
        for (name, detail) in BUILTINS {
            a.rule();
            label(&p, a.x, a.y + 24., name, 16., "M", t.text);
            if name == "Bash" {
                role_switch(a, name, &mut draft);
            } else if let Some(policy) = draft.permissions.get_mut(name) {
                ask_switch(a, name, policy);
            }
            a.y = para(&p, a.x, a.y + 42., a.w - 236., detail, 14., t.muted) + 17.;
        }
        a.subhead("Models");
        for (role, name) in [
            ("Sort", "Sorting Hat"),
            ("Lead", "Lead"),
            ("Subagent", "Subagents"),
        ] {
            label(&p, a.x, a.y + 18., name, 16., "M", t.text);
            let current = draft
                .models
                .get(role)
                .map(String::as_str)
                .unwrap_or(match role {
                    "Sort" => "haiku",
                    "Subagent" => "sonnet",
                    _ => "opus",
                });
            if let Some(model) = t.segments(
                a.ui,
                role,
                a.end(),
                a.y,
                current,
                [
                    ("haiku", "Haiku", 76.),
                    ("sonnet", "Sonnet", 82.),
                    ("opus", "Opus", 74.),
                ]
                .into_iter(),
            ) {
                draft.models.insert(role.into(), model.into());
            }
            a.y += 50.;
        }
        a.subhead("Parallel sessions");
        for (name, value, first, last) in [
            ("Total", &mut draft.concurrency, 1usize, 6usize),
            ("Subagents", &mut draft.children, 0, 4),
        ] {
            label(&p, a.x, a.y + 18., name, 16., "M", t.text);
            let choices = (first..=last).map(|n| n.to_string()).collect::<Vec<_>>();
            if let Some(n) = t.segments(
                a.ui,
                name,
                a.end(),
                a.y,
                *value,
                choices
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (first + i, s.as_str(), 46.)),
            ) {
                *value = n;
            }
            a.y += 50.;
        }
        a.subhead("Spending limits");
        let (spent, reserved) = self.s.today(None, domain::now());
        a.note(&format!("Today · ${spent:.2} reported · ${reserved:.2} reserved or unconfirmed. Daily limits reset at local midnight."));
        a.y += 14.;
        a.note(&format!(
            "Amounts in USD. Leave a daily limit blank for no cap. Blank turn limits use ${:.2}.",
            self.s.settings.budget_usd
        ));
        a.y += 14.;
        for (key, name) in [
            ("Daily", "All agents per day"),
            ("Lead", "Lead per turn"),
            ("Lead daily", "Lead per day"),
            ("Subagent", "Subagent per turn"),
            ("Subagent daily", "Subagents per day"),
            ("Sort", "Sorting Hat per turn"),
            ("Sort daily", "Sorting Hat per day"),
        ] {
            let value = draft.limits.entry(key.into()).or_default();
            a.field(name, value, "Default", 42.);
        }
        if draft.amounts().is_none() {
            a.note("Enter a positive amount up to $50 per turn or $100,000 per day.");
        }
        self.v.tools = (draft != current).then_some(draft);
    }

    pub(super) fn tool_actions(&mut self, bar: &Ui, t: &Theme, right: f32) {
        let dirty = self.v.tools.is_some();
        let save = t.button(
            bar,
            rect(right - 142., 16., 142., 37.),
            "Save changes",
            "",
            primary(dirty && self.v.tools.as_ref().is_some_and(|d| d.amounts().is_some())),
        );
        let shortcut = bar.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        if (save || shortcut)
            && let Some(draft) = &self.v.tools
            && let Some(limits) = draft.amounts()
        {
            let mut settings = self.s.settings.clone();
            settings.tools.clone_from(&draft.permissions);
            settings.models.clone_from(&draft.models);
            settings.limits = limits;
            settings.concurrency = draft.concurrency;
            settings.children = draft.children;
            (self.send)(Command::Configure(settings));
        }
        let discard = dirty && t.button(bar, rect(right - 235., 16., 88., 37.), "Discard", "", "");
        if discard {
            self.v.tools = None;
        }
    }

    pub(super) fn guidelines(&mut self, a: &mut Page) {
        if a.action("New guideline", "plus", "outline") {
            self.v.rule_scope = Some(false);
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
                self.v.rule_scope = g.sorting;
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
        if let Some(scope) = a.t.segments(
            a.ui,
            "Guideline scope",
            a.end(),
            a.y,
            self.v.rule_scope,
            [
                (None, "All", 66.),
                (Some(false), "Lead & subagents", 157.),
                (Some(true), "Sorting Hat", 116.),
            ]
            .into_iter(),
        ) {
            self.v.rule_scope = scope;
        }
        a.y += 54.;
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
                sorting: self.v.rule_scope,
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
