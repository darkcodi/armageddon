//! Web addresses in what people and agents write. A click opens one in the browser.
//!
//! The text is untrusted, so only web addresses open, and where one leads always shows: in the
//! text itself, or when the pointer rests on it.
use super::*;
use std::ops::Range;
use url::Url;

/// Text that is laid out, with the links in it.
pub struct Prose {
    galley: Arc<Galley>,
    /// The characters that each one covers.
    links: Vec<(Range<usize>, Url)>,
    color: Color32,
}

impl From<Arc<Galley>> for Prose {
    fn from(galley: Arc<Galley>) -> Self {
        Self::new(galley, Vec::new(), Color32::PLACEHOLDER)
    }
}

impl Prose {
    pub(super) fn new(
        galley: Arc<Galley>,
        links: Vec<(Range<usize>, Url)>,
        color: Color32,
    ) -> Self {
        Self {
            galley,
            links,
            color,
        }
    }

    pub fn size(&self) -> Vec2 {
        self.galley.size()
    }

    /// Returns where it ends.
    pub fn paint<'a>(self, ink: impl Into<Ink<'a>>, pos: Pos2, c: Color32) -> f32 {
        let ink = ink.into();
        ink.galley(pos, self.galley.clone(), c);
        if let Ink::Select(ui) = ink {
            // Above the text, which keeps the drags that select it.
            for (range, url) in &self.links {
                self.link(ui, pos, range, url);
            }
        }
        pos.y + self.size().y
    }

    fn link(&self, ui: &Ui, pos: Pos2, range: &Range<usize>, url: &Url) {
        let areas = areas(&self.galley, range).map(|r| r.translate(pos.to_vec2()));
        let areas: Vec<_> = areas.filter(|r| ui.is_rect_visible(*r)).collect();
        let text = self.galley.text().chars();
        let text: String = text.skip(range.start).take(range.len()).collect();
        let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
        let mut focus = false;
        for (i, area) in areas.iter().enumerate() {
            let at = area.min - ui.max_rect().min;
            let id = ui
                .scope_id()
                .with(("link", at.x.round() as i32, at.y.round() as i32));
            let mut sense = Sense::click();
            if i > 0 {
                // The keyboard stops once at a link that goes over several rows.
                sense -= Sense::FOCUSABLE;
            }
            let mut a = ui
                .interact(*area, id, sense)
                .on_hover_cursor(CursorIcon::PointingHand);
            a.widget_info(|| WidgetInfo::labeled(Role::Link, ui.is_enabled(), &text));
            if !same(&text, url.as_str()) {
                a = a.on_hover_text(url.as_str());
            }
            if a.clicked() || a.middle_clicked() {
                ui.ctx().open_url(OpenUrl::new_tab(url));
            }
            focus |= a.has_focus();
        }
        for area in areas.iter().filter(|_| focus) {
            ui.painter()
                .rect_stroke(*area, RADIUS_SM, (1.5, self.color), StrokeKind::Outside);
        }
    }
}

/// Where these characters are in the galley, one area for each row.
fn areas(galley: &Galley, range: &Range<usize>) -> impl Iterator<Item = Rect> {
    let mut next = 0;
    galley.rows.iter().filter_map(move |row| {
        let first = next;
        next += row.char_count_including_newline().0;
        let from = range.start.max(first);
        let to = range.end.min(first + row.glyphs.len());
        let x = |at: usize| row.pos.x + row.x_offset(text::CharIndex(at - first));
        (from < to)
            .then(|| Rect::from_two_pos(pos2(x(from), row.min_y()), pos2(x(to), row.max_y())))
    })
}

/// The address, if a browser is what opens it.
pub(super) fn web(address: &str) -> Option<Url> {
    if !starts(address) {
        return None;
    }
    Url::parse(address).ok()
}

pub(super) fn starts(text: &str) -> bool {
    text.starts_with("https://") || text.starts_with("http://")
}

/// The web address at the start of a text. What follows it in a sentence isn't part of it, nor
/// is a bracket that closes one from before it.
pub(super) fn address(text: &str) -> Option<&str> {
    if !starts(text) {
        return None;
    }
    let ends = |c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '`' | '|' | '\\')
    };
    let mut found = text.split(ends).next()?;
    while let Some(last) = found.chars().next_back() {
        let unopened = |open| found.matches(last).count() > found.matches(open).count();
        let around = match last {
            ')' => unopened('('),
            ']' => unopened('['),
            '}' => unopened('{'),
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '*' | '_' | '~' => true,
            '…' | '”' | '’' | '»' => true,
            _ => false,
        };
        if !around {
            break;
        }
        found = found.get(..found.len() - last.len_utf8())?;
    }
    web(found).map(|_| found)
}

/// Whether a label reads as an address on another site than the one it leads to.
pub(super) fn misleads(label: &str, url: &Url) -> bool {
    let label = label.trim();
    let bare = label.split_once("://").map_or(label, |(_, rest)| rest);
    // Without a scheme or a path, it can as well be a file and a line in it.
    let reads_as_one = bare.len() < label.len()
        || bare.starts_with("www.")
        || bare
            .split_once('/')
            .is_some_and(|(site, _)| site.contains('.'));
    let named = || Url::parse(&format!("https://{bare}")).ok();
    reads_as_one && named().is_none_or(|named| named.host() != url.host())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_an_address_ends() {
        for (text, found) in [
            ("https://a.test/x, then", "https://a.test/x"),
            ("https://a.test/x.", "https://a.test/x"),
            ("https://a.test/x).", "https://a.test/x"),
            ("https://a.test/x_(y) z", "https://a.test/x_(y)"),
            (
                "https://a.test/_a_/b*c?d=e&f#g",
                "https://a.test/_a_/b*c?d=e&f#g",
            ),
            ("http://localhost:3000\nnext", "http://localhost:3000"),
            ("https://a.test/x|MR>", "https://a.test/x"),
        ] {
            assert_eq!(address(text), Some(found), "{text}");
        }
        for text in [
            "https://",
            "https://.",
            "ftp://a.test",
            "file:///etc",
            "a.test",
        ] {
            assert_eq!(address(text), None, "{text}");
        }
    }

    #[test]
    fn only_a_label_that_names_another_site_misleads() {
        let url = web("https://gitlab.test/pay/-/12").unwrap();
        for label in [
            "MR !12",
            "https://gitlab.test/pay",
            "GitLab.test/pay",
            "retry.rs",
            "checkout/retry.rs",
            "retry.rs:42",
            "retry.rs#L42",
            "gitlab.test:443/pay",
        ] {
            assert!(!misleads(label, &url), "{label}");
        }
        for label in [
            "https://bank.test",
            "bank.test/login",
            "www.bank.test",
            "https://gitlab.test@bank.test/",
            "https://gitlab.test:x@bank.test/",
            "Open bank.test/login",
        ] {
            assert!(misleads(label, &url), "{label}");
        }
    }
}
