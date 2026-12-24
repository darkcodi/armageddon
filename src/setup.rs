//! The first steps of a new profile, and the same again from Settings.
use crate::{
    discovery::Totals,
    domain::{Connection, Id, OTHER_ACCOUNT, Source},
    history::Lookback,
};
use serde::{Deserialize, Serialize};

/// Where the person is in the setup. No secret is ever kept here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    pub step: Step,
    /// Automatic sorting waits until this setup ends. Only that of a new profile holds it.
    pub holding: bool,
    /// The chosen services, in the order they are connected.
    pub tools: Vec<Source>,
    /// Which of them is being connected.
    pub at: usize,
    pub skipped: Vec<Source>,
    /// The connections that were made for them.
    pub connected: Vec<(Source, Id)>,
    /// The choices for discovery: the accounts that are left out, and how far to look
    /// back.
    pub without: Vec<Id>,
    pub back: Lookback,
    pub review: Option<Id>,
    /// What was saved, for the last page.
    pub totals: Option<Totals>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Not in a setup. Also for profiles from before there was one.
    #[default]
    Closed,
    Welcome,
    Tools,
    Connect,
    Discover,
    Review,
    Finished,
}

/// How far back discovery looks, until the person says otherwise.
pub const USUAL: Lookback = Lookback::Days(30);

impl Setup {
    /// The setup that a new profile starts in.
    pub fn first() -> Self {
        Self {
            step: Step::Welcome,
            holding: true,
            back: USUAL,
            ..Default::default()
        }
    }
    /// Whether there is still something to do in it. The last page only says what came of it.
    pub fn open(&self) -> bool {
        !matches!(self.step, Step::Closed | Step::Finished)
    }
    /// The service that is being connected.
    pub fn tool(&self) -> Option<Source> {
        let tool = self.tools.get(self.at).copied();
        tool.filter(|_| self.step == Step::Connect)
    }
    /// The connection that was made for a service. It may not have signed in.
    pub fn connection(&self, source: Source) -> Option<Id> {
        let mut known = self.connected.iter();
        known.find(|(s, _)| *s == source).map(|(_, id)| *id)
    }
}

/// Whether the service has confirmed this connection. The bridge can be offline or paused by now.
pub fn confirmed(c: &Connection) -> bool {
    let hello = c.wire.as_ref().and_then(|w| w.hello.as_ref());
    !c.account.is_empty()
        && c.status != OTHER_ACCOUNT
        && hello.is_none_or(|h| h.state != armageddon_proto::BridgeState::NeedsSettings)
}

/// What the person does in the setup.
#[derive(Clone, Debug, PartialEq)]
pub enum Move {
    /// From Settings. Leaves sorting on.
    Open,
    /// On to a step that can follow or precede this one.
    To(Step),
    /// Connect these services, and go on to the first that isn't yet. None is fine for somebody
    /// who has a bridge already.
    Choose(Vec<Source>),
    /// Leave out the service that is being connected. What it has connected stays.
    Pass,
    /// Go on from a service that has connected.
    Next,
    /// To the page before, which can be that of another service.
    Back,
    /// What to analyze. Only a note of the choices: it starts nothing.
    Options { without: Vec<Id>, back: Lookback },
    /// Leave without saving drafts. Connections, imports and events stay.
    Skip,
    /// Close the last page.
    Enter,
}

/// Whether Claude Code can be used for analysis, as far as is known without spending anything.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Readiness {
    #[default]
    Unknown,
    Checking,
    Ready,
    /// It can't be used, and what to do about that.
    Not(String),
    /// Claude Code is there but doesn't say whether it is signed in, as versions do that are older
    /// than the question. An analysis may still work.
    Unsure(String),
}
