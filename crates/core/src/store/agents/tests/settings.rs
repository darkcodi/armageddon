use super::*;
use armageddon_proto::local_api::agents::settings::{AgentSettings, PutAgentSettings};

fn register(store: &mut Store, name: &str) -> BridgeId {
    let id: BridgeId = name.parse().unwrap();
    store
        .insert_bridge(&Registration {
            id: id.clone(),
            name: name.into(),
            created_at: t("08:00"),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
        })
        .unwrap();
    id
}

fn put(store: &mut Store, settings: AgentSettings) -> Result<AgentSettings, AgentsError> {
    store.put_agent_settings(&PutAgentSettings { settings })
}

#[test]
fn defaults_match_the_fixture_and_two_forms_cannot_both_win() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut store = Store::open(&path).unwrap();
    let mut second = Store::open(&path).unwrap();
    let slack = register(&mut store, "slack");
    let jira = register(&mut store, "jira");
    let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/local_api/methods/agents.settings_get.json"
    )))
    .unwrap();
    let mut defaults: AgentSettings =
        serde_json::from_value(fixture["response"]["result"].clone()).unwrap();
    defaults.revision = 0;
    let stale = second.agent_settings().unwrap();
    assert_eq!(stale, defaults);
    let mut s = defaults;
    s.roles[1].at_once = 0;
    s.roles[2].model = "sonnet".parse().unwrap();
    s.roles[3].per_run_micros = Some(500_000);
    s.total.at_once = 4;
    s.total.per_day_micros = Some(900_000);
    s.investigator_ask = vec![jira, slack];
    let mut reversed = s.clone();
    reversed.roles.reverse();
    reversed.investigator_ask.reverse();
    s.revision = 1;
    assert_eq!(put(&mut store, reversed).unwrap(), s);
    assert!(matches!(
        put(&mut second, stale),
        Err(AgentsError::Conflict(_))
    ));
    drop(store);
    drop(second);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.agent_settings().unwrap(), s);
    let mut bad = s.clone();
    bad.total.at_once = 0;
    assert!(matches!(
        put(&mut store, bad),
        Err(AgentsError::Invalid { .. })
    ));
    assert_eq!(store.agent_settings().unwrap(), s);
    s.investigator_ask.clear();
    let saved = put(&mut store, s.clone()).unwrap();
    assert!(saved.investigator_ask.is_empty());
    assert_eq!(saved.revision, 2);
    assert_eq!(put(&mut store, saved).unwrap().revision, 3);
}

#[test]
fn removal_in_either_order_never_transfers_an_override_to_a_new_registration() {
    let mut store = Store::open_in_memory().unwrap();
    let jira = register(&mut store, "jira");
    let slack = register(&mut store, "slack");
    let mut s = store.agent_settings().unwrap();
    s.investigator_ask = vec![jira.clone(), slack.clone()];
    let saved = put(&mut store, s).unwrap();
    store.set_bridge_enabled(&jira, false, j("09:00")).unwrap();
    assert_eq!(store.agent_settings().unwrap(), saved);
    for name in ["other", "jira"] {
        if name == "jira" {
            store.mark_bridge_removing(&jira).unwrap();
        }
        let mut bad = saved.clone();
        bad.investigator_ask = vec![slack.clone(), name.parse().unwrap()];
        bad.total.at_once = 2;
        assert!(matches!(
            put(&mut store, bad),
            Err(AgentsError::Conflict(_))
        ));
        assert_eq!(store.agent_settings().unwrap(), saved);
    }
    store.forget_bridge(&jira, j("10:00")).unwrap();
    register(&mut store, "jira");
    let after = store.agent_settings().unwrap();
    assert_eq!(after.revision, saved.revision + 1);
    assert_eq!(after.investigator_ask, [slack]);
    assert!(matches!(
        put(&mut store, saved),
        Err(AgentsError::Conflict(_))
    ));
    // The stale form was the first to request Ask on a formerly defaulted bridge.
    store.forget_bridge(&jira, j("10:01")).unwrap();
    register(&mut store, "jira");
    let mut stale = after;
    stale.investigator_ask.push(jira);
    assert!(matches!(
        put(&mut store, stale),
        Err(AgentsError::Conflict(_))
    ));
}

#[test]
fn a_revision_cannot_wrap_and_corrupt_settings_are_not_defaults() {
    let mut store = Store::open_in_memory().unwrap();
    store
        .conn
        .execute("UPDATE agent_settings SET revision = 4294967295", [])
        .unwrap();
    let saved = store.agent_settings().unwrap();
    assert!(matches!(
        put(&mut store, saved.clone()),
        Err(AgentsError::Conflict(_))
    ));
    assert_eq!(store.agent_settings().unwrap(), saved);
    store
        .conn
        .execute("UPDATE agent_settings SET limits = '{}'", [])
        .unwrap();
    assert!(store.agent_settings().is_err());
}

#[test]
fn an_exhausted_revision_cannot_block_removal_or_reapply_a_stale_override() {
    let mut store = Store::open_in_memory().unwrap();
    let jira = register(&mut store, "jira");
    store
        .conn
        .execute("UPDATE agent_settings SET revision = 4294967294", [])
        .unwrap();
    let mut form = store.agent_settings().unwrap();
    form.investigator_ask.push(jira.clone());
    let stale = put(&mut store, form).unwrap();
    assert_eq!(stale.revision, u32::MAX);
    store.forget_bridge(&jira, j("10:00")).unwrap();
    register(&mut store, "jira");
    let after = store.agent_settings().unwrap();
    assert_eq!(after.revision, u32::MAX);
    assert!(after.investigator_ask.is_empty());
    assert!(matches!(
        put(&mut store, stale),
        Err(AgentsError::Conflict(_))
    ));
}
