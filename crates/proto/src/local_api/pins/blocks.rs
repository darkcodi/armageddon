//! The block library (`pins-blocks`): what every pin is made of, an agent's and a built-in's
//! alike. Each block takes its width from the grid; the app draws it, and nothing in one is a
//! link or an action: a choice, a button, a tick or a field only answers the pin's owner.

use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Number;

use crate::Timestamp;
use crate::error::Problem;
use crate::text::short_text_problem;

use super::BlockId;

/// Blocks on a pin.
pub const MAX_BLOCKS: usize = 12;
/// A label: a stat's, a bar's, a pill's, a column's, a fact's, a mark's.
pub const MAX_BLOCK_LABEL_CHARS: usize = 40;
/// A line of a list, a checklist, a table cell, a fact's value, a section's line.
pub const MAX_LINE_CHARS: usize = 200;
/// A side note: a list's or a checklist's.
pub const MAX_NOTE_CHARS: usize = 60;
/// A stat's value, or its unit.
pub const MAX_STAT_CHARS: usize = 24;
/// A stat's note: "up from 420 ms before v2.31.0".
pub const MAX_STAT_NOTE_CHARS: usize = 120;
/// A button's or a choice's words, and a field's button.
pub const MAX_BUTTON_CHARS: usize = 24;
/// A choice's words.
pub const MAX_CHOICE_CHARS: usize = 40;
/// A question, a section's title.
pub const MAX_QUESTION_CHARS: usize = 200;
/// The Markdown of a text block.
pub const MAX_MARKDOWN_CHARS: usize = 4_000;
/// Stats side by side.
pub const MAX_STATS: usize = 4;
/// Progress bars.
pub const MAX_BARS: usize = 6;
/// Status pills.
pub const MAX_PILLS: usize = 12;
/// A table's columns, and its rows.
pub const MAX_COLUMNS: usize = 6;
pub const MAX_ROWS: usize = 50;
/// A table cell's lead, in tabular grey: "!123".
pub const MAX_LEAD_CHARS: usize = 16;
/// The items of a list or a checklist, and a section's lines.
pub const MAX_ITEMS: usize = 30;
/// A chart's points, a bar chart's bars and its marks.
pub const MAX_POINTS: usize = 500;
pub const MAX_CHART_BARS: usize = 60;
pub const MAX_MARKS: usize = 8;
/// Facts.
pub const MAX_FACTS: usize = 20;
/// Buttons in a row.
pub const MAX_BUTTONS: usize = 3;
/// A choice's choices.
pub const MAX_CHOICES: usize = 6;
/// A field's placeholder.
pub const MAX_PLACEHOLDER_CHARS: usize = 60;
/// A flow's boxes, each box's label, the note under the highlighted one, the caption.
pub const MAX_FLOW_BOXES: usize = 5;
pub const MAX_FLOW_LABEL_CHARS: usize = 24;
pub const MAX_FLOW_NOTE_CHARS: usize = 60;
pub const MAX_CAPTION_CHARS: usize = 120;

/// One block, tagged by `block`. A block this build doesn't know reads as [`Block::Unknown`],
/// which the app leaves out and `check` refuses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "block", rename_all = "snake_case")]
pub enum Block {
    /// Big figures side by side: "p95 now 910 ms", "14 of 22".
    Stat {
        #[schemars(length(min = 1, max = MAX_STATS))]
        stats: Vec<Stat>,
    },
    /// Bars of done out of total: "Tests passing 14 of 22".
    Progress {
        #[schemars(length(min = 1, max = MAX_BARS))]
        bars: Vec<Bar>,
    },
    /// The state of a few things at a glance: "GitLab rate-limited".
    Pills {
        #[schemars(length(min = 1, max = MAX_PILLS))]
        pills: Vec<Pill>,
    },
    Table(Table),
    List(List),
    Chart(Chart),
    /// Labels and values: "Service checkout".
    Facts {
        #[schemars(length(min = 1, max = MAX_FACTS))]
        facts: Vec<Fact>,
    },
    /// Markdown: paragraphs, **bold**, *italic*, `code`, bullet and numbered lists. Never a
    /// link, an image, HTML or a heading.
    Text {
        #[schemars(length(min = 1, max = MAX_MARKDOWN_CHARS))]
        markdown: String,
    },
    /// A titled group of lines, open or folded: "Queries run 3".
    Section {
        #[schemars(length(min = 1, max = MAX_QUESTION_CHARS))]
        title: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        open: bool,
        #[schemars(length(min = 1, max = MAX_ITEMS), inner(length(min = 1, max = MAX_LINE_CHARS)))]
        lines: Vec<String>,
    },
    /// A field and its button: "Note to Investigator … Send". The words go to the owner.
    Input {
        id: BlockId,
        #[schemars(length(min = 1, max = MAX_PLACEHOLDER_CHARS))]
        placeholder: String,
        #[schemars(length(min = 1, max = MAX_BUTTON_CHARS))]
        button: String,
    },
    Buttons(Buttons),
    Choice(Choice),
    Checklist(Checklist),
    Flow(Flow),
    #[serde(other)]
    #[schemars(skip)]
    Unknown,
}

/// A state, drawn as DESIGN's glyphs: ✓ ok, ✕ failed, a spinner, a clock, an amber dot, a
/// violet dashed ring, the red bell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Glyph {
    Ok,
    Failed,
    Working,
    Waiting,
    NeedsYou,
    Degraded,
    Alert,
    #[serde(other)]
    #[schemars(skip)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Stat {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: Option<String>,
    /// As the source writes it: "910", "14".
    #[schemars(length(min = 1, max = MAX_STAT_CHARS))]
    pub value: String,
    /// "ms", "of 22".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_STAT_CHARS))]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_STAT_NOTE_CHARS))]
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Bar {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: Option<String>,
    pub done: u32,
    /// At least 1, and at least `done`.
    #[schemars(range(min = 1))]
    pub total: u32,
    /// "jobs".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_STAT_CHARS))]
    pub unit: Option<String>,
    pub state: BarState,
    /// Words under its start and its end: "Done", "Ends Fri 18 Dec".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub end: Option<String>,
}

/// Green for what is done, blue for what is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BarState {
    Done,
    Working,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Pill {
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: String,
    pub glyph: Glyph,
    /// "rate-limited".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub note: Option<String>,
}

/// A compact table. The app sorts it by a column marked sortable; `sort` is the order it
/// comes in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Table {
    #[schemars(length(min = 1, max = MAX_COLUMNS))]
    pub columns: Vec<Column>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<Sort>,
    /// Each row has a cell for each column.
    #[schemars(length(max = MAX_ROWS), inner(length(min = 1, max = MAX_COLUMNS)))]
    pub rows: Vec<Vec<Cell>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Column {
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: String,
    #[serde(default, skip_serializing_if = "is_start")]
    pub align: Align,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sortable: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Align {
    #[default]
    Start,
    End,
}

fn is_start(align: &Align) -> bool {
    *align == Align::Start
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Sort {
    /// The column's index.
    pub column: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub descending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Cell {
    /// In tabular grey before the text: "!123".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_LEAD_CHARS))]
    pub lead: Option<String>,
    #[schemars(length(min = 1, max = MAX_LINE_CHARS))]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyph: Option<Glyph>,
}

/// Lines with a glyph, a number or a bullet before each, and a side note.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct List {
    pub marker: Marker,
    #[schemars(length(min = 1, max = MAX_ITEMS))]
    pub items: Vec<ListItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Marker {
    /// Each item's own glyph.
    Glyph,
    Number,
    Bullet,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListItem {
    /// Each item has one when the marker is `glyph`, and none otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyph: Option<Glyph>,
    /// `code` spans show in mono.
    #[schemars(length(min = 1, max = MAX_LINE_CHARS))]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_NOTE_CHARS))]
    pub note: Option<String>,
}

/// A series over time. The latest point is drawn as a dot; the axes come from the points.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Chart {
    pub style: ChartStyle,
    /// "ms".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_STAT_CHARS))]
    pub unit: Option<String>,
    /// In time order: 2 to 500, or to 60 bars.
    #[schemars(length(min = 2, max = MAX_POINTS))]
    pub points: Vec<Point>,
    /// A line chart's dashed guide, in time order: a burndown's ideal.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_POINTS))]
    pub guide: Vec<Point>,
    /// Drawn dashed across: "800".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<Number>,
    /// Moments marked: "v2.31.0".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = MAX_MARKS))]
    pub marks: Vec<Mark>,
    /// A bar chart's one bar in the accent colour, by index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<u16>,
    /// Words under its start and its end: "5xx per 10 min · 09:30" … "11:20".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<Caption>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChartStyle {
    Line,
    Area,
    Bar,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Point {
    pub at: Timestamp,
    pub value: Number,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Mark {
    pub at: Timestamp,
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Caption {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_NOTE_CHARS))]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_NOTE_CHARS))]
    pub end: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Fact {
    #[schemars(length(min = 1, max = MAX_BLOCK_LABEL_CHARS))]
    pub label: String,
    #[schemars(length(min = 1, max = MAX_LINE_CHARS))]
    pub value: String,
    /// The value in mono: "/payments/authorize".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mono: bool,
}

/// A row of buttons, at most one of them primary. With `awaits`, the pin waits on you until
/// one is pressed: a plan's "Ask for changes" and "Approve". A press only answers the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Buttons {
    pub id: BlockId,
    #[schemars(length(min = 1, max = MAX_BUTTONS))]
    pub buttons: Vec<Button>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaits: bool,
    /// The button you pressed: the person's, never the agent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressed: Option<BlockId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Button {
    pub id: BlockId,
    #[schemars(length(min = 1, max = MAX_BUTTON_CHARS))]
    pub label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<ButtonIcon>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ButtonIcon {
    /// "Re-run search".
    Refresh,
}

/// A question and its choices. Until you choose, the pin waits on you; then "You chose …",
/// with Change. It never blocks its agent: `ask_user` is the road for that.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Choice {
    pub id: BlockId,
    #[schemars(length(min = 1, max = MAX_QUESTION_CHARS))]
    pub question: String,
    #[schemars(length(min = 2, max = MAX_CHOICES), inner(length(min = 1, max = MAX_CHOICE_CHARS)))]
    pub choices: Vec<String>,
    /// The choice you made, by index: the person's, never the agent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chosen: Option<u32>,
}

/// Items to tick. Each tick answers the owner; it waits on no one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checklist {
    pub id: BlockId,
    #[schemars(length(min = 1, max = MAX_ITEMS))]
    pub items: Vec<CheckItem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CheckItem {
    pub id: BlockId,
    #[schemars(length(min = 1, max = MAX_LINE_CHARS))]
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// "Reviewer done".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_NOTE_CHARS))]
    pub note: Option<String>,
}

/// Boxes in a row joined by arrows, one of them highlighted, with a note under it and a
/// caption: "checkout → payments → db pool". Drawn by the app: never an image.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Flow {
    #[schemars(length(min = 2, max = MAX_FLOW_BOXES), inner(length(min = 1, max = MAX_FLOW_LABEL_CHARS)))]
    pub boxes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<u8>,
    /// Under the highlighted box: "/payments/authorize".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_FLOW_NOTE_CHARS))]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = MAX_CAPTION_CHARS))]
    pub caption: Option<String>,
}

impl Block {
    /// The id a press names it by: a field's, a row of buttons', a choice's, a checklist's.
    pub fn id(&self) -> Option<&BlockId> {
        match self {
            Self::Input { id, .. } => Some(id),
            Self::Buttons(b) => Some(&b.id),
            Self::Choice(c) => Some(&c.id),
            Self::Checklist(c) => Some(&c.id),
            _ => None,
        }
    }

    /// Whether it waits on you: a choice not made, or buttons that await and weren't pressed.
    pub fn waits(&self) -> bool {
        match self {
            Self::Choice(c) => c.chosen.is_none(),
            Self::Buttons(b) => b.awaits && b.pressed.is_none(),
            _ => false,
        }
    }
}

/// Collects problems at their paths.
pub(super) struct Check<'a> {
    pub problems: &'a mut Vec<Problem>,
}

impl Check<'_> {
    pub fn push(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.problems.push(Problem::new(path, message));
    }

    /// A short text: 1 to `max` characters, nothing hidden or reordered, not blank.
    pub fn text(&mut self, path: &str, text: &str, max: usize) {
        if text.trim().is_empty() {
            self.push(path, "not blank");
        } else if let Some(problem) = short_text_problem(text, max) {
            self.push(path, problem);
        }
    }

    pub fn opt(&mut self, path: &str, text: Option<&String>, max: usize) {
        if let Some(text) = text {
            self.text(path, text, max);
        }
    }

    /// A list of `min` to `max` entries.
    pub fn count(&mut self, path: &str, len: usize, min: usize, max: usize) -> bool {
        if len < min || len > max {
            self.push(path, format!("{min} to {max}"));
            return false;
        }
        true
    }
}

/// Checks `blocks` at `blocks[i]`: their bounds, their ids (unique in the pin, and items in
/// their block), and, when an agent sent them, that nothing of the person's is in them.
pub(super) fn check_blocks(problems: &mut Vec<Problem>, blocks: &[Block], from_agent: bool) {
    let mut check = Check { problems };
    check.count("blocks", blocks.len(), 1, MAX_BLOCKS);
    let mut ids = BTreeSet::new();
    for (i, block) in blocks.iter().enumerate() {
        let at = format!("blocks[{i}]");
        if let Some(id) = block.id()
            && !ids.insert(id.as_str())
        {
            check.push(format!("{at}.id"), "another block of this pin has it");
        }
        if from_agent {
            match block {
                Block::Choice(c) if c.chosen.is_some() => {
                    check.push(format!("{at}.chosen"), "the person's choice, never set");
                }
                Block::Buttons(b) if b.pressed.is_some() => {
                    check.push(format!("{at}.pressed"), "the person's press, never set");
                }
                _ => {}
            }
        }
        check_block(&mut check, &at, block);
    }
}

fn check_block(check: &mut Check, at: &str, block: &Block) {
    let path = |rest: &str| format!("{at}.{rest}");
    match block {
        Block::Stat { stats } => {
            check.count(&path("stats"), stats.len(), 1, MAX_STATS);
            for (n, stat) in stats.iter().enumerate() {
                let p = |f: &str| path(&format!("stats[{n}].{f}"));
                check.opt(&p("label"), stat.label.as_ref(), MAX_BLOCK_LABEL_CHARS);
                check.text(&p("value"), &stat.value, MAX_STAT_CHARS);
                check.opt(&p("unit"), stat.unit.as_ref(), MAX_STAT_CHARS);
                check.opt(&p("note"), stat.note.as_ref(), MAX_STAT_NOTE_CHARS);
            }
        }
        Block::Progress { bars } => {
            check.count(&path("bars"), bars.len(), 1, MAX_BARS);
            for (n, bar) in bars.iter().enumerate() {
                let p = |f: &str| path(&format!("bars[{n}].{f}"));
                check.opt(&p("label"), bar.label.as_ref(), MAX_BLOCK_LABEL_CHARS);
                if bar.total == 0 {
                    check.push(p("total"), "at least 1");
                } else if bar.done > bar.total {
                    check.push(p("done"), "at most total");
                }
                check.opt(&p("unit"), bar.unit.as_ref(), MAX_STAT_CHARS);
                check.opt(&p("start"), bar.start.as_ref(), MAX_BLOCK_LABEL_CHARS);
                check.opt(&p("end"), bar.end.as_ref(), MAX_BLOCK_LABEL_CHARS);
            }
        }
        Block::Pills { pills } => {
            check.count(&path("pills"), pills.len(), 1, MAX_PILLS);
            for (n, pill) in pills.iter().enumerate() {
                let p = |f: &str| path(&format!("pills[{n}].{f}"));
                check.text(&p("label"), &pill.label, MAX_BLOCK_LABEL_CHARS);
                glyph(check, &p("glyph"), Some(pill.glyph));
                check.opt(&p("note"), pill.note.as_ref(), MAX_BLOCK_LABEL_CHARS);
            }
        }
        Block::Table(table) => check_table(check, at, table),
        Block::List(list) => {
            check.count(&path("items"), list.items.len(), 1, MAX_ITEMS);
            for (n, item) in list.items.iter().enumerate() {
                let p = |f: &str| path(&format!("items[{n}].{f}"));
                match (list.marker, item.glyph) {
                    (Marker::Glyph, None) => check.push(p("glyph"), "each item has one"),
                    (Marker::Glyph, g) => glyph(check, &p("glyph"), g),
                    (_, Some(_)) => check.push(p("glyph"), "only with the glyph marker"),
                    (_, None) => {}
                }
                check.text(&p("text"), &item.text, MAX_LINE_CHARS);
                check.opt(&p("note"), item.note.as_ref(), MAX_NOTE_CHARS);
            }
        }
        Block::Chart(chart) => check_chart(check, at, chart),
        Block::Facts { facts } => {
            check.count(&path("facts"), facts.len(), 1, MAX_FACTS);
            for (n, fact) in facts.iter().enumerate() {
                let p = |f: &str| path(&format!("facts[{n}].{f}"));
                check.text(&p("label"), &fact.label, MAX_BLOCK_LABEL_CHARS);
                check.text(&p("value"), &fact.value, MAX_LINE_CHARS);
            }
        }
        Block::Text { markdown } => {
            if let Some(problem) = markdown_problem(markdown) {
                check.push(path("markdown"), problem);
            }
        }
        Block::Section { title, lines, .. } => {
            check.text(&path("title"), title, MAX_QUESTION_CHARS);
            check.count(&path("lines"), lines.len(), 1, MAX_ITEMS);
            for (n, line) in lines.iter().enumerate() {
                check.text(&path(&format!("lines[{n}]")), line, MAX_LINE_CHARS);
            }
        }
        Block::Input {
            placeholder,
            button,
            ..
        } => {
            check.text(&path("placeholder"), placeholder, MAX_PLACEHOLDER_CHARS);
            check.text(&path("button"), button, MAX_BUTTON_CHARS);
        }
        Block::Buttons(row) => {
            check.count(&path("buttons"), row.buttons.len(), 1, MAX_BUTTONS);
            let mut ids = BTreeSet::new();
            for (n, button) in row.buttons.iter().enumerate() {
                let p = |f: &str| path(&format!("buttons[{n}].{f}"));
                if !ids.insert(button.id.as_str()) {
                    check.push(p("id"), "another button of this row has it");
                }
                check.text(&p("label"), &button.label, MAX_BUTTON_CHARS);
            }
            if row.buttons.iter().filter(|b| b.primary).count() > 1 {
                check.push(path("buttons"), "at most one primary");
            }
            if let Some(pressed) = &row.pressed
                && !ids.contains(pressed.as_str())
            {
                check.push(path("pressed"), "one of its buttons");
            }
        }
        Block::Choice(choice) => {
            check.text(&path("question"), &choice.question, MAX_QUESTION_CHARS);
            check.count(&path("choices"), choice.choices.len(), 2, MAX_CHOICES);
            for (n, words) in choice.choices.iter().enumerate() {
                check.text(&path(&format!("choices[{n}]")), words, MAX_CHOICE_CHARS);
            }
            if choice
                .chosen
                .is_some_and(|n| usize::try_from(n).map_or(true, |n| n >= choice.choices.len()))
            {
                check.push(path("chosen"), "one of its choices");
            }
        }
        Block::Checklist(list) => {
            check.count(&path("items"), list.items.len(), 1, MAX_ITEMS);
            let mut ids = BTreeSet::new();
            for (n, item) in list.items.iter().enumerate() {
                let p = |f: &str| path(&format!("items[{n}].{f}"));
                if !ids.insert(item.id.as_str()) {
                    check.push(p("id"), "another item of this checklist has it");
                }
                check.text(&p("text"), &item.text, MAX_LINE_CHARS);
                check.opt(&p("note"), item.note.as_ref(), MAX_NOTE_CHARS);
            }
        }
        Block::Flow(flow) => {
            check.count(&path("boxes"), flow.boxes.len(), 2, MAX_FLOW_BOXES);
            for (n, label) in flow.boxes.iter().enumerate() {
                check.text(&path(&format!("boxes[{n}]")), label, MAX_FLOW_LABEL_CHARS);
            }
            if flow
                .highlight
                .is_some_and(|n| usize::from(n) >= flow.boxes.len())
            {
                check.push(path("highlight"), "one of its boxes");
            }
            if flow.note.is_some() && flow.highlight.is_none() {
                check.push(path("note"), "only under a highlighted box");
            }
            check.opt(&path("note"), flow.note.as_ref(), MAX_FLOW_NOTE_CHARS);
            check.opt(&path("caption"), flow.caption.as_ref(), MAX_CAPTION_CHARS);
        }
        Block::Unknown => check.push(path("block"), "a block this daemon doesn't know"),
    }
}

fn glyph(check: &mut Check, path: &str, glyph: Option<Glyph>) {
    if glyph == Some(Glyph::Unknown) {
        check.push(path, "a glyph this daemon doesn't know");
    }
}

fn check_table(check: &mut Check, at: &str, table: &Table) {
    let path = |rest: &str| format!("{at}.{rest}");
    check.count(&path("columns"), table.columns.len(), 1, MAX_COLUMNS);
    for (n, column) in table.columns.iter().enumerate() {
        check.text(
            &path(&format!("columns[{n}].label")),
            &column.label,
            MAX_BLOCK_LABEL_CHARS,
        );
    }
    if let Some(sort) = table.sort
        && table
            .columns
            .get(usize::from(sort.column))
            .is_none_or(|c| !c.sortable)
    {
        check.push(path("sort.column"), "a sortable column");
    }
    check.count(&path("rows"), table.rows.len(), 0, MAX_ROWS);
    for (r, row) in table.rows.iter().enumerate() {
        if row.len() != table.columns.len() {
            check.push(path(&format!("rows[{r}]")), "a cell for each column");
        }
        for (c, cell) in row.iter().enumerate() {
            let p = |f: &str| path(&format!("rows[{r}][{c}].{f}"));
            check.opt(&p("lead"), cell.lead.as_ref(), MAX_LEAD_CHARS);
            check.text(&p("text"), &cell.text, MAX_LINE_CHARS);
            glyph(check, &p("glyph"), cell.glyph);
        }
    }
}

fn check_chart(check: &mut Check, at: &str, chart: &Chart) {
    let path = |rest: &str| format!("{at}.{rest}");
    let most = if chart.style == ChartStyle::Bar {
        MAX_CHART_BARS
    } else {
        MAX_POINTS
    };
    check.opt(&path("unit"), chart.unit.as_ref(), MAX_STAT_CHARS);
    if check.count(&path("points"), chart.points.len(), 2, most) {
        in_order(check, &path("points"), &chart.points);
    }
    if !chart.guide.is_empty() {
        if chart.style != ChartStyle::Line {
            check.push(path("guide"), "only on a line chart");
        } else if check.count(&path("guide"), chart.guide.len(), 2, MAX_POINTS) {
            in_order(check, &path("guide"), &chart.guide);
        }
    }
    check.count(&path("marks"), chart.marks.len(), 0, MAX_MARKS);
    for (n, mark) in chart.marks.iter().enumerate() {
        check.text(
            &path(&format!("marks[{n}].label")),
            &mark.label,
            MAX_BLOCK_LABEL_CHARS,
        );
    }
    if let Some(accent) = chart.accent
        && (chart.style != ChartStyle::Bar || usize::from(accent) >= chart.points.len())
    {
        check.push(path("accent"), "one bar of a bar chart");
    }
    if let Some(caption) = &chart.caption {
        check.opt(
            &path("caption.start"),
            caption.start.as_ref(),
            MAX_NOTE_CHARS,
        );
        check.opt(&path("caption.end"), caption.end.as_ref(), MAX_NOTE_CHARS);
    }
}

fn in_order(check: &mut Check, path: &str, points: &[Point]) {
    if let Some(n) = points.windows(2).position(|w| w[1].at <= w[0].at) {
        check.push(format!("{path}[{}].at", n + 1), "after the point before");
    }
}

/// Why `markdown` can't be a text block's: blank, over its bound, a hidden or reordering
/// character but a line feed, or what a pin never shows: a link, an image, HTML, a heading.
pub fn markdown_problem(markdown: &str) -> Option<String> {
    if markdown.trim().is_empty() {
        return Some("not blank".to_owned());
    }
    let chars = markdown.chars().count();
    if chars > MAX_MARKDOWN_CHARS {
        return Some(format!("{chars} characters; at most {MAX_MARKDOWN_CHARS}"));
    }
    for line in markdown.split('\n') {
        if let Some(problem) = short_text_problem(line, MAX_MARKDOWN_CHARS) {
            return Some(problem);
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            return Some("no headings".to_owned());
        }
        if trimmed.starts_with('[') && trimmed.contains("]:") {
            return Some("no links".to_owned());
        }
    }
    if markdown.contains("](") || markdown.contains("][") {
        return Some("no links or images".to_owned());
    }
    let bytes = markdown.as_bytes();
    if bytes
        .windows(2)
        .any(|w| w[0] == b'<' && (w[1].is_ascii_alphabetic() || matches!(w[1], b'/' | b'!' | b'?')))
    {
        return Some("no HTML or autolinks".to_owned());
    }
    None
}
