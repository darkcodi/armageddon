//! Faults a bridge can be told to have, each breaking one rule of SPEC §20.1, so that
//! `armctl bridge check` can be seen to catch each (plan M1). [`Sdk::faults`](super::Sdk::faults)
//! sets them only with the `faults` feature, which only the mock bridge turns on: a bridge
//! built without it has none.

/// Which rules the bridge breaks. None, by default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Faults {
    /// `GET /v1/settings` returns the secrets among the values (SPEC §9.2: check 4).
    pub leak_secret: bool,
    /// `test.echo` runs again when its key comes again with the same body, and is answered as
    /// a new action (SPEC §9.4: check 6).
    pub double_execute: bool,
    /// An action is taken with a precondition its kind doesn't declare (SPEC §12.4: check 9).
    pub ignore_precondition: bool,
    /// A scan report is pushed before its events (SPEC §17.1: check 12).
    pub report_before_events: bool,
    /// A push answered `5xx` or `429` is dropped, not tried again (SPEC §17.1: check 14).
    pub no_retry: bool,
}
