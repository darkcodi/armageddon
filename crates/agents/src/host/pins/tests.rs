use armageddon_proto::local_api::pins::{
    BlockId, Button, Buttons, CheckItem, Checklist, Choice, PinBy, PinKind,
};
use armageddon_proto::local_api::proposals::AgentKind;

use super::*;

fn bid(s: &str) -> BlockId {
    BlockId::try_from(s).unwrap()
}

fn pin() -> Pin {
    Pin {
        id: "pin_00000000000000000000000001".try_into().unwrap(),
        kind: PinKind::Agent,
        title: "Billing: two questions".into(),
        by: PinBy::Agent {
            kind: AgentKind::Lead,
            session: "ses_00000000000000000000000001".try_into().unwrap(),
        },
        bridge: None,
        workstream_id: None,
        workstream: None,
        wide: false,
        version: 3,
        updated_at: "2026-12-17T10:00:00Z".parse().unwrap(),
        until: None,
        waits_on_you: true,
        resting: false,
        blocks: vec![
            Block::Choice(Choice {
                id: bid("round"),
                question: "Round half-even or half-up?".into(),
                choices: vec!["Half-even".into(), "Half-up".into()],
                chosen: None,
            }),
            Block::Buttons(Buttons {
                id: bid("plan"),
                buttons: vec![
                    Button {
                        id: bid("changes"),
                        label: "Ask for changes".into(),
                        primary: false,
                        icon: None,
                    },
                    Button {
                        id: bid("approve"),
                        label: "Approve".into(),
                        primary: true,
                        icon: None,
                    },
                ],
                awaits: true,
                pressed: None,
            }),
            Block::Checklist(Checklist {
                id: bid("today"),
                items: vec![CheckItem {
                    id: bid("dana"),
                    text: "Reply to Dana about PAY-42".into(),
                    done: false,
                    note: None,
                }],
            }),
            Block::Input {
                id: bid("note"),
                placeholder: "Note".into(),
                button: "Send".into(),
            },
        ],
    }
}

fn pressed(block: &str, press: Press) -> PinPressed {
    PinPressed {
        key: bid("billing"),
        version: 3,
        block: bid(block),
        press,
        at: "2026-12-17T10:05:00Z".parse().unwrap(),
    }
}

fn said(pin: Option<&Pin>, block: &str, press: Press) -> String {
    words(pin, &pressed(block, press))
}

#[test]
fn each_press_is_the_person_speaking_of_the_agents_pin_by_its_labels() {
    let p = pin();
    let p = Some(&p);
    assert_eq!(
        said(p, "round", Press::Choose { index: 1 }),
        "The person chose \"Half-up\" for \"Round half-even or half-up?\" on your pin \
         \"Billing: two questions\"."
    );
    assert_eq!(
        said(p, "plan", Press::Button { id: bid("approve") }),
        "The person pressed \"Approve\" on your pin \"Billing: two questions\"."
    );
    let tick = |done| Press::Tick {
        item: bid("dana"),
        done,
    };
    assert_eq!(
        said(p, "today", tick(true)),
        "The person ticked \"Reply to Dana about PAY-42\" on your pin \"Billing: two questions\"."
    );
    assert_eq!(
        said(p, "today", tick(false)),
        "The person unticked \"Reply to Dana about PAY-42\" on your pin \
         \"Billing: two questions\"."
    );
    let input = Press::Input {
        text: "Use cents".into(),
    };
    assert_eq!(
        said(p, "note", input),
        "The person wrote on your pin \"Billing: two questions\":"
    );
}

#[test]
fn a_label_the_pin_no_longer_has_is_left_out_and_a_gone_pin_is_named_by_its_key() {
    let p = pin();
    let p = Some(&p);
    let on = "on your pin \"Billing: two questions\".";
    assert_eq!(
        said(p, "round", Press::Choose { index: 2 }),
        format!("The person made a choice {on}")
    );
    // The block of that id is no longer a choice.
    assert_eq!(
        said(p, "plan", Press::Choose { index: 0 }),
        format!("The person made a choice {on}")
    );
    assert_eq!(
        said(p, "plan", Press::Button { id: bid("gone") }),
        format!("The person pressed a button {on}")
    );
    assert_eq!(
        said(p, "gone", Press::Button { id: bid("approve") }),
        format!("The person pressed a button {on}")
    );
    let tick = |item: &str, done| Press::Tick {
        item: bid(item),
        done,
    };
    assert_eq!(
        said(p, "today", tick("gone", true)),
        format!("The person ticked an item {on}")
    );
    assert_eq!(
        said(p, "round", tick("dana", false)),
        format!("The person unticked an item {on}")
    );
    assert_eq!(
        said(None, "round", Press::Choose { index: 1 }),
        "The person made a choice on your pin \"billing\"."
    );
    assert_eq!(
        said(None, "plan", Press::Button { id: bid("approve") }),
        "The person pressed a button on your pin \"billing\"."
    );
}
