//! A bridge's secret (SPEC §4): `armb_` and 43 base64url characters.

use std::fmt;

/// The secret a bridge authenticates with. It never prints: `Debug` and `Display`
/// show `armb_[redacted]`, so it can't reach a log by accident. Only
/// [`Token::expose`] gives the value, for the places that must send or compare it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

/// What a token is replaced with wherever it would be shown.
pub const REDACTED: &str = "armb_[redacted]";

/// The part of every token that isn't secret.
pub const PREFIX: &str = "armb_";

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself. Every caller is a place the value is meant to go.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_never_prints() {
        let t = Token::new("armb_q8Hk2vSECRETSECRETSECRETSECRETSECRETSECR");
        assert_eq!(
            format!("{t:?} {t} {:?}", Some(&t)),
            "armb_[redacted] armb_[redacted] Some(armb_[redacted])"
        );
        assert!(t.expose().ends_with("SECR"));
    }
}
