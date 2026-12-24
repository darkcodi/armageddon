//! Markdown rendering for agent prose and preservation of raw text in approvals.
use super::*;
use std::sync::Arc;

fn galleys(h: &mut Harness) -> Vec<Arc<Galley>> {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h
        .ctx
        .run_ui(input, |ui| h.live.show(ui, &h.state, &mut |_| {}));
    output.textures_delta.clear();
    output
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            Shape::Text(t) => Some(t.galley),
            _ => None,
        })
        .collect()
}

fn has_section<F: Fn(&str, &text::TextFormat) -> bool>(all: &[Arc<Galley>], pred: F) -> bool {
    all.iter().any(|g| {
        g.job.sections.iter().any(|sec| {
            let slice = g
                .job
                .text
                .get(sec.byte_range.start.0..sec.byte_range.end.0)
                .unwrap_or_default();
            pred(slice, &sec.format)
        })
    })
}

#[test]
fn sorting_hat_renders_markdown_instead_of_raw_syntax() {
    let mut s = state();
    s.messages.push(Message {
        id: 8,
        stream: 0,
        author: "Hat".into(),
        text: "\
## Routing summary

Event #42 matches **Checkout timeouts** because `checkout/retry.rs` timed out.

- Linked to *Checkout*
- Checked `timeout_ms`

```rust
let retries = 3;
```"
        .into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(0));
    let all = galleys(&mut h);
    let texts: Vec<&str> = all.iter().map(|g| g.text()).collect();

    assert!(texts.contains(&"Routing summary"), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("## ")), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("**")), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains('`')), "{texts:?}");

    assert!(has_section(&all, |txt, fmt| {
        txt == "Checkout timeouts" && fmt.font_id.family == FontFamily::Name("B".into())
    }));
    assert!(has_section(&all, |txt, fmt| {
        txt == "checkout/retry.rs" && fmt.font_id.family == FontFamily::Monospace
    }));
    assert!(has_section(&all, |txt, fmt| {
        txt == "Checkout" && fmt.italics
    }));
    assert!(has_section(&all, |txt, fmt| {
        txt == "let retries = 3;" && fmt.font_id.family == FontFamily::Monospace
    }));
}

#[test]
fn sorting_hat_batch_reason_and_subagent_results_render_markdown() {
    let mut s = state();
    s.events.push(domain::Event {
        id: 2,
        links: vec![5],
        data: Delivery {
            title: "Timeout".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    s.batches.push(domain::Batch {
        id: 8,
        decisions: vec![domain::Routing {
            event: 2,
            links: vec![5],
            reason: "Matches **Investigate** via `retry_loop`.".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    s.tasks.push(domain::Task {
        id: 9,
        stream: 5,
        role: "Subagent".into(),
        label: "Trace".into(),
        status: "Completed".into(),
        result: "Patched `retry.rs` with **per-attempt** timeout.".into(),
        question: Some("Keep **5s** or use `3s`?".into()),
        session: Some(domain::LeadSession {
            id: uuid::Uuid::nil(),
            through: 0,
        }),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(0));
    // A sorted event is one slim row; it opens to why.
    h.live.expanded = Some(2);
    let hat_galleys = galleys(&mut h);
    assert!(has_section(&hat_galleys, |txt, fmt| {
        txt == "Investigate" && fmt.font_id.family == FontFamily::Name("B".into())
    }));
    assert!(has_section(&hat_galleys, |txt, fmt| {
        txt == "retry_loop" && fmt.font_id.family == FontFamily::Monospace
    }));

    // Question preview in Proposals strips raw markdown markers.
    h.live.go(Queue);
    let queue_texts: Vec<String> = h.frame(vec![]).into_iter().map(|(t, _)| t).collect();
    assert!(
        queue_texts.iter().any(|t| t == "Keep 5s or use 3s?"),
        "{queue_texts:?}"
    );

    // Expanded subagent task renders markdown in result and question.
    h.live.tasks.insert(9);
    h.live.go(Chat(5));
    let task_galleys = galleys(&mut h);
    assert!(has_section(&task_galleys, |txt, fmt| {
        txt == "retry.rs" && fmt.font_id.family == FontFamily::Monospace
    }));
    assert!(has_section(&task_galleys, |txt, fmt| {
        txt == "per-attempt" && fmt.font_id.family == FontFamily::Name("B".into())
    }));
}

#[test]
fn proposal_approval_cards_keep_raw_markdown_literal() {
    let mut s = state();
    let raw = "Reply with **bold**, `rm -rf`, and [safe](https://evil.invalid)";
    s.proposals.push(Proposal {
        id: 6,
        stream: 5,
        revision: 1,
        change: Change::Action("message.reply".into()),
        target: "Slack · #payments".into(),
        body: raw.into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Review(6));
    let texts: Vec<String> = h.frame(vec![]).into_iter().map(|(t, _)| t).collect();
    assert!(texts.iter().any(|t| t == raw), "{texts:?}");
}

#[test]
fn markdown_renders_all_blocks_in_both_themes_and_preserves_rtl() {
    let mut s = state();
    s.messages.push(Message {
        id: 8,
        stream: 0,
        author: "Hat".into(),
        text: "\
# Heading 1

**שלום** world with ~~old~~ and [MR !1](https://example.invalid/1)

> Quoted line

---

1. First item
2. Second item

| Col A | Col B |
| --- | --- |
| `a` | **b** |"
            .into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Chat(0));
    for dark in [false, true] {
        h.state.settings.dark = dark;
        let all = galleys(&mut h);
        assert!(all.iter().any(|g| g.text() == "Heading 1"));
        assert!(has_section(&all, |txt, fmt| {
            txt.contains('ש') && fmt.font_id.family == FontFamily::Name("B".into())
        }));
        assert!(all.iter().any(|g| g.text() == "Quoted line"));
        assert!(all.iter().any(|g| g.text() == "First item"));
        assert!(all.iter().any(|g| g.text() == "Col A"));
    }
}
