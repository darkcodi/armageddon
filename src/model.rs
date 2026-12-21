use crate::bridges::{Bridge, BridgePage};
pub const EXPORT_RULE: &str = "Check that billing exports match the ledger.";
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    SortingHat,
    HatAttach,
    Thread,
    Events,
    Wake(usize),
    Attach,
    Agents,
    Queue,
    AllEvents,
    Bridges,
    Tools,
    Rules,
    New,
    Bridge(usize),
    Rule(usize),
    Review(usize),
}

impl Screen {
    pub fn settings_section(self) -> Option<Self> {
        match self {
            Self::Bridge(_) | Self::Bridges => Some(Self::Bridges),
            Self::Tools => Some(Self::Tools),
            Self::Rule(_) | Self::Rules => Some(Self::Rules),
            _ => None,
        }
    }
}

// Settings forms reuse the workspace's editor fields. Restore them on Back.
struct Workspace {
    screen: Screen,
    field: String,
    value: String,
    editing: bool,
    expanded: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Pending,
    Approved,
    Rejected,
    Superseded,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProposalKind {
    CreateWorkstream,
    ArchiveWorkstream,
    AddGuideline,
    UpdateGuideline,
    Action(&'static str),
}

impl ProposalKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::CreateWorkstream => "Create workstream",
            Self::ArchiveWorkstream => "Archive workstream",
            Self::AddGuideline => "Add guideline",
            Self::UpdateGuideline => "Update guideline",
            Self::Action(label) => label,
        }
    }
}

#[derive(Clone)]
pub struct Proposal {
    pub stream: usize,
    pub service: &'static str,
    pub kind: ProposalKind,
    pub target: &'static str,
    pub draft: String,
    pub decision: Decision,
}

#[derive(Clone)]
pub struct Event(
    pub &'static str,
    pub &'static str,
    pub &'static str,
    pub &'static str,
);
#[derive(Clone)]
pub struct Task(pub &'static str, pub &'static str, pub &'static str);
pub enum Turn {
    Wake(&'static [Event]),
    User(&'static str),
    Lead(&'static str, &'static str),
}

#[derive(Default, Clone)]
pub struct Stream {
    pub history: &'static [Turn],
    pub archived: bool,
    pub name: String,
    pub request: &'static str,
    pub answer: &'static str,
    pub tasks: Vec<Task>,
    pub messages: Vec<String>,
    pub draft: String,
}

pub struct Model {
    pub hat: crate::sorting::SortingHat,
    pub events: Vec<crate::events::Incoming>,
    pub screen: Screen,
    pub active: usize,
    pub streams: Vec<Stream>,
    pub proposals: Vec<Proposal>,
    pub rules: Vec<String>,
    pub export_rule: usize,
    pub bridges: Vec<Bridge>,
    pub bridge_page: BridgePage,
    pub tools: crate::tools::Tools,
    workspace: Option<Workspace>,
    pub field: String,
    pub value: String,
    pub editing: bool,
    pub expanded: Option<usize>,
    pub jumped: bool,
}

impl Default for Model {
    fn default() -> Self {
        let mut streams = vec![
            Stream {
                name: "Checkout timeouts".into(),
                request: "Can you trace the spike and draft an update for #payments?",
                answer: "I traced the spike to a retry change in the latest deploy. Two retries now share a single 5-second timeout. I have a fix locally, and all 28 checkout tests pass.",
                tasks: vec![
                    Task(
                        "Investigator",
                        "Traced 47 failed requests",
                        "All 47 failures used the same retry path. Splunk shows the first attempt took 4.6 seconds on average, leaving only 400 ms for the retry.",
                    ),
                    Task(
                        "Coder",
                        "Patched the retry logic",
                        "Moved the timeout inside the retry loop in checkout/retry.rs and added a slow-first-attempt regression test. Local only. No commits pushed.",
                    ),
                ],
                ..Default::default()
            },
            Stream {
                name: "Webhook retries".into(),
                answer: "The worker retried successful deliveries after a restart. I added a check for the delivery ID and a regression test. Both changes are local.",
                tasks: vec![
                    Task(
                        "Coder",
                        "Guarded against duplicate delivery",
                        "The worker now checks the delivery log before retrying.",
                    ),
                    Task(
                        "Reviewer",
                        "Verified the restart case",
                        "The new test failed before the patch and passed after it. No schema changes.",
                    ),
                ],
                ..Default::default()
            },
            Stream {
                name: "SDK release 2.4".into(),
                history: crate::sdk::HISTORY,
                request: "Give me a go or no-go with a reason. Hold the release until I confirm.",
                answer: "The release is on hold. I’m checking the notes against the public API while the reviewer looks for breaking changes.",
                tasks: vec![Task(
                    "Reviewer",
                    "Checking the public API",
                    "Comparing exported signatures in 2.3 and 2.4. The new pagination helper is backward compatible so far.",
                )],
                ..Default::default()
            },
            Stream {
                name: "CI cache misses".into(),
                answer: "Six cache warnings came from the same pipeline. I grouped them here and drafted a guideline for future runs.",
                tasks: vec![Task(
                    "Investigator",
                    "Compared pipeline logs",
                    "Each retry produced another warning for the same cache key.",
                )],
                ..Default::default()
            },
        ];
        for (name, summary) in [
            (
                "Search relevance",
                "I compared the new ranking weights with last week’s results. Exact matches now appear first in all 12 examples.",
            ),
            (
                "Billing exports",
                "The totals match the ledger, but a local time conversion moved two sales to the next day. I’d check the time zone on future exports too.",
            ),
            (
                "Auth migration",
                "The migration passed staging. I’ll watch for the production rollout event.",
            ),
        ] {
            streams.push(Stream {
                name: name.into(),
                answer: summary,
                ..Default::default()
            });
        }
        use ProposalKind::*;
        let proposals = [
            (
                0,
                "Slack",
                Action("Reply in #payments"),
                "Maya Chen’s thread",
                "Found the cause of the checkout timeouts. The last deploy gave all retries a shared 5-second limit. I’ve tested a fix locally that gives each attempt its own timeout. It hasn’t been deployed yet.",
            ),
            (
                1,
                "GitLab",
                Action("Push to origin"),
                "acme/hooks  ·  !284",
                "fix/webhook-retries",
            ),
            (
                3,
                "Guideline",
                AddGuideline,
                "Event categorization",
                "Group cache warnings from the same GitLab pipeline into one workstream, even when the jobs run on different runners.",
            ),
            (
                usize::MAX,
                "Sentry",
                CreateWorkstream,
                "API-829  ·  16 new errors",
                "Invoice PDF failures",
            ),
            (
                5,
                "Guideline",
                UpdateGuideline,
                "Billing exports",
                "Check that billing exports match the ledger and use UTC for the reporting period.",
            ),
            (
                4,
                "Archive",
                ArchiveWorkstream,
                "Ranking check complete",
                "Remove this workstream from the sidebar and keep its conversation and linked events.",
            ),
        ]
        .map(|(stream, service, kind, target, draft)| Proposal {
            stream,
            service,
            kind,
            target,
            draft: draft.into(),
            decision: Decision::Pending,
        })
        .into();
        let rules = vec![
            "Link Sentry alerts and Slack reports about the same checkout release to one workstream.".into(),
            "When you investigate a production incident, include the last deploy and the tests you ran in your update.".into(),
            EXPORT_RULE.into(),
        ];
        let (events, hat) = crate::events::samples(&streams);
        Self {
            screen: Screen::Thread,
            events,
            hat,
            active: 0,
            streams,
            proposals,
            bridges: Bridge::samples(),
            bridge_page: BridgePage::default(),
            tools: crate::tools::Tools::default(),
            workspace: None,
            rules,
            export_rule: 2,
            field: String::new(),
            value: String::new(),
            editing: false,
            expanded: None,
            jumped: false,
        }
    }
}

impl Model {
    pub fn back_to_workspace(&mut self) {
        if let Some(workspace) = self.workspace.take() {
            self.screen = workspace.screen;
            self.field = workspace.field;
            self.value = workspace.value;
            self.editing = workspace.editing
                && !matches!(self.screen, Screen::Review(i) if self.proposals[i].decision != Decision::Pending);
            self.expanded = workspace.expanded;
            self.jumped = false;
        }
    }

    pub fn go(&mut self, screen: Screen) {
        if screen.settings_section().is_none() {
            self.workspace = None;
        } else if self.screen.settings_section().is_none() {
            self.workspace = Some(Workspace {
                screen: self.screen,
                field: std::mem::take(&mut self.field),
                value: std::mem::take(&mut self.value),
                editing: self.editing,
                expanded: self.expanded,
            });
        }
        self.jumped = true;
        self.screen = screen;
        self.editing = false;
        self.expanded = None;
        self.field.clear();
        self.value.clear();
        match screen {
            Screen::Bridge(i) if i < self.bridges.len() => {
                self.bridge_page = BridgePage::open(&self.bridges[i]);
            }
            Screen::Rule(i) if i < self.rules.len() => self.value = self.rules[i].clone(),
            _ => {}
        }
    }
    pub fn open(&mut self, i: usize) {
        self.active = i;
        self.go(Screen::Thread);
    }
    pub fn create(&mut self, name: String) {
        self.streams.push(Stream {
            name,
            ..Default::default()
        });
        self.open(self.streams.len() - 1);
    }
    pub fn pending(&self, i: usize) -> bool {
        self.proposals
            .iter()
            .any(|p| p.stream == i && p.decision == Decision::Pending)
    }
    pub fn decide(&mut self, i: usize, decision: Decision) {
        let p = &mut self.proposals[i];
        if self.editing || p.decision != Decision::Pending {
            return;
        }
        p.decision = decision;
        if decision == Decision::Approved {
            match p.kind {
                ProposalKind::Action(_) => {}
                ProposalKind::UpdateGuideline => self.rules[self.export_rule] = p.draft.clone(),
                ProposalKind::AddGuideline => self.rules.push(p.draft.clone()),
                ProposalKind::ArchiveWorkstream => self.streams[p.stream].archived = true,
                ProposalKind::CreateWorkstream => {
                    let name = p.draft.clone();
                    self.create(name);
                    self.proposals[i].stream = self.active;
                    for event in &mut self.events {
                        if event.suggestion == Some(i) {
                            event.links.push(self.active);
                        }
                    }
                    self.streams[self.active].answer = "I linked the Sentry errors and started checking which invoice templates use the missing font.";
                }
            }
        }
    }
    pub fn draft(&mut self) -> &mut String {
        if matches!(self.screen, Screen::SortingHat | Screen::HatAttach) {
            &mut self.hat.draft
        } else {
            &mut self.streams[self.active].draft
        }
    }
    pub fn send(&mut self) {
        if !self.draft().trim().is_empty() {
            let message = std::mem::take(self.draft());
            if self.screen == Screen::SortingHat {
                self.hat.send(message);
            } else {
                self.streams[self.active].messages.push(message);
            }
            self.jumped = true;
        }
    }
}

impl Model {
    pub fn change_rule(&mut self, index: usize, value: Option<String>) {
        if index == self.export_rule && value.as_ref() != self.rules.get(index) {
            for q in &mut self.proposals {
                if q.kind == ProposalKind::UpdateGuideline && q.decision == Decision::Pending {
                    q.decision = Decision::Superseded;
                }
            }
        }
        match value {
            Some(text) if index == self.rules.len() => self.rules.push(text),
            Some(text) => self.rules[index] = text,
            None => {
                self.rules.remove(index);
                if index < self.export_rule {
                    self.export_rule -= 1;
                }
            }
        }
    }
}
