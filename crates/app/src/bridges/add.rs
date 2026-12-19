//! Adding a bridge (frames `bridge-add-*`), as a state machine with no window: the dialog feeds
//! it what the person does and what the daemon answers, and runs the effects it gives back.
//!
//! - A command bridge takes two steps, the form then connecting; a URL bridge three, the form,
//!   its token, then connecting (DESIGN, Bridge states: Add bridge's steps).
//! - The form's Continue registers, under an id the app chooses from the name. Once registered,
//!   Continue after Back sends `update` with that id, never a second register.
//! - A register whose answer was lost is settled by the bridges the daemon shows: the app's id
//!   there, with what this flow sent, is this flow's bridge. The flow takes another id only when
//!   a bridge under its id differs from what it sent, or none shows after the keyring's
//!   patience and one last look. So a bridge is never registered twice.
//! - Cancel after registering removes the half-added bridge, with no dialog.
//! - A secret variable's value is sent once; once the daemon has it, the flow wipes its copy and
//!   the field shows it as kept. Not typed again, it goes to `update` as `None`, which keeps it.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use armageddon_proto::local_api::bridges::{
    BuiltinBridge, GetBridge, NewCommand, NewEnvVar, NewMode, RegisterBridge, RemoveBridge,
    RestartBridge, TestBridge, UpdateBridge,
};
use armageddon_proto::local_api::wire::{ApiErrorCode, KeyringFailure};
use armageddon_proto::local_api::{Bridge, BridgeStatus, Mode};
use armageddon_proto::settings::Secret;
use armageddon_proto::{BridgeId, LoopbackUrl};
use jiff::{SignedDuration, Timestamp};
use zeroize::{Zeroize as _, Zeroizing};

use crate::api::client::{CallError, KEYRING_PATIENCE};

/// How the bridge runs: the form's Built-in / Command / URL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    Builtin,
    #[default]
    Command,
    Url,
}

/// Where the flow is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// "1 of 2" or "1 of 3": the name, the mode, and how it runs.
    Form,
    /// A URL bridge's "2 of 3": its access token.
    Token,
    /// The last step: waiting for it, connected, or couldn't connect.
    Connect,
}

/// An environment variable as the form holds it.
#[derive(Clone, Default, PartialEq)]
pub struct EnvRow {
    pub name: String,
    /// What was typed. A secret's is wiped once the daemon has it.
    pub value: Zeroizing<String>,
    /// The lock: kept in the keyring, never shown again.
    pub secret: bool,
    /// The daemon keeps a secret value for it: the field shows it as kept, and an empty value
    /// keeps it.
    pub kept: bool,
}

impl fmt::Debug for EnvRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value: &dyn fmt::Debug = if self.secret {
            &"[secret]"
        } else {
            &self.value.as_str()
        };
        f.debug_struct("EnvRow")
            .field("name", &self.name)
            .field("value", value)
            .field("secret", &self.secret)
            .field("kept", &self.kept)
            .finish()
    }
}

/// The form's fields, as typed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fields {
    pub name: String,
    pub kind: Kind,
    /// Which built-in bridge is selected when `kind == Kind::Builtin`.
    pub builtin: Option<BuiltinBridge>,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<EnvRow>,
    /// The working folder; the bridge's state folder when empty.
    pub folder: String,
    /// A URL bridge's address.
    pub address: String,
}

/// What the form's text inputs hold: each field's, and each variable's name and value, in order.
#[derive(Default)]
pub struct Typed {
    pub name: String,
    pub program: String,
    pub folder: String,
    pub address: String,
    pub env: Vec<(String, Zeroizing<String>)>,
}

/// Where a problem is shown: under its field, or under the form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Name,
    Program,
    Arg(usize),
    EnvName(usize),
    EnvValue(usize),
    Folder,
    Address,
    Form,
}

impl Field {
    /// The field an `invalid_params` path names (`mode.args[1]`); a path the app doesn't know
    /// is the form's.
    pub fn of(path: &str) -> Field {
        let index = |rest: &str| -> Option<(usize, String)> {
            let (n, after) = rest.strip_prefix('[')?.split_once(']')?;
            Some((n.parse().ok()?, after.to_owned()))
        };
        match path {
            "name" => Field::Name,
            "mode.program" => Field::Program,
            "mode.cwd" => Field::Folder,
            "mode.base_url" => Field::Address,
            _ => {
                if let Some((i, rest)) = path.strip_prefix("mode.args").and_then(index)
                    && rest.is_empty()
                {
                    return Field::Arg(i);
                }
                match path.strip_prefix("mode.env").and_then(index) {
                    Some((i, rest)) if rest == ".name" => Field::EnvName(i),
                    Some((i, rest)) if rest == ".value" => Field::EnvValue(i),
                    _ => Field::Form,
                }
            }
        }
    }

    /// The app's words for the keyring, at the top of the first step: what register couldn't
    /// do, and what to do about it. A value this build doesn't know reads as `failed`.
    pub fn keyring(failure: &KeyringFailure) -> &'static str {
        match failure {
            KeyringFailure::Absent => {
                "Armageddon can't reach the keyring, so it can't keep the bridge's token"
            }
            KeyringFailure::NoAnswer => "The keyring didn't answer: unlock it, then Continue",
            KeyringFailure::Refused => "The keyring refused to keep the bridge's token",
            KeyringFailure::Unreadable => "The keyring gave back a token Armageddon can't read",
            KeyringFailure::Incomplete => "Enter the missing secret or remove the variable",
            KeyringFailure::Failed | KeyringFailure::Other(_) => {
                "The keyring couldn't keep the bridge's token"
            }
        }
    }

    /// The app's words under the field. The daemon's message is never shown.
    pub fn problem(self) -> &'static str {
        match self {
            Field::Name => "Give it a name",
            Field::Program => "Armageddon can't find this program",
            Field::Arg(_) => "This argument isn't valid",
            Field::EnvName(_) => "Not a valid variable name",
            Field::EnvValue(_) => "This value isn't valid",
            Field::Folder => "No such folder",
            Field::Address => "Use an address on this computer, like http://127.0.0.1:47830",
            Field::Form => "Armageddon couldn't add it",
        }
    }
}

/// What the dialog is to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Register(RegisterBridge),
    Update(UpdateBridge),
    /// One last look for the flow's id before it takes another.
    Look(GetBridge),
    Remove(RemoveBridge),
    Restart(RestartBridge),
    Test(TestBridge),
    /// The dialog closes; with `Some`, Settings shows that bridge's page.
    Close(Option<BridgeId>),
}

/// A call's answer, as the flow reads it.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    Done,
    /// `invalid_params`, at these paths.
    Problems(Vec<String>),
    /// The id is taken.
    Conflict,
    /// The request went out, and its answer never came: it may have been done.
    Lost,
    /// It wasn't done: the daemon refused it, or it never went out.
    Failed,
    /// It wasn't done: the daemon couldn't use the keyring, which did this.
    Keyring(KeyringFailure),
    /// What [`Effect::Look`] found.
    Found(Option<Box<Bridge>>),
}

impl Answer {
    /// How a call's error reads to the flow.
    pub fn of(error: &CallError) -> Answer {
        match error {
            CallError::Api(e) => match e.code {
                ApiErrorCode::InvalidParams => {
                    let mut paths: Vec<String> = e.details.path.iter().cloned().collect();
                    paths.extend(e.details.problems.iter().map(|p| p.path.clone()));
                    if paths.is_empty() {
                        paths.push(String::new());
                    }
                    Answer::Problems(paths)
                }
                ApiErrorCode::Conflict => Answer::Conflict,
                ApiErrorCode::NotFound => Answer::Found(None),
                // Only the code and its detail are read, never the message. Without the
                // detail, `unavailable` is the daemon stopping.
                ApiErrorCode::Unavailable => match e.keyring_failure() {
                    Some(failure) => Answer::Keyring(failure.clone()),
                    None => Answer::Failed,
                },
                _ => Answer::Failed,
            },
            CallError::Disconnected | CallError::Timeout => Answer::Lost,
            CallError::Offline | CallError::NotAllowed | CallError::Busy | CallError::TooLarge => {
                Answer::Failed
            }
        }
    }
}

/// Which call an answer is to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Called {
    Register,
    Update,
    Look,
    Restart,
    Test,
}

/// What the flow sent, to know its bridge by: the name and how it runs, secret values aside.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Sent {
    name: String,
    shape: Shape,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Shape {
    Builtin {
        builtin: BuiltinBridge,
    },
    Command {
        program: String,
        args: Vec<String>,
        /// Each variable's name, and its value unless secret.
        env: Vec<(String, Option<String>, bool)>,
        cwd: Option<String>,
    },
    Url {
        base_url: String,
    },
}

impl Shape {
    fn of_bridge(mode: &Mode) -> Shape {
        match mode {
            Mode::Builtin { builtin } => Shape::Builtin { builtin: *builtin },
            Mode::Command(c) => Shape::Command {
                program: c.program.clone(),
                args: c.args.clone(),
                env: c
                    .env
                    .iter()
                    .map(|v| {
                        let value = if v.secret { None } else { v.value.clone() };
                        (v.name.clone(), value, v.secret)
                    })
                    .collect(),
                cwd: c.cwd.clone(),
            },
            Mode::Url { base_url } => Shape::Url {
                base_url: base_url.as_str().to_owned(),
            },
        }
    }
}

/// Where the registration is.
#[derive(Clone, Debug, PartialEq)]
enum Registration {
    /// Not sent, or refused.
    None,
    /// Sent; its answer is due.
    Sending,
    /// Its answer never came: settled once live, from the bridges.
    Lost,
    /// The id was taken, by nothing the bridges show yet: perhaps this flow's own register,
    /// still waiting on the keyring. Settled by the bridges, or at `until`.
    Taken {
        until: Timestamp,
    },
    /// One last look before another id.
    Looking,
    Done,
}

/// The last step's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Waiting,
    Connected,
    Failed,
}

/// The add flow.
#[derive(Debug)]
pub struct Add {
    pub step: Step,
    /// The form. Every change goes through a method (`typed`, `push_arg`, …), each behind
    /// `edited_at` or `cleared`, so none can leave the keyring's line or the form's problem.
    fields: Fields,
    /// The id the flow registers under; set at the first Continue.
    id: Option<BridgeId>,
    /// Ids found taken by other bridges: never tried again.
    refused: BTreeSet<BridgeId>,
    registration: Registration,
    sent: Option<Sent>,
    /// A call other than register is out.
    calling: Option<Called>,
    /// Problems from the daemon's last answer, by field.
    pub problems: Vec<Field>,
    /// The keyring, when the daemon's last answer was that it couldn't use it: said at the top
    /// of the first step.
    pub keyring: Option<KeyringFailure>,
    /// The last step holds a failure until a hello, or Try again.
    held: bool,
}

impl Add {
    pub fn new(kind: Kind) -> Self {
        Self::with_fields(Fields {
            kind,
            ..Fields::default()
        })
    }

    pub(crate) fn with_fields(fields: Fields) -> Self {
        Self {
            step: Step::Form,
            fields,
            id: None,
            refused: BTreeSet::new(),
            registration: Registration::None,
            sent: None,
            calling: None,
            problems: Vec::new(),
            keyring: None,
            held: false,
        }
    }

    /// While a register refused as taken waits for its bridge to show: until when.
    pub fn waiting_until(&self) -> Option<Timestamp> {
        match self.registration {
            Registration::Taken { until } => Some(until),
            _ => None,
        }
    }

    /// A flow at `step` with `fields`, registered as `id` when it is past the form: for the
    /// `--add` pictures.
    pub fn at(step: Step, fields: Fields, id: Option<BridgeId>) -> Self {
        let registered = id.is_some();
        Self {
            step,
            fields,
            id,
            registration: if registered {
                Registration::Done
            } else {
                Registration::None
            },
            ..Self::new(Kind::Command)
        }
    }

    /// The flow's bridge, once it is registered.
    pub fn registered(&self) -> Option<&BridgeId> {
        match self.registration {
            Registration::Done => self.id.as_ref(),
            _ => None,
        }
    }

    /// "1 of 2", "2 of 3": the step and how many there are.
    pub fn counted(&self) -> (u8, u8) {
        match (self.fields.kind, self.step) {
            (Kind::Builtin | Kind::Command, Step::Form) => (1, 2),
            (Kind::Builtin | Kind::Command, _) => (2, 2),
            (Kind::Url, Step::Form) => (1, 3),
            (Kind::Url, Step::Token) => (2, 3),
            (Kind::Url, Step::Connect) => (3, 3),
        }
    }

    /// Whether a call is out, or a lost one being settled: the main button shows busy.
    pub fn busy(&self) -> bool {
        self.calling.is_some()
            || matches!(
                self.registration,
                Registration::Sending
                    | Registration::Lost
                    | Registration::Taken { .. }
                    | Registration::Looking
            )
    }

    /// Whether the form is filled enough to go on: a name, and a built-in, program, or address.
    pub fn filled(&self) -> bool {
        let f = &self.fields;
        !f.name.trim().is_empty()
            && match f.kind {
                Kind::Builtin => f.builtin.is_some(),
                Kind::Command => !f.program.trim().is_empty(),
                Kind::Url => !f.address.trim().is_empty(),
            }
    }

    /// What the form would send, or the field that can't be sent as it is. A secret value not
    /// typed again is `None`: the daemon keeps it.
    fn mode(&self) -> Result<NewMode, Field> {
        let f = &self.fields;
        Ok(match f.kind {
            Kind::Builtin => NewMode::Builtin {
                builtin: f.builtin.ok_or(Field::Form)?,
            },
            Kind::Command => NewMode::Command(NewCommand {
                program: f.program.trim().to_owned(),
                args: f.args.clone(),
                env: f
                    .env
                    .iter()
                    .map(|row| NewEnvVar {
                        name: row.name.trim().to_owned(),
                        value: if row.kept && row.value.is_empty() {
                            None
                        } else {
                            Some(Secret::new(row.value.as_str()))
                        },
                        secret: row.secret,
                    })
                    .collect(),
                cwd: Some(f.folder.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            }),
            Kind::Url => NewMode::Url {
                base_url: LoopbackUrl::try_from(f.address.trim()).map_err(|_| Field::Address)?,
            },
        })
    }

    /// What this flow sends now, secret values aside.
    fn sending(&self, mode: &NewMode) -> Sent {
        let shape = match mode {
            NewMode::Builtin { builtin } => Shape::Builtin { builtin: *builtin },
            NewMode::Command(c) => Shape::Command {
                program: c.program.clone(),
                args: c.args.clone(),
                env: c
                    .env
                    .iter()
                    .map(|v| {
                        let value = match (&v.value, v.secret) {
                            (Some(value), false) => Some(value.expose().to_owned()),
                            _ => None,
                        };
                        (v.name.clone(), value, v.secret)
                    })
                    .collect(),
                cwd: c.cwd.clone(),
            },
            NewMode::Url { base_url } => Shape::Url {
                base_url: base_url.as_str().to_owned(),
            },
        };
        Sent {
            name: self.fields.name.trim().to_owned(),
            shape,
        }
    }

    /// Whether the form differs from what the daemon has: a field changed, or a secret typed
    /// again.
    pub fn changed(&self) -> bool {
        let Ok(mode) = self.mode() else {
            return true;
        };
        Some(self.sending(&mode)) != self.sent
            || self
                .fields
                .env
                .iter()
                .any(|r| r.secret && !r.value.is_empty())
    }

    /// The form as the person has it.
    pub fn fields(&self) -> &Fields {
        &self.fields
    }

    #[cfg(test)]
    pub fn fields_mut(&mut self) -> &mut Fields {
        &mut self.fields
    }

    /// Any change to the form: the daemon's last answer about it no longer holds, so the
    /// keyring's line and the form's own problem go.
    fn cleared(&mut self) {
        self.problems.retain(|p| *p != Field::Form);
        self.keyring = None;
    }

    /// The person changed `field`: its own problem goes too.
    fn edited_at(&mut self, field: Field) {
        self.problems.retain(|p| *p != field);
        self.cleared();
    }

    /// What the form's inputs hold now. Only what differs from the flow's is a change, so
    /// reading them before Continue clears nothing.
    pub fn typed(&mut self, typed: Typed) {
        let f = &mut self.fields;
        let mut changed = Vec::new();
        for (held, now, field) in [
            (&mut f.name, typed.name, Field::Name),
            (&mut f.program, typed.program, Field::Program),
            (&mut f.folder, typed.folder, Field::Folder),
            (&mut f.address, typed.address, Field::Address),
        ] {
            if *held != now {
                *held = now;
                changed.push(field);
            }
        }
        for (ix, (row, (name, value))) in f.env.iter_mut().zip(typed.env).enumerate() {
            if row.name != name {
                row.name = name;
                changed.push(Field::EnvName(ix));
            }
            if *row.value != *value {
                row.value = value;
                changed.push(Field::EnvValue(ix));
            }
        }
        for field in changed {
            self.edited_at(field);
        }
    }

    /// An argument added at the end.
    pub fn push_arg(&mut self, word: String) {
        self.fields.args.push(word);
        self.edited_at(Field::Arg(self.fields.args.len() - 1));
    }

    /// The argument at `ix` taken out: its problem goes, and those after it move up with
    /// their arguments.
    pub fn remove_arg(&mut self, ix: usize) {
        if ix >= self.fields.args.len() {
            return;
        }
        self.fields.args.remove(ix);
        self.problems = self
            .problems
            .iter()
            .filter_map(|p| match *p {
                Field::Arg(i) if i == ix => None,
                Field::Arg(i) if i > ix => Some(Field::Arg(i - 1)),
                p => Some(p),
            })
            .collect();
        self.cleared();
    }

    /// Mode: the form's fields change with it, so every problem goes.
    pub fn set_kind(&mut self, kind: Kind) {
        if self.fields.kind != kind {
            self.fields.kind = kind;
            self.problems.clear();
            self.cleared();
        }
    }

    /// Picks a built-in bridge. If the Name field is empty or still matches the previously
    /// picked built-in's default label, returns the new default name so the input stays in sync.
    pub fn set_builtin(&mut self, builtin: BuiltinBridge) -> Option<String> {
        let previous = self.fields.builtin.map(BuiltinBridge::label);
        self.fields.builtin = Some(builtin);
        self.cleared();
        let current = self.fields.name.trim();
        if current.is_empty() || previous.is_some_and(|label| current == label) {
            let next = builtin.label().to_owned();
            self.fields.name = next.clone();
            self.edited_at(Field::Name);
            Some(next)
        } else {
            None
        }
    }

    /// The lock on variable `ix`: a secret, kept in the keyring, or not. One already kept,
    /// opened, is to be typed again. Its new state, if there is such a variable.
    pub fn toggle_secret(&mut self, ix: usize) -> Option<bool> {
        let row = self.fields.env.get_mut(ix)?;
        row.secret = !row.secret;
        row.kept = false;
        let secret = row.secret;
        self.edited_at(Field::EnvValue(ix));
        Some(secret)
    }

    /// A variable added at the end.
    pub fn push_env(&mut self, row: EnvRow) {
        self.fields.env.push(row);
        self.cleared();
    }

    /// Variable `ix` taken out: its problems go, and those after it move up with their rows.
    pub fn remove_env(&mut self, ix: usize) {
        if ix >= self.fields.env.len() {
            return;
        }
        self.fields.env.remove(ix);
        let up = |i: usize| (i != ix).then(|| if i > ix { i - 1 } else { i });
        self.problems = self
            .problems
            .iter()
            .filter_map(|p| match *p {
                Field::EnvName(i) => up(i).map(Field::EnvName),
                Field::EnvValue(i) => up(i).map(Field::EnvValue),
                p => Some(p),
            })
            .collect();
        self.cleared();
    }

    /// Continue, or Done on the last step.
    pub fn next(&mut self, known: &[Bridge]) -> Option<Effect> {
        if self.busy() {
            return None;
        }
        match self.step {
            Step::Form => {
                if !self.filled() {
                    return None;
                }
                let mode = match self.mode() {
                    Ok(mode) => mode,
                    Err(field) => {
                        self.problems = vec![field];
                        return None;
                    }
                };
                self.problems.clear();
                self.keyring = None;
                match (&self.registration, &self.id) {
                    (Registration::Done, Some(id)) => {
                        if self.changed() {
                            self.calling = Some(Called::Update);
                            self.sent = Some(self.sending(&mode));
                            Some(Effect::Update(UpdateBridge {
                                id: id.clone(),
                                name: self.fields.name.trim().to_owned(),
                                mode,
                            }))
                        } else {
                            self.advance();
                            None
                        }
                    }
                    _ => {
                        let id = match &self.id {
                            Some(id) => id.clone(),
                            None => {
                                let id = choose_id(&self.fields.name, known, &self.refused)?;
                                self.id = Some(id.clone());
                                id
                            }
                        };
                        Some(self.register(id, mode))
                    }
                }
            }
            Step::Token => {
                self.step = Step::Connect;
                self.held = false;
                None
            }
            Step::Connect => Some(Effect::Close(self.registered().cloned())),
        }
    }

    fn register(&mut self, id: BridgeId, mode: NewMode) -> Effect {
        self.registration = Registration::Sending;
        self.sent = Some(self.sending(&mode));
        Effect::Register(RegisterBridge {
            id: Some(id),
            name: self.fields.name.trim().to_owned(),
            mode,
            enabled: true,
        })
    }

    /// From the form to the next step, once the daemon has what it says.
    fn advance(&mut self) {
        self.step = match self.fields.kind {
            Kind::Builtin | Kind::Command => Step::Connect,
            Kind::Url => Step::Token,
        };
        self.held = false;
    }

    /// The daemon has the form: secrets typed are wiped and shown as kept.
    fn accepted(&mut self) {
        for row in &mut self.fields.env {
            if row.secret && !row.value.is_empty() {
                row.value.zeroize();
                row.value.clear();
                row.kept = true;
            }
        }
    }

    /// Back.
    pub fn back(&mut self) {
        self.step = match (self.fields.kind, self.step) {
            (Kind::Url, Step::Connect) => Step::Token,
            _ => Step::Form,
        };
        self.held = false;
    }

    /// Try again, on the last step: `update` if a field changed, else `restart` a command
    /// bridge or `test` a URL one.
    pub fn try_again(&mut self) -> Option<Effect> {
        let id = self.registered()?.clone();
        if self.busy() {
            return None;
        }
        self.held = false;
        if self.changed()
            && let Ok(mode) = self.mode()
        {
            self.calling = Some(Called::Update);
            self.sent = Some(self.sending(&mode));
            return Some(Effect::Update(UpdateBridge {
                id,
                name: self.fields.name.trim().to_owned(),
                mode,
            }));
        }
        Some(match self.fields.kind {
            Kind::Builtin | Kind::Command => {
                self.calling = Some(Called::Restart);
                Effect::Restart(RestartBridge { id })
            }
            Kind::Url => {
                self.calling = Some(Called::Test);
                Effect::Test(TestBridge { id })
            }
        })
    }

    /// Cancel: the dialog closes at once. A bridge this flow registered, or may have, is
    /// removed when the daemon can hear it; offline, it stays in the list, where its Remove is.
    pub fn cancel(&mut self, live: bool) -> Vec<Effect> {
        let mut effects = Vec::new();
        if live
            && !matches!(self.registration, Registration::None)
            && let Some(id) = &self.id
        {
            effects.push(Effect::Remove(RemoveBridge { id: id.clone() }));
        }
        effects.push(Effect::Close(None));
        effects
    }

    /// Escape: Close, never the main action. Once the bridge has connected (Done or Open
    /// settings shows), it is kept: Done's own close, or with settings to fill in, Settings stays
    /// on the Bridges list. Before that, Cancel's: what the flow registered is removed.
    pub fn escape(&mut self, known: &[Bridge], needs_settings: bool, live: bool) -> Vec<Effect> {
        if self.step == Step::Connect && self.outcome(known) == Outcome::Connected {
            let page = if needs_settings {
                None
            } else {
                self.registered().cloned()
            };
            return vec![Effect::Close(page)];
        }
        self.cancel(live)
    }

    /// A call's answer.
    pub fn answered(
        &mut self,
        called: Called,
        answer: Answer,
        known: &[Bridge],
        now: Timestamp,
    ) -> Option<Effect> {
        match called {
            Called::Register => self.register_answered(answer, known, now),
            Called::Look => {
                self.registration = Registration::None;
                match answer {
                    Answer::Found(Some(bridge)) => self.settle(&bridge, known),
                    Answer::Found(None) => self.another_id(known),
                    // The look itself failed: look again at the next chance.
                    _ => {
                        self.registration = Registration::Taken { until: now };
                        None
                    }
                }
            }
            Called::Update => {
                self.calling = None;
                match answer {
                    Answer::Done => {
                        self.accepted();
                        if self.step == Step::Form {
                            self.advance();
                        }
                    }
                    Answer::Problems(paths) => self.problems_at(&paths),
                    Answer::Keyring(failure) => {
                        self.keyring = Some(failure);
                        self.sent = None;
                    }
                    // Not sent, or not known to be done: the form shows it changed, and
                    // Continue sends it again.
                    _ => self.sent = None,
                }
                None
            }
            Called::Restart | Called::Test => {
                self.calling = None;
                None
            }
        }
    }

    fn register_answered(
        &mut self,
        answer: Answer,
        known: &[Bridge],
        now: Timestamp,
    ) -> Option<Effect> {
        match answer {
            Answer::Done => {
                self.registration = Registration::Done;
                self.accepted();
                self.advance();
                None
            }
            Answer::Problems(paths) => {
                self.registration = Registration::None;
                self.problems_at(&paths);
                None
            }
            Answer::Conflict => {
                self.registration = Registration::Taken {
                    until: now + signed(KEYRING_PATIENCE),
                };
                self.look(known, true, now)
            }
            Answer::Lost => {
                self.registration = Registration::Lost;
                None
            }
            Answer::Keyring(failure) => {
                self.registration = Registration::None;
                self.keyring = Some(failure);
                None
            }
            Answer::Failed | Answer::Found(_) => {
                self.registration = Registration::None;
                self.problems = vec![Field::Form];
                None
            }
        }
    }

    fn problems_at(&mut self, paths: &[String]) {
        let mut fields: Vec<Field> = paths.iter().map(|p| Field::of(p)).collect();
        fields.sort();
        fields.dedup();
        self.problems = fields;
    }

    /// The bridges changed, or the clock moved: a lost or taken register is settled, and the
    /// last step follows its bridge.
    pub fn look(&mut self, known: &[Bridge], live: bool, now: Timestamp) -> Option<Effect> {
        if self.step == Step::Connect
            && let Some(bridge) = self.bridge(known)
        {
            match outcome_of(bridge) {
                Outcome::Failed => self.held = true,
                Outcome::Connected => self.held = false,
                Outcome::Waiting => {}
            }
        }
        if !live {
            return None;
        }
        let id = self.id.clone()?;
        let visible = known.iter().find(|b| b.id == id);
        match (&self.registration, visible) {
            (Registration::Lost | Registration::Taken { .. }, Some(bridge)) => {
                let bridge = bridge.clone();
                self.settle(&bridge, known)
            }
            // The register went out and nothing shows: send it again under the same id. If
            // the first is still waiting in the daemon, this one is refused as taken.
            (Registration::Lost, None) => {
                let mode = self.mode().ok()?;
                Some(self.register(id, mode))
            }
            (Registration::Taken { until }, None) if now >= *until => {
                self.registration = Registration::Looking;
                Some(Effect::Look(GetBridge { id }))
            }
            _ => None,
        }
    }

    /// A bridge under the flow's id: this flow's if it is what was sent, else someone else's.
    fn settle(&mut self, bridge: &Bridge, known: &[Bridge]) -> Option<Effect> {
        let theirs = Sent {
            name: bridge.name.clone(),
            shape: Shape::of_bridge(&bridge.mode),
        };
        if self.sent.as_ref() == Some(&theirs) {
            self.registration = Registration::Done;
            self.accepted();
            if self.step == Step::Form {
                self.advance();
            }
            None
        } else {
            self.another_id(known)
        }
    }

    /// The flow's id belongs to another bridge: register under the next free one.
    fn another_id(&mut self, known: &[Bridge]) -> Option<Effect> {
        if let Some(id) = self.id.take() {
            self.refused.insert(id);
        }
        let mode = self.mode().ok()?;
        let id = choose_id(&self.fields.name, known, &self.refused)?;
        self.id = Some(id.clone());
        Some(self.register(id, mode))
    }

    /// The flow's bridge, as the daemon shows it.
    pub fn bridge<'a>(&self, known: &'a [Bridge]) -> Option<&'a Bridge> {
        let id = self.registered()?;
        known.iter().find(|b| b.id == *id)
    }

    /// The last step's outcome: a failure holds until a hello, or Try again.
    pub fn outcome(&self, known: &[Bridge]) -> Outcome {
        match self.bridge(known).map(outcome_of) {
            Some(Outcome::Connected) => Outcome::Connected,
            Some(Outcome::Failed) => Outcome::Failed,
            _ if self.held => Outcome::Failed,
            _ => Outcome::Waiting,
        }
    }
}

/// A bridge's state, read as the last step's outcome. Waiting for the keyring is waiting.
pub fn outcome_of(bridge: &Bridge) -> Outcome {
    use armageddon_proto::local_api::bridges::BlockedReason;
    match &bridge.status {
        BridgeStatus::Ok { .. }
        | BridgeStatus::Degraded { .. }
        | BridgeStatus::NeedsSettings { .. }
            if bridge.hello.is_some() =>
        {
            Outcome::Connected
        }
        BridgeStatus::Blocked {
            reason: BlockedReason::KeyringUnavailable,
            keyring,
            ..
        } if super::words::keyring_words(keyring.as_ref()).is_some() => Outcome::Failed,
        BridgeStatus::Starting {
            hello_refused: Some(_),
            ..
        }
        | BridgeStatus::Error { .. }
        | BridgeStatus::Unreachable { .. }
        | BridgeStatus::Exited { .. }
        | BridgeStatus::Removing { .. }
        | BridgeStatus::Blocked {
            reason: BlockedReason::TokenMissing,
            ..
        } => Outcome::Failed,
        _ => Outcome::Waiting,
    }
}

fn signed(d: Duration) -> SignedDuration {
    SignedDuration::try_from(d).unwrap_or(SignedDuration::MAX)
}

/// An id for `name` in SPEC §6.3's grammar, `[a-z0-9][a-z0-9-]{0,39}`, that no bridge has and
/// the flow wasn't refused: `confluence`, then `confluence-2`. Every candidate is in the
/// grammar and each is new, so one is free within as many tries as ids are taken.
pub fn choose_id(name: &str, known: &[Bridge], refused: &BTreeSet<BridgeId>) -> Option<BridgeId> {
    const MAX: usize = 40;
    let mut base = String::new();
    for c in name.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            base.push(c);
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    base.truncate(MAX);
    let mut base = base.trim_end_matches('-').to_owned();
    if base.is_empty() {
        base = "bridge".into();
    }
    let taken = |id: &str| {
        known.iter().any(|b| b.id.as_str() == id) || refused.iter().any(|r| r.as_str() == id)
    };
    (1..=known.len() + refused.len() + 1)
        .map(|n| {
            if n == 1 {
                base.clone()
            } else {
                let suffix = format!("-{n}");
                let mut head = base.clone();
                head.truncate(MAX - suffix.len());
                format!("{}{suffix}", head.trim_end_matches('-'))
            }
        })
        .filter(|candidate| !taken(candidate))
        .find_map(|candidate| BridgeId::try_from(candidate.as_str()).ok())
}

#[cfg(test)]
mod tests {
    use armageddon_proto::error::Problem;
    use armageddon_proto::local_api::wire::{ApiError, ErrorDetails};

    use super::*;

    const SECRET: &str = "s3cr3t-confluence-token";

    /// What the inputs would hold for `add`'s form as it is.
    fn typed_as(add: &Add) -> Typed {
        let f = add.fields();
        Typed {
            name: f.name.clone(),
            program: f.program.clone(),
            folder: f.folder.clone(),
            address: f.address.clone(),
            env: f
                .env
                .iter()
                .map(|r| (r.name.clone(), r.value.clone()))
                .collect(),
        }
    }

    fn now() -> Timestamp {
        "2026-12-16T09:00:00Z".parse().unwrap()
    }

    fn id(s: &str) -> BridgeId {
        s.try_into().unwrap()
    }

    /// Confluence, as bridge-add-1 fills it.
    fn command() -> Add {
        let mut add = Add::new(Kind::Command);
        add.fields.name = "Confluence".into();
        add.fields.program = "~/bin/confluence-bridge".into();
        add.fields.args = vec!["--site".into(), "acme.atlassian.net".into()];
        add.fields.env = vec![
            EnvRow {
                name: "CONFLUENCE_USER".into(),
                value: Zeroizing::new("zed@acme.dev".into()),
                ..EnvRow::default()
            },
            EnvRow {
                name: "CONFLUENCE_TOKEN".into(),
                value: Zeroizing::new(SECRET.into()),
                secret: true,
                kept: false,
            },
        ];
        add
    }

    fn url() -> Add {
        let mut add = Add::new(Kind::Url);
        add.fields.name = "Confluence".into();
        add.fields.address = "http://127.0.0.1:47830".into();
        add
    }

    /// A bridge as the daemon shows one, `mode` and `status` given.
    fn bridge(id: &str, name: &str, mode: serde_json::Value, status: serde_json::Value) -> Bridge {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": name,
            "mode": mode,
            "enabled": true,
            "registered_at": "2026-12-16T08:59:00Z",
            "status": status,
            "coverage": {"fresh": 0, "stale": 0, "broken": 0, "archived": 0},
        }))
        .unwrap()
    }

    /// The bridge the daemon makes of `command()`.
    fn confluence(status: serde_json::Value) -> Bridge {
        bridge(
            "confluence",
            "Confluence",
            serde_json::json!({"mode": "command", "program": "~/bin/confluence-bridge",
                "args": ["--site", "acme.atlassian.net"],
                "env": [{"name": "CONFLUENCE_USER", "value": "zed@acme.dev"},
                        {"name": "CONFLUENCE_TOKEN", "value": null, "secret": true}]}),
            status,
        )
    }

    fn starting() -> serde_json::Value {
        serde_json::json!({"state": "starting", "since": "2026-12-16T09:00:00Z"})
    }

    fn registered(effect: Option<Effect>) -> RegisterBridge {
        match effect {
            Some(Effect::Register(r)) => r,
            other => panic!("not a register: {other:?}"),
        }
    }

    /// `unavailable` reads as the keyring only by its detail, never its message; without the
    /// detail it is the daemon stopping. The line stands until the next Continue or an edit.
    #[test]
    fn a_keyring_refusal_is_read_by_its_detail_and_goes_with_an_edit() {
        let keyring = |failure: KeyringFailure| {
            CallError::Api(ApiError::keyring(failure, "the keyring is on fire"))
        };
        for failure in KeyringFailure::KNOWN {
            assert_eq!(
                Answer::of(&keyring(failure.clone())),
                Answer::Keyring(failure)
            );
        }
        let stopping = CallError::Api(ApiError::new(
            ApiErrorCode::Unavailable,
            "keyring locked, says the message",
        ));
        assert_eq!(Answer::of(&stopping), Answer::Failed);
        let elsewhere = CallError::Api(ApiError::with(
            ApiErrorCode::Internal,
            "",
            ErrorDetails {
                keyring: Some(KeyringFailure::Refused),
                ..ErrorDetails::default()
            },
        ));
        assert_eq!(
            Answer::of(&elsewhere),
            Answer::Failed,
            "only under unavailable"
        );

        let mut add = command();
        add.next(&[]);
        add.answered(
            Called::Register,
            Answer::Keyring(KeyringFailure::Absent),
            &[],
            now(),
        );
        assert_eq!(add.keyring, Some(KeyringFailure::Absent));
        assert_eq!(add.step, Step::Form);
        assert!(add.problems.is_empty());
        assert!(!add.busy(), "Continue tries again");
        let mut typed = typed_as(&add);
        typed.name.push('!');
        add.typed(typed);
        assert_eq!(add.keyring, None);
        add.answered(
            Called::Register,
            Answer::Keyring(KeyringFailure::NoAnswer),
            &[],
            now(),
        );
        assert!(registered(add.next(&[])).id.is_some(), "registers again");
        assert_eq!(add.keyring, None, "gone with Continue");
    }

    /// QA 453b516/02: every change to the form clears the keyring's line and the form's own
    /// problem, not typing alone.
    #[test]
    fn every_change_to_the_form_clears_the_keyrings_line_and_the_forms_problem() {
        type Change = fn(&mut Add);
        let changes: [(&str, Change); 7] = [
            ("typing", |add| {
                let mut typed = typed_as(add);
                typed.program.push('x');
                add.typed(typed);
            }),
            ("a chip added", |add| add.push_arg("--verbose".into())),
            ("a chip removed", |add| add.remove_arg(0)),
            ("Mode switched", |add| add.set_kind(Kind::Url)),
            ("a lock toggled", |add| {
                add.toggle_secret(0);
            }),
            ("a variable added", |add| add.push_env(EnvRow::default())),
            ("a variable removed", |add| add.remove_env(1)),
        ];
        for (what, change) in changes {
            let mut add = command();
            add.keyring = Some(KeyringFailure::Refused);
            add.problems = vec![Field::Form];
            change(&mut add);
            assert_eq!(add.keyring, None, "{what}");
            assert!(!add.problems.contains(&Field::Form), "{what}");
        }
        // Mode changes the form's fields: every problem goes.
        let mut add = command();
        add.problems = vec![Field::Program, Field::Arg(0), Field::EnvName(0)];
        add.set_kind(Kind::Url);
        assert_eq!(add.problems, []);
        // Reading the inputs as they are (before Continue) changes nothing, so clears nothing.
        let mut add = command();
        add.keyring = Some(KeyringFailure::Refused);
        add.problems = vec![Field::Form, Field::Program];
        add.typed(typed_as(&add));
        assert_eq!(add.keyring, Some(KeyringFailure::Refused));
        assert_eq!(add.problems, [Field::Form, Field::Program]);
    }

    /// A removed row's problem goes; those after it move up with their rows.
    #[test]
    fn a_removal_moves_the_problems_after_it_up() {
        let mut add = command();
        add.push_arg("third".into());
        add.problems = vec![Field::Arg(0), Field::Arg(2), Field::Name];
        add.remove_arg(0);
        assert_eq!(add.problems, [Field::Arg(1), Field::Name]);
        add.push_env(EnvRow::default());
        add.problems = vec![Field::EnvValue(1), Field::EnvName(2), Field::EnvName(0)];
        add.remove_env(0);
        assert_eq!(add.problems, [Field::EnvValue(0), Field::EnvName(1)]);
    }

    #[test]
    fn a_command_bridge_registers_then_connects_in_two_steps() {
        let mut add = command();
        assert_eq!(add.counted(), (1, 2));
        let r = registered(add.next(&[]));
        assert_eq!(r.id, Some(id("confluence")));
        assert_eq!(r.name, "Confluence");
        let NewMode::Command(c) = &r.mode else {
            panic!("{:?}", r.mode)
        };
        assert_eq!(c.args, ["--site", "acme.atlassian.net"]);
        assert_eq!(c.env[1].value.as_ref().map(Secret::expose), Some(SECRET));
        assert_eq!(c.cwd, None);
        assert!(add.busy());
        assert_eq!(
            add.next(&[]),
            None,
            "Continue while registering does nothing"
        );

        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!(add.step, Step::Connect);
        assert_eq!(add.counted(), (2, 2));
        assert_eq!(add.registered(), Some(&id("confluence")));
        // The secret is wiped once the daemon has it, and shown as kept.
        let token = &add.fields.env[1];
        assert!(token.value.is_empty() && token.kept);
        assert_eq!(add.fields.env[0].value.as_str(), "zed@acme.dev");

        let known = [confluence(starting())];
        add.look(&known, true, now());
        assert_eq!(add.outcome(&known), Outcome::Waiting);
        let mut ok =
            confluence(serde_json::json!({"state": "ok", "since": "2026-12-16T09:00:01Z"}));
        ok.hello = Some(
            serde_json::from_value(serde_json::json!({"at": "2026-12-16T09:00:01Z",
                "protocol": "1.0", "name": "confluence-bridge", "version": "0.3.1",
                "system": "confluence", "scopes": [], "event_kinds": [], "action_kinds": [],
                "request_kinds": [], "has_settings": false}))
            .unwrap(),
        );
        let known = [ok];
        add.look(&known, true, now());
        assert_eq!(add.outcome(&known), Outcome::Connected);
        assert_eq!(
            add.next(&known),
            Some(Effect::Close(Some(id("confluence"))))
        );
    }

    #[test]
    fn a_url_bridge_takes_three_steps() {
        let mut add = url();
        assert_eq!(add.counted(), (1, 3));
        let r = registered(add.next(&[]));
        assert_eq!(
            r.mode,
            NewMode::Url {
                base_url: LoopbackUrl::try_from("http://127.0.0.1:47830").unwrap()
            }
        );
        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!((add.step, add.counted()), (Step::Token, (2, 3)));
        assert_eq!(add.next(&[]), None);
        assert_eq!((add.step, add.counted()), (Step::Connect, (3, 3)));
        add.back();
        assert_eq!(add.step, Step::Token);
        add.back();
        assert_eq!(add.step, Step::Form);
    }

    #[test]
    fn an_address_off_this_computer_is_said_at_its_field() {
        let mut add = url();
        add.fields.address = "https://wiki.acme.dev".into();
        assert_eq!(add.next(&[]), None);
        assert_eq!(add.problems, [Field::Address]);
        let mut typed = typed_as(&add);
        typed.address = "http://127.0.0.1:1".into();
        add.typed(typed);
        assert!(add.problems.is_empty());
    }

    #[test]
    fn back_then_continue_updates_and_never_registers_again() {
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        let known = [confluence(starting())];
        add.back();
        assert_eq!(add.step, Step::Form);
        // Nothing changed: on to the last step, with no call.
        assert!(!add.changed());
        assert_eq!(add.next(&known), None);
        assert_eq!(add.step, Step::Connect);
        add.back();
        add.fields.args.push("--verbose".into());
        let Some(Effect::Update(update)) = add.next(&known) else {
            panic!("an update")
        };
        assert_eq!(update.id, id("confluence"));
        // The kept secret goes as None, which keeps it.
        let NewMode::Command(c) = &update.mode else {
            panic!()
        };
        assert_eq!(c.env[1].value, None);
        assert!(c.env[1].secret);
        add.answered(Called::Update, Answer::Done, &known, now());
        assert_eq!(add.step, Step::Connect);
    }

    /// The command flow's bridge, connected, as the daemon shows it.
    fn connected() -> Bridge {
        let mut ok =
            confluence(serde_json::json!({"state": "ok", "since": "2026-12-16T09:00:01Z"}));
        ok.hello = Some(
            serde_json::from_value(serde_json::json!({"at": "2026-12-16T09:00:01Z",
                "protocol": "1.0", "name": "confluence-bridge", "version": "0.3.1",
                "system": "confluence", "scopes": [], "event_kinds": [], "action_kinds": [],
                "request_kinds": [], "has_settings": false}))
            .unwrap(),
        );
        ok
    }

    /// Escape is Close: once connected it keeps the bridge (Done's close, or Settings left on
    /// the Bridges list when settings are wanted); before, it is Cancel, removing it.
    #[test]
    fn escape_keeps_a_connected_bridge_and_cancels_before() {
        let remove_then_close = [
            Effect::Remove(RemoveBridge {
                id: id("confluence"),
            }),
            Effect::Close(None),
        ];
        // The form: nothing registered, nothing to remove.
        let mut add = command();
        assert_eq!(add.escape(&[], false, true), [Effect::Close(None)]);
        // Waiting.
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!(add.step, Step::Connect);
        let waiting = [confluence(starting())];
        assert_eq!(add.outcome(&waiting), Outcome::Waiting);
        assert_eq!(add.escape(&waiting, false, true), remove_then_close);
        // Failed.
        add.held = true;
        assert_eq!(add.outcome(&waiting), Outcome::Failed);
        assert_eq!(add.escape(&waiting, false, true), remove_then_close);
        // Connected: Done's close, or with settings wanted, the Bridges list. No Remove.
        let known = [connected()];
        assert_eq!(add.outcome(&known), Outcome::Connected);
        assert_eq!(
            add.escape(&known, false, true),
            [Effect::Close(Some(id("confluence")))]
        );
        assert_eq!(add.escape(&known, true, true), [Effect::Close(None)]);
        // The token step: what the URL flow registered is removed.
        let mut add = url();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!(add.step, Step::Token);
        let mut url_bridge = connected();
        url_bridge.id = id("confluence");
        let escaped = add.escape(&[url_bridge], false, true);
        assert!(matches!(escaped[0], Effect::Remove(_)), "{escaped:?}");
    }

    #[test]
    fn cancel_removes_what_it_registered_and_never_waits() {
        let mut add = command();
        assert_eq!(add.cancel(true), [Effect::Close(None)]);
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!(
            add.cancel(true),
            [
                Effect::Remove(RemoveBridge {
                    id: id("confluence")
                }),
                Effect::Close(None)
            ]
        );
        // Offline: it closes, and the half-added bridge stays in the list.
        assert_eq!(add.cancel(false), [Effect::Close(None)]);
        // A register whose answer is out may have been done: it is removed too.
        let mut add = command();
        registered(add.next(&[]));
        assert_eq!(add.cancel(true).len(), 2);
    }

    #[test]
    fn try_again_restarts_tests_or_updates() {
        let exited = serde_json::json!({"state": "exited", "since": "2026-12-16T09:00:01Z",
            "exit": {"kind": "code", "code": 2}, "started_at": "2026-12-16T09:00:00.600Z",
            "said_hello": false});
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        let known = [confluence(exited)];
        add.look(&known, true, now());
        assert_eq!(add.outcome(&known), Outcome::Failed);
        // It holds while the daemon starts it again on its own.
        let known = [confluence(starting())];
        add.look(&known, true, now());
        assert_eq!(add.outcome(&known), Outcome::Failed);
        assert_eq!(
            add.try_again(),
            Some(Effect::Restart(RestartBridge {
                id: id("confluence")
            }))
        );
        assert_eq!(add.outcome(&known), Outcome::Waiting);
        add.answered(Called::Restart, Answer::Done, &known, now());

        let mut add = url();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::Done, &[], now());
        assert_eq!(
            add.try_again(),
            Some(Effect::Test(TestBridge {
                id: id("confluence")
            }))
        );
        add.answered(Called::Test, Answer::Done, &[], now());
        add.fields.address = "http://127.0.0.1:47831".into();
        assert!(matches!(add.try_again(), Some(Effect::Update(_))));
    }

    #[test]
    fn invalid_params_put_their_problems_at_their_fields() {
        let error = CallError::Api(ApiError::with(
            ApiErrorCode::InvalidParams,
            "bad",
            ErrorDetails {
                path: Some("mode.program".into()),
                problems: vec![
                    Problem {
                        path: "mode.env[1].value".into(),
                        message: "no".into(),
                    },
                    Problem {
                        path: "mode.args[0]".into(),
                        message: "no".into(),
                    },
                ],
                ..ErrorDetails::default()
            },
        ));
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::of(&error), &[], now());
        assert_eq!(add.step, Step::Form);
        assert_eq!(
            add.problems,
            [Field::Program, Field::Arg(0), Field::EnvValue(1)]
        );
        assert_eq!(add.registered(), None);
        // Nothing was registered: Continue registers, under the same id.
        assert_eq!(registered(add.next(&[])).id, Some(id("confluence")));
    }

    #[test]
    fn paths_name_their_fields() {
        for (path, field) in [
            ("name", Field::Name),
            ("mode.program", Field::Program),
            ("mode.args[3]", Field::Arg(3)),
            ("mode.env[0].name", Field::EnvName(0)),
            ("mode.env[12].value", Field::EnvValue(12)),
            ("mode.cwd", Field::Folder),
            ("mode.base_url", Field::Address),
            ("mode.args[x]", Field::Form),
            ("mode.env[1]", Field::Form),
            ("", Field::Form),
            ("enabled", Field::Form),
        ] {
            assert_eq!(Field::of(path), field, "{path:?}");
        }
    }

    #[test]
    fn offline_in_the_middle_registers_nothing_and_says_so() {
        let mut add = command();
        registered(add.next(&[]));
        add.answered(
            Called::Register,
            Answer::of(&CallError::Offline),
            &[],
            now(),
        );
        assert_eq!(add.problems, [Field::Form]);
        assert!(!add.busy());
        assert_eq!(add.registered(), None);
        // Offline, a look settles nothing.
        assert_eq!(add.look(&[], false, now()), None);
    }

    /// The lead's case: register's answer is lost while the daemon, waiting on the keyring,
    /// finishes it after the app is back. The second register is refused as taken; the bridge
    /// then shows with what was sent, and it is this flow's: one bridge.
    #[test]
    fn a_lost_register_finished_later_is_one_bridge() {
        let mut add = command();
        let first = registered(add.next(&[]));
        add.answered(
            Called::Register,
            Answer::of(&CallError::Disconnected),
            &[],
            now(),
        );
        assert!(add.busy());
        // Offline: nothing.
        assert_eq!(add.look(&[], false, now()), None);
        // Live, and the bridge isn't there yet: the same register again, same id.
        let again = registered(add.look(&[], true, now()));
        assert_eq!(again.id, first.id);
        let conflict = CallError::Api(ApiError::new(ApiErrorCode::Conflict, "taken"));
        assert_eq!(
            add.answered(Called::Register, Answer::of(&conflict), &[], now()),
            None
        );
        assert!(add.busy());
        // Not yet seen, and the keyring's patience not over: wait.
        let later = now() + SignedDuration::from_secs(30);
        assert_eq!(add.look(&[], true, later), None);
        // It shows, as sent: this flow's.
        let known = [confluence(starting())];
        assert_eq!(add.look(&known, true, later), None);
        assert_eq!(add.registered(), Some(&id("confluence")));
        assert_eq!(add.step, Step::Connect);
        assert!(add.fields.env[1].value.is_empty());
        // Back, then Continue with a change: an update.
        add.back();
        add.fields.name = "Wiki".into();
        assert!(matches!(add.next(&known), Some(Effect::Update(_))));
    }

    #[test]
    fn an_id_taken_by_another_bridge_moves_on() {
        let other = bridge(
            "confluence",
            "Someone else's",
            serde_json::json!({"mode": "url", "base_url": "http://127.0.0.1:9000"}),
            starting(),
        );
        let mut add = command();
        registered(add.next(&[]));
        let conflict = CallError::Api(ApiError::new(ApiErrorCode::Conflict, "taken"));
        let next = add.answered(
            Called::Register,
            Answer::of(&conflict),
            std::slice::from_ref(&other),
            now(),
        );
        assert_eq!(registered(next).id, Some(id("confluence-2")));

        // Nothing shows within the keyring's patience: one last look, then the next id.
        let mut add = command();
        registered(add.next(&[]));
        assert_eq!(
            add.answered(Called::Register, Answer::of(&conflict), &[], now()),
            None
        );
        let late = now() + signed(KEYRING_PATIENCE);
        assert_eq!(
            add.look(&[], true, late),
            Some(Effect::Look(GetBridge {
                id: id("confluence")
            }))
        );
        let next = add.answered(Called::Look, Answer::Found(None), &[], late);
        assert_eq!(registered(next).id, Some(id("confluence-2")));
        // The last look finds this flow's after all: no other id.
        let mut add = command();
        registered(add.next(&[]));
        add.answered(Called::Register, Answer::of(&conflict), &[], now());
        add.look(&[], true, late);
        let mine = confluence(starting());
        assert_eq!(
            add.answered(Called::Look, Answer::Found(Some(Box::new(mine))), &[], late),
            None
        );
        assert_eq!(add.registered(), Some(&id("confluence")));
    }

    #[test]
    fn an_id_is_chosen_from_the_name() {
        let none = BTreeSet::new();
        let pick = |name: &str, known: &[Bridge]| choose_id(name, known, &none).unwrap();
        assert_eq!(pick("Confluence", &[]), id("confluence"));
        assert_eq!(pick("  GitLab (work) ", &[]), id("gitlab-work"));
        // Letters outside a–z go as a break: the id stays in its grammar.
        assert_eq!(pick("Ünïcode Wiki", &[]), id("n-code-wiki"));
        assert_eq!(pick("!!", &[]), id("bridge"));
        assert_eq!(pick("42", &[]), id("42"));
        let known = [confluence(starting())];
        assert_eq!(pick("Confluence", &known), id("confluence-2"));
        let long = "a".repeat(60);
        assert_eq!(pick(&long, &[]).as_str().len(), 40);
        let taken = [bridge(
            &"a".repeat(40),
            "A",
            serde_json::json!({"mode": "command",
            "program": "a"}),
            starting(),
        )];
        let next = pick(&long, &taken);
        assert_eq!(next.as_str(), format!("{}-2", "a".repeat(38)));
        let refused = BTreeSet::from([id("confluence")]);
        assert_eq!(
            choose_id("Confluence", &[], &refused),
            Some(id("confluence-2"))
        );
    }

    #[test]
    fn a_secret_is_in_no_debug() {
        let add = command();
        let printed = format!("{add:?} {:?}", add.fields.env);
        assert!(!printed.contains(SECRET), "{printed}");
        assert!(printed.contains("zed@acme.dev"));
    }

    #[test]
    fn builtin_flow_auto_fills_name_and_registers_builtin_mode() {
        let mut add = Add::new(Kind::Builtin);
        assert!(!add.filled());
        assert_eq!(add.counted(), (1, 2));

        assert_eq!(
            add.set_builtin(BuiltinBridge::Gitlab),
            Some("GitLab".into())
        );
        assert!(add.filled());
        // Switching before the user edits the name updates it to the new label.
        assert_eq!(add.set_builtin(BuiltinBridge::Jira), Some("Jira".into()));
        assert_eq!(add.fields().name, "Jira");
        // Once the user types a custom name, picking another built-in keeps it.
        add.typed(Typed {
            name: "Work Jira".into(),
            ..Typed::default()
        });
        assert_eq!(add.set_builtin(BuiltinBridge::Sentry), None);
        assert_eq!(add.fields().name, "Work Jira");

        let r = registered(add.next(&[]));
        assert_eq!(r.id, Some(id("work-jira")));
        assert_eq!(r.name, "Work Jira");
        assert_eq!(
            r.mode,
            NewMode::Builtin {
                builtin: BuiltinBridge::Sentry
            }
        );
        assert_eq!(
            add.answered(Called::Register, Answer::Done, &[], now()),
            None
        );
        assert_eq!(add.step, Step::Connect);
        assert_eq!(add.counted(), (2, 2));
        assert!(matches!(add.try_again(), Some(Effect::Restart(_))));
    }
}
