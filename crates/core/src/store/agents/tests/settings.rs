use super::*;
use armageddon_proto::local_api::agents::settings::{
    AgentSettings, PutAgentSettings, TriageTiming,
};

fn put(store: &mut Store, settings: AgentSettings) -> Result<AgentSettings, AgentsError> {
    store.put_agent_settings(&PutAgentSettings { settings })
}

#[test]
fn defaults_and_optimistic_concurrency() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.db");
    let mut store = Store::open(&path).unwrap();
    let mut second = Store::open(&path).unwrap();

    let stale = second.agent_settings().unwrap();
    assert_eq!(stale.revision, 0);
    let mut s = stale.clone();
    s.categorizer.model = "haiku".parse().unwrap();
    s.categorizer.timing = TriageTiming {
        debounce_seconds: 45,
        cooldown_seconds: 900,
        fast_lane_cooldown_seconds: None,
    };
    s.categorizer.notes = "Ignore automated CI noise.".into();
    s.lead.default_model = "sonnet".parse().unwrap();
    s.lead.per_run_micros = Some(500_000);
    s.subagent.at_once = 3;
    s.subagent.per_day_micros = Some(2_000_000);
    s.total.at_once = 4;
    s.total.per_day_micros = Some(5_000_000);

    let saved = put(&mut store, s.clone()).unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.categorizer, s.categorizer);
    assert_eq!(saved.lead, s.lead);
    assert_eq!(saved.subagent, s.subagent);
    assert_eq!(saved.total, s.total);
    assert!(matches!(
        put(&mut second, stale),
        Err(AgentsError::Conflict(_))
    ));
    drop(store);
    drop(second);

    let mut reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.agent_settings().unwrap(), saved);

    let mut bad = saved.clone();
    bad.total.at_once = 0;
    assert!(matches!(
        put(&mut reopened, bad),
        Err(AgentsError::Invalid { .. })
    ));
    assert_eq!(reopened.agent_settings().unwrap(), saved);
}

#[test]
fn revision_cannot_wrap() {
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
}
