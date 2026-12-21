//! Safe GitHub-Flavored Markdown rendering for agent chat, transcripts, notes, and questions.
//!
//! Powered by `gpui_component::text::TextView` with Armageddon's Light theme typography and
//! security boundaries (Invariant I4):
//! - Control, invisible, and bidi characters are spelled out visibly before parsing (while
//!   preserving `\n` and `\t` and normalizing `\r\n`/`\r` line endings).
//! - Raw HTML is disabled (`raw_html(false)`): tags like `<img>`, `<script>`, and `<b>` stay
//!   literal text.
//! - Markdown images (`![alt](url)` and image references) are intercepted before image loading
//!   and rendered as literal inline text — zero network fetches, zero `data:` decoding, and zero
//!   filesystem reads.
//! - Links are filtered through [`crate::events::display::safe_web_url`]: only safe `http://` and
//!   `https://` web URLs are clickable (with a hover tooltip showing the exact destination);
//!   everything else (`file://`, `javascript:`, userinfo URLs, bridge tokens, etc.) draws as plain
//!   non-clickable text.
//! - Inline code and fenced code blocks use `JetBrains Mono` with ligatures disabled, and fenced
//!   code blocks include a quiet language label and one-click Copy button.

use std::sync::OnceLock;
use std::time::Duration;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, ElementId, FontFeatures, FontWeight,
    HighlightStyle, Hsla, InteractiveElement as _, IntoElement, MouseButton, Overflow,
    ParentElement as _, SharedString, SharedUri, StatefulInteractiveElement as _, StyleRefinement,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, rems,
};
use gpui_component::text::{
    InlineElement, InlineRenderContext, MarkdownExtensions, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin, TextView, TextViewStyle, markdown_ast,
};
use gpui_component::tooltip::Tooltip;
use gpui_component::{ActiveTheme as _, h_flex};

use crate::agents::words::visible;
use crate::events::display::safe_web_url;
use crate::theme::States;
use crate::ui;

const COPY_FEEDBACK_DURATION: Duration = Duration::from_millis(1500);
const LITERAL_IMAGE_NODE: &str = "armageddon-literal-image";

/// Visual options for rendering a Markdown block.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MarkdownLook {
    /// Body text size in pixels (e.g. `13.` for chat/notes, `12.` for muted summaries, `15.` for asks).
    pub size: f32,
    /// Explicit body text color; `None` uses `theme.foreground`.
    pub color: Option<Hsla>,
    /// Whether safe `http://`/`https://` links are clickable.
    pub links: bool,
    /// Whether the text can be selected and copied with the mouse.
    pub selectable: bool,
    /// Whether fenced code blocks show the quiet top-right language label and Copy button.
    pub code_actions: bool,
}

impl MarkdownLook {
    /// Standard body prose (chat messages, transcripts, notes, questions).
    pub(crate) fn body(size: f32) -> Self {
        Self {
            size,
            color: None,
            links: true,
            selectable: true,
            code_actions: true,
        }
    }

    /// Muted prose (e.g. compacted conversation summaries).
    pub(crate) fn muted(size: f32, cx: &App) -> Self {
        Self {
            size,
            color: Some(cx.theme().muted_foreground),
            links: true,
            selectable: true,
            code_actions: false,
        }
    }
}

/// Normalizes line endings for CommonMark and escapes invisible, bidi, and control characters
/// while preserving `\n` and `\t`.
pub(crate) fn sanitize(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(c),
            c if armageddon_proto::text::is_escaped(c) => out.extend(c.escape_unicode()),
            c => out.push(c),
        }
    }
    out
}

/// Validates a Markdown link destination, returning a clean `http://`/`https://` URL if safe.
pub(crate) fn safe_link_url(raw: &str) -> Option<String> {
    safe_web_url(raw)
}

/// Intercepts Markdown images (`![alt](url)` and `![alt][ref]`) and renders their literal source
/// as inline text so no remote URL, `data:` URI, or local path is ever fetched or decoded.
struct LiteralImagePlugin;

impl MarkdownPlugin for LiteralImagePlugin {
    fn name(&self) -> &str {
        LITERAL_IMAGE_NODE
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let fallback = match node {
            markdown_ast::Node::Image(img) => format!("![{}]({})", img.alt, img.url),
            markdown_ast::Node::ImageReference(img) => {
                if img.identifier.is_empty() {
                    format!("![{}]", img.alt)
                } else {
                    format!("![{}][{}]", img.alt, img.identifier)
                }
            }
            _ => return None,
        };
        let literal = cx
            .node_source(node)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or(fallback);
        Some(
            MarkdownNode::new(LITERAL_IMAGE_NODE, ())
                .text(literal.clone())
                .markdown(literal),
        )
    }

    fn render_inline(
        &self,
        _node: &MarkdownNode,
        _context: &InlineRenderContext,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<InlineElement> {
        // Returning `None` renders `node.as_text()` natively in the surrounding inline text flow.
        None
    }
}

/// Shared Markdown parser extensions: raw HTML disabled and images neutralized as literal text.
pub(crate) fn extensions() -> MarkdownExtensions {
    static EXT: OnceLock<MarkdownExtensions> = OnceLock::new();
    EXT.get_or_init(|| {
        MarkdownExtensions::default()
            .raw_html(false)
            .plugin(LiteralImagePlugin)
            .parser_revision(1)
    })
    .clone()
}

/// Heading sizes scaled calmly for chat sidebars and prose cards, staying below 22 px page titles.
pub(crate) fn heading_size(level: u8, body: f32) -> f32 {
    match level {
        1 => (body + 4.).min(20.),
        2 => (body + 2.).min(18.),
        3 => (body + 1.).min(16.),
        _ => body,
    }
}

fn text_view_style(body: f32, code_actions: bool, cx: &App) -> TextViewStyle {
    let theme = cx.theme();
    let states = States::current(cx);

    let mut code_block = StyleRefinement::default()
        .bg(states.code_background.0)
        .border_1()
        .border_color(theme.border)
        .rounded(px(8.))
        .px(px(12.))
        .pt(px(if code_actions { 32. } else { 10. }))
        .pb(px(10.))
        .text_size(px(12.))
        .line_height(px(18.));
    code_block.text.font_family = Some(crate::assets::MONO.into());
    code_block.text.font_features = Some(FontFeatures::disable_ligatures());

    let mut table = StyleRefinement::default()
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border);
    table.overflow.x = Some(Overflow::Scroll);

    let table_head = StyleRefinement::default()
        .bg(states.code_background.0)
        .text_color(theme.foreground)
        .font_weight(FontWeight::MEDIUM);

    let table_cell = StyleRefinement::default().px(px(10.)).py(px(6.));

    TextViewStyle::default()
        .paragraph_gap(rems(0.55))
        .heading_font_size(move |level, _| px(heading_size(level, body)))
        .code_block(code_block)
        .table(table)
        .table_head(table_head)
        .table_cell(table_cell)
        .inline_code(HighlightStyle {
            background_color: Some(states.code_background.0),
            ..Default::default()
        })
}

fn inline_code_style(cx: &App) -> StyleRefinement {
    let states = States::current(cx);
    let mut style = StyleRefinement::default()
        .bg(states.code_background.0)
        .rounded(px(4.))
        .px(px(4.));
    style.text.font_family = Some(crate::assets::MONO.into());
    style.text.font_features = Some(FontFeatures::disable_ligatures());
    style
}

fn list_style(cx: &App) -> StyleRefinement {
    StyleRefinement::default().text_color(States::current(cx).foreground_subtle.0)
}

fn blockquote_style(cx: &App) -> StyleRefinement {
    StyleRefinement::default()
        .border_color(States::current(cx).border_strong.0)
        .text_color(cx.theme().muted_foreground)
}

#[derive(Default)]
struct CopyButtonState {
    copied: bool,
    generation: u64,
}

fn render_code_actions(
    lang: Option<SharedString>,
    code: SharedString,
    key: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let state = window.use_keyed_state(key, cx, |_, _| CopyButtonState::default());
    let copied = state.read(cx).copied;
    let theme = cx.theme();
    let states = States::current(cx);
    let lang = lang
        .as_deref()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(visible);

    let icon_name = if copied { "check" } else { "copy" };
    let icon_color = if copied {
        states.good.foreground.0
    } else {
        theme.muted_foreground
    };
    let tip = if copied { "Copied" } else { "Copy code" };
    let hover_bg = theme.accent;

    h_flex()
        .gap(px(6.))
        .items_center()
        .h(px(20.))
        .when_some(lang, |row, lang| {
            row.child(ui::text(11., 400, states.foreground_subtle.0, lang).line_height(px(16.)))
        })
        .child(
            div()
                .id("copy")
                .debug_selector(|| "md-code-copy".into())
                .size(px(20.))
                .rounded(px(4.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                .child(ui::icon(icon_name, 12, icon_color))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()));
                    let next_gen = state.update(cx, |s, cx| {
                        s.copied = true;
                        s.generation = s.generation.wrapping_add(1);
                        cx.notify();
                        s.generation
                    });
                    let weak = state.downgrade();
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(COPY_FEEDBACK_DURATION).await;
                        let _ = weak.update(cx, |s, cx| {
                            if s.generation == next_gen {
                                s.copied = false;
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                }),
        )
        .into_any_element()
}

fn is_link_activation(event: &ClickEvent) -> bool {
    match event {
        ClickEvent::Mouse(click) => {
            matches!(click.up.button, MouseButton::Left | MouseButton::Middle)
        }
        ClickEvent::Keyboard(_) => true,
        ClickEvent::Touch(click) => !click.long_press,
    }
}

fn configure(view: TextView, copy_scope: String, look: MarkdownLook, cx: &App) -> AnyElement {
    let color = look.color.unwrap_or_else(|| cx.theme().foreground);

    let mut view = view
        .w_full()
        .min_w_0()
        .text_size(px(look.size))
        .line_height(px(ui::line_height(look.size)))
        .font_family(crate::assets::SANS)
        .text_color(color)
        .selectable(look.selectable)
        .markdown_extensions(extensions())
        // Belt-and-suspenders: never resolve any URI as an image even if an ImageNode is created.
        .image_source(|_| gpui::ImageSource::from(SharedUri::from("")))
        .style(text_view_style(look.size, look.code_actions, cx))
        .inline_code_style(inline_code_style(cx))
        .list_style(list_style(cx))
        .blockquote_style(blockquote_style(cx));

    if look.links {
        view = view
            .link(|link, _| {
                let url = safe_link_url(link.url.as_ref())?;
                let mut safe = link.clone();
                safe.url = url.into();
                Some(safe)
            })
            .link_tooltip(|url, window, cx| {
                ui::whole_text_tip(format!("md-link-tip-{url}"), url.clone())(window, cx)
            })
            .on_link_click(|url, event, _, cx| {
                if is_link_activation(event)
                    && let Some(clean) = safe_link_url(url.as_ref())
                {
                    cx.stop_propagation();
                    cx.open_url(&clean);
                }
            });
    } else {
        view = view.link(|_, _| None);
    }

    if look.code_actions {
        view = view.code_block_actions(move |block, window, cx| {
            let key = SharedString::from(format!(
                "md-copy-{copy_scope}-{:?}-{}",
                block.span.map(|s| (s.start, s.end)),
                block.code().len()
            ));
            render_code_actions(block.lang(), block.code(), key, window, cx)
        });
    }

    view.into_any_element()
}

/// Renders `src` as safe GitHub-Flavored Markdown with Armageddon styling.
///
/// `id` must be stable and unique within the window (e.g. scoped by session and entry number or
/// note ID) so `TextView` can cache parsed state and perform incremental streaming updates.
pub(crate) fn render(
    id: impl Into<ElementId>,
    src: &str,
    look: MarkdownLook,
    cx: &App,
) -> AnyElement {
    let id: ElementId = id.into();
    let copy_scope = format!("{id:?}");
    let clean = sanitize(src);
    configure(TextView::markdown(id, clean), copy_scope, look, cx)
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, Entity, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Render,
        TestAppContext, Window, div, px, size,
    };

    use super::*;

    #[test]
    fn sanitize_normalizes_line_endings_keeps_tabs_and_escapes_controls_and_bidi() {
        assert_eq!(sanitize("a\r\nb\rc\n\td"), "a\nb\nc\n\td");
        assert_eq!(
            sanitize("safe \u{202e}spoof\u{1b}[31m\u{200b}end"),
            "safe \\u{202e}spoof\\u{1b}[31m\\u{200b}end"
        );
    }

    #[test]
    fn safe_link_url_allows_only_safe_http_and_https_urls() {
        assert_eq!(
            safe_link_url("https://gitlab.example.com/pay/api/-/merge_requests/123"),
            Some("https://gitlab.example.com/pay/api/-/merge_requests/123".to_owned())
        );
        assert_eq!(
            safe_link_url("http://127.0.0.1:47821/health"),
            Some("http://127.0.0.1:47821/health".to_owned())
        );
        for blocked in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:user@example.com",
            "data:text/html,<b>hi</b>",
            "https://github.com@evil.example/phish",
            "https://example.com/?token=armb_secret",
            "https://example.com/a\\b",
            "https://example.com/a\u{202e}b",
            "/relative/path",
            "",
        ] {
            assert_eq!(safe_link_url(blocked), None, "should reject {blocked:?}");
        }
    }

    #[test]
    fn heading_sizes_step_down_and_stay_compact() {
        let h1 = heading_size(1, 13.);
        let h2 = heading_size(2, 13.);
        let h3 = heading_size(3, 13.);
        let h4 = heading_size(4, 13.);
        assert!(h1 > h2 && h2 > h3 && h3 > h4);
        assert!(h1 <= 20.);
        assert_eq!(h4, 13.);
    }

    struct Host {
        source: String,
        look: MarkdownLook,
    }

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(360.))
                .p(px(12.))
                .bg(cx.theme().background)
                .child(render("test-md", &self.source, self.look, cx))
        }
    }

    fn mount<'a>(
        cx: &'a mut TestAppContext,
        source: &str,
        look: MarkdownLook,
    ) -> (Entity<Host>, &'a mut gpui::VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
        });
        let source = source.to_owned();
        let (view, vcx) = cx.add_window_view(move |_, _| Host { source, look });
        vcx.simulate_resize(size(px(400.), px(600.)));
        vcx.run_until_parked();
        (view, vcx)
    }

    #[gpui::test]
    fn renders_full_gfm_markdown_and_copies_code_block(cx: &mut TestAppContext) {
        let doc = "\
# Release Summary

Updated **rounding** with *half-even* and ~~legacy~~ `round_half_even(x)` logic.

> Verified against `pay/api!123` on [GitLab](https://gitlab.example.com/pay/api/-/merge_requests/123).

- [x] Unit tests pass
- [ ] Staging deploy

| Crate | Status |
| --- | --- |
| `core` | Ready |
| `app` | Ready |

```rust
let ok = a >= b && c != d;
```

---

Raw HTML stays literal: `<script>alert(1)</script>` and <img src=\"https://evil.test/x.png\">.
Markdown image stays literal: ![tracker](https://evil.test/pixel.png).
Unsafe link is plain text: [read file](file:///etc/passwd).";

        let (_view, vcx) = mount(cx, doc, MarkdownLook::body(13.));
        let copy_bounds = vcx
            .debug_bounds("md-code-copy")
            .expect("fenced code block should render a copy button");
        let pos = copy_bounds.center();
        vcx.simulate_event(MouseDownEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
            first_mouse: false,
        });
        vcx.simulate_event(MouseUpEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 1,
        });
        vcx.run_until_parked();

        let copied = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some("let ok = a >= b && c != d;"));
    }

    #[gpui::test]
    fn renders_raw_html_images_and_bidi_safely_without_panicking(cx: &mut TestAppContext) {
        use gpui::AppContext as _;
        use gpui_component::text::TextViewState;

        struct StateHost {
            state: Entity<TextViewState>,
        }

        impl Render for StateHost {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div().w(px(360.)).p(px(12.)).child(configure(
                    TextView::new(&self.state),
                    "state-test".into(),
                    MarkdownLook::body(13.),
                    cx,
                ))
            }
        }

        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
        });

        let hostile = "### Heading\n\n**bold** *italic* <img src=\"https://evil.test/a\"> ![tracker](https://evil.test/b) ![ref][r]\n\n[r]: https://evil.test/c\n\n[bad](javascript:alert(1)) \u{202e}\u{1b}";
        let clean = sanitize(hostile);
        let (view, vcx) = cx.add_window_view(move |_, cx| {
            let state = cx.new(|cx| TextViewState::markdown(&clean, cx));
            StateHost { state }
        });
        vcx.simulate_resize(size(px(400.), px(600.)));
        vcx.run_until_parked();

        let rendered = view.read_with(vcx, |host, cx| {
            host.state.read(cx).rendered_text().as_str().to_owned()
        });
        // Markdown formatting was parsed (delimiters stripped from rendered text).
        assert!(rendered.contains("Heading"), "{rendered:?}");
        assert!(!rendered.contains("### "), "{rendered:?}");
        assert!(rendered.contains("bold italic"), "{rendered:?}");
        assert!(!rendered.contains("**bold**"), "{rendered:?}");
        // Raw HTML stayed literal.
        assert!(
            rendered.contains("<img src=\"https://evil.test/a\">"),
            "raw HTML must render literally: {rendered:?}"
        );
        // Markdown images stayed literal (never loaded as ImageNode).
        assert!(
            rendered.contains("![tracker](https://evil.test/b)"),
            "inline image must render literally: {rendered:?}"
        );
        assert!(
            rendered.contains("![ref][r]"),
            "reference image must render literally: {rendered:?}"
        );
        // Bidi/control characters stayed visibly escaped.
        assert!(rendered.contains("\\u{202e}\\u{1b}"), "{rendered:?}");

        // Incremental streaming append updates cleanly without panicking.
        view.update(vcx, |host, cx| {
            host.state.update(cx, |s, cx| {
                s.push_str("\n\nAppended `code` line.", cx);
            });
        });
        vcx.run_until_parked();
        let after = view.read_with(vcx, |host, cx| {
            host.state.read(cx).rendered_text().as_str().to_owned()
        });
        assert!(after.contains("Appended code line."), "{after:?}");
    }
}
