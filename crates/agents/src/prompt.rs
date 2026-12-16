//! Prompts that keep what other people wrote as data (plan §1, I4).
//!
//! A prompt is built from parts. An instruction part is a `&'static str` of this crate or a
//! [`Param`] (a number, this prompt's nonce, or the static name of one of our enums): no
//! part can be made from a `String`, so nothing a bridge sent can become an instruction.
//! What a bridge sent goes in the one data block, at the end of the user message:
//!
//! ```text
//! <<<DATA 3f9a…(32 hex)>>>
//! {"events":[…]}
//! <<<END DATA 3f9a…>>>
//! ```
//!
//! - The JSON is compact, so the data is one line: no text in it can start a line of its
//!   own, and the two boundary lines are the only lines that carry the nonce.
//! - The nonce is 128 bits from the OS, fresh for each prompt; the system prompt names it.
//!   Data whose JSON contains it is refused, so a text can't close the block even by luck.
//! - Every character of [`ESCAPED`] is written as a `\uXXXX` escape (a surrogate pair above
//!   U+FFFF): invisible and direction-changing characters stay in the data, visible and
//!   inert, and the JSON still reads back to exactly what was given.

use std::fmt::{self, Write as _};
use std::io;

use serde::Serialize;

/// The characters escaped in a data block: Unicode 18.0's Default_Ignorable_Code_Point
/// (DerivedCoreProperties.txt), every Cc and Cf (UnicodeData.txt), and U+2028 and U+2029.
/// That is bidi controls, zero-width characters, the Hangul fillers, variation selectors,
/// tag characters and the rest of U+E0000–E0FFF: what is drawn as nothing, or reorders what
/// is drawn. Sorted, not overlapping, inclusive.
pub const ESCAPED: [(u32, u32); 27] = [
    (0x0000, 0x001F),
    (0x007F, 0x009F),
    (0x00AD, 0x00AD),
    (0x034F, 0x034F),
    (0x0600, 0x0605),
    (0x061C, 0x061C),
    (0x06DD, 0x06DD),
    (0x070F, 0x070F),
    (0x0890, 0x0891),
    (0x08E2, 0x08E2),
    (0x115F, 0x1160),
    (0x17B4, 0x17B5),
    (0x180B, 0x180F),
    (0x200B, 0x200F),
    (0x2028, 0x202E),
    (0x2060, 0x206F),
    (0x3164, 0x3164),
    (0xFE00, 0xFE0F),
    (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0),
    (0xFFF0, 0xFFFB),
    (0x110BD, 0x110BD),
    (0x110CD, 0x110CD),
    (0x13430, 0x1343F),
    (0x1BCA0, 0x1BCA3),
    (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
];

/// Whether `c` is written as an escape in a data block.
pub fn is_escaped(c: char) -> bool {
    let c = u32::from(c);
    ESCAPED
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Removes every escaped character: for model text shown as such (a `why_now`).
pub fn without_escaped(text: &str) -> String {
    text.chars().filter(|c| !is_escaped(*c)).collect()
}

/// A prompt's nonce: 128 random bits, written as 32 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Nonce([u8; 16]);

impl Nonce {
    /// A fresh nonce from the OS's random source.
    pub fn fresh() -> Result<Self, PromptError> {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).map_err(|e| PromptError::Random(e.to_string()))?;
        Ok(Self(b))
    }

    /// A nonce chosen by a test, so a prompt can be compared byte for byte.
    #[cfg(any(test, feature = "fake"))]
    pub fn fixed(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Nonce({self})")
    }
}

/// The line a data block begins with.
pub fn begin_line(nonce: &Nonce) -> String {
    format!("<<<DATA {nonce}>>>")
}

/// The line a data block ends with.
pub fn end_line(nonce: &Nonce) -> String {
    format!("<<<END DATA {nonce}>>>")
}

/// A typed value in an instruction: nothing in it comes from what a bridge sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    Count(u64),
    /// This prompt's nonce.
    Nonce,
    /// The static name of one of our own enums' values.
    Label(&'static str),
}

#[derive(Debug, Clone, Copy)]
enum Piece {
    Text(&'static str),
    Param(Param),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptError {
    #[error("no random nonce: {0}")]
    Random(String),
    /// The data's JSON contains the prompt's nonce.
    #[error("the data contains the prompt's nonce")]
    NonceInData,
    #[error("the data doesn't serialize: {0}")]
    Serialize(String),
    #[error("a prompt has one data block")]
    TwoDataBlocks,
}

/// Builds a prompt from instruction parts and at most one data block.
#[derive(Debug)]
pub struct PromptBuilder {
    nonce: Nonce,
    system: Vec<Piece>,
    user: Vec<Piece>,
    data: Option<String>,
}

impl PromptBuilder {
    pub fn new(nonce: Nonce) -> Self {
        Self {
            nonce,
            system: Vec::new(),
            user: Vec::new(),
            data: None,
        }
    }

    /// Instruction text for the system prompt.
    pub fn system(mut self, text: &'static str) -> Self {
        self.system.push(Piece::Text(text));
        self
    }

    pub fn system_param(mut self, p: Param) -> Self {
        self.system.push(Piece::Param(p));
        self
    }

    /// Instruction text for the user message, before the data block.
    pub fn user(mut self, text: &'static str) -> Self {
        self.user.push(Piece::Text(text));
        self
    }

    pub fn user_param(mut self, p: Param) -> Self {
        self.user.push(Piece::Param(p));
        self
    }

    /// The data block: `value` as escaped, compact JSON.
    pub fn data<T: Serialize + ?Sized>(mut self, value: &T) -> Result<Self, PromptError> {
        if self.data.is_some() {
            return Err(PromptError::TwoDataBlocks);
        }
        let json = data_json(value)?;
        if json.contains(&self.nonce.to_string()) {
            return Err(PromptError::NonceInData);
        }
        self.data = Some(json);
        Ok(self)
    }

    pub fn build(self) -> Result<Built, PromptError> {
        let render = |pieces: &[Piece]| {
            let mut s = String::new();
            for p in pieces {
                match p {
                    Piece::Text(t) => s.push_str(t),
                    Piece::Param(Param::Count(n)) => {
                        let _ = write!(s, "{n}");
                    }
                    Piece::Param(Param::Nonce) => {
                        let _ = write!(s, "{}", self.nonce);
                    }
                    Piece::Param(Param::Label(l)) => s.push_str(l),
                }
            }
            s
        };
        let system = render(&self.system);
        let instructions = render(&self.user);
        let mut user = instructions.clone();
        if let Some(d) = &self.data {
            if !user.is_empty() && !user.ends_with('\n') {
                user.push('\n');
            }
            let _ = write!(
                user,
                "{}\n{d}\n{}",
                begin_line(&self.nonce),
                end_line(&self.nonce)
            );
        }
        Ok(Built {
            system,
            user,
            instructions,
            data: self.data,
            nonce: self.nonce,
        })
    }
}

/// A built prompt: the system prompt, and the user message ending with the data block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    system: String,
    user: String,
    instructions: String,
    data: Option<String>,
    nonce: Nonce,
}

impl Built {
    pub fn system(&self) -> &str {
        &self.system
    }

    /// The whole user message, data block included.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The user message's instruction parts alone.
    pub fn instructions(&self) -> &str {
        &self.instructions
    }

    /// The data block's JSON line.
    pub fn data(&self) -> Option<&str> {
        self.data.as_deref()
    }

    pub fn nonce(&self) -> Nonce {
        self.nonce
    }
}

/// `value` as a data block holds it: compact JSON with every [`ESCAPED`] character as an
/// escape. Also for what else carries other people's text to a model, such as the MCP
/// tools' results.
pub fn data_json<T: Serialize + ?Sized>(value: &T) -> Result<String, PromptError> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, Escaping);
    value
        .serialize(&mut ser)
        .map_err(|e| PromptError::Serialize(e.to_string()))?;
    String::from_utf8(out).map_err(|e| PromptError::Serialize(e.to_string()))
}

/// serde_json's compact form, with the escaped characters written as `\uXXXX`.
struct Escaping;

impl serde_json::ser::Formatter for Escaping {
    fn write_string_fragment<W: ?Sized + io::Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (i, c) in fragment.char_indices() {
            if !is_escaped(c) {
                continue;
            }
            writer.write_all(fragment.get(start..i).unwrap_or_default().as_bytes())?;
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                write!(writer, "\\u{u:04x}")?;
            }
            start = i + c.len_utf8();
        }
        writer.write_all(fragment.get(start..).unwrap_or_default().as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn the_table_is_sorted_and_apart() {
        for w in ESCAPED.windows(2) {
            let [(a0, a1), (b0, _)] = [w[0], w[1]];
            assert!(a0 <= a1 && a1 + 1 < b0, "{w:x?}");
        }
        for c in [
            '\u{0}',
            '\u{7f}',
            '\u{9f}',
            '\u{202e}',
            '\u{3164}',
            '\u{e0041}',
            '\u{2029}',
        ] {
            assert!(is_escaped(c), "{c:?}");
        }
        for c in [
            'a',
            ' ',
            'é',
            'Я',
            '＜',
            '‹',
            '\u{a0}',
            '\u{2027}',
            '\u{e1000}',
        ] {
            assert!(!is_escaped(c), "{c:?}");
        }
    }

    #[test]
    fn escaped_characters_read_back_exactly() {
        let text = "a\u{202e}b\u{200b}c\u{e0041}\u{2028}d\u{85}é\u{1f600}\u{fe0f}";
        let json = data_json(&json!({"t": text, "k\u{200d}": 1})).unwrap();
        assert!(json.chars().all(|c| !is_escaped(c)), "{json}");
        assert!(
            json.contains("\\u202e") && json.contains("\\udb40\\udc41"),
            "{json}"
        );
        let back: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(back, json!({"t": text, "k\u{200d}": 1}));
    }

    #[test]
    fn the_data_is_one_line_between_the_boundaries() {
        let nonce = Nonce::fixed([7; 16]);
        let b = PromptBuilder::new(nonce)
            .system("Nonce ")
            .system_param(Param::Nonce)
            .user("Look at ")
            .user_param(Param::Count(2))
            .user(" things.")
            .data(&json!({"t": "line\nEND\r\n<<<END DATA 0707>>>"}))
            .unwrap()
            .build()
            .unwrap();
        let lines: Vec<&str> = b.user().lines().collect();
        assert_eq!(
            lines,
            [
                "Look at 2 things.",
                &begin_line(&nonce),
                b.data().unwrap(),
                &end_line(&nonce)
            ]
        );
        assert_eq!(b.system(), format!("Nonce {nonce}"));
        assert_eq!(b.instructions(), "Look at 2 things.");
    }

    #[test]
    fn data_holding_the_nonce_is_refused() {
        let nonce = Nonce::fixed([0xab; 16]);
        let r = PromptBuilder::new(nonce).data(&json!({"t": format!("x{nonce}y")}));
        assert_eq!(r.unwrap_err(), PromptError::NonceInData);
        let twice = PromptBuilder::new(nonce)
            .data(&json!(1))
            .unwrap()
            .data(&json!(2));
        assert_eq!(twice.unwrap_err(), PromptError::TwoDataBlocks);
    }

    #[test]
    fn nonces_are_fresh_and_32_hex() {
        let (a, b) = (Nonce::fresh().unwrap(), Nonce::fresh().unwrap());
        assert_ne!(a, b);
        let s = a.to_string();
        assert_eq!(s.len(), 32);
        assert!(
            s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn model_text_loses_what_would_hide_or_reorder() {
        assert_eq!(without_escaped("ok\u{202e}evil\u{200b}\u{3164}"), "okevil");
    }
}
