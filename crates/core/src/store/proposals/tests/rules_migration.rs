//! V49: the rules' and memories' tables upgrade cleanly from V48.
use super::*;
use armageddon_proto::local_api::rules::{AddMemory, AddRule, RuleBook};

#[test]
fn v48_upgrades_with_the_rules_and_memories() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rules.db");
    {
        let mut c = rusqlite::Connection::open(&path).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        crate::store::migrate(&mut c, 48).unwrap();
    }
    let copy = dir.path().join("copy.db");
    std::fs::copy(&path, &copy).unwrap();
    let mut s = Store::open(&copy).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    assert_eq!(s.rules_book().unwrap(), RuleBook::default());
    let now = jiff::Timestamp::UNIX_EPOCH;
    let does =
        serde_json::from_value(serde_json::json!({"does": "guide", "kind": "message.reply"}))
            .unwrap();
    s.add_rule(
        &AddRule {
            name: "Keep Slack replies under three sentences".to_owned(),
            does,
            enabled: true,
        },
        now,
    )
    .unwrap();
    s.add_memory(
        &AddMemory {
            text: "The release train leaves on Thursdays".to_owned(),
        },
        now,
    )
    .unwrap();
    for table in ["rules", "rule_versions", "memories", "memory_versions"] {
        assert_eq!(count(&s, table), 1, "{table}");
    }
}
