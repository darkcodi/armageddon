//! The faults `armctl bridge mock --fault NAME` plays (plan M1): each breaks one rule of SPEC
//! §20.1, and `armctl bridge check` must fail exactly the check for it.

use std::fmt;
use std::str::FromStr;

use armageddon_bridge::sdk::Faults;

/// One rule the mock breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fault {
    /// Each scan's events get ids of their own (check 13).
    UnstableIds,
    /// A scan report goes before its events (check 12).
    ReportBeforeEvents,
    /// `test.echo` runs again when its key comes again (check 6).
    DoubleExecute,
    /// An undeclared precondition is taken (check 9).
    IgnorePrecondition,
    /// A push answered `5xx` or `429` is dropped (check 14).
    NoRetry,
    /// `GET /v1/settings` returns the secrets (check 4).
    LeakSecret,
}

impl Fault {
    pub const ALL: [Self; 6] = [
        Self::UnstableIds,
        Self::ReportBeforeEvents,
        Self::DoubleExecute,
        Self::IgnorePrecondition,
        Self::NoRetry,
        Self::LeakSecret,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::UnstableIds => "unstable-ids",
            Self::ReportBeforeEvents => "report-before-events",
            Self::DoubleExecute => "double-execute",
            Self::IgnorePrecondition => "ignore-precondition",
            Self::NoRetry => "no-retry",
            Self::LeakSecret => "leak-secret",
        }
    }

    /// The check of SPEC §20.2 it must fail, alone.
    pub fn check(self) -> u8 {
        match self {
            Self::LeakSecret => 4,
            Self::DoubleExecute => 6,
            Self::IgnorePrecondition => 9,
            Self::ReportBeforeEvents => 12,
            Self::UnstableIds => 13,
            Self::NoRetry => 14,
        }
    }

    /// The faults the SDK plays among `faults`; the mock plays `unstable-ids` itself.
    pub fn sdk(faults: &[Self]) -> Faults {
        Faults {
            leak_secret: faults.contains(&Self::LeakSecret),
            double_execute: faults.contains(&Self::DoubleExecute),
            ignore_precondition: faults.contains(&Self::IgnorePrecondition),
            report_before_events: faults.contains(&Self::ReportBeforeEvents),
            no_retry: faults.contains(&Self::NoRetry),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Fault {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|fault| fault.name() == text)
            .ok_or_else(|| {
                let names: Vec<&str> = Self::ALL.iter().map(|f| f.name()).collect();
                format!("{text}: no such fault; there are {}", names.join(", "))
            })
    }
}
