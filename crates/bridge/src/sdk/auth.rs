//! The token check every call the bridge serves goes through (SPEC §4).
//!
//! The presented token and the bridge's are compared as SHA-256 digests, over all 32 bytes
//! without an early exit, so the time taken says nothing about how much of a guess was right:
//! a prefix or a token one byte longer hashes to an unrelated digest.

use std::hint::black_box;

use sha2::{Digest, Sha256};

use super::env::Token;

#[derive(Clone)]
pub(crate) struct TokenCheck {
    digest: [u8; 32],
}

impl TokenCheck {
    pub(crate) fn new(token: &Token) -> Self {
        Self {
            digest: Sha256::digest(token.expose().as_bytes()).into(),
        }
    }

    /// Whether an `Authorization` header's value is `Bearer <the token>`. The scheme's case is
    /// free (RFC 9110 §11.1).
    pub(crate) fn accepts_header(&self, header: Option<&[u8]>) -> bool {
        let Some(header) = header else {
            return false;
        };
        let token = match header.split_at_checked(7) {
            Some((scheme, token)) if scheme.eq_ignore_ascii_case(b"bearer ") => token,
            _ => return false,
        };
        self.accepts(token)
    }

    /// Whether `presented` is the token, in time that doesn't depend on where they differ.
    pub(crate) fn accepts(&self, presented: &[u8]) -> bool {
        let presented: [u8; 32] = Sha256::digest(presented).into();
        let mut difference = 0u8;
        for (a, b) in presented.iter().zip(self.digest.iter()) {
            difference |= black_box(a ^ b);
        }
        black_box(difference) == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_whole_token_passes() {
        let check = TokenCheck::new(&Token::new("armb_abcdef").unwrap());
        assert!(check.accepts_header(Some(b"Bearer armb_abcdef")));
        assert!(check.accepts_header(Some(b"bearer armb_abcdef")));
        for wrong in [
            &b"Bearer armb_abcde"[..],
            b"Bearer armb_abcdefg",
            b"Bearer armb_abcdeF",
            b"Bearer ",
            b"Basic armb_abcdef",
            b"Digest armb_abcdef",
            b"Bearer:armb_abcdef",
            b"armb_abcdef",
            b"Bearerarmb_abcdef",
            b"",
        ] {
            assert!(
                !check.accepts_header(Some(wrong)),
                "{}",
                String::from_utf8_lossy(wrong)
            );
        }
        assert!(!check.accepts_header(None));
    }
}
