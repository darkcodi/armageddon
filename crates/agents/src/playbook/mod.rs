//! Playbooks (plan §3.4). Code selects the role, prompt and proposal policy of a run.
//! Triage can start a drafter on a thread. The person can start an investigation from a card.

pub mod ask;
pub mod coder;
pub mod commitments;
pub mod incident;
pub mod investigate;
pub mod reply;
pub mod review;
