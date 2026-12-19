use super::*;
use crate::api::fake::FakeDaemon;
use crate::settings_window::{
    Page, SettingsWindow,
    tests::{click, live, rooted, until},
};
use armageddon_proto::local_api::playbooks::{
    MAX_OPEN_PER_SUBJECT, MAX_PLAYBOOK_DO_CHARS, MAX_PLAYBOOK_NAME_CHARS, MAX_PLAYBOOK_WHEN_CHARS,
    MAX_RUNS_PER_HOUR, PlaybookBudget, builtin_presets,
};
use armageddon_proto::local_api::wire::Response;
use gpui::{TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};

const LIST: &str = "playbooks.list";
const CREATE: &str = "playbooks.create";
const UPDATE: &str = "playbooks.update";
const DELETE: &str = "playbooks.delete";

#[test]
fn form_validation_matches_proto_bounds_and_allows_triage_only() {
    // Empty Do is allowed (triage-only rule).
    let valid = DraftValues {
        name: "Track my commitments".into(),
        when: "I promise to follow up".into(),
        do_instructions: String::new(),
        model: "haiku".into(),
        max_runs_per_hour: "3".into(),
        max_open_per_subject: "1".into(),
        per_run_dollars: String::new(),
        enabled: true,
        preset: Some("commitments".into()),
    };
    let req = form::to_create(&valid).unwrap();
    assert!(req.do_instructions.is_empty());
    assert_eq!(req.budget, PlaybookBudget::default());

    // Valid optional per-run dollar cap and max bounds.
    let mut maxed = valid.clone();
    maxed.per_run_dollars = "1.50".into();
    maxed.max_runs_per_hour = MAX_RUNS_PER_HOUR.to_string();
    maxed.max_open_per_subject = MAX_OPEN_PER_SUBJECT.to_string();
    let req = form::to_create(&maxed).unwrap();
    assert_eq!(req.budget.per_run_micros, Some(1_500_000));
    assert_eq!(
        form::budget_summary(&req.budget),
        format!("{MAX_RUNS_PER_HOUR}/hr · {MAX_OPEN_PER_SUBJECT} open · $1.50/run")
    );

    // Invalid fields report exact FormProblem::field.
    type BadCase = (&'static str, fn(&mut DraftValues), Field);
    let bad_cases: [BadCase; 9] = [
        ("blank name", |v| v.name = "   ".into(), Field::Name),
        (
            "overlong name",
            |v| v.name = "x".repeat(MAX_PLAYBOOK_NAME_CHARS + 1),
            Field::Name,
        ),
        ("blank when", |v| v.when = "".into(), Field::When),
        (
            "overlong when",
            |v| v.when = "w".repeat(MAX_PLAYBOOK_WHEN_CHARS + 1),
            Field::When,
        ),
        (
            "overlong do",
            |v| v.do_instructions = "d".repeat(MAX_PLAYBOOK_DO_CHARS + 1),
            Field::Do,
        ),
        ("bad model", |v| v.model = "-invalid".into(), Field::Model),
        (
            "zero runs/hr",
            |v| v.max_runs_per_hour = "0".into(),
            Field::MaxRunsPerHour,
        ),
        (
            "zero open/subject",
            |v| v.max_open_per_subject = "0".into(),
            Field::MaxOpenPerSubject,
        ),
        (
            "sub-cent cap",
            |v| v.per_run_dollars = "0.001".into(),
            Field::PerRunDollars,
        ),
    ];
    for (label, mutate, expected_field) in bad_cases {
        let mut draft = valid.clone();
        mutate(&mut draft);
        let err = form::to_create(&draft).expect_err(label);
        assert_eq!(err.field, expected_field, "{label}");
    }

    // All built-in presets produce valid CreatePlaybook requests.
    for preset in builtin_presets() {
        let draft = DraftValues::from_preset(&preset);
        assert!(form::to_create(&draft).is_ok(), "{}", preset.slug);
    }
}

struct Open {
    _dir: tempfile::TempDir,
    daemon: FakeDaemon,
    _store: Entity<Store>,
    _view: Entity<SettingsWindow>,
    page: Entity<Playbooks>,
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
    let (view, cx) = rooted(Page::Playbooks, cx);
    cx.simulate_resize(size(px(1440.), px(1400.)));
    let page = view.read_with(cx, |v, _| v.playbooks.clone()).unwrap();
    until(&page, cx, |p| p.list.is_some() || p.error.is_some()).await;
    cx.run_until_parked();
    (
        Open {
            _dir: dir,
            daemon,
            _store: store,
            _view: view,
            page,
        },
        cx,
    )
}

impl Open {
    fn calls(&self, method: &str) -> Vec<Value> {
        self.daemon
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .map(|r| r.params)
            .collect()
    }
}

#[gpui::test]
async fn preset_prefills_editor_and_creates_updates_and_deletes_playbooks(cx: &mut TestAppContext) {
    let (open, cx) = open(cx, |d| {
        d.handle(CREATE, |req| {
            let mut pb = req.params.clone();
            pb["id"] = json!("pb_01JFW00000000000000COMMIT1");
            pb["created_at"] = json!("2026-12-15T11:24:00Z");
            pb["updated_at"] = json!("2026-12-15T11:24:00Z");
            Some((Response::ok(req.id, &pb).ok()?, vec![]))
        });
        d.handle(UPDATE, |req| {
            let mut pb = req.params.clone();
            pb["created_at"] = json!("2026-12-15T09:00:00Z");
            pb["updated_at"] = json!("2026-12-15T11:25:00Z");
            Some((Response::ok(req.id, &pb).ok()?, vec![]))
        });
    })
    .await;

    assert!(cx.debug_bounds("playbooks-settings-page").is_some());
    assert!(cx.debug_bounds("playbook-row-0").is_some());
    assert!(cx.debug_bounds("playbook-preset-0").is_some());

    // 1. Use preset pre-fills editor and Save sends playbooks.create.
    click(cx, "playbook-use-preset-0");
    assert!(cx.debug_bounds("playbook-editor").is_some());
    let name_val = open.page.read_with(cx, |p, cx| {
        p.editor.as_ref().unwrap().name.read(cx).value().to_string()
    });
    assert_eq!(name_val, "Track my commitments");

    click(cx, "playbook-save");
    assert!(open.daemon.wait_for(CREATE, 1));
    until(&open.page, cx, |p| p.pending == Pending::Idle).await;
    let created = open.calls(CREATE);
    assert_eq!(created[0]["name"], json!("Track my commitments"));
    assert_eq!(created[0]["preset"], json!("commitments"));

    // 2. Edit existing playbook sends playbooks.update.
    click(cx, "playbook-edit-0");
    assert!(cx.debug_bounds("playbook-editor").is_some());
    let name_input = open
        .page
        .read_with(cx, |p, _| p.editor.as_ref().unwrap().name.clone());
    cx.update(|window, cx| {
        name_input.update(cx, |i, cx| i.set_value("Reply drafting v2", window, cx))
    });
    cx.run_until_parked();
    click(cx, "playbook-save");
    assert!(open.daemon.wait_for(UPDATE, 1));
    until(&open.page, cx, |p| p.pending == Pending::Idle).await;
    let updated = open.calls(UPDATE);
    assert_eq!(updated[0]["name"], json!("Reply drafting v2"));
    assert_eq!(updated[0]["id"], json!("pb_01JFW000000000000000REPLY1"));

    // 3. Delete sends playbooks.delete.
    click(cx, "playbook-delete-0");
    assert!(open.daemon.wait_for(DELETE, 1));
    until(&open.page, cx, |p| p.pending == Pending::Idle).await;
    let deleted = open.calls(DELETE);
    assert_eq!(deleted[0]["id"], json!("pb_01JFW000000000000000REPLY1"));
    assert!(open.calls(LIST).len() >= 2);
}
