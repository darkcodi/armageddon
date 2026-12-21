//! Workstream state labels.
use armageddon_proto::local_api::workstreams::{WorkstreamHead, WorkstreamState};

pub(crate) fn state(head: &WorkstreamHead) -> &'static str {
    match head.state {
        WorkstreamState::Archived => "Archived",
        _ if head.needs_you > 0 => "Needs you",
        WorkstreamState::Doing => "Working",
        WorkstreamState::Done => "Done",
        WorkstreamState::Next => "Next",
        WorkstreamState::Waiting => "Waiting",
    }
}
