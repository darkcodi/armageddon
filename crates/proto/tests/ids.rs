//! The grammars of SPEC §6: what each id accepts and refuses, and that each type's JSON Schema
//! `pattern` agrees with its parser.

// Tests state what they expect with `unwrap`, as clippy.toml allows inside `#[test]`; this
// file's helpers are test code too.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use armageddon_proto::{
    BranchName, BridgeId, CommitSha, IdempotencyKey, LoopbackUrl, Name, OpaqueId, Ref, RefType,
    RepoPath, RequestId, ScanId, ScopeId, System,
};
use proptest::prelude::*;
use schemars::{JsonSchema, SchemaGenerator};

/// The anchored `pattern` of `T`'s schema, compiled.
fn pattern_of<T: JsonSchema>() -> regex::Regex {
    let schema = T::json_schema(&mut SchemaGenerator::default());
    let pattern = schema.get("pattern").and_then(|p| p.as_str()).unwrap();
    regex::Regex::new(pattern).unwrap()
}

/// `T` accepts `text` exactly when its pattern matches it, and what it accepts round-trips
/// through serde unchanged.
fn agrees<T>(text: &str) -> Result<(), TestCaseError>
where
    T: JsonSchema
        + TryFrom<String>
        + serde::Serialize
        + serde::de::DeserializeOwned
        + PartialEq
        + std::fmt::Debug,
{
    let parsed = T::try_from(text.to_owned());
    prop_assert_eq!(
        pattern_of::<T>().is_match(text),
        parsed.is_ok(),
        "{:?}",
        text
    );
    if let Ok(value) = parsed {
        let json = serde_json::to_string(&value).unwrap();
        prop_assert_eq!(&json, &serde_json::to_string(text).unwrap());
        prop_assert_eq!(serde_json::from_str::<T>(&json).unwrap(), value);
    }
    Ok(())
}

const SYSTEM: &str = "[a-z][a-z0-9-]{0,31}";
const TYPE: &str = "[a-z][a-z0-9_.-]{0,31}";
const KEY: &str = r"[^\s\p{Cc}\x{feff}]{1,40}";

/// Strings near the grammars: mostly the characters ids use, plus some that they don't.
fn near() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9:._/@#!-]{0,12}",
        r"[a-z0-9:_ \t\x00é#-]{0,12}",
        any::<String>(),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn valid_refs_are_accepted(system in SYSTEM, ref_type in TYPE, key in KEY) {
        let text = format!("{system}:{ref_type}:{key}");
        let parsed = Ref::try_from(text.as_str()).unwrap();
        prop_assert_eq!(parsed.system(), system.as_str());
        prop_assert_eq!(parsed.ref_type(), ref_type.as_str());
        prop_assert_eq!(parsed.key(), key.as_str());
        agrees::<Ref>(&text)?;
    }

    #[test]
    fn refs_with_a_broken_part_are_refused(
        system in SYSTEM,
        ref_type in TYPE,
        key in KEY,
        bad in prop_oneof![" ", "\t", "\n", "\u{0}", "\u{7f}", "\u{85}", "\u{a0}", "\u{2028}", "\u{3000}", "\u{feff}"],
        position in 0usize..3,
    ) {
        let text = match position {
            0 => format!("{system}{bad}:{ref_type}:{key}"),
            1 => format!("{system}:{ref_type}{bad}:{key}"),
            _ => format!("{system}:{ref_type}:{key}{bad}"),
        };
        prop_assert!(Ref::try_from(text.as_str()).is_err(), "{:?}", text);
        agrees::<Ref>(&text)?;
    }

    #[test]
    fn refs_with_uppercase_or_long_systems_are_refused(system in "[A-Z][a-z]{0,5}|[a-z]{33,40}", key in KEY) {
        let text = format!("{system}:msg:{key}");
        prop_assert!(Ref::try_from(text.as_str()).is_err());
        agrees::<Ref>(&text)?;
    }

    #[test]
    fn refs_agree_with_their_pattern(text in near()) {
        agrees::<Ref>(&text)?;
    }

    #[test]
    fn ids_agree_with_their_patterns(text in near()) {
        agrees::<System>(&text)?;
        agrees::<RefType>(&text)?;
        agrees::<BridgeId>(&text)?;
        agrees::<ScopeId>(&text)?;
        agrees::<ScanId>(&text)?;
        agrees::<IdempotencyKey>(&text)?;
        agrees::<RequestId>(&text)?;
        agrees::<OpaqueId>(&text)?;
        agrees::<Name>(&text)?;
        agrees::<BranchName>(&text)?;
        agrees::<RepoPath>(&text)?;
        agrees::<CommitSha>(&text)?;
    }

    #[test]
    fn valid_ids_are_accepted(
        bridge in "[a-z0-9][a-z0-9-]{0,39}",
        scope in "[A-Za-z0-9:._/@#-]{1,200}",
        scan in "[A-Za-z0-9_-]{1,128}",
        ulid in "[A-Za-z0-9]{26}",
        sha in "[0-9a-fA-F]{7,64}",
    ) {
        agrees::<BridgeId>(&bridge)?;
        agrees::<ScopeId>(&scope)?;
        agrees::<ScanId>(&scan)?;
        agrees::<IdempotencyKey>(&format!("act_{ulid}"))?;
        agrees::<RequestId>(&format!("req_{ulid}"))?;
        agrees::<CommitSha>(&sha)?;
        let as_request = format!("req_{ulid}");
        let as_action = format!("act_{ulid}");
        prop_assert!(IdempotencyKey::try_from(as_request).is_err());
        prop_assert!(RequestId::try_from(as_action).is_err());
    }

    #[test]
    fn ids_past_their_length_are_refused(
        bridge in "[a-z0-9][a-z0-9-]{40,60}",
        scope in "[A-Za-z0-9:._/@#-]{201,220}",
        scan in "[A-Za-z0-9_-]{129,140}",
        short in "[A-Za-z0-9]{0,25}",
        long in "[A-Za-z0-9]{27,30}",
    ) {
        prop_assert!(BridgeId::try_from(bridge).is_err());
        prop_assert!(ScopeId::try_from(scope).is_err());
        prop_assert!(ScanId::try_from(scan).is_err());
        let (short, long) = (format!("act_{short}"), format!("act_{long}"));
        prop_assert!(IdempotencyKey::try_from(short).is_err());
        prop_assert!(IdempotencyKey::try_from(long).is_err());
    }

    #[test]
    fn loopback_urls_with_real_ports_are_accepted(
        host in prop_oneof!["127\\.0\\.0\\.1", "\\[::1\\]", "localhost"],
        port in 1u16..,
        path in r"(/[a-z0-9/_.\-?#\\%]{0,20})?",
    ) {
        agrees::<LoopbackUrl>(&format!("http://{host}:{port}{path}"))?;
        agrees::<LoopbackUrl>(&format!("http://{host}{path}"))?;
    }

    #[test]
    fn non_loopback_urls_are_refused(host in "[a-z]{1,10}\\.[a-z]{2,3}", port in 1u16..) {
        let text = format!("http://{host}:{port}");
        prop_assume!(host != "localhost");
        prop_assert!(LoopbackUrl::try_from(text.as_str()).is_err());
        agrees::<LoopbackUrl>(&text)?;
        let https = format!("https://127.0.0.1:{port}");
        prop_assert!(LoopbackUrl::try_from(https).is_err());
    }
}
