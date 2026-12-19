use super::*;
use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page, SettingsWindow,
    tests::{click, live, rooted, until},
};
use armageddon_proto::local_api::{ApiError, wire::Response};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

const GET: &str = "agents.settings_get";
const PUT: &str = "agents.settings_put";

fn example() -> AgentSettings {
    let v: Value = serde_json::from_str(include_str!(
        "../../../../../fixtures/local_api/methods/agents.settings_get.json"
    ))
    .unwrap();
    serde_json::from_value(v["response"]["result"].clone()).unwrap()
}

fn edited(s: &AgentSettings, changes: &[(Field, &str)]) -> Result<AgentSettings, form::Problem> {
    let mut fields: HashMap<_, _> = form::fields(s).into_iter().collect();
    for &(key, value) in changes {
        fields.insert(key, value.into());
    }
    form::edited(s.clone(), |field| fields[&field].clone())
}

#[test]
fn every_role_and_every_micro_dollar_survive_an_unrelated_edit() {
    let mut s = example();
    assert_eq!(edited(&s, &[]).unwrap(), s);
    assert!(s.total.per_day_micros.is_none());
    for (i, r) in s.roles.iter_mut().enumerate() {
        assert!(r.per_run_micros.is_none() && r.per_day_micros.is_none());
        r.per_run_micros = Some(
            [
                10_000,
                10_001,
                123_456,
                110_010,
                12_345_678,
                90_000_001,
                100_000_000,
            ][i],
        );
        r.per_day_micros = Some(999_999_999);
    }
    s.total.per_day_micros = Some(1_000_000_000);
    s.roles.reverse();
    let changed = edited(&s, &[(AtOnce(Some(2)), "0")]).unwrap();
    s.roles[2].at_once = 0;
    assert_eq!(changed, s);
    let cleared = edited(&s, &[(Run(4), ""), (Day(Some(4)), ""), (Day(None), "")]).unwrap();
    assert!(cleared.roles[4].per_run_micros.is_none());
    assert!(cleared.roles[4].per_day_micros.is_none());
    assert!(cleared.total.per_day_micros.is_none());
}

#[test]
fn limits_and_incomplete_forms_never_turn_into_other_settings() {
    let s = example();
    let changed = edited(
        &s,
        &[
            (Model(1), "opus[1m]"),
            (Run(2), ".01"),
            (Day(Some(2)), "1000"),
            (AtOnce(None), "32"),
            (AtOnce(Some(0)), "16"),
        ],
    )
    .unwrap();
    assert!(form::supported(&changed));
    assert_eq!(changed.roles[2].per_run_micros, Some(10_000));
    assert_eq!(changed.roles[2].per_day_micros, Some(1_000_000_000));
    for (field, bad) in [
        (Model(2), "-bad"),
        (Model(0), ""),
        (AtOnce(None), "0"),
        (AtOnce(None), "33"),
        (AtOnce(Some(4)), "17"),
        (AtOnce(Some(4)), "-1"),
        (Day(None), "1000.000001"),
        (Day(Some(2)), "0.000001"),
        (Run(1), "1.0100001"),
        (Run(4), "100.01"),
        (Run(4), "."),
        (Run(4), "0"),
        (Run(4), "1e1"),
        (Run(4), "1,34"),
        (Run(4), "999999999999999999999999999999999999999999999"),
    ] {
        assert_eq!(edited(&s, &[(field, bad)]).unwrap_err().field, field);
    }
    let mut invalid = s.clone();
    invalid.roles.pop();
    assert!(!form::supported(&invalid));
    invalid.roles.push(invalid.roles[0].clone());
    assert!(!form::supported(&invalid));
    let day = edited(&s, &[(Day(Some(1)), "1")]).unwrap();
    assert!(form::warning(&day).unwrap().contains("Summarizer"));
    assert!(form::warning(&edited(&day, &[(Run(1), "1.000001")]).unwrap()).is_some());
    assert!(form::warning(&edited(&day, &[(Run(1), "1")]).unwrap()).is_none());
}

struct Open {
    _dir: tempfile::TempDir,
    daemon: FakeDaemon,
    store: Entity<Store>,
    view: Entity<SettingsWindow>,
    form: Entity<Agents>,
}

async fn open(
    cx: &mut TestAppContext,
    configure: impl FnOnce(&FakeDaemon),
) -> (Open, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let daemon = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    configure(&daemon);
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
    let (view, cx) = rooted(Page::Agents, cx);
    let form = view.read_with(cx, |v, _| v.agents.clone()).unwrap();
    until(&form, cx, |f| f.saved.is_some() || f.error.is_some()).await;
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            daemon,
            store,
            view,
            form,
        },
        cx,
    )
}

impl Open {
    fn edit(&self, field: Field, value: &str, cx: &mut VisualTestContext) {
        let input = self.form.read_with(cx, |f, _| f.inputs[&field].clone());
        cx.update(|window, cx| input.update(cx, |i, cx| i.set_value(value, window, cx)));
        cx.run_until_parked();
    }
    fn draft(&self, cx: &mut VisualTestContext) -> AgentSettings {
        self.form
            .read_with(cx, |f, cx| f.draft(cx).unwrap().unwrap())
    }
    fn puts(&self) -> Vec<Value> {
        self.daemon
            .received()
            .into_iter()
            .filter(|r| r.method == PUT)
            .map(|r| r.params["settings"].clone())
            .collect()
    }
    fn show(&self, page: Page, cx: &mut VisualTestContext) {
        cx.update(|window, cx| self.view.update(cx, |v, cx| v.show(page, window, cx)));
        cx.run_until_parked();
    }
}

fn save(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-s"
    } else {
        "ctrl-s"
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn opening_agents_reads_the_form_without_writing(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    assert!(cx.debug_bounds("agent-settings-page").is_some());
    assert_eq!(open.draft(cx), example());
    for (width, height) in [(1440., 900.), (1024., 680.), (800., 680.), (720., 600.)] {
        cx.simulate_resize(gpui::size(px(width), px(height)));
        cx.run_until_parked();
        let button = cx.debug_bounds("agent-settings-save").unwrap();
        assert!(button.right() <= px(width) && button.bottom() <= px(height));
        for selector in [
            "agent-role-0",
            "agent-role-1",
            "agent-role-2",
            "agent-role-3",
            "agent-role-4",
            "agent-role-5",
            "agent-role-6",
        ] {
            let row = cx.debug_bounds(selector).unwrap();
            assert!(row.left() >= px(super::super::SIDEBAR_WIDTH) && row.right() <= px(width));
        }
    }
    open.edit(Run(2), "0.000003", cx);
    save(cx);
    click(cx, "agent-settings-revert");
    assert_eq!(open.draft(cx), example());
    assert!(open.puts().is_empty());
}

#[gpui::test]
async fn a_removed_bridge_keeps_its_unsaved_permission(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    cx.simulate_resize(gpui::size(px(1440.), px(1400.)));
    cx.run_until_parked();
    let removed: BridgeId = "confluence".parse().unwrap();
    assert_eq!(
        open.store.read_with(cx, |s, _| s.bridges()[4].id.clone()),
        removed
    );
    click(cx, "agent-ask-4");
    for line in open.daemon.goldens().pushes("bridges") {
        open.daemon.send(&line).unwrap();
    }
    until(&open.store, cx, |s| {
        !s.bridges().iter().any(|b| b.id == removed)
    })
    .await;
    assert_eq!(open.draft(cx).investigator_ask, [removed]);
    assert!(open.puts().is_empty());
}

#[gpui::test]
async fn one_explicit_save_includes_hidden_ids_and_all_edits(cx: &mut TestAppContext) {
    let mut loaded = example();
    loaded.investigator_ask.push("absent".parse().unwrap());
    loaded.roles[5].per_day_micros = Some(797_654_321);
    let (open, cx) = open(cx, |d| {
        d.answer_with(GET, Response::ok(0, &loaded).unwrap());
        d.handle(PUT, |r| {
            let mut settings = r.params["settings"].clone();
            settings["revision"] = json!(5);
            Some((Response::ok(r.id, &settings).ok()?, vec![]))
        });
    })
    .await;
    cx.simulate_resize(gpui::size(px(1440.), px(1400.)));
    cx.run_until_parked();
    open.edit(Model(6), "sonnet", cx);
    open.edit(AtOnce(None), "8", cx);
    open.edit(Run(1), "0.124567", cx);
    click(cx, "agent-ask-0");
    loaded
        .investigator_ask
        .push(open.store.read_with(cx, |s, _| s.bridges()[0].id.clone()));
    loaded.investigator_ask.sort();
    loaded.roles[6].model = "sonnet".parse().unwrap();
    loaded.total.at_once = 8;
    loaded.roles[1].per_run_micros = Some(124_567);
    assert_eq!(open.draft(cx), loaded);
    open.show(Page::General, cx);
    open.show(Page::Agents, cx);
    assert!(open.puts().is_empty());
    save(cx);
    save(cx);
    assert!(open.daemon.wait_for(PUT, 1));
    until(&open.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(open.puts(), [json!(loaded)]);
    loaded.revision = 5;
    assert_eq!(open.draft(cx), loaded);
}

#[gpui::test]
async fn failures_and_conflicts_keep_edits_until_explicit_reload(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |_| {}).await;
    open.edit(AtOnce(None), "12", cx);
    let draft = open.draft(cx);
    for code in [ApiErrorCode::InvalidParams, ApiErrorCode::Conflict] {
        open.daemon
            .answer_with(PUT, Response::error(0, ApiError::new(code, "refused")));
        save(cx);
        until(&open.form, cx, |f| f.pending == Pending::Idle).await;
        assert_eq!(open.draft(cx), draft);
    }
    assert!(open.form.read_with(cx, |f, _| f.conflict));
    save(cx);
    assert_eq!(open.puts().len(), 2);
    let mut latest = example();
    latest.revision = 8;
    open.daemon
        .answer_with(GET, Response::ok(0, &latest).unwrap());
    click(cx, "agent-settings-revert");
    until(&open.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(open.draft(cx), latest);
}

#[gpui::test]
async fn a_disconnected_save_is_never_replayed_on_reconnect(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |d| d.silence(PUT)).await;
    open.edit(AtOnce(None), "8", cx);
    let draft = open.draft(cx);
    save(cx);
    assert!(open.daemon.wait_for(PUT, 1));
    save(cx);
    open.daemon.hang_up();
    until(&open.form, cx, |f| f.pending == Pending::Idle).await;
    assert_eq!(open.draft(cx), draft);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    until(&open.store, cx, |s| s.client().live()).await;
    assert_eq!(open.draft(cx), draft);
    assert_eq!(open.puts().len(), 1);
}

#[gpui::test]
async fn read_only_connections_cannot_save(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |d| {
        d.set_hello(
            Response::ok(
                0,
                &json!({"daemon_version":"test","api_version":1,"capabilities":["read","operate"]}),
            )
            .unwrap(),
        )
    })
    .await;
    assert_eq!(open.draft(cx), example());
    open.edit(AtOnce(None), "8", cx);
    save(cx);
    assert!(open.puts().is_empty());
}

#[gpui::test]
async fn unfamiliar_roles_are_never_replaced_by_defaults(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |d| {
        let mut s = json!(example());
        s["roles"][0]["role"] = json!("another");
        d.answer_with(GET, Response::ok(0, &s).unwrap());
    })
    .await;
    assert!(open.form.read_with(cx, |f, _| f.saved.is_none()));
    save(cx);
    assert!(open.puts().is_empty());
}

#[test]
fn triage_timing_validation_and_empty_fast_lane() {
    use armageddon_proto::local_api::agents::settings::{
        MAX_TRIAGE_COOLDOWN_SECS, MAX_TRIAGE_DEBOUNCE_SECS, MIN_TRIAGE_DEBOUNCE_SECS,
    };

    let s = example();
    let changed = edited(
        &s,
        &[
            (TriageDebounce, &MIN_TRIAGE_DEBOUNCE_SECS.to_string()),
            (TriageCooldown, "0"),
            (TriageFastLaneCooldown, ""),
        ],
    )
    .unwrap();
    assert!(form::supported(&changed));
    assert_eq!(
        changed.triage_timing.debounce_seconds,
        MIN_TRIAGE_DEBOUNCE_SECS
    );
    assert_eq!(changed.triage_timing.cooldown_seconds, 0);
    assert_eq!(changed.triage_timing.fast_lane_cooldown_seconds, None);

    let max_ok = edited(
        &s,
        &[
            (TriageDebounce, &MAX_TRIAGE_DEBOUNCE_SECS.to_string()),
            (TriageCooldown, &MAX_TRIAGE_COOLDOWN_SECS.to_string()),
            (
                TriageFastLaneCooldown,
                &MAX_TRIAGE_COOLDOWN_SECS.to_string(),
            ),
        ],
    )
    .unwrap();
    assert!(form::supported(&max_ok));
    assert_eq!(
        max_ok.triage_timing.fast_lane_cooldown_seconds,
        Some(MAX_TRIAGE_COOLDOWN_SECS)
    );

    let over_debounce = (MAX_TRIAGE_DEBOUNCE_SECS + 1).to_string();
    let over_cooldown = (MAX_TRIAGE_COOLDOWN_SECS + 1).to_string();
    for (field, bad) in [
        (TriageDebounce, ""),
        (TriageDebounce, "0"),
        (TriageDebounce, "-1"),
        (TriageDebounce, over_debounce.as_str()),
        (TriageDebounce, "10.5"),
        (TriageCooldown, ""),
        (TriageCooldown, "-1"),
        (TriageCooldown, over_cooldown.as_str()),
        (TriageFastLaneCooldown, "-1"),
        (TriageFastLaneCooldown, over_cooldown.as_str()),
        (TriageFastLaneCooldown, "abc"),
    ] {
        assert_eq!(
            edited(&s, &[(field, bad)]).unwrap_err().field,
            field,
            "expected {field:?} to reject {bad:?}"
        );
    }
}

#[gpui::test]
async fn triage_timing_dirty_revert_and_save_null_fast_lane(cx: &mut TestAppContext) {
    let mut loaded = example();
    loaded.triage_timing.debounce_seconds = 20;
    loaded.triage_timing.cooldown_seconds = 300;
    loaded.triage_timing.fast_lane_cooldown_seconds = Some(30);
    let next_rev = loaded.revision + 1;
    let (open, cx) = open(cx, |d| {
        d.answer_with(GET, Response::ok(0, &loaded).unwrap());
        d.handle(PUT, move |r| {
            let mut settings = r.params["settings"].clone();
            settings["revision"] = json!(next_rev);
            Some((Response::ok(r.id, &settings).ok()?, vec![]))
        });
    })
    .await;

    assert!(!open.form.read_with(cx, |f, cx| f.dirty(cx)));

    // Edit and revert restores original values cleanly.
    open.edit(TriageDebounce, "45", cx);
    assert!(open.form.read_with(cx, |f, cx| f.dirty(cx)));
    click(cx, "agent-settings-revert");
    assert!(!open.form.read_with(cx, |f, cx| f.dirty(cx)));
    assert_eq!(open.draft(cx).triage_timing, loaded.triage_timing);

    // Edit all three including clearing fast lane cooldown to None -> saves null on wire.
    open.edit(TriageDebounce, "15", cx);
    open.edit(TriageCooldown, "120", cx);
    open.edit(TriageFastLaneCooldown, "", cx);
    assert!(open.form.read_with(cx, |f, cx| f.dirty(cx)));
    save(cx);
    assert!(open.daemon.wait_for(PUT, 1));
    until(&open.form, cx, |f| f.pending == Pending::Idle).await;

    let puts = open.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(puts[0]["triage_timing"]["debounce_seconds"], json!(15));
    assert_eq!(puts[0]["triage_timing"]["cooldown_seconds"], json!(120));
    assert!(
        puts[0]["triage_timing"]
            .get("fast_lane_cooldown_seconds")
            .is_some_and(Value::is_null),
        "fast_lane_cooldown_seconds must serialize explicitly as null when off"
    );
    assert!(!open.form.read_with(cx, |f, cx| f.dirty(cx)));
    assert_eq!(
        open.draft(cx).triage_timing.fast_lane_cooldown_seconds,
        None
    );
}
