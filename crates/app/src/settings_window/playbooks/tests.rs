use super::*;
use armageddon_proto::local_api::playbooks::{
    MAX_OPEN_PER_SUBJECT, MAX_PLAYBOOK_NAME_CHARS, MAX_PLAYBOOK_PROMPT_CHARS, MAX_RUNS_PER_HOUR,
    PlaybookAutonomy, PlaybookBudget, builtin_presets,
};

#[test]
fn form_validation_matches_proto_bounds_and_supports_autonomy_and_optional_model() {
    let valid = DraftValues {
        name: "Track my commitments".into(),
        prompt: "When I promise to follow up, propose adding a promise.".into(),
        autonomy: PlaybookAutonomy::ProposeOnly,
        model: String::new(),
        max_runs_per_hour: "3".into(),
        max_open_per_subject: "1".into(),
        per_run_dollars: String::new(),
        enabled: true,
        preset: Some("commitments".into()),
    };
    let req = form::to_create(&valid).unwrap();
    assert_eq!(req.autonomy, PlaybookAutonomy::ProposeOnly);
    assert!(req.model.is_none());
    assert_eq!(req.budget, PlaybookBudget::default());

    let mut maxed = valid.clone();
    maxed.autonomy = PlaybookAutonomy::AutonomousWriteSubagents;
    maxed.model = "opus".into();
    maxed.per_run_dollars = "1.50".into();
    maxed.max_runs_per_hour = MAX_RUNS_PER_HOUR.to_string();
    maxed.max_open_per_subject = MAX_OPEN_PER_SUBJECT.to_string();
    let req = form::to_create(&maxed).unwrap();
    assert_eq!(req.autonomy, PlaybookAutonomy::AutonomousWriteSubagents);
    assert_eq!(req.model.unwrap().as_str(), "opus");
    assert_eq!(req.budget.per_run_micros, Some(1_500_000));
    assert_eq!(
        form::budget_summary(&req.budget),
        format!("{MAX_RUNS_PER_HOUR}/hr · {MAX_OPEN_PER_SUBJECT} open · $1.50/run")
    );

    type BadCase = (&'static str, fn(&mut DraftValues), Field);
    let bad_cases: [BadCase; 8] = [
        ("blank name", |v| v.name = "   ".into(), Field::Name),
        (
            "overlong name",
            |v| v.name = "x".repeat(MAX_PLAYBOOK_NAME_CHARS + 1),
            Field::Name,
        ),
        ("blank prompt", |v| v.prompt = "   ".into(), Field::Prompt),
        (
            "overlong prompt",
            |v| v.prompt = "p".repeat(MAX_PLAYBOOK_PROMPT_CHARS + 1),
            Field::Prompt,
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

    for preset in builtin_presets() {
        let draft = DraftValues::from_preset(&preset);
        assert!(form::to_create(&draft).is_ok(), "{}", preset.slug);
    }
}

#[gpui::test]
async fn selecting_permissions_stages_a_draft_without_replacing_it_or_writing(
    cx: &mut gpui::TestAppContext,
) {
    use crate::api::fake::FakeDaemon;
    use crate::settings_window::{
        Page,
        tests::{click, live, rooted, until},
    };
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
    let (view, cx) = rooted(Page::Playbooks, cx);
    let page = view.read_with(cx, |v, _| v.playbooks.clone()).unwrap();
    until(&page, cx, |p| p.list.is_some() || p.error.is_some()).await;
    cx.simulate_resize(gpui::size(px(1440.), px(1200.)));
    cx.run_until_parked();
    let row = cx.debug_bounds("playbook-row-0").unwrap();
    let editor = cx.debug_bounds("playbook-editor").unwrap();
    assert!(row.right() < editor.left());
    let initial = page.read_with(cx, |p, cx| {
        assert!(!p.has_edits(cx));
        p.editor.as_ref().unwrap().editing.clone()
    });
    // An automatically selected saved playbook must not suppress refreshes.
    cx.update(|window, cx| {
        page.update(cx, |p, cx| {
            p.open(window, cx);
            assert!(p.pending == Pending::Loading);
        })
    });
    until(&page, cx, |p| p.pending == Pending::Idle).await;
    cx.run_until_parked();
    click(cx, "playbook-permission-2");
    click(cx, "playbook-new");
    cx.update(|window, cx| {
        page.update(cx, |p, cx| {
            p.open(window, cx);
            assert!(p.pending == Pending::Idle);
        })
    });
    page.read_with(cx, |p, cx| {
        assert!(p.has_edits(cx));
        let edit = p.editor.as_ref().unwrap();
        assert_eq!(edit.autonomy, PlaybookAutonomy::AutonomousWriteSubagents);
        assert_eq!(edit.editing, initial);
    });
    click(cx, "playbook-cancel");
    assert!(
        !fake
            .received()
            .iter()
            .any(|r| r.method.starts_with("playbooks.") && r.method != "playbooks.list")
    );
}
