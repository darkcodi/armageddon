//! A bridge's secret (SPEC §4): 32 random bytes, base64url without padding, after `armb_`:
//! 48 characters in all.

use std::fmt;

use sha2::{Digest as _, Sha256};
use zeroize::{Zeroize as _, Zeroizing};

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
        let mut bytes = Zeroizing::new([0u8; RANDOM_BYTES]);
        getrandom::fill(bytes.as_mut()).map_err(|e| RandomError(e.to_string()))?;
        Ok(Self(format!("{PREFIX}{}", base64url(bytes.as_ref()))))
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

impl Drop for Token {
    fn drop(&mut self) {
        self.0.zeroize();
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
///
/// A token is found whatever characters of proto's [`ESCAPED`](armageddon_proto::text::ESCAPED)
/// stand inside it, in its prefix, between the prefix and its body, or between the body's
/// characters: they are drawn as nothing, or dropped by a later cleaning, so a token split by
/// them is read whole. The whole span, those characters included, is replaced. One before the
/// `a` or after the body's last character isn't part of it.
pub fn mask_all(text: &str) -> std::borrow::Cow<'_, str> {
    let mut out = String::new();
    // How much of `text` is in `out`, and where the search goes on.
    let mut copied = 0;
    let mut from = 0;
    while let Some(at) = text.get(from..).and_then(|rest| rest.find('a')) {
        let at = from + at;
        match token_at(text, at) {
            Ok(end) => {
                out.push_str(text.get(copied..at).unwrap_or(""));
                out.push_str(REDACTED);
                copied = end;
                from = end;
            }
            // Nothing between `at` and `resume` can start a token: what was matched there is
            // the one `a`, then `r`, `m`, `b`, `_` and escaped characters.
            Err(resume) => from = resume,
        }
    }
    if copied == 0 {
        return std::borrow::Cow::Borrowed(text);
    }
    out.push_str(text.get(copied..).unwrap_or(""));
    std::borrow::Cow::Owned(out)
}

/// A token's base64url character.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// Where the run of escaped characters at byte `i` of `text` ends.
fn skip_escaped(text: &str, i: usize) -> usize {
    let rest = text.get(i..).unwrap_or("");
    i + rest
        .find(|c: char| !armageddon_proto::text::is_escaped(c))
        .unwrap_or(rest.len())
}

/// The character at byte `i` of `text`.
fn char_at(text: &str, i: usize) -> Option<char> {
    text.get(i..).and_then(|rest| rest.chars().next())
}

/// The token starting at the `a` at byte `at`, escaped characters inside it skipped: `Ok` with
/// the byte after its body's last character, or `Err` with the byte to search on from, the
/// first that didn't match.
fn token_at(text: &str, at: usize) -> Result<usize, usize> {
    let mut i = at + 'a'.len_utf8();
    for want in PREFIX.chars().skip(1) {
        i = skip_escaped(text, i);
        match char_at(text, i) {
            Some(c) if c == want => i += c.len_utf8(),
            _ => return Err(i),
        }
    }
    let mut end = None;
    loop {
        let next = skip_escaped(text, i);
        match char_at(text, next) {
            Some(c) if is_token_char(c) => {
                i = next + c.len_utf8();
                end = Some(i);
            }
            _ => break,
        }
    }
    end.ok_or(i)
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
    use armageddon_proto::text::{ESCAPED, is_escaped, without_escaped};

    /// A token's body: what must never be left of it.
    const BODY: &str = "QAFAKESECRETq8Hk2vXy-_0123456789abcdefghijk";

    /// Every character of `ESCAPED`.
    fn every_escaped() -> Vec<char> {
        ESCAPED
            .iter()
            .flat_map(|&(lo, hi)| (lo..=hi).filter_map(char::from_u32))
            .collect()
    }

    /// `token` with `ins` inserted before its character `at` (counted in characters).
    fn inserted(token: &str, at: usize, ins: &str) -> String {
        let mut out = String::new();
        for (i, c) in token.chars().enumerate() {
            if i == at {
                out.push_str(ins);
            }
            out.push(c);
        }
        out
    }

    /// Nothing of `body` is left in `masked`, even read with escaped characters removed: no
    /// window of four of its characters.
    fn holds_nothing_of(masked: &str, body: &str) -> bool {
        let shown = without_escaped(masked);
        let chars: Vec<char> = body.chars().collect();
        chars
            .windows(4)
            .all(|w| !shown.contains(&w.iter().collect::<String>()))
    }

    /// The places inside a token, as character counts: after each of `a`, `r`, `m`, `b`; between
    /// `_` and the body; between body characters.
    const PLACES: [usize; 8] = [1, 2, 3, 4, 5, 6, 20, 47];

    #[test]
    fn a_token_split_by_an_invisible_character_is_masked_whole() {
        let token = format!("{PREFIX}{BODY}");
        for ins in ["\u{200B}", "\u{2060}", "\u{FEFF}", "\u{202E}"] {
            for at in PLACES {
                for times in [1, 3] {
                    let split = inserted(&token, at, &ins.repeat(times));
                    for (text, want) in [
                        (split.clone(), REDACTED.to_owned()),
                        (
                            format!("unknown variant `{split}`, expected"),
                            format!("unknown variant `{REDACTED}`, expected"),
                        ),
                    ] {
                        let masked = mask_all(&text);
                        assert_eq!(masked, want, "{ins:?} at {at}");
                        assert!(holds_nothing_of(&masked, BODY), "{masked:?}");
                    }
                }
            }
        }
        // At several places at once.
        let split = [1, 3, 5, 9, 30]
            .iter()
            .rev()
            .fold(token.clone(), |t, &at| inserted(&t, at, "\u{200B}\u{202E}"));
        assert_eq!(mask_all(&split), REDACTED);
    }

    #[test]
    fn every_escaped_character_inside_a_token_is_skipped() {
        let token = format!("{PREFIX}q8Hk2v");
        let mut tried = 0;
        for c in every_escaped() {
            for at in [1, 2, 3, 4, 5, 6, 8] {
                let split = inserted(&token, at, &c.to_string());
                let masked = mask_all(&split);
                assert_eq!(masked, REDACTED, "U+{:04X} at {at}", u32::from(c));
                tried += 1;
            }
        }
        // The set is all there: its ranges, whole.
        let count: u32 = ESCAPED.iter().map(|&(lo, hi)| hi - lo + 1).sum();
        assert_eq!(tried, count as usize * 7);
    }

    #[test]
    fn what_isnt_a_token_or_isnt_inside_one_stays() {
        let z = '\u{200B}';
        for text in [
            format!("arm{z}b_"),
            format!("{PREFIX}{z}"),
            format!("{PREFIX}{z} x"),
            format!("a{z}r{z}m{z}b{z}_{z}."),
            format!("a{z}{z}x armb"),
            format!("{z}{REDACTED}{z}"),
        ] {
            assert_eq!(mask_all(&text), text, "{text:?}");
            assert!(matches!(mask_all(&text), std::borrow::Cow::Borrowed(_)));
        }
        // An invisible character before the `a`, or after the body's last character, stays
        // where it was.
        assert_eq!(
            mask_all(&format!("{z}{PREFIX}X{z} y")),
            format!("{z}{REDACTED}{z} y")
        );
        assert_eq!(mask_all(&format!("{PREFIX}X\n")), format!("{REDACTED}\n"));
        // A line break inside one is skipped as the others are: a word of the next line is
        // masked with it, which hides more than the token, never less.
        assert_eq!(
            mask_all(&format!("{PREFIX}\nAbc d")),
            format!("{REDACTED} d")
        );
        assert_eq!(
            mask_all(&format!("{PREFIX}X\nnext line")),
            format!("{REDACTED} line")
        );
    }

    // Include a valid body sharing four letters with the replacement text. Generate
    // the others from the proptest seed so the saved case reproduces the whole input.
    fn split_token_body() -> impl Strategy<Value = String> {
        prop_oneof![
            1 => Just(format!("reda{}", "A".repeat(39))),
            9 => any::<[u8; RANDOM_BYTES]>().prop_map(|bytes| base64url(&bytes)),
        ]
    }

    proptest! {
        #[test]
        fn a_token_with_escaped_characters_anywhere_inside_is_masked_to_nothing_of_it(
            before in ".{0,20}",
            after in ".{0,20}",
            body in split_token_body(),
            inserts in prop::collection::vec((1usize..LEN, any::<prop::sample::Index>(), 1usize..3), 1..8),
        ) {
            let escaped = every_escaped();
            let token = Token::parse(&format!("{PREFIX}{body}")).unwrap();
            // Inserted from the last place back, so each place counts in the token's characters.
            let mut places = inserts;
            places.sort_by_key(|p| std::cmp::Reverse(p.0));
            let split = places.iter().fold(token.expose().to_owned(), |t, (at, which, n)| {
                inserted(&t, *at, &which.get(&escaped).to_string().repeat(*n))
            });
            prop_assert!(split.chars().any(is_escaped));
            let (before, after) = (format!("{before} "), format!(" {after}"));
            let text = format!("{before}{split}{after}");
            let masked = mask_all(&text);
            prop_assert_eq!(
                masked.as_ref(),
                format!("{}{REDACTED}{}", mask_all(&before), mask_all(&after))
            );
            // Only the token's span must disappear. Both the literal replacement
            // and the surrounding text can contain fragments of this random body.
            prop_assert_eq!(mask_all(&split), REDACTED);
        }
    }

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

    #[test]
    fn token_zeroizes_on_drop() {
        let mut t = Token::generate().unwrap();
        assert!(!t.0.is_empty());
        t.0.zeroize();
        assert!(t.0.is_empty());
        assert!(std::mem::needs_drop::<Token>());
    }
}
