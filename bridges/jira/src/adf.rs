//! Atlassian Document Format as plain text, with the people it mentions and the links in it.

use serde_json::{Value, json};

const MAX_DEPTH: usize = 64;
const MS_PER_DAY: i64 = 86_400_000;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plain {
    pub text: String,
    /// The account ids of the people it mentions.
    pub mentions: Vec<String>,
    /// The URLs of its links and cards.
    pub links: Vec<String>,
}

impl Plain {
    pub fn mentions(&self, account_id: &str) -> bool {
        self.mentions.iter().any(|m| m == account_id)
    }
}

pub fn plain(doc: &Value) -> Plain {
    let mut walk = Walk::default();
    let text = walk.block(doc, 0);
    Plain {
        text: text.trim_end().to_owned(),
        mentions: walk.mentions,
        links: walk.links,
    }
}

/// Plain text as a document: a blank line ends a paragraph, a line break stays one.
pub fn doc(text: &str) -> Value {
    let mut paragraphs: Vec<Value> = Vec::new();
    let mut lines: Vec<&str> = Vec::new();
    let mut blank_before = false;
    for line in text.trim_end_matches(['\n', '\r']).split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if !line.is_empty() {
            lines.push(line);
            blank_before = false;
            continue;
        }
        if !lines.is_empty() {
            paragraphs.push(paragraph(&lines));
            lines.clear();
        } else if blank_before || paragraphs.is_empty() {
            // A blank line more than the one that ends a paragraph.
            paragraphs.push(json!({"type": "paragraph"}));
        }
        blank_before = true;
    }
    if !lines.is_empty() {
        paragraphs.push(paragraph(&lines));
    }
    json!({"type": "doc", "version": 1, "content": paragraphs})
}

fn paragraph(lines: &[&str]) -> Value {
    let mut content = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            content.push(json!({"type": "hardBreak"}));
        }
        content.push(json!({"type": "text", "text": line}));
    }
    json!({"type": "paragraph", "content": content})
}

#[derive(Default)]
struct Walk {
    mentions: Vec<String>,
    links: Vec<String>,
}

impl Walk {
    fn block(&mut self, node: &Value, depth: usize) -> String {
        if depth > MAX_DEPTH {
            return String::new();
        }
        let content = children(node);
        match kind(node) {
            "paragraph" | "heading" | "codeBlock" => self.inline(content, depth),
            "blockquote" => self
                .blocks(content, depth, "\n\n")
                .lines()
                .map(|line| format!("> {line}"))
                .collect::<Vec<_>>()
                .join("\n"),
            "bulletList" => self.list(content, depth, None),
            "orderedList" => {
                let start = attr(node, "order").and_then(Value::as_u64).unwrap_or(1);
                self.list(content, depth, Some(start))
            }
            "rule" => "---".to_owned(),
            "table" => self.table(content, depth),
            "expand" | "nestedExpand" => {
                let title = attr(node, "title").and_then(Value::as_str).unwrap_or("");
                let body = self.blocks(content, depth, "\n\n");
                [title, body.as_str()]
                    .iter()
                    .filter(|t| !t.is_empty())
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "mediaSingle" | "mediaGroup" | "media" => String::new(),
            other if is_inline(other) => self.inline(std::slice::from_ref(node), depth),
            _ => self.blocks(content, depth, "\n\n"),
        }
    }

    fn blocks(&mut self, nodes: &[Value], depth: usize, between: &str) -> String {
        nodes
            .iter()
            .map(|n| self.block(n, depth + 1))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(between)
    }

    fn list(&mut self, items: &[Value], depth: usize, start: Option<u64>) -> String {
        let mut lines = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let marker = match start {
                Some(n) => format!("{}. ", n.saturating_add(i as u64)),
                None => "- ".to_owned(),
            };
            let body = self.blocks(children(item), depth + 1, "\n");
            let indent = " ".repeat(marker.len());
            let mut first = true;
            for line in body.lines() {
                let lead = if first {
                    marker.as_str()
                } else {
                    indent.as_str()
                };
                lines.push(format!("{lead}{line}"));
                first = false;
            }
            if first {
                lines.push(marker.trim_end().to_owned());
            }
        }
        lines.join("\n")
    }

    fn table(&mut self, rows: &[Value], depth: usize) -> String {
        rows.iter()
            .map(|row| {
                children(row)
                    .iter()
                    .map(|cell| self.blocks(children(cell), depth + 2, " "))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn inline(&mut self, nodes: &[Value], depth: usize) -> String {
        let mut text = String::new();
        if depth > MAX_DEPTH {
            return text;
        }
        for node in nodes {
            match kind(node) {
                "text" => {
                    text.push_str(node.get("text").and_then(Value::as_str).unwrap_or(""));
                    self.link_marks(node);
                }
                "hardBreak" => text.push('\n'),
                "mention" => {
                    let id = attr(node, "id").and_then(Value::as_str).unwrap_or("");
                    match attr(node, "text").and_then(Value::as_str) {
                        Some(name) if !name.is_empty() => text.push_str(name),
                        _ => text.push_str(&format!("@{id}")),
                    }
                    if !id.is_empty() && !self.mentions.iter().any(|m| m == id) {
                        self.mentions.push(id.to_owned());
                    }
                }
                "emoji" => {
                    let emoji = attr(node, "text")
                        .or_else(|| attr(node, "shortName"))
                        .and_then(Value::as_str);
                    text.push_str(emoji.unwrap_or(""));
                }
                "inlineCard" | "blockCard" | "embedCard" => {
                    if let Some(url) = attr(node, "url").and_then(Value::as_str) {
                        text.push_str(url);
                        self.link(url);
                    }
                }
                "date" => {
                    let day = attr(node, "timestamp").and_then(|t| match t {
                        Value::String(ms) => ms.parse().ok(),
                        other => other.as_i64(),
                    });
                    if let Some(day) = day.map(date) {
                        text.push_str(&day);
                    }
                }
                "status" => {
                    text.push_str(attr(node, "text").and_then(Value::as_str).unwrap_or(""));
                }
                "mediaInline" | "placeholder" => {}
                _ => text.push_str(&self.inline(children(node), depth + 1)),
            }
        }
        text
    }

    fn link_marks(&mut self, node: &Value) {
        let marks = node.get("marks").and_then(Value::as_array);
        for mark in marks.map(Vec::as_slice).unwrap_or_default() {
            if kind(mark) == "link"
                && let Some(href) = attr(mark, "href").and_then(Value::as_str)
            {
                self.link(href);
            }
        }
    }

    fn link(&mut self, url: &str) {
        if !self.links.iter().any(|l| l == url) {
            self.links.push(url.to_owned());
        }
    }
}

fn kind(node: &Value) -> &str {
    node.get("type").and_then(Value::as_str).unwrap_or("")
}

fn children(node: &Value) -> &[Value] {
    node.get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn attr<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get("attrs")?.get(name)
}

fn is_inline(kind: &str) -> bool {
    matches!(
        kind,
        "text"
            | "hardBreak"
            | "mention"
            | "emoji"
            | "inlineCard"
            | "blockCard"
            | "embedCard"
            | "date"
            | "status"
            | "mediaInline"
            | "placeholder"
    )
}

/// A date node's day, `YYYY-MM-DD` in UTC, from milliseconds since 1970.
fn date(ms: i64) -> String {
    let (year, month, day) = civil(ms.div_euclid(MS_PER_DAY));
    format!("{year:04}-{month:02}-{day:02}")
}

/// The calendar day of a count of days since 1970-01-01, by Howard Hinnant's method.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_becomes_paragraphs_and_line_breaks() {
        let written = super::doc("Fix in pay/api!123.\nPlease check.\n\n  - one\n");
        assert_eq!(
            written,
            json!({"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [
                    {"type": "text", "text": "Fix in pay/api!123."},
                    {"type": "hardBreak"},
                    {"type": "text", "text": "Please check."}
                ]},
                {"type": "paragraph", "content": [{"type": "text", "text": "  - one"}]}
            ]})
        );
        let spaced = super::doc("a\n\n\nb");
        let sizes: Vec<usize> = spaced["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.get("content").map_or(0, |c| c.as_array().unwrap().len()))
            .collect();
        assert_eq!(sizes, [1, 0, 1]);
        assert_eq!(
            super::doc("\r\nx\r\ny\r\n")["content"][1]["content"][2]["text"],
            "y"
        );
    }

    #[test]
    fn a_written_document_reads_back_as_its_text() {
        for text in ["one line", "a\nb\n\nc", "x  \n\ty", "@Zed Ward see PAY-42"] {
            assert_eq!(plain(&super::doc(text)).text, text, "{text:?}");
        }
    }

    fn text(t: &str) -> Value {
        json!({"type": "text", "text": t})
    }

    fn para(content: Value) -> Value {
        json!({"type": "paragraph", "content": content})
    }

    fn doc(content: Value) -> Value {
        json!({"type": "doc", "version": 1, "content": content})
    }

    #[test]
    fn paragraphs_mentions_and_breaks() {
        let plain = plain(&doc(json!([
            para(json!([
                {"type": "mention", "attrs": {"id": "557058:zed", "text": "@Zed Ward"}},
                text(" can you look?"),
                {"type": "hardBreak"},
                text("Before Friday.")
            ])),
            para(json!([text("Thanks")]))
        ])));
        assert_eq!(
            plain.text,
            "@Zed Ward can you look?\nBefore Friday.\n\nThanks"
        );
        assert_eq!(plain.mentions, ["557058:zed"]);
        assert!(plain.mentions("557058:zed"));
        assert!(!plain.mentions("557058:dana"));
    }

    #[test]
    fn lists_quotes_code_and_rules() {
        let item = |t: &str| json!({"type": "listItem", "content": [para(json!([text(t)]))]});
        let plain = plain(&doc(json!([
            {"type": "bulletList", "content": [item("one"), item("two\nlines")]},
            {"type": "orderedList", "attrs": {"order": 3}, "content": [item("three"), item("four")]},
            {"type": "blockquote", "content": [para(json!([text("quoted")]))]},
            {"type": "codeBlock", "attrs": {"language": "rust"}, "content": [text("let x = 1;")]},
            {"type": "rule"}
        ])));
        assert_eq!(
            plain.text,
            "- one\n- two\n  lines\n\n3. three\n4. four\n\n> quoted\n\nlet x = 1;\n\n---"
        );
    }

    #[test]
    fn links_cards_dates_and_tables() {
        let link = json!({"type": "text", "text": "the MR",
            "marks": [{"type": "link", "attrs": {"href": "https://gitlab.example.com/pay/api/-/merge_requests/123"}}]});
        let card = json!({"type": "inlineCard", "attrs": {"url": "https://example.com/doc"}});
        let cell = |t: &str| json!({"type": "tableCell", "content": [para(json!([text(t)]))]});
        let plain = plain(&doc(json!([
            para(json!([text("See "), link, text(" and "), card])),
            para(json!([text("Due "), {"type": "date", "attrs": {"timestamp": "1734220800000"}}])),
            {"type": "table", "content": [{"type": "tableRow", "content": [cell("a"), cell("b")]}]},
            {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"id": "x"}}]}
        ])));
        assert_eq!(
            plain.text,
            "See the MR and https://example.com/doc\n\nDue 2024-12-15\n\na | b"
        );
        assert_eq!(
            plain.links,
            [
                "https://gitlab.example.com/pay/api/-/merge_requests/123",
                "https://example.com/doc"
            ]
        );
    }

    #[test]
    fn civil_days_are_calendar_days() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(-1), (1969, 12, 31));
        assert_eq!(civil(19_782), (2024, 2, 29));
        assert_eq!(date(1_797_206_400_000), "2026-12-14");
    }

    #[test]
    fn deep_or_odd_documents_do_not_fail() {
        let mut node = text("deep");
        for _ in 0..200 {
            node = json!({"type": "blockquote", "content": [node]});
        }
        let _ = plain(&doc(json!([node])));
        assert_eq!(plain(&json!(null)).text, "");
        assert_eq!(plain(&json!({"type": "doc", "content": "x"})).text, "");
    }
}
