use super::*;
use armageddon_proto::local_api::agents::settings::{
    CategorizerSettings, LeadSettings, MAX_CATEGORIZER_NOTES_CHARS, SubagentSettings,
    TotalSettings, TriageTiming,
};

fn example() -> AgentSettings {
    AgentSettings {
        revision: 1,
        categorizer: CategorizerSettings {
            model: "sonnet".parse().unwrap(),
            timing: TriageTiming::default(),
            notes: "Group payment incidents together.".into(),
        },
        lead: LeadSettings {
            default_model: "opus".parse().unwrap(),
            per_run_micros: Some(500_000),
            per_day_micros: Some(5_000_000),
        },
        subagent: SubagentSettings {
            default_model: "sonnet".parse().unwrap(),
            at_once: 4,
            per_run_micros: Some(250_000),
            per_day_micros: Some(4_000_000),
        },
        total: TotalSettings {
            at_once: 8,
            per_day_micros: Some(10_000_000),
        },
    }
}

fn edited(
    s: &AgentSettings,
    changes: &[(Field, &str)],
    notes: &str,
) -> Result<AgentSettings, form::Problem> {
    let mut fields: HashMap<_, _> = form::fields(s).into_iter().collect();
    for &(key, value) in changes {
        fields.insert(key, value.into());
    }
    form::edited(s.clone(), |field| fields[&field].clone(), notes.into())
}

#[test]
fn round_trip_preserves_models_timing_notes_and_micro_dollars() {
    let s = example();
    assert_eq!(edited(&s, &[], &s.categorizer.notes).unwrap(), s);
    let updated = edited(
        &s,
        &[
            (CategorizerModel, "haiku"),
            (TriageDebounce, "45"),
            (TriageFastLaneCooldown, ""),
            (LeadRun, "1.25"),
            (SubagentAtOnce, "0"),
            (TotalDay, ""),
        ],
        "Prefer merging follow-up alerts.",
    )
    .unwrap();
    assert_eq!(updated.categorizer.model.as_str(), "haiku");
    assert_eq!(updated.categorizer.timing.debounce_seconds, 45);
    assert_eq!(updated.categorizer.timing.fast_lane_cooldown_seconds, None);
    assert_eq!(
        updated.categorizer.notes,
        "Prefer merging follow-up alerts."
    );
    assert_eq!(updated.lead.per_run_micros, Some(1_250_000));
    assert_eq!(updated.subagent.at_once, 0);
    assert_eq!(updated.total.per_day_micros, None);
    assert!(form::supported(&updated));
}

#[test]
fn validation_rejects_bad_limits_and_reports_warnings() {
    let s = example();
    for (field, bad) in [
        (CategorizerModel, "-bad"),
        (TriageDebounce, "0"),
        (TriageCooldown, "9999"),
        (LeadModel, ""),
        (SubagentAtOnce, "17"),
        (TotalAtOnce, "0"),
        (TotalAtOnce, "33"),
        (LeadRun, "100.01"),
        (TotalDay, "1000.000001"),
    ] {
        assert_eq!(
            edited(&s, &[(field, bad)], &s.categorizer.notes)
                .unwrap_err()
                .field,
            Some(field)
        );
    }

    let overlong_notes = "x".repeat(MAX_CATEGORIZER_NOTES_CHARS + 1);
    assert_eq!(edited(&s, &[], &overlong_notes).unwrap_err().field, None);

    let warn = edited(&s, &[(LeadDay, "1"), (LeadRun, "2")], &s.categorizer.notes).unwrap();
    assert!(form::warning(&warn).unwrap().contains("Workstream Lead"));
}
