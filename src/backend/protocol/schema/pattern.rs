//! The daemon's own `pattern`: a fully built DFA, one transition per byte whatever the pattern.
//!
//! jsonschema matches a pattern with regex's meta engine, which runs a lazy DFA and, when that
//! DFA thrashes (a pattern whose DFA has many states), falls back to the PikeVM: linear in the
//! string, but at a cost per byte that grows with the pattern, about 50 s on 4 MiB for
//! `^[\s\S]*\w[\s\S]{1000}$`. Here a pattern is accepted only if its DFA can be built in full
//! within [`MAX_DFA_BYTES`], and is then matched with it: nothing can fall back, quit or give up.
//!
//! A pattern means what jsonschema makes of it: its own ECMA 262 translation, read with the
//! defaults `regex` reads it with. One difference, ECMA 262's: `\b` and `\B` are ASCII word
//! boundaries (jsonschema's translation leaves them Unicode ones, which a full DFA can't build).
//!
//! A hello's patterns are built once, into one [`Patterns`]: shared by a schema's validator and
//! its locator, and by every schema of the hello that writes the same pattern. It bounds what
//! they hold ([`MAX_HELLO_BYTES`]) and the work of building them ([`MAX_HELLO_WORK`]), counting
//! refused patterns too; after a refusal it builds nothing more.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jsonschema::{Keyword, ValidationError};
use regex_automata::Input;
use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::nfa::thompson::{self, WhichCaptures};
use regex_syntax::hir::{Hir, HirKind, Look};
use serde_json::Value;

/// The most a pattern's NFA may take; building its DFA costs at most its size for each of the
/// DFA's states and byte classes.
pub const MAX_NFA_BYTES: usize = 512 * 1024;
/// The most a pattern's DFA may take.
pub const MAX_DFA_BYTES: usize = 1024 * 1024;
/// The most building one DFA may hold while it builds.
pub const MAX_DETERMINIZE_BYTES: usize = 2 * 1024 * 1024;
/// The most a hello's DFAs may hold together.
pub const MAX_HELLO_BYTES: usize = 4 * 1024 * 1024;
/// The most work a hello's patterns take to build, counted as each pattern's NFA bytes times its
/// DFA bytes, or the limit it crossed: determinization visits the NFA for each state and byte
/// class of the DFA. The limits above bound it with no check of their own: a hello keeps at
/// most [`MAX_HELLO_BYTES`] of DFAs, each from at most [`MAX_NFA_BYTES`] of NFA, and the one
/// pattern refused after them works at most [`MAX_NFA_BYTES`] × [`MAX_DETERMINIZE_BYTES`].
#[cfg(test)]
pub const MAX_HELLO_WORK: u128 =
    MAX_NFA_BYTES as u128 * (MAX_HELLO_BYTES + MAX_DETERMINIZE_BYTES) as u128;

/// A pattern's DFA.
pub type Dfa = dense::DFA<Vec<u32>>;

/// The patterns of one hello, built once each, within its budgets.
#[derive(Default)]
pub struct Patterns {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    built: HashMap<String, Arc<Dfa>>,
    bytes: usize,
    work: u128,
    stopped: bool,
}

impl Patterns {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether a pattern has been refused, so nothing more is built.
    pub fn stopped(&self) -> bool {
        self.lock().stopped
    }

    /// What the DFAs hold, and the work they took.
    #[cfg(test)]
    pub fn spent(&self) -> (usize, u128) {
        let inner = self.lock();
        (inner.bytes, inner.work)
    }

    /// Builds `pattern`'s DFA, once; `Err` says why it is refused, for its author.
    pub fn prepare(&self, pattern: &str) -> Result<(), String> {
        let mut inner = self.lock();
        if inner.built.contains_key(pattern) {
            return Ok(());
        }
        if inner.stopped {
            return Err("not built: another pattern in this hello was refused".to_owned());
        }
        let built = build(pattern);
        inner.work = inner.work.saturating_add(built.work);
        let refused = match built.dfa {
            Err(why) => Some(why),
            Ok(ref dfa) if inner.bytes.saturating_add(dfa.memory_usage()) > MAX_HELLO_BYTES => {
                Some(format!(
                    "this hello's patterns together are larger than {} MiB",
                    MAX_HELLO_BYTES >> 20
                ))
            }
            Ok(dfa) => {
                inner.bytes += dfa.memory_usage();
                inner.built.insert(pattern.to_owned(), Arc::new(dfa));
                None
            }
        };
        match refused {
            Some(why) => {
                inner.stopped = true;
                Err(why)
            }
            None => Ok(()),
        }
    }

    fn get(&self, pattern: &str) -> Option<Arc<Dfa>> {
        self.lock().built.get(pattern).cloned()
    }

    /// The `pattern` keyword's factory, matching with the DFAs [`Patterns::prepare`] built.
    pub fn keyword<'a>(
        &self,
        value: &'a Value,
        slot: Arc<super::Slot>,
    ) -> Result<Box<dyn for<'i> Keyword<'i>>, ValidationError<'a>> {
        let pattern = value.as_str().unwrap_or_default();
        match self.get(pattern) {
            Some(dfa) => Ok(Box::new(Matcher {
                dfa,
                pattern: pattern.to_owned(),
                slot,
            })),
            None => Err(ValidationError::custom(format!(
                "the pattern {pattern:?} wasn't prepared"
            ))),
        }
    }
}

struct Built {
    dfa: Result<Dfa, String>,
    work: u128,
}

fn build(pattern: &str) -> Built {
    let refused = |why: String| Built {
        dfa: Err(why),
        work: 0,
    };
    let Ok(translated) = jsonschema_regex::to_rust_regex(pattern) else {
        return refused("not a valid pattern".to_owned());
    };
    // The translation takes only valid ECMA 262 patterns, and writes what `regex` can't read
    // (lookaround, backreferences) for fancy-regex: what it gives that doesn't parse needs
    // backtracking.
    let Ok(hir) = regex_syntax::ParserBuilder::new()
        .build()
        .parse(&translated)
    else {
        return refused(
            "a pattern must match in linear time: no lookahead, lookbehind or backreference"
                .to_owned(),
        );
    };
    let hir = ascii_words(hir);
    let nfa = match thompson::Compiler::new()
        .configure(
            thompson::Config::new()
                .which_captures(WhichCaptures::None)
                .nfa_size_limit(Some(MAX_NFA_BYTES)),
        )
        .build_from_hir(&hir)
    {
        Ok(nfa) => nfa,
        Err(e) if e.size_limit().is_some() => return refused(too_large()),
        Err(e) => return refused(format!("not a valid pattern: {e}")),
    };
    let dfa = dense::Builder::new()
        .configure(
            dense::Config::new()
                .start_kind(StartKind::Unanchored)
                .minimize(false)
                .dfa_size_limit(Some(MAX_DFA_BYTES))
                .determinize_size_limit(Some(MAX_DETERMINIZE_BYTES)),
        )
        .build_from_nfa(&nfa);
    let nfa_bytes = nfa.memory_usage() as u128;
    match dfa {
        Ok(dfa) => Built {
            work: nfa_bytes * dfa.memory_usage() as u128,
            dfa: Ok(dfa),
        },
        Err(e) if e.is_size_limit_exceeded() => Built {
            dfa: Err(too_large()),
            work: nfa_bytes * MAX_DETERMINIZE_BYTES as u128,
        },
        Err(e) => refused(format!("not a valid pattern: {e}")),
    }
}

fn too_large() -> String {
    format!(
        "this pattern's automaton is larger than {} MiB: a long count of a wide class \
         (.{{1,1000}}) or a character a fixed distance from the end of a repeat builds a large \
         one; check lengths with minLength and maxLength, and keep counts in patterns short",
        MAX_DFA_BYTES >> 20
    )
}

/// `hir` with its word boundaries ASCII ones, as ECMA 262 defines `\b`.
fn ascii_words(hir: Hir) -> Hir {
    match hir.into_kind() {
        HirKind::Look(look) => Hir::look(match look {
            Look::WordUnicode => Look::WordAscii,
            Look::WordUnicodeNegate => Look::WordAsciiNegate,
            Look::WordStartUnicode => Look::WordStartAscii,
            Look::WordEndUnicode => Look::WordEndAscii,
            Look::WordStartHalfUnicode => Look::WordStartHalfAscii,
            Look::WordEndHalfUnicode => Look::WordEndHalfAscii,
            other => other,
        }),
        HirKind::Empty => Hir::empty(),
        HirKind::Literal(literal) => Hir::literal(literal.0),
        HirKind::Class(class) => Hir::class(class),
        HirKind::Repetition(mut repetition) => {
            repetition.sub = Box::new(ascii_words(*repetition.sub));
            Hir::repetition(repetition)
        }
        HirKind::Capture(mut capture) => {
            capture.sub = Box::new(ascii_words(*capture.sub));
            Hir::capture(capture)
        }
        HirKind::Concat(subs) => Hir::concat(subs.into_iter().map(ascii_words).collect()),
        HirKind::Alternation(subs) => Hir::alternation(subs.into_iter().map(ascii_words).collect()),
    }
}

struct Matcher {
    dfa: Arc<Dfa>,
    pattern: String,
    slot: Arc<super::Slot>,
}

/// The most of a string a failed match's message quotes.
const QUOTED_CHARS: usize = 64;

impl<'i> Keyword<'i> for Matcher {
    fn validate(&self, instance: &'i Value) -> Result<(), ValidationError<'i>> {
        if self.is_valid(instance) {
            return Ok(());
        }
        let quoted = match instance {
            Value::String(text) if text.chars().count() > QUOTED_CHARS => {
                let mut start: String = text.chars().take(QUOTED_CHARS).collect();
                start.push('…');
                Value::String(start).to_string()
            }
            other => other.to_string(),
        };
        self.slot.fail(
            instance,
            format!("{quoted} does not match {:?}", self.pattern),
        )
    }

    fn is_valid(&self, instance: &'i Value) -> bool {
        match instance {
            Value::String(text) => matches(&self.dfa, text),
            _ => true,
        }
    }
}

/// Whether `dfa` finds a match anywhere in `text`: one transition per byte.
pub fn matches(dfa: &Dfa, text: &str) -> bool {
    // A dense DFA built without quit bytes never fails a search.
    dfa.try_search_fwd(&Input::new(text).earliest(true))
        .is_ok_and(|found| found.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dfa(pattern: &str) -> Result<Dfa, String> {
        build(pattern).dfa
    }

    #[test]
    fn a_pattern_matches_as_the_crate_s_regex_does() {
        let patterns = [
            "^U[A-Z0-9]+$",
            "^[a-z0-9_-]{1,64}$",
            "^[^@\\s]+@[^@\\s]+\\.[^@\\s]+$",
            "\\d{4}-\\d{2}",
            "^\\p{L}+$",
            "^.{1,8}$",
            "colou?r",
            "^$",
            "a|b|^c",
            "^[\\s\\S]*x[\\s\\S]{3}$",
            "\\w+\\s\\w+",
            "(?i)abc",
            "^(?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{2}==|[A-Za-z0-9+/]{3}=)?$",
        ];
        let texts = [
            "",
            "U12AB",
            "u12",
            "a_b-9",
            "x@y.z",
            "x @y.z",
            "2026-12",
            "é",
            "éé",
            "aé",
            "Δx",
            "12345678",
            "123456789",
            "color",
            "colour",
            "c",
            "xc",
            "abcxdef",
            "hello world",
            "ABC",
            "QUJD",
            "QUI=",
            "a\nb",
            "€€€€€€€€",
        ];
        for pattern in patterns {
            let ours = dfa(pattern).unwrap();
            let translated = jsonschema_regex::to_rust_regex(pattern).unwrap();
            let theirs = regex::Regex::new(&translated).unwrap();
            for text in texts {
                assert_eq!(
                    matches(&ours, text),
                    theirs.is_match(text),
                    "{pattern:?} on {text:?}"
                );
            }
        }
    }

    #[test]
    fn word_boundaries_are_ascii_as_in_ecma_262() {
        let word = dfa("\\bab\\b").unwrap();
        assert!(matches(&word, "x ab y"));
        assert!(!matches(&word, "xab"));
        // `é` isn't an ECMA 262 word character, so `ab` after it starts a word.
        assert!(matches(&word, "éab"));
        let not = dfa("a\\Bb").unwrap();
        assert!(matches(&not, "ab"));
    }

    #[test]
    fn what_can_t_be_matched_in_linear_time_is_refused() {
        for (pattern, words) in [
            ("^(?=a)a$", "linear time"),
            ("(?<=a)b", "linear time"),
            ("(a)\\1", "linear time"),
            ("(", "not a valid pattern"),
            ("^[\\s\\S]*\\w[\\s\\S]{100}$", "larger than 1 MiB"),
            ("^[\\s\\S]*\\w[\\s\\S]{1000}$", "larger than 1 MiB"),
            ("[\\s\\S]{1000}x0", "larger than 1 MiB"),
            ("^.{1,1000}$", "larger than 1 MiB"),
            ("[\\s\\S]{0,20000}", "larger than 1 MiB"),
        ] {
            let why = dfa(pattern).unwrap_err();
            assert!(why.contains(words), "{pattern}: {why}");
        }
        assert!(dfa("^[\\s\\S]*\\w[\\s\\S]{8}$").is_ok());
        assert!(dfa("^.{1,256}$").is_ok());
    }

    #[test]
    fn a_hello_s_patterns_are_built_once_within_its_budgets() {
        let patterns = Patterns::new();
        patterns.prepare("^a+$").unwrap();
        let (bytes, work) = patterns.spent();
        patterns.prepare("^a+$").unwrap();
        assert_eq!(patterns.spent(), (bytes, work));
        // DFAs of about 330 KB each, from tiny NFAs: the memory budget is crossed first.
        let mut refused = None;
        for k in 0..100 {
            if let Err(why) = patterns.prepare(&format!("^[\\s\\S]*\\w[\\s\\S]{{8}}{k}$")) {
                refused = Some((k, why));
                break;
            }
        }
        let (k, why) = refused.unwrap();
        assert!(why.contains("larger than 4 MiB"), "{why}");
        assert!((5..20).contains(&k), "{k}");
        assert!(patterns.spent().0 <= MAX_HELLO_BYTES);
        // Then nothing more is built, not even a small one.
        assert!(patterns.stopped());
        assert!(
            patterns
                .prepare("^b$")
                .unwrap_err()
                .contains("another pattern")
        );

        // Large NFAs: the work stays within its bound, the memory budget stopping them.
        let patterns = Patterns::new();
        let mut refused = None;
        for k in 0..100 {
            if let Err(why) = patterns.prepare(&format!("x{k}(?:\\d+,?){{1,2000}}")) {
                refused = Some(why);
                break;
            }
        }
        let why = refused.unwrap();
        assert!(why.contains("larger than 4 MiB"), "{why}");
        let (bytes, work) = patterns.spent();
        assert!(
            bytes <= MAX_HELLO_BYTES && work <= MAX_HELLO_WORK,
            "{bytes} {work}"
        );
    }
}
