//! `approve_group`: all or nothing.

use armageddon_proto::local_api::proposals::ApproveGroup;
use armageddon_proto::local_api::{ApiErrorCode, ProposalConflict, StateName};

use super::*;
use crate::effects::Effect;

fn fifty(store: &mut Store) -> Vec<Approve> {
    let ws = default_ws(store);
    (0..50)
        .map(|n| {
            let mut params = dev(&previews()[0], &format!("group-{n}"));
            params.workstream = Target::Existing { id: ws.clone() };
            let id = store
                .propose(&params, &Author::Dev, &Accept, t("11:18"))
                .unwrap()
                .0
                .proposal;
            approve_params(store, &id)
        })
        .collect()
}

#[test]
fn a_group_is_approved_whole_in_the_order_given() {
    let mut store = world();
    let items = fifty(&mut store);
    let approved = store
        .approve_group(
            &ApproveGroup {
                items: items.clone(),
            },
            t("11:24"),
        )
        .unwrap();
    assert_eq!(approved.answer.rows.len(), 50);
    assert_eq!(approved.effects.len(), 50);
    for ((item, row), effect) in items
        .iter()
        .zip(&approved.answer.rows)
        .zip(&approved.effects)
    {
        assert_eq!(row.id, item.id);
        assert_eq!(row.state.name(), StateName::Sending);
        let Effect::Post { key, .. } = effect else {
            panic!("no Post")
        };
        let armageddon_proto::local_api::ProposalState::Sending { approval, .. } = &row.state
        else {
            panic!("unexpected")
        };
        assert_eq!(*key, approval.idempotency_key);
    }
    assert_eq!(count(&store, "approvals"), 50);
    assert_eq!(count(&store, "activity"), 50);
}

#[test]
fn one_that_differs_approves_none_and_every_one_that_differs_is_listed() {
    let mut store = world();
    let mut items = fifty(&mut store);
    items[17].revision = 2;
    items[34].payload_hash = PayloadHash::of("x", &json!({}), &Default::default()).unwrap();
    let before = dump(&store);
    let error = refused(store.approve_group(
        &ApproveGroup {
            items: items.clone(),
        },
        t("11:24"),
    ));
    assert_eq!(error.code, ApiErrorCode::Conflict);
    let listed: Vec<&ProposalId> = error.details.conflicts.iter().map(|c| &c.id).collect();
    assert_eq!(listed, [&items[17].id, &items[34].id]);
    for conflict in &error.details.conflicts {
        assert_eq!(
            *conflict,
            ProposalConflict {
                id: conflict.id.clone(),
                revision: Some(1),
                state: StateName::Pending
            }
        );
    }
    assert_eq!(dump(&store), before, "nothing is approved");
}

#[test]
fn a_duplicate_too_many_a_suggestion_or_an_unknown_id_is_refused() {
    let mut store = world();
    let items = fifty(&mut store);
    let before = dump(&store);
    let mut twice = items[..3].to_vec();
    twice.push(items[1].clone());
    assert_invalid_at(
        store.approve_group(&ApproveGroup { items: twice }, t("11:24")),
        "items",
    );
    let mut over = items.clone();
    over.push(Approve {
        id: suggestion(&mut store, 1),
        ..items[0].clone()
    });
    let before_over = dump(&store);
    assert_invalid_at(
        store.approve_group(
            &ApproveGroup {
                items: over.clone(),
            },
            t("11:24"),
        ),
        "items",
    );
    assert_invalid_at(
        store.approve_group(
            &ApproveGroup {
                items: over[1..].to_vec(),
            },
            t("11:24"),
        ),
        "items[49].id",
    );
    let unknown = vec![
        items[0].clone(),
        Approve {
            id: ProposalId::try_from("prop_01JFP000000000000000000099").unwrap(),
            ..items[1].clone()
        },
    ];
    let error = refused(store.approve_group(&ApproveGroup { items: unknown }, t("11:24")));
    assert_eq!(error.code, ApiErrorCode::NotFound);
    assert_eq!(dump(&store), before_over);
    assert_ne!(before, before_over, "the suggestion was added");
}
