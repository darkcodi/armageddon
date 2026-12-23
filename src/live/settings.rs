use super::*;
use armageddon_agents::roles::{HAT, LEAD, SUBAGENT_READ_ONLY};

const BUILTINS: [(&str, &str); 6] = [
    (
        "Read",
        "Inspect files outside granted folders too. Credential and app data paths are blocked.",
    ),
    ("Edit", "Modify existing files in granted folders."),
    ("Write", "Create or replace files in granted folders."),
    (
        "Bash",
        "Run commands in Claude Code’s required sandbox. Commands can change granted folders.",
    ),
    (
        "WebFetch",
        "Use Claude Code to fetch and summarize a public HTTPS page.",
    ),
    ("WebSearch", "Search the web through Claude Code."),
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

fn tool_permissions(s: &Settings) -> BTreeMap<String, Policy> {
    let mut permissions = s.tools.clone();
    permissions.entry("Read".into()).or_insert(Policy::Always);
    for (name, _) in BUILTINS {
        permissions.entry(name.into()).or_insert(Policy::Never);
    }
    permissions
}

impl Live {
    // A save can be confirmed after the user has switched pages.
    pub(super) fn sync_settings(&mut self, s: &Settings) {
        if let Some(tools) = &mut self.tools {
            for (name, policy) in &s.tools {
                if name.starts_with("mcp:") && !tools.contains_key(name) {
                    tools.insert(name.clone(), *policy);
                }
            }
            if *tools == s.tools {
                self.tools = None;
            }
        }
        if self
            .models
            .as_ref()
            .is_some_and(|draft| *draft == ModelSettings::from(s))
        {
            self.models = None;
        }
    }
}

pub(super) fn actions<T: Clone>(
    bar: &Ui,
    t: &Theme,
    right: f32,
    draft: &mut Option<T>,
) -> Option<T> {
    let dirty = draft.is_some();
    let save = t.button(
        bar,
        rect(right - 142., 16., 142., BTN_MD),
        "Save changes",
        None,
        primary(dirty),
    );
    let shortcut = bar.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
    if dirty
        && t.button(
            bar,
            rect(right - 235., 16., 88., BTN_MD),
            "Discard",
            None,
            ButtonStyle::Ghost,
        )
    {
        *draft = None;
    }
    if save || shortcut {
        draft.clone()
    } else {
        None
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
                ""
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
            if a.action("Revoke", None, ButtonStyle::Secondary) {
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
            None,
            primary(!folder.is_empty() && !s.folders.contains(&folder)),
        ) {
            (self.send)(Command::Grant(id, folder, true));
        }
        a.y += 54.;
        if !s.files.is_empty() && s.folders.is_empty() {
            a.note("Only copies of your previous Git selection are shared until you grant a folder. Clear the selection to use live sessions without granting a folder.");
            a.y += 14.;
            if a.action("Clear file selection", None, ButtonStyle::Secondary) {
                (self.send)(Command::Files(id, vec![]));
            }
            a.y += 54.;
        }
        a.subhead("Tool permissions");
        a.note("Default follows MCP & Tools. Changing access stops affected sessions.");
        a.y += 12.;
        for (key, level) in tool_permissions(&self.s.settings) {
            let name = key.strip_prefix("mcp:").unwrap_or(&key);
            let inherited = match level {
                Policy::Always => "Allow",
                Policy::Ask => "Ask",
                _ => "Off",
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
            if a.action("Confirm archive", Some(Icon::Archive), ButtonStyle::Danger) {
                (self.send)(Command::Archive(id));
                self.v.go(Chat(id));
            }
            if a.t.ghost_button(a.ui, a.x, a.y, BTN_MD, "Cancel", None) {
                self.v.confirm = false;
            }
        } else if a.action(
            "Archive workstream",
            Some(Icon::Archive),
            ButtonStyle::Secondary,
        ) {
            self.v.confirm = true;
        }
        a.y += 54.;
    }

    pub(super) fn tools(&mut self, a: &mut Page) {
        let p = a.ui.painter().clone();
        let t = a.t;
        let current = tool_permissions(&self.s.settings);
        let mut draft = self.v.tools.take().unwrap_or_else(|| current.clone());
        a.heading("MCP & Tools", "");
        a.subhead("Built-in tools");
        for (key, help) in BUILTINS {
            a.rule();
            let name = if key == "Read" {
                "Read, Grep, Glob"
            } else {
                key
            };
            label(&p, a.x, a.y + 28., name, 16., "M", t.text);
            if let Some(policy) = draft.get_mut(key) {
                ask_switch(a, key, policy);
            }
            a.y += 48.;
            a.note(help);
            a.y += 12.;
        }
        a.rule();
        a.y += 22.;
        if a.action("Refresh", Some(Icon::Scan), ButtonStyle::Secondary) {
            (self.send)(Command::Discover);
        }
        a.subhead("MCP servers");
        a.note(if self.s.demo {
            "Refresh adds a sample server without reading your configuration."
        } else {
            "Refresh reads server names from your Claude profile. Enabled servers start with each session and may run with your user permissions. Ask reviews each tool call. Enable only trusted servers."
        });
        a.y += 15.;
        for (name, policy) in &mut draft {
            let Some(server) = name.strip_prefix("mcp:") else {
                continue;
            };
            a.rule();
            icon(&p, Icon::Plug, pos2(a.x + 13., a.y + 28.), 19., t.muted);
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
        self.v.tools = (draft != current).then_some(draft);
    }

    pub(super) fn models(&mut self, a: &mut Page) {
        let p = a.ui.painter().clone();
        let t = a.t;
        let current = ModelSettings::from(&self.s.settings);
        let mut draft = self.v.models.take().unwrap_or_else(|| current.clone());
        a.heading("Models & Sessions", "");
        a.subhead("Models");
        for (role, name, default) in [
            ("Sort", "Sorting Hat", HAT.default_model),
            ("Lead", "Lead", LEAD.default_model),
            ("Subagent", "Subagents", SUBAGENT_READ_ONLY.default_model),
        ] {
            label(&p, a.x, a.y + 18., name, 16., "M", t.text);
            let selected = draft
                .models
                .get(role)
                .map(String::as_str)
                .unwrap_or(default);
            if let Some(model) = t.segments(
                a.ui,
                role,
                a.end(),
                a.y,
                selected,
                [
                    ("haiku", "Haiku", 76.),
                    ("sonnet", "Sonnet", 82.),
                    ("opus", "Opus", 74.),
                    ("fable", "Fable", 74.),
                ]
                .into_iter(),
            ) {
                if model == default && !current.models.contains_key(role) {
                    draft.models.remove(role);
                } else {
                    draft.models.insert(role.into(), model.into());
                }
            }
            a.y += 50.;
        }
        a.y += 16.;
        a.subhead("Parallel sessions");
        a.note("Subagents count toward the total. Set their limit to 0 to disable them.");
        a.y += 16.;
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
        self.v.models = (draft != current).then_some(draft);
    }

    pub(super) fn guidelines(&mut self, a: &mut Page) {
        if a.action("New guideline", Some(Icon::Plus), ButtonStyle::Secondary) {
            self.v.rule_name.clear();
            self.v.rule_scope = GuidelineScope::lead_and_subagents();
            self.v.rule = TextEditState::default();
            self.v.go(Guideline(0));
        }
        a.heading("Guidelines", "");
        if self.s.guidelines.is_empty() {
            a.note("No guidelines yet.");
        }
        let (p, t) = (a.ui.painter().clone(), a.t);
        for g in &self.s.guidelines {
            let name = g.display_name();
            let preview = g.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let scope = g.scope.summary();
            let scope_w = measure(&p, &scope, 13., "M");
            let height = 84.;
            let cy = a.y + height / 2.;
            let text_x = a.x + 41.;
            let text_w = (a.w - 41. - scope_w - 52.).max(120.);
            a.rule();
            if t.hit(
                a.ui,
                rect(a.x - 9., a.y + 2., a.w + 18., height - 4.),
                &format!("guideline-{}", g.id),
            ) {
                self.v.rule_name = g.name.clone();
                self.v.rule_scope = g.scope;
                self.v.rule = TextEditState {
                    revision: g.revision,
                    body: g.text.clone(),
                };
                self.v.go(Guideline(g.id));
            }
            icon(&p, Icon::Guideline, pos2(a.x + 12., cy), 20., t.muted);
            fit(&p, text_x, cy - 12., &name, text_w, 16., "M", t.text);
            fit(&p, text_x, cy + 12., &preview, text_w, 14., "R", t.muted);
            right(&p, a.end() - 36., cy, &scope, 13., t.muted);
            icon(&p, Icon::Edit, pos2(a.end() - 12., cy), 17., t.muted);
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
            "",
        );
        a.field(
            "Name",
            &mut self.v.rule_name,
            "e.g. Incident update checklist",
            46.,
        );
        label(
            a.ui.painter(),
            a.x,
            a.y + 10.,
            "Applies to",
            15.,
            "M",
            a.t.text,
        );
        a.y += 31.;
        let mut x = a.x;
        for (key, name, flag) in [
            ("scope-lead", "Lead", &mut self.v.rule_scope.lead),
            (
                "scope-subagents",
                "Subagents",
                &mut self.v.rule_scope.subagents,
            ),
            (
                "scope-sorting-hat",
                "Sorting Hat",
                &mut self.v.rule_scope.sorting_hat,
            ),
        ] {
            x += a.t.checkbox(a.ui, x, a.y, key, name, flag) + 10.;
        }
        a.y += BTN_MD + 22.;
        if self.v.rule_scope.is_empty() {
            label(
                a.ui.painter(),
                a.x,
                a.y - 6.,
                "Select at least one role.",
                13.,
                "M",
                a.t.warning_text,
            );
            a.y += 18.;
        }
        let edit = &mut self.v.rule;
        a.field("Instruction", &mut edit.body, "When…", 170.);
        if id != 0 && self.v.confirm {
            let confirm_style = if self.v.pending.is_none() {
                ButtonStyle::Danger
            } else {
                ButtonStyle::Disabled
            };
            if a.action("Confirm removal", None, confirm_style) {
                self.v.pending = Some(Pending::Rule(id, edit.revision));
                (self.send)(Command::Guideline {
                    scope: self.v.rule_scope,
                    id,
                    revision: edit.revision,
                    name: String::new(),
                    text: None,
                });
            }
            if a.t.ghost_button(a.ui, a.x, a.y, BTN_MD, "Cancel", None) {
                self.v.confirm = false;
            }
        } else {
            if a.action(
                "Save guideline",
                None,
                primary(
                    !self.v.rule_name.trim().is_empty()
                        && !edit.body.trim().is_empty()
                        && !self.v.rule_scope.is_empty()
                        && self.v.pending.is_none(),
                ),
            ) {
                self.v.pending = Some(Pending::Rule(
                    id,
                    if id == 0 { self.s.next } else { edit.revision },
                ));
                (self.send)(Command::Guideline {
                    scope: self.v.rule_scope,
                    id,
                    revision: edit.revision,
                    name: self.v.rule_name.trim().to_owned(),
                    text: Some(edit.body.trim().to_owned()),
                });
            }
            if id != 0 && a.t.ghost_button(a.ui, a.x, a.y, BTN_MD, "Remove", None) {
                self.v.confirm = true;
            }
        }
        a.y += 50.;
    }
}
