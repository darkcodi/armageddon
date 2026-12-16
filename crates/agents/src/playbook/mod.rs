//! Playbooks (plan §3.4): what runs for an event, decided by code, never by a model.
//!
//! Triage labels an event; a playbook turns the label into a run: its role, its prompt, and
//! the one action the run may propose ([`crate::mcp::Proposes`]), which the daemon keeps in the
//! run's record so the MCP server can hold the run to it.

pub mod reply;
