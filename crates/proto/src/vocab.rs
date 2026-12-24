//! The vocabulary (SPEC §15): event, action and request kinds, vendor kinds and preconditions.
//!
//! A kind is kept as the text it came as. [`EventKind::standard`] and its siblings say which
//! standard kind it is, [`EventKind::vendor`] whether it is a vendor kind `x.<system>.<name>`,
//! and anything else is an unknown kind, stored and passed on as it is (SPEC §15.5).

use std::fmt;

use crate::ids::System;
use crate::limits::{InvalidValue, MAX_KIND_BYTES};
use crate::macros::checked_string;

/// SPEC §15: `kind = [a-z][a-z0-9_]* *( "." [a-z0-9_-]+ )`, at most 128 bytes.
fn check_kind(value: &str) -> Result<(), InvalidValue> {
    let what = "kind";
    if value.len() > MAX_KIND_BYTES {
        return Err(InvalidValue::invalid(
            what,
            format_args!(
                "it is {} bytes, at most {MAX_KIND_BYTES} allowed",
                value.len()
            ),
        ));
    }
    let mut segments = value.split('.');
    let head = segments.next().unwrap_or_default();
    let mut head_bytes = head.bytes();
    let head_ok = head_bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && head_bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !head_ok {
        return Err(InvalidValue::invalid(
            what,
            format_args!("{value:?} must start with [a-z][a-z0-9_]*"),
        ));
    }
    for segment in segments {
        let ok = !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !ok {
            return Err(InvalidValue::invalid(
                what,
                format_args!("{value:?} has a segment {segment:?} outside [a-z0-9_-]+"),
            ));
        }
    }
    Ok(())
}

/// A vendor kind's parts: `x.<system>.<name>` (SPEC §15.4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VendorKind<'a> {
    pub system: System,
    /// Everything after the system; it may contain dots.
    pub name: &'a str,
}

fn vendor_of(kind: &str) -> Option<VendorKind<'_>> {
    let rest = kind.strip_prefix("x.")?;
    let (system, name) = rest.split_once('.')?;
    let system = System::try_from(system).ok()?;
    (!name.is_empty()).then_some(VendorKind { system, name })
}

macro_rules! kind_type {
    ($(#[$meta:meta])* $name:ident) => {
        checked_string! {
            $(#[$meta])*
            pub struct $name;
            check = check_kind;
            schema = {
                "type": "string",
                "pattern": "^[a-z][a-z0-9_]*(\\.[a-z0-9_-]+)*$",
                "maxLength": MAX_KIND_BYTES,
                "description": "A standard kind (SPEC §15), a vendor kind x.<system>.<name>, or a newer kind"
            };
        }

        impl $name {
            /// The vendor kind's parts, when this is `x.<system>.<name>`.
            pub fn vendor(&self) -> Option<VendorKind<'_>> {
                vendor_of(self.as_str())
            }
        }
    };
}

kind_type! {
    /// An event's kind (SPEC §15.1).
    EventKind
}

kind_type! {
    /// An action's kind (SPEC §15.2).
    ActionKind
}

kind_type! {
    /// A request's kind (SPEC §13.4).
    RequestKind
}

macro_rules! standard_kinds {
    (
        $(#[$meta:meta])*
        $name:ident for $wire:ident {
            $($(#[$variant_meta:meta])* $variant:ident = $text:literal,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)*
        }

        impl $name {
            /// Every standard kind, in SPEC's order.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// The standard kind named `text`, if it is one.
            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl From<$name> for $wire {
            fn from(kind: $name) -> Self {
                Self(kind.as_str().to_owned())
            }
        }

        impl PartialEq<$name> for $wire {
            fn eq(&self, other: &$name) -> bool {
                self.as_str() == other.as_str()
            }
        }

        impl $wire {
            /// The standard kind this is, if it is one.
            pub fn standard(&self) -> Option<$name> {
                $name::parse(self.as_str())
            }
        }
    };
}

standard_kinds! {
    /// The standard event kinds (SPEC §15.1).
    StandardEventKind for EventKind {
        MessageDm = "message.dm",
        MessageMention = "message.mention",
        MessageThreadReply = "message.thread_reply",
        MessageChannel = "message.channel",
        TicketCreated = "ticket.created",
        TicketAssigned = "ticket.assigned",
        TicketCommented = "ticket.commented",
        TicketMentioned = "ticket.mentioned",
        TicketTransitioned = "ticket.transitioned",
        TicketUpdated = "ticket.updated",
        ChangeOpened = "change.opened",
        ChangeReviewRequested = "change.review_requested",
        ChangeCommented = "change.commented",
        ChangeUpdated = "change.updated",
        ChangeApproved = "change.approved",
        ChangeUnapproved = "change.unapproved",
        ChangeMerged = "change.merged",
        ChangeClosed = "change.closed",
        PipelineFailed = "pipeline.failed",
        PipelineSucceeded = "pipeline.succeeded",
        DeployStarted = "deploy.started",
        DeployFinished = "deploy.finished",
        DeployFailed = "deploy.failed",
        AlertFired = "alert.fired",
        AlertResolved = "alert.resolved",
        QueryThresholdBreached = "query.threshold_breached",
        QueryResult = "query.result",
    }
}

/// The groups of SPEC §15.1, each with its own well-known `fields`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventFamily {
    Message,
    Ticket,
    Change,
    /// Pipelines and deployments.
    Pipeline,
    /// Alerts and queries.
    Operations,
}

impl StandardEventKind {
    pub fn family(self) -> EventFamily {
        let (head, _) = self.as_str().split_once('.').unwrap_or_default();
        match head {
            "message" => EventFamily::Message,
            "ticket" => EventFamily::Ticket,
            "change" => EventFamily::Change,
            "pipeline" | "deploy" => EventFamily::Pipeline,
            _ => EventFamily::Operations,
        }
    }
}

standard_kinds! {
    /// The standard action kinds (SPEC §15.2), each with its payload in [`crate::payloads`].
    StandardActionKind for ActionKind {
        MessageReply = "message.reply",
        MessageSend = "message.send",
        MessageReact = "message.react",
        TicketComment = "ticket.comment",
        TicketTransition = "ticket.transition",
        TicketAssign = "ticket.assign",
        ChangeComment = "change.comment",
        ChangeApprove = "change.approve",
        ChangeOpen = "change.open",
        /// Does nothing outside; every bridge supports it.
        TestEcho = "test.echo",
    }
}

impl StandardActionKind {
    /// The preconditions a bridge may support for this kind (SPEC §15.2).
    pub fn preconditions(self) -> &'static [Precondition] {
        use Precondition::*;
        match self {
            Self::MessageReply => &[Exists, NotRepliedSince],
            Self::MessageSend | Self::MessageReact | Self::ChangeOpen => &[Exists],
            Self::TicketComment | Self::TicketTransition | Self::TicketAssign => {
                &[Exists, TicketStatus]
            }
            Self::ChangeComment | Self::ChangeApprove => &[ChangeHeadSha, Exists],
            Self::TestEcho => &[],
        }
    }
}

/// The daemon's own action kinds (SPEC §15.2): run by its executor, never sent to a bridge and
/// never declared by one. Each has its payload in [`crate::local_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LocalActionKind {
    /// Adds one reviewed commit to an MR's own source branch.
    GitPush,
}

impl LocalActionKind {
    pub const ALL: &'static [Self] = &[Self::GitPush];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitPush => "git.push",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|k| k.as_str() == text)
    }

    /// The preconditions the daemon checks itself for this kind. None is sent to a bridge.
    pub const fn preconditions(self) -> &'static [&'static str] {
        match self {
            Self::GitPush => &[REMOTE_REF_AT],
        }
    }

    /// Whether the person may give this kind `level`. `git.push` waits for each approval, or is
    /// never prepared: never a countdown, never on its own.
    pub const fn allows(self, level: crate::local_api::autonomy::Level) -> bool {
        use crate::local_api::autonomy::Level;
        match self {
            Self::GitPush => matches!(level, Level::Ask | Level::Never),
        }
    }
}

/// `git.push`'s precondition: `refs/heads/<branch>` is still at the value, `base`, at the remote.
/// The push's lease makes it atomic there. Its found value is the sha the remote has, or `null`
/// when the branch is gone.
pub const REMOTE_REF_AT: &str = "remote_ref_at";

/// The daemon's own precondition for a send your rule stopped before it began: a `never` rule on
/// its target, or an `ask` rule made since auto or a countdown approved it. Its found value is
/// the rule's name ([`local_api::rules`](crate::local_api::rules)).
pub const RULE: &str = "rule";

impl fmt::Display for LocalActionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<LocalActionKind> for ActionKind {
    fn from(kind: LocalActionKind) -> Self {
        Self(kind.as_str().to_owned())
    }
}

impl PartialEq<LocalActionKind> for ActionKind {
    fn eq(&self, other: &LocalActionKind) -> bool {
        self.as_str() == other.as_str()
    }
}

impl ActionKind {
    /// The daemon's own kind this is, if it is one: never a bridge's.
    pub fn local(&self) -> Option<LocalActionKind> {
        LocalActionKind::parse(self.as_str())
    }
}

standard_kinds! {
    /// The standard request kinds (SPEC §13.4), each with its params in [`crate::requests`].
    StandardRequestKind for RequestKind {
        Scan = "scan",
        /// One past window of one scope, for an import. Leaves the normal scans as they are.
        History = "history",
        Thread = "thread",
        Object = "object",
        ChangeDiff = "change.diff",
        Search = "search",
        /// Answers `{ "pong": true }`; every bridge supports it.
        TestPing = "test.ping",
    }
}

checked_string! {
    /// The name of a precondition (SPEC §12.4), as it came. [`PreconditionName::known`] says which
    /// standard one it is; a bridge refuses any it doesn't check.
    pub struct PreconditionName;
    check = |value| crate::ids::Name::try_from(value).map(drop);
    schema = {
        "type": "string",
        "pattern": r"^[^\x00-\x1f\x7f-\x9f]+$",
        "maxLength": crate::limits::MAX_ID_BYTES,
        "description": "At most 512 bytes of UTF-8, no control characters"
    };
}

/// The preconditions SPEC §12.4 names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Precondition {
    /// The MR's or PR's head commit is still this SHA.
    ChangeHeadSha,
    /// The ticket's status is still this value.
    TicketStatus,
    /// The target ref still exists (value `true`).
    Exists,
    /// The user has posted nothing in the target thread since this time.
    NotRepliedSince,
}

impl Precondition {
    pub const ALL: [Self; 4] = [
        Self::ChangeHeadSha,
        Self::TicketStatus,
        Self::Exists,
        Self::NotRepliedSince,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChangeHeadSha => "change_head_sha",
            Self::TicketStatus => "ticket_status",
            Self::Exists => "exists",
            Self::NotRepliedSince => "not_replied_since",
        }
    }
}

impl fmt::Display for Precondition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<Precondition> for PreconditionName {
    fn from(known: Precondition) -> Self {
        Self(known.as_str().to_owned())
    }
}

impl PreconditionName {
    /// The standard precondition this names, if it is one.
    pub fn known(&self) -> Option<Precondition> {
        Precondition::ALL
            .into_iter()
            .find(|p| p.as_str() == self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kind_grammar() {
        for good in [
            "scan",
            "message.dm",
            "change.review_requested",
            "x.slack.huddle_started",
            "x.slack-acme.a.b",
            "test.ping",
            "a1_b.c-d",
        ] {
            assert!(EventKind::try_from(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "Message.dm",
            "message..dm",
            "message.",
            ".dm",
            "1scan",
            "message.DM",
            "message dm",
            "-x",
            "x-y.z",
        ] {
            assert!(EventKind::try_from(bad).is_err(), "{bad:?}");
        }
        assert!(EventKind::try_from(format!("a.{}", "b".repeat(126))).is_ok());
        assert!(EventKind::try_from(format!("a.{}", "b".repeat(127))).is_err());
    }

    #[test]
    fn standard_vendor_and_unknown_kinds() {
        let dm = EventKind::try_from("message.dm").unwrap();
        assert_eq!(dm.standard(), Some(StandardEventKind::MessageDm));
        assert_eq!(dm.vendor(), None);
        assert_eq!(dm, StandardEventKind::MessageDm);

        let huddle = EventKind::try_from("x.slack.huddle.started").unwrap();
        assert_eq!(huddle.standard(), None);
        let vendor = huddle.vendor().unwrap();
        assert_eq!(
            (vendor.system.as_str(), vendor.name),
            ("slack", "huddle.started")
        );

        for not_vendor in [
            "x.slack",
            "x.my_sys.thing",
            "xx.slack.thing",
            "message.later",
        ] {
            let kind = EventKind::try_from(not_vendor).unwrap();
            assert_eq!(
                (kind.standard(), kind.vendor()),
                (None, None),
                "{not_vendor}"
            );
            assert_eq!(kind.as_str(), not_vendor);
        }
    }

    #[test]
    fn every_standard_kind_reads_back_and_fits_the_grammar() {
        for kind in StandardEventKind::ALL {
            assert_eq!(
                EventKind::try_from(kind.as_str()).unwrap().standard(),
                Some(*kind)
            );
        }
        for kind in StandardActionKind::ALL {
            assert_eq!(
                ActionKind::try_from(kind.as_str()).unwrap().standard(),
                Some(*kind)
            );
        }
        for kind in StandardRequestKind::ALL {
            assert_eq!(
                RequestKind::try_from(kind.as_str()).unwrap().standard(),
                Some(*kind)
            );
        }
    }

    #[test]
    fn families() {
        assert_eq!(
            StandardEventKind::DeployFailed.family(),
            EventFamily::Pipeline
        );
        assert_eq!(
            StandardEventKind::QueryResult.family(),
            EventFamily::Operations
        );
        assert_eq!(
            StandardEventKind::ChangeMerged.family(),
            EventFamily::Change
        );
    }

    #[test]
    fn precondition_names() {
        let name = PreconditionName::try_from("not_replied_since").unwrap();
        assert_eq!(name.known(), Some(Precondition::NotRepliedSince));
        assert_eq!(
            PreconditionName::try_from("assignee_is").unwrap().known(),
            None
        );
        assert!(PreconditionName::try_from("").is_err());
    }
}
