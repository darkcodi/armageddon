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
