//! A bridge's secret (SPEC §4): 32 random bytes, base64url without padding, after `armb_`:
//! 48 characters in all.

use std::fmt;

use sha2::{Digest as _, Sha256};

/// The secret a bridge authenticates with. It never prints: `Debug` and `Display`
/// show `armb_[redacted]`, so it can't reach a log by accident. Only
/// [`Token::expose`] gives the value, for the places that must send or compare it.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

/// What a token is replaced with wherever it would be shown.
pub const REDACTED: &str = "armb_[redacted]";

/// The part of every token that isn't secret.
pub const PREFIX: &str = "armb_";

/// How many random bytes a token carries.
pub const RANDOM_BYTES: usize = 32;

/// A token's length: the prefix and 43 base64url characters.
pub const LEN: usize = 48;

/// The OS gave no random bytes.
#[derive(Debug, thiserror::Error)]
#[error("the system's random number generator failed: {0}")]
pub struct RandomError(pub(crate) String);

/// A value that isn't a token's shape. It never carries the value.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a bridge token (armb_ and 43 base64url characters)")]
pub struct NotAToken;

/// SHA-256 of a token: what the daemon keys its token map on, so that no raw token is compared.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Digest([u8; 32]);

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(..)")
    }
}

impl Digest {
    /// The digest of whatever was presented, a token or not.
    pub fn of(presented: &str) -> Self {
        Self(Sha256::digest(presented.as_bytes()).into())
    }
}

impl Token {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// A new token from the OS's CSPRNG.
    pub fn generate() -> Result<Self, RandomError> {
        let mut bytes = [0u8; RANDOM_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| RandomError(e.to_string()))?;
        Ok(Self(format!("{PREFIX}{}", base64url(&bytes))))
    }

    /// A token read back from somewhere (the keyring), if it has a token's shape.
    pub fn parse(value: &str) -> Result<Self, NotAToken> {
        let body = value.strip_prefix(PREFIX).ok_or(NotAToken)?;
        let shaped = value.len() == LEN
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if shaped {
            Ok(Self(value.to_owned()))
        } else {
            Err(NotAToken)
        }
    }

    pub fn digest(&self) -> Digest {
        Digest::of(&self.0)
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

/// `text` with every token in it, whoever's, replaced by [`REDACTED`]: `armb_` followed by one
/// or more base64url characters, up to the first character that isn't one. A bare `armb_`, and
/// `REDACTED` itself, stay as they are. For logs, where any token might turn up.
pub fn mask_all(text: &str) -> std::borrow::Cow<'_, str> {
    let is_token_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if !text.contains(PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(PREFIX) {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let after = from.get(PREFIX.len()..).unwrap_or("");
        let body = after
            .find(|c: char| !is_token_char(c))
            .unwrap_or(after.len());
        if body == 0 {
            out.push_str(PREFIX);
        } else {
            out.push_str(REDACTED);
        }
        rest = after.get(body..).unwrap_or("");
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Base64url without padding (RFC 4648 §5).
pub fn base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk.first().copied().unwrap_or(0),
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        // A chunk of k bytes gives k + 1 characters.
        for i in 0..=chunk.len() {
            let six = (n >> (18 - 6 * i)) & 0x3f;
            out.push(char::from(ALPHABET[six as usize]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    #[test]
    fn every_token_in_a_text_is_masked_and_nothing_else() {
        let token = Token::generate().unwrap();
        let t = token.expose();
        let cases = [
            (t.to_owned(), REDACTED.to_owned()),
            (format!("Bearer {t}."), format!("Bearer {REDACTED}.")),
            (format!("{t}{t} x {t}"), format!("{REDACTED} x {REDACTED}")),
            ("armb_q8Hk".to_owned(), REDACTED.to_owned()),
            (
                "armb_ is the prefix".to_owned(),
                "armb_ is the prefix".to_owned(),
            ),
            (format!("path=/v1/{t}?a"), format!("path=/v1/{REDACTED}?a")),
            (REDACTED.to_owned(), REDACTED.to_owned()),
            ("narmb_x armb_".to_owned(), format!("n{REDACTED} armb_")),
            ("é armb_ü".to_owned(), "é armb_ü".to_owned()),
            ("nothing here".to_owned(), "nothing here".to_owned()),
        ];
        for (text, want) in cases {
            assert_eq!(mask_all(&text), want, "{text}");
        }
    }

    proptest! {
        #[test]
        fn no_token_survives_masking(prefix in ".{0,20}", suffix in ".{0,20}") {
            let token = Token::generate().unwrap();
            let text = format!("{prefix}{}{suffix}", token.expose());
            let masked = mask_all(&text);
            prop_assert!(!masked.contains(token.expose()));
            prop_assert!(!masked.contains(token.expose().get(5..20).unwrap()));
        }
    }

    use super::*;

    #[test]
    fn base64url_matches_rfc_4648() {
        // RFC 4648 §10, without padding, and the two characters base64url changes.
        for (input, want) in [
            ("", ""),
            ("f", "Zg"),
            ("fo", "Zm8"),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg"),
            ("fooba", "Zm9vYmE"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64url(input.as_bytes()), want);
        }
        assert_eq!(base64url(&[0xfb, 0xff, 0xbf]), "-_-_");
    }

    /// Base64url the slow way: every bit in turn.
    fn by_bits(bytes: &[u8]) -> String {
        let bits: Vec<u8> = bytes
            .iter()
            .flat_map(|b| (0..8).rev().map(move |i| (b >> i) & 1))
            .collect();
        bits.chunks(6)
            .map(|six| {
                let v = (0..6).fold(0usize, |v, i| {
                    v << 1 | usize::from(six.get(i).copied().unwrap_or(0))
                });
                char::from(ALPHABET[v])
            })
            .collect()
    }

    proptest! {
        #[test]
        fn base64url_agrees_with_the_bit_by_bit_encoding(bytes in prop::collection::vec(any::<u8>(), 0..100)) {
            prop_assert_eq!(base64url(&bytes), by_bits(&bytes));
        }
    }

    #[test]
    fn a_generated_token_has_spec_shape_and_never_repeats() {
        let tokens: std::collections::HashSet<String> = (0..1000)
            .map(|_| {
                let t = Token::generate().unwrap();
                assert_eq!(t.expose().len(), LEN);
                assert!(t.expose().starts_with(PREFIX));
                assert_eq!(Token::parse(t.expose()), Ok(t.clone()));
                t.expose().to_owned()
            })
            .collect();
        assert_eq!(tokens.len(), 1000);
    }

    #[test]
    fn parse_refuses_what_is_not_a_token() {
        let good = format!("{PREFIX}{}", "A".repeat(43));
        assert!(Token::parse(&good).is_ok());
        for bad in [
            format!("{PREFIX}{}", "A".repeat(42)),
            format!("{PREFIX}{}", "A".repeat(44)),
            format!("armx_{}", "A".repeat(43)),
            format!("{PREFIX}{}=", "A".repeat(42)),
            format!("{PREFIX}{}+", "A".repeat(42)),
            format!("{PREFIX}{}é", "A".repeat(41)),
            String::new(),
        ] {
            assert_eq!(Token::parse(&bad), Err(NotAToken), "{bad}");
        }
    }

    #[test]
    fn digests_tell_tokens_apart_and_never_print() {
        let a = Token::generate().unwrap();
        let b = Token::generate().unwrap();
        assert_eq!(a.digest(), Digest::of(a.expose()));
        assert_ne!(a.digest(), b.digest());
        assert_eq!(format!("{:?}", a.digest()), "Digest(..)");
    }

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
