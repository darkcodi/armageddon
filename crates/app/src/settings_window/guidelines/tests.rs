use super::*;
use armageddon_proto::local_api::guidelines::{
    GuidelineScope, MAX_GUIDELINE_NAME_CHARS, MAX_GUIDELINE_TEXT_CHARS,
};

#[test]
fn form_validation_matches_proto_bounds_for_both_scopes() {
    let valid = DraftValues {
        scope: GuidelineScope::General,
        name: "One MR per subagent".into(),
        text: "Don't review more than 1 MR in each subagent.".into(),
        enabled: true,
    };
    let req = form::to_create(&valid).unwrap();
    assert_eq!(req.scope, GuidelineScope::General);
    assert_eq!(req.name, "One MR per subagent");
    assert!(req.enabled);

    let cat = DraftValues {
        scope: GuidelineScope::Categorizer,
        name: "Checkout grouping".into(),
        text: "Keep checkout incidents in one workstream.".into(),
        enabled: false,
    };
    let id: GuidelineId = "gl_01JFW000000000000000CATEG1".parse().unwrap();
    let upd = form::to_update(id.clone(), &cat).unwrap();
    assert_eq!(upd.id, id);
    assert_eq!(upd.scope, GuidelineScope::Categorizer);
    assert!(!upd.enabled);

    type BadCase = (&'static str, fn(&mut DraftValues), Field);
    let bad_cases: [BadCase; 4] = [
        ("blank name", |v| v.name = "   ".into(), Field::Name),
        (
            "overlong name",
            |v| v.name = "x".repeat(MAX_GUIDELINE_NAME_CHARS + 1),
            Field::Name,
        ),
        ("blank text", |v| v.text = "   ".into(), Field::Text),
        (
            "overlong text",
            |v| v.text = "p".repeat(MAX_GUIDELINE_TEXT_CHARS + 1),
            Field::Text,
        ),
    ];
    for (label, mutate, expected_field) in bad_cases {
        let mut draft = valid.clone();
        mutate(&mut draft);
        let err = form::to_create(&draft).expect_err(label);
        assert_eq!(err.field, expected_field, "{label}");
    }
}

#[gpui::test]
async fn two_sections_render_and_staging_edits_protects_draft(cx: &mut gpui::TestAppContext) {
    use crate::api::fake::FakeDaemon;
    use crate::settings_window::{
        Page,
        tests::{click, live, rooted, until},
    };
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let store = live(dir.path(), cx);
    until(&store, cx, |s| s.client().live() && !s.bridges().is_empty()).await;
    let (view, cx) = rooted(Page::Guidelines, cx);
    let page = view.read_with(cx, |v, _| v.guidelines.clone()).unwrap();
    until(&page, cx, |p| p.list.is_some() || p.error.is_some()).await;
    cx.simulate_resize(gpui::size(px(1440.), px(1200.)));
    cx.run_until_parked();

    let cat_row = cx.debug_bounds("guideline-row-categorizer-0").unwrap();
    let gen_row = cx.debug_bounds("guideline-row-general-0").unwrap();
    let editor = cx.debug_bounds("guideline-editor").unwrap();
    assert!(cat_row.bottom() < gen_row.top());
    assert!(cat_row.right() < editor.left());
    assert!(gen_row.right() < editor.left());

    let initial = page.read_with(cx, |p, cx| {
        assert!(!p.has_edits(cx));
        p.editor.as_ref().unwrap().editing.clone()
    });
    // An automatically selected saved guideline must not suppress refreshes.
    cx.update(|window, cx| {
        page.update(cx, |p, cx| {
            p.open(window, cx);
            assert!(p.pending == Pending::Loading);
        })
    });
    until(&page, cx, |p| p.pending == Pending::Idle).await;
    cx.run_until_parked();

    // Toggling Enabled in the editor stages a draft without writing.
    click(cx, "guideline-editor-enabled");
    click(cx, "guideline-new-general");
    cx.update(|window, cx| {
        page.update(cx, |p, cx| {
            p.open(window, cx);
            assert!(p.pending == Pending::Idle);
        })
    });
    page.read_with(cx, |p, cx| {
        assert!(p.has_edits(cx));
        let edit = p.editor.as_ref().unwrap();
        assert!(!edit.enabled);
        assert_eq!(edit.editing, initial);
    });
    click(cx, "guideline-cancel");

    // Creating in each section sets the corresponding scope.
    click(cx, "guideline-new-categorizer");
    page.read_with(cx, |p, _| {
        let edit = p.editor.as_ref().unwrap();
        assert!(edit.editing.is_none());
        assert_eq!(edit.scope, GuidelineScope::Categorizer);
        assert!(edit.enabled);
    });
    click(cx, "guideline-cancel");

    click(cx, "guideline-new-general");
    page.read_with(cx, |p, _| {
        let edit = p.editor.as_ref().unwrap();
        assert!(edit.editing.is_none());
        assert_eq!(edit.scope, GuidelineScope::General);
        assert!(edit.enabled);
    });
    click(cx, "guideline-cancel");

    assert!(
        !fake
            .received()
            .iter()
            .any(|r| r.method.starts_with("guidelines.") && r.method != "guidelines.list")
    );
}
