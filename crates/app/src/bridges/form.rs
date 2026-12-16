//! A bridge's settings form (SPEC §14, §9.2, §9.3; frames `bridge-settings` and
//! `bridge-settings-full`), with no window: built from the schema and the values, it holds the
//! person's edits, checks what SPEC has the form check, places the bridge's problems under their
//! fields, and gives the `PUT`.
//!
//! The edits are the window's alone until Save (I5): nothing here is stored or sent. A secret's
//! typed text is never here either: a field only says it is being replaced, and the view hands
//! the text to [`SettingsForm::put`] once, at Save.

use std::collections::BTreeMap;
use std::fmt;

use armageddon_proto::ids::{Name, Revision};
use armageddon_proto::settings::{
    Choice, ListSetting, NumberRange, Secret, SettingKind, SettingNode, SettingsGet, SettingsPut,
    SettingsSchema, StringFormat,
};
use serde_json::{Map, Number, Value};

/// What a set secret shows as in Edit as JSON.
pub const MASK: &str = "••••••••";

/// Where a value is: `auth.token`, `channels[0]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Path(pub Vec<Step>);

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Step {
    Key(String),
    Index(usize),
}

impl Path {
    /// Reads `auth.token`, `channels[0]` or `a.b[2].c`; `None` for anything else. An empty
    /// path, or `/`, is the root.
    pub fn parse(text: &str) -> Option<Path> {
        let text = text.trim();
        if text.is_empty() || text == "/" {
            return Some(Path(Vec::new()));
        }
        let mut steps = Vec::new();
        for part in text.split('.') {
            let (key, mut rest) = match part.find('[') {
                Some(at) => part.split_at(at),
                None => (part, ""),
            };
            if key.contains(']') || (key.is_empty() && (rest.is_empty() || !steps.is_empty())) {
                return None;
            }
            if !key.is_empty() {
                steps.push(Step::Key(key.to_owned()));
            }
            while !rest.is_empty() {
                let inner = rest.strip_prefix('[')?;
                let end = inner.find(']')?;
                let (number, after) = inner.split_at(end);
                steps.push(Step::Index(number.parse().ok()?));
                rest = after.strip_prefix(']')?;
            }
        }
        Some(Path(steps))
    }

    fn keys(keys: &[String]) -> Path {
        Path(keys.iter().cloned().map(Step::Key).collect())
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (ix, step) in self.0.iter().enumerate() {
            match step {
                Step::Key(key) if ix == 0 => f.write_str(key)?,
                Step::Key(key) => write!(f, ".{key}")?,
                Step::Index(i) => write!(f, "[{i}]")?,
            }
        }
        Ok(())
    }
}

/// What a field is drawn as: one for each row of SPEC §14's table.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text,
    Multiline,
    Url,
    /// Write-only: "Set" or "Not set", Replace… and Clear.
    Secret,
    Dropdown(Vec<Choice>),
    Integer(NumberRange),
    Number(NumberRange),
    Switch,
    /// An editable list, with "Add {singular}" (or "Add").
    List {
        singular: Option<String>,
    },
    /// A multi-select, as checks.
    Checks(Vec<Choice>),
    /// Outside the subset, or a value the field can't hold: a JSON editor for this field.
    Raw,
}

/// A secret field's edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretEdit {
    Keep,
    /// A new value is being typed; the view holds it.
    Replace,
    Clear,
}

/// A field's value as the person edits it.
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    /// Text, URL, dropdown, number, or a raw field's JSON text.
    Text(String),
    Bool(bool),
    List(Vec<String>),
    /// A multi-select's chosen values.
    Chosen(Vec<String>),
    Secret {
        set: bool,
        edit: SecretEdit,
    },
}

/// What a field is checked against (SPEC §14).
#[derive(Clone, Debug, Default, PartialEq)]
struct Bounds {
    min_length: Option<u64>,
    max_length: Option<u64>,
    range: NumberRange,
    list: ListSetting,
}

/// A problem under a field: the app's words for a check, or the bridge's own message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub message: String,
    /// The list item it is under, for a list.
    pub item: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub path: Vec<String>,
    /// `title`, else the property's name.
    pub title: String,
    pub description: Option<String>,
    /// The first of `examples`.
    pub placeholder: Option<String>,
    pub kind: FieldKind,
    pub read_only: bool,
    pub required: bool,
    pub unit: Option<String>,
    pub draft: Draft,
    original: Draft,
    /// The schema's `default`: what applies while the key is left out (SPEC §9.3).
    default: Option<Value>,
    /// The values leave the key out and the person hasn't set it: a switch, dropdown, list or
    /// checks shows the default's state, and the key stays out of `values`. (A field that
    /// can be empty stands for no key by being empty.)
    pub left_out: bool,
    original_left_out: bool,
    bounds: Bounds,
    /// The bridge's, from its last 422; gone once the field is edited.
    bridge: Vec<Problem>,
    /// Edited since the form was built, or a Save was tried: its checks show.
    touched: bool,
    /// A secret in Replace has text typed (the view says so as it changes; the form never
    /// sees the text).
    typed: bool,
}

impl Field {
    pub fn is_changed(&self) -> bool {
        self.draft != self.original || self.left_out != self.original_left_out
    }

    /// A secret in Replace with nothing typed: Save can't replace it with anything.
    fn empty_replace(&self) -> bool {
        matches!(
            self.draft,
            Draft::Secret {
                edit: SecretEdit::Replace,
                ..
            }
        ) && !self.typed
    }

    /// The dotted path, as SPEC names a secret: `auth.token`.
    pub fn name(&self) -> String {
        self.path.join(".")
    }

    /// The value the draft stands for; `None` when it leaves the key out (an empty text, an
    /// unparsable number, an empty raw field) or is a secret.
    fn value(&self) -> Option<Value> {
        if self.left_out {
            return None;
        }
        match (&self.kind, &self.draft) {
            (_, Draft::Secret { .. }) => None,
            (FieldKind::Integer(_), Draft::Text(text)) => {
                text.trim().parse::<i64>().ok().map(Value::from)
            }
            (FieldKind::Number(_), Draft::Text(text)) => text
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(Number::from_f64)
                .map(Value::Number),
            (FieldKind::Raw, Draft::Text(text)) if text.trim().is_empty() => None,
            (FieldKind::Raw, Draft::Text(text)) => serde_json::from_str(text).ok(),
            (_, Draft::Text(text)) if text.is_empty() => None,
            (_, Draft::Text(text)) => Some(Value::String(text.clone())),
            (_, Draft::Bool(on)) => Some(Value::Bool(*on)),
            (_, Draft::List(items)) => Some(Value::Array(
                items
                    .iter()
                    .filter(|i| !i.is_empty())
                    .cloned()
                    .map(Value::String)
                    .collect(),
            )),
            (FieldKind::Checks(choices), Draft::Chosen(chosen)) => Some(Value::Array(
                choices
                    .iter()
                    .filter(|c| chosen.contains(&c.value))
                    .map(|c| Value::String(c.value.clone()))
                    .collect(),
            )),
            (_, Draft::Chosen(chosen)) => Some(Value::Array(
                chosen.iter().cloned().map(Value::String).collect(),
            )),
        }
    }

    /// The app's checks of the draft (SPEC §14): `minLength`, `maxLength`, `minimum`,
    /// `maximum`, `minItems`, `maxItems`, `uniqueItems`, `required`, a number that reads, and
    /// JSON that parses. A `pattern` is the daemon's to check.
    fn checks(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        let field = |message: String| Problem {
            message,
            item: None,
        };
        let b = &self.bounds;
        match (&self.kind, &self.draft) {
            (FieldKind::Secret, Draft::Secret { set, edit }) => {
                let none = match edit {
                    SecretEdit::Keep => !set,
                    SecretEdit::Clear => true,
                    SecretEdit::Replace => false,
                };
                if self.required && none {
                    problems.push(field("Needs a value".into()));
                }
            }
            (FieldKind::Integer(range) | FieldKind::Number(range), Draft::Text(text)) => {
                let text = text.trim();
                if text.is_empty() {
                    if self.required {
                        problems.push(field("Needs a value".into()));
                    }
                } else {
                    let whole = matches!(self.kind, FieldKind::Integer(_));
                    let number = if whole {
                        text.parse::<i64>().ok().map(|n| n as f64)
                    } else {
                        text.parse::<f64>().ok().filter(|n| n.is_finite())
                    };
                    match number {
                        None if whole => problems.push(field("A whole number".into())),
                        None => problems.push(field("A number".into())),
                        Some(n) => {
                            let unit = |bound: &Number| match &self.unit {
                                Some(unit) => format!("{bound} {unit}"),
                                None => bound.to_string(),
                            };
                            if let Some(min) = &range.minimum
                                && min.as_f64().is_some_and(|min| n < min)
                            {
                                problems.push(field(format!("At least {}", unit(min))));
                            }
                            if let Some(max) = &range.maximum
                                && max.as_f64().is_some_and(|max| n > max)
                            {
                                problems.push(field(format!("At most {}", unit(max))));
                            }
                        }
                    }
                }
            }
            (FieldKind::Raw, Draft::Text(text)) => {
                if let Err(e) = (!text.trim().is_empty())
                    .then(|| serde_json::from_str::<Value>(text))
                    .transpose()
                {
                    problems.push(field(format!("Not JSON: {e}")));
                } else if self.required && text.trim().is_empty() {
                    problems.push(field("Needs a value".into()));
                }
            }
            (_, Draft::Text(text)) => {
                let chars = text.chars().count() as u64;
                if text.is_empty() {
                    if self.required {
                        problems.push(field("Needs a value".into()));
                    }
                } else {
                    if let Some(min) = b.min_length
                        && chars < min
                    {
                        problems.push(field(format!("At least {}", count(min, "character"))));
                    }
                    if let Some(max) = b.max_length
                        && chars > max
                    {
                        problems.push(field(format!("At most {}", count(max, "character"))));
                    }
                }
            }
            (_, Draft::List(items)) => {
                let filled: Vec<&String> = items.iter().filter(|i| !i.is_empty()).collect();
                self.count_checks(filled.len() as u64, &mut problems);
                if b.list.unique {
                    for (ix, item) in items.iter().enumerate() {
                        if !item.is_empty() && items[..ix].contains(item) {
                            problems.push(Problem {
                                message: "Already in the list".into(),
                                item: Some(ix),
                            });
                        }
                    }
                }
            }
            (_, Draft::Chosen(chosen)) => self.count_checks(chosen.len() as u64, &mut problems),
            _ => {}
        }
        problems
    }

    fn count_checks(&self, n: u64, problems: &mut Vec<Problem>) {
        let what = |n: u64| match &self.kind {
            FieldKind::List {
                singular: Some(one),
            } => count(n, one),
            FieldKind::Checks(_) => count(n, singular(&self.title).as_deref().unwrap_or("item")),
            _ => count(n, "item"),
        };
        let b = &self.bounds.list;
        let min = b.min_items.or(self.required.then_some(1));
        if let Some(min) = min
            && n < min
        {
            problems.push(Problem {
                message: format!("At least {}", what(min)),
                item: None,
            });
        }
        if let Some(max) = b.max_items
            && n > max
        {
            problems.push(Problem {
                message: format!("At most {}", what(max)),
                item: None,
            });
        }
    }
}

/// "1 character", "40 characters".
fn count(n: u64, one: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {one}s")
    }
}

/// A group of the form: the root's own fields first (no title), then one for each object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: Option<String>,
    /// Indices into [`SettingsForm::fields`], in form order.
    pub fields: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SettingsForm {
    /// The bridge's name, for Edit as JSON's words.
    name: String,
    base: Revision,
    /// The values as the bridge gave them, with Edit as JSON's edits laid over.
    doc: Map<String, Value>,
    original_doc: Map<String, Value>,
    /// Each object's keys in form order, for Edit as JSON: by path.
    order: BTreeMap<Vec<String>, Vec<String>>,
    fields: Vec<Field>,
    sections: Vec<Section>,
    /// The bridge's problems no field can hold: "path: message".
    top: Vec<String>,
    /// The JSON view's text as last edited, and why it doesn't read; `None` while it shows
    /// the form's values.
    json: Option<(String, Option<String>)>,
    /// A Save was tried: every field's checks show.
    tried: bool,
}

impl SettingsForm {
    pub fn new(schema: &SettingsSchema, got: &SettingsGet, name: &str) -> Self {
        let doc: Map<String, Value> = got
            .values
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
            .collect();
        let secrets_set: Vec<&str> = got.secrets_set.iter().map(|n| n.as_str()).collect();
        let mut form = SettingsForm {
            name: name.to_owned(),
            base: got.revision.clone(),
            original_doc: doc.clone(),
            doc,
            order: BTreeMap::new(),
            fields: Vec::new(),
            sections: Vec::new(),
            top: Vec::new(),
            json: None,
            tried: false,
        };
        let mut root = Section {
            title: None,
            fields: Vec::new(),
        };
        let mut nested = Vec::new();
        match &schema.root.kind {
            SettingKind::Object { properties } => {
                form.add_object(&[], properties, &secrets_set, &mut root, &mut nested, true)
            }
            // A root that isn't an object is one raw field for the whole of `values`.
            _ => {
                let value = Value::Object(form.doc.clone());
                let ix = form.push(
                    Vec::new(),
                    "Settings",
                    false,
                    &schema.root,
                    Some(&value),
                    &secrets_set,
                );
                root.fields.push(ix);
            }
        }
        if !root.fields.is_empty() {
            form.sections.push(root);
        }
        form.sections.extend(nested);
        // A secret is never a value (SPEC §9.2), whatever a bridge puts there: not shown in
        // Edit as JSON, not sent back. Whether it is set comes from `secrets_set` alone.
        let secrets: Vec<Vec<String>> = form
            .fields
            .iter()
            .filter(|f| matches!(f.kind, FieldKind::Secret))
            .map(|f| f.path.clone())
            .collect();
        // A null is a key left out (SPEC §9.3): not sent back as null.
        let nulls: Vec<Vec<String>> = form
            .fields
            .iter()
            .filter(|f| get(&form.doc, &f.path).is_some_and(Value::is_null))
            .map(|f| f.path.clone())
            .collect();
        for path in secrets.iter().chain(&nulls) {
            remove(&mut form.doc, path);
            remove(&mut form.original_doc, path);
        }
        form
    }

    /// Adds an object's fields to `section` and its groups to `nested`. With `in_place` (the
    /// root), each group sits where its `x-order` puts it: the fields before it go out as a
    /// section of their own first, and those after it start another.
    fn add_object(
        &mut self,
        at: &[String],
        properties: &[armageddon_proto::settings::Property],
        secrets_set: &[&str],
        section: &mut Section,
        nested: &mut Vec<Section>,
        in_place: bool,
    ) {
        let flush = |section: &mut Section, nested: &mut Vec<Section>| {
            if in_place && !section.fields.is_empty() {
                nested.push(Section {
                    title: section.title.clone(),
                    fields: std::mem::take(&mut section.fields),
                });
            }
        };
        self.order.insert(
            at.to_vec(),
            properties.iter().map(|p| p.name.clone()).collect(),
        );
        for property in properties {
            let mut path = at.to_vec();
            path.push(property.name.clone());
            let title = property
                .node
                .title
                .clone()
                .unwrap_or_else(|| property.name.clone());
            match &property.node.kind {
                SettingKind::Object { properties } => {
                    flush(section, nested);
                    let mut inner = Section {
                        title: Some(title),
                        fields: Vec::new(),
                    };
                    let mut deeper = Vec::new();
                    self.add_object(
                        &path,
                        properties,
                        secrets_set,
                        &mut inner,
                        &mut deeper,
                        false,
                    );
                    nested.push(inner);
                    nested.extend(deeper);
                }
                _ => {
                    let value = get(&self.doc, &path).cloned();
                    let ix = self.push(
                        path,
                        &title,
                        property.required,
                        &property.node,
                        value.as_ref(),
                        secrets_set,
                    );
                    section.fields.push(ix);
                }
            }
        }
        flush(section, nested);
    }

    fn push(
        &mut self,
        path: Vec<String>,
        title: &str,
        required: bool,
        node: &SettingNode,
        value: Option<&Value>,
        secrets_set: &[&str],
    ) -> usize {
        let mut bounds = Bounds::default();
        let mut kind = match &node.kind {
            SettingKind::String(s) => {
                bounds.min_length = s.min_length;
                bounds.max_length = s.max_length;
                match (&s.format, s.choices.is_empty()) {
                    (StringFormat::Secret, _) => FieldKind::Secret,
                    (_, false) => FieldKind::Dropdown(s.choices.clone()),
                    (StringFormat::Multiline, _) => FieldKind::Multiline,
                    (StringFormat::Uri, _) => FieldKind::Url,
                    _ => FieldKind::Text,
                }
            }
            SettingKind::Integer(range) => {
                bounds.range = range.clone();
                FieldKind::Integer(range.clone())
            }
            SettingKind::Number(range) => {
                bounds.range = range.clone();
                FieldKind::Number(range.clone())
            }
            SettingKind::Boolean => FieldKind::Switch,
            SettingKind::StringList(list) => {
                bounds.list = list.clone();
                if list.choices.is_empty() {
                    FieldKind::List {
                        singular: singular(title),
                    }
                } else {
                    FieldKind::Checks(list.choices.clone())
                }
            }
            SettingKind::Raw(_) | SettingKind::Object { .. } => FieldKind::Raw,
        };
        let name = path.join(".");
        let value = value.filter(|v| !v.is_null());
        let (draft, left_out) = match value {
            None => left_out_draft(&kind, node.default.as_ref()),
            Some(value) => match draft_of(&kind, Some(value)) {
                Some(draft) => (draft, false),
                // A value the field can't hold is kept as it is, in a JSON editor.
                None => {
                    kind = FieldKind::Raw;
                    (raw_draft(Some(value)), false)
                }
            },
        };
        // A secret is never in the values, and never left out: Set or Not set stands for it.
        let (draft, left_out) = match kind {
            FieldKind::Secret => (
                Draft::Secret {
                    set: secrets_set.contains(&name.as_str()),
                    edit: SecretEdit::Keep,
                },
                false,
            ),
            _ => (draft, left_out),
        };
        self.fields.push(Field {
            path,
            title: title.to_owned(),
            description: node.description.clone(),
            // What applies when the field is left empty: its default, else an example.
            placeholder: node
                .default
                .as_ref()
                .filter(|_| empties(&kind))
                .or(node.examples.first())
                .map(|e| match e {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }),
            kind,
            read_only: node.read_only,
            required,
            unit: node.unit.clone(),
            original: draft.clone(),
            draft,
            default: node.default.clone(),
            left_out,
            original_left_out: left_out,
            bounds,
            bridge: Vec::new(),
            touched: false,
            typed: false,
        });
        self.fields.len() - 1
    }

    pub fn base(&self) -> &Revision {
        &self.base
    }

    pub fn fields(&self) -> &[Field] {
        &self.fields
    }

    pub fn sections(&self) -> &[Section] {
        &self.sections
    }

    /// The field at `path`, by its dotted name.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.name() == name)
    }

    /// Sets a field's draft, as the person edits it. A read-only field takes no edit.
    pub fn edit(&mut self, ix: usize, draft: Draft) {
        let Some(field) = self.fields.get_mut(ix) else {
            return;
        };
        if field.read_only {
            return;
        }
        field.draft = draft;
        field.left_out = false;
        field.touched = true;
        field.typed = false;
        field.bridge.clear();
        self.json = None;
    }

    /// Whether the secret at `ix`, in Replace, has text typed: the view says so as it
    /// changes, and when it empties the field.
    pub fn secret_typed(&mut self, ix: usize, typed: bool) {
        if let Some(field) = self.fields.get_mut(ix) {
            field.typed = typed;
        }
    }

    /// A list's `+ Add …`: an empty item at its end.
    pub fn add_item(&mut self, ix: usize) {
        if let Some(Draft::List(mut items)) = self.fields.get(ix).map(|f| f.draft.clone()) {
            items.push(String::new());
            self.edit(ix, Draft::List(items));
        }
    }

    pub fn remove_item(&mut self, ix: usize, item: usize) {
        if let Some(Draft::List(mut items)) = self.fields.get(ix).map(|f| f.draft.clone())
            && item < items.len()
        {
            items.remove(item);
            self.edit(ix, Draft::List(items));
        }
    }

    pub fn set_item(&mut self, ix: usize, item: usize, text: String) {
        if let Some(Draft::List(mut items)) = self.fields.get(ix).map(|f| f.draft.clone())
            && let Some(slot) = items.get_mut(item)
        {
            *slot = text;
            self.edit(ix, Draft::List(items));
        }
    }

    /// A multi-select's check, on or off.
    pub fn toggle(&mut self, ix: usize, value: &str) {
        if let Some(Draft::Chosen(mut chosen)) = self.fields.get(ix).map(|f| f.draft.clone()) {
            match chosen.iter().position(|c| c == value) {
                Some(at) => {
                    chosen.remove(at);
                }
                None => chosen.push(value.to_owned()),
            }
            self.edit(ix, Draft::Chosen(chosen));
        }
    }

    /// A secret's Replace…, Clear, or back to as it was.
    pub fn secret(&mut self, ix: usize, edit: SecretEdit) {
        if let Some(Draft::Secret { set, .. }) = self.fields.get(ix).map(|f| f.draft.clone()) {
            self.edit(ix, Draft::Secret { set, edit });
        }
    }

    /// Whether anything differs from what the bridge gave.
    pub fn is_changed(&self) -> bool {
        self.fields.iter().any(Field::is_changed) || self.doc != self.original_doc
    }

    /// The fields changed, by title.
    pub fn changed_titles(&self) -> Vec<String> {
        self.fields
            .iter()
            .filter(|f| f.is_changed())
            .map(|f| f.title.clone())
            .collect()
    }

    /// Revert: as the bridge gave it.
    pub fn revert(&mut self) {
        for field in &mut self.fields {
            field.draft = field.original.clone();
            field.left_out = field.original_left_out;
            field.touched = false;
            field.bridge.clear();
        }
        self.doc = self.original_doc.clone();
        self.json = None;
        self.top.clear();
        self.tried = false;
    }

    /// The problems shown under field `ix`: the bridge's, then the app's checks once it has
    /// been edited or a Save tried.
    pub fn problems(&self, ix: usize) -> Vec<Problem> {
        let Some(field) = self.fields.get(ix) else {
            return Vec::new();
        };
        let mut problems = field.bridge.clone();
        if field.touched || self.tried {
            problems.extend(field.checks());
        }
        // Said once Save is tried, not as Replace… opens.
        if self.tried && field.empty_replace() {
            problems.push(Problem {
                message: "Needs a value".into(),
                item: None,
            });
        }
        problems
    }

    /// The first of the app's own refusals that shows, in the form's order: its field and
    /// "name: message", for Edit as JSON to name and ⌘S to bring into view. The bridge's
    /// problems aren't among them: they don't hold Save back.
    pub fn first_problem(&self) -> Option<(usize, String)> {
        self.sections
            .iter()
            .flat_map(|s| s.fields.iter().copied())
            .find_map(|ix| {
                let field = self.fields.get(ix)?;
                let check = (field.touched || self.tried)
                    .then(|| field.checks().into_iter().next())
                    .flatten()
                    .or_else(|| {
                        (self.tried && field.empty_replace()).then(|| Problem {
                            message: "Needs a value".into(),
                            item: None,
                        })
                    })?;
                let name = match check.item {
                    Some(item) => format!("{}.{item}", field.name()),
                    None => field.name(),
                };
                Some((ix, format!("{name}: {}", check.message)))
            })
    }

    /// The bridge's problems no field holds, as "path: message", for the top of the form.
    pub fn top_problems(&self) -> &[String] {
        &self.top
    }

    /// Whether every check passes, the JSON view included.
    pub fn passes(&self) -> bool {
        self.json_error().is_none()
            && self
                .fields
                .iter()
                .all(|f| f.checks().is_empty() && !f.empty_replace())
    }

    /// Save is enabled: something changed and none of the app's checks fails where it shows.
    /// The bridge's problems don't hold it back: it decides again at each Save (frame
    /// `bridge-settings` keeps Save enabled under its problem).
    pub fn can_save(&self) -> bool {
        self.is_changed()
            && self.json_error().is_none()
            && self
                .fields
                .iter()
                .all(|f| !f.touched || f.checks().is_empty())
    }

    /// Save is pressed: every field's checks show, and whether they all pass.
    pub fn try_save(&mut self) -> bool {
        self.tried = true;
        self.passes()
    }

    /// The `PUT` (SPEC §9.3): `values` complete, as the bridge gave them with each edit laid
    /// over; `secrets` only those replaced (with `secret(ix)`'s text, the one place it is
    /// read) or cleared.
    pub fn put(&self, secret: impl Fn(usize) -> Option<Secret>) -> SettingsPut {
        let mut doc = self.doc.clone();
        let mut secrets = BTreeMap::new();
        for (ix, field) in self.fields.iter().enumerate() {
            match &field.draft {
                Draft::Secret { edit, .. } => {
                    let Ok(name) = Name::try_from(field.name()) else {
                        continue;
                    };
                    match edit {
                        SecretEdit::Keep => {}
                        SecretEdit::Clear => {
                            secrets.insert(name, None);
                        }
                        SecretEdit::Replace => {
                            if let Some(typed) = secret(ix).filter(|s| !s.expose().is_empty()) {
                                secrets.insert(name, Some(typed));
                            }
                        }
                    }
                }
                _ if field.is_changed() => match field.value() {
                    Some(value) => set_value(&mut doc, &field.path, value),
                    None => remove(&mut doc, &field.path),
                },
                _ => {}
            }
        }
        SettingsPut {
            base_revision: self.base.clone(),
            values: doc
                .into_iter()
                .filter_map(|(k, v)| Name::try_from(k).ok().map(|k| (k, v)))
                .collect(),
            secrets,
        }
    }

    /// A Save's 200: what was sent is what the bridge has now, at `revision`.
    pub fn saved(&mut self, put: &SettingsPut, revision: Revision) {
        self.doc = put
            .values
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.clone()))
            .collect();
        self.original_doc = self.doc.clone();
        for field in &mut self.fields {
            if let Draft::Secret { set, edit } = &mut field.draft {
                match edit {
                    SecretEdit::Replace
                        if put.secrets.contains_key(field.path.join(".").as_str()) =>
                    {
                        *set = true
                    }
                    SecretEdit::Clear => *set = false,
                    _ => {}
                }
                *edit = SecretEdit::Keep;
            }
            field.original = field.draft.clone();
            field.original_left_out = field.left_out;
            field.touched = false;
            field.bridge.clear();
        }
        self.base = revision;
        self.json = None;
        self.top.clear();
        self.tried = false;
    }

    /// A Save's 422 (SPEC §9.3): each problem under its field by its path; a list's item under
    /// that item; one the form can't place at the top, with its path.
    pub fn place(&mut self, problems: &[(String, String)]) {
        self.top.clear();
        for field in &mut self.fields {
            field.bridge.clear();
        }
        for (path_text, message) in problems {
            let placed = Path::parse(path_text).and_then(|path| self.holder(&path));
            match placed {
                Some((ix, item, inner)) => {
                    let message = match inner {
                        Some(inner) => format!("{inner}: {message}"),
                        None => message.clone(),
                    };
                    self.fields[ix].bridge.push(Problem { message, item });
                }
                None if path_text.trim().is_empty() || path_text.trim() == "/" => {
                    self.top.push(message.clone())
                }
                None => self.top.push(format!("{path_text}: {message}")),
            }
        }
    }

    /// The field that holds `path`: the field itself, a list's item, or a place inside a raw
    /// field (said with the problem).
    fn holder(&self, path: &Path) -> Option<(usize, Option<usize>, Option<String>)> {
        self.fields.iter().enumerate().find_map(|(ix, field)| {
            let own = Path::keys(&field.path);
            let rest = path.0.strip_prefix(own.0.as_slice())?;
            match (&field.kind, rest) {
                (_, []) => Some((ix, None, None)),
                (FieldKind::List { .. } | FieldKind::Checks(_), [Step::Index(i)]) => {
                    let item = matches!(field.kind, FieldKind::List { .. }).then_some(*i);
                    Some((ix, item, None))
                }
                (FieldKind::Raw, _) => Some((ix, None, Some(path.to_string()))),
                _ => None,
            }
        })
    }

    /// Edit as JSON's text: the values the form stands for, in form order, a set secret as
    /// [`MASK`]. As last typed while that doesn't read.
    pub fn json_text(&self) -> String {
        if let Some((text, Some(_))) = &self.json {
            return text.clone();
        }
        let mut doc = self.doc.clone();
        for field in &self.fields {
            match &field.draft {
                Draft::Secret { set, edit } => {
                    let shown = match edit {
                        SecretEdit::Keep => *set,
                        SecretEdit::Replace => true,
                        SecretEdit::Clear => false,
                    };
                    if shown {
                        set_value(&mut doc, &field.path, Value::String(MASK.into()));
                    }
                }
                _ if field.is_changed() => match field.value() {
                    Some(value) => set_value(&mut doc, &field.path, value),
                    None => remove(&mut doc, &field.path),
                },
                _ => {}
            }
        }
        let mut out = String::new();
        self.write_object(&doc, &[], 0, &mut out);
        out
    }

    /// Why Edit as JSON's text doesn't read, if it doesn't.
    /// Edit as JSON folded shut: text that didn't read goes with it, and no longer holds Save
    /// back unseen. Open again, it shows the form's values.
    pub fn close_json(&mut self) {
        if self.json_error().is_some() {
            self.json = None;
        }
    }

    pub fn json_error(&self) -> Option<&str> {
        self.json.as_ref().and_then(|(_, e)| e.as_deref())
    }

    /// Edit as JSON's text changed: when it reads, each field the form draws takes its value
    /// from it, and the rest of it is what the form sends. A secret can't be edited there: its
    /// value must stay as shown.
    pub fn edit_json(&mut self, text: &str) {
        let parsed: Result<Map<String, Value>, String> = match serde_json::from_str::<Value>(text) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err("Not an object".into()),
            Err(e) => Err(format!("Not JSON: {e}")),
        };
        let mut doc = match parsed {
            Ok(doc) => doc,
            Err(why) => {
                self.json = Some((text.to_owned(), Some(why)));
                return;
            }
        };
        // Secrets first: each must be as shown, and none reaches `values`.
        for field in &self.fields {
            if let Draft::Secret { set, edit } = &field.draft {
                let shown = match edit {
                    SecretEdit::Keep => *set,
                    SecretEdit::Replace => true,
                    SecretEdit::Clear => false,
                };
                let there = get(&doc, &field.path);
                let as_shown = match there {
                    Some(Value::String(s)) => shown && s == MASK,
                    None => !shown,
                    _ => false,
                };
                if !as_shown {
                    self.json = Some((
                        text.to_owned(),
                        Some(format!(
                            "{}: a secret is changed with Replace… or Clear, not here",
                            field.name()
                        )),
                    ));
                    return;
                }
                remove(&mut doc, &field.path);
            }
        }
        if let Some(key) = self.unknown_key(&doc, &[]) {
            self.json = Some((
                text.to_owned(),
                Some(format!("{key}: not a setting of {}", self.name)),
            ));
            return;
        }
        for field in &self.fields {
            if field.read_only && get(&doc, &field.path) != get(&self.original_doc, &field.path) {
                self.json = Some((
                    text.to_owned(),
                    Some(format!("{}: can't be changed", field.name())),
                ));
                return;
            }
        }
        for ix in 0..self.fields.len() {
            if matches!(self.fields[ix].draft, Draft::Secret { .. }) {
                continue;
            }
            let value = get(&doc, &self.fields[ix].path)
                .filter(|v| !v.is_null())
                .cloned();
            let field = &self.fields[ix];
            let (draft, left_out) = match &value {
                // Left out: back to its default (SPEC §9.3), and not sent.
                None => left_out_draft(&field.kind, field.default.as_ref()),
                Some(value) => match draft_of(&field.kind, Some(value)) {
                    Some(draft) => (draft, false),
                    None if field.kind == FieldKind::Raw => (raw_draft(Some(value)), false),
                    None => {
                        self.json = Some((
                            text.to_owned(),
                            Some(format!("{}: not a value this field takes", field.name())),
                        ));
                        return;
                    }
                },
            };
            if draft != field.draft || left_out != field.left_out {
                let field = &mut self.fields[ix];
                field.draft = draft;
                field.left_out = left_out;
                field.touched = true;
                field.bridge.clear();
            }
        }
        // What the fields hold is theirs; the rest is kept as typed.
        for field in &self.fields {
            if !matches!(field.draft, Draft::Secret { .. }) {
                match get(&self.original_doc, &field.path) {
                    Some(original) => set_value(&mut doc, &field.path, original.clone()),
                    None => remove(&mut doc, &field.path),
                }
            }
        }
        self.doc = doc;
        self.json = Some((text.to_owned(), None));
    }

    /// The first key of `map` (the object at `at`) that the schema doesn't name and the bridge
    /// didn't give, by its dotted path. Under a raw field, or an object the schema doesn't
    /// describe, anything goes.
    fn unknown_key(&self, map: &Map<String, Value>, at: &[String]) -> Option<String> {
        // An object the schema gives no properties is a map: any key goes, the bridge judges it.
        let known = self.order.get(at).filter(|known| !known.is_empty())?;
        let given = if at.is_empty() {
            Some(&self.original_doc)
        } else {
            match get(&self.original_doc, at) {
                Some(Value::Object(given)) => Some(given),
                _ => None,
            }
        };
        for (key, value) in map {
            let mut path = at.to_vec();
            path.push(key.clone());
            if !known.contains(key) && !given.is_some_and(|g| g.contains_key(key)) {
                return Some(path.join("."));
            }
            if let Value::Object(inner) = value
                && let Some(unknown) = self.unknown_key(inner, &path)
            {
                return Some(unknown);
            }
        }
        None
    }

    fn write_object(
        &self,
        map: &Map<String, Value>,
        at: &[String],
        depth: usize,
        out: &mut String,
    ) {
        if map.is_empty() {
            out.push_str("{}");
            return;
        }
        let order = self.order.get(at);
        let mut keys: Vec<&String> = order
            .into_iter()
            .flatten()
            .filter(|k| map.contains_key(*k))
            .collect();
        let mut rest: Vec<&String> = map.keys().filter(|k| !keys.contains(k)).collect();
        rest.sort();
        keys.extend(rest);
        out.push_str("{\n");
        for (i, key) in keys.iter().enumerate() {
            let Some(value) = map.get(*key) else {
                continue;
            };
            out.push_str(&"  ".repeat(depth + 1));
            out.push_str(&Value::String((*key).clone()).to_string());
            out.push_str(": ");
            match value {
                Value::Object(inner) => {
                    let mut path = at.to_vec();
                    path.push((*key).clone());
                    self.write_object(inner, &path, depth + 1, out);
                }
                Value::Array(items) if items.iter().all(|i| !i.is_object() && !i.is_array()) => {
                    // A list of plain values on one line, as the frame has it.
                    let items: Vec<String> = items.iter().map(Value::to_string).collect();
                    out.push('[');
                    out.push_str(&items.join(", "));
                    out.push(']');
                }
                other => {
                    let text = serde_json::to_string_pretty(other).unwrap_or_default();
                    let pad = "  ".repeat(depth + 1);
                    out.push_str(&text.replace('\n', &format!("\n{pad}")));
                }
            }
            if i + 1 < keys.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str(&"  ".repeat(depth));
        out.push('}');
    }
}

/// Whether the field stands for no key by being empty: text, numbers and raw JSON.
fn empties(kind: &FieldKind) -> bool {
    matches!(
        kind,
        FieldKind::Text
            | FieldKind::Multiline
            | FieldKind::Url
            | FieldKind::Integer(_)
            | FieldKind::Number(_)
            | FieldKind::Raw
    )
}

/// A field's draft for a key left out, and whether it is `left_out`: one that can be empty is
/// (its default is its placeholder); a switch, dropdown, list or checks shows its default's
/// state.
fn left_out_draft(kind: &FieldKind, default: Option<&Value>) -> (Draft, bool) {
    if empties(kind) {
        return (raw_draft(None), false);
    }
    let draft = default
        .and_then(|d| draft_of(kind, Some(d)))
        .or_else(|| draft_of(kind, None))
        .unwrap_or_else(|| raw_draft(None));
    (draft, true)
}

/// A field's draft from its value; `None` when the value is one the field can't hold.
fn draft_of(kind: &FieldKind, value: Option<&Value>) -> Option<Draft> {
    Some(match kind {
        FieldKind::Secret => Draft::Secret {
            set: false,
            edit: SecretEdit::Keep,
        },
        FieldKind::Text | FieldKind::Multiline | FieldKind::Url | FieldKind::Dropdown(_) => {
            match value {
                None | Some(Value::Null) => Draft::Text(String::new()),
                Some(Value::String(s)) => Draft::Text(s.clone()),
                Some(_) => return None,
            }
        }
        FieldKind::Integer(_) | FieldKind::Number(_) => match value {
            None | Some(Value::Null) => Draft::Text(String::new()),
            Some(Value::Number(n)) => Draft::Text(n.to_string()),
            Some(_) => return None,
        },
        FieldKind::Switch => match value {
            None | Some(Value::Null) => Draft::Bool(false),
            Some(Value::Bool(on)) => Draft::Bool(*on),
            Some(_) => return None,
        },
        FieldKind::List { .. } | FieldKind::Checks(_) => {
            let items: Vec<String> = match value {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|i| i.as_str().map(str::to_owned))
                    .collect::<Option<_>>()?,
                Some(_) => return None,
            };
            if matches!(kind, FieldKind::Checks(_)) {
                Draft::Chosen(items)
            } else {
                Draft::List(items)
            }
        }
        FieldKind::Raw => return None,
    })
}

fn raw_draft(value: Option<&Value>) -> Draft {
    Draft::Text(
        value
            .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
            .unwrap_or_default(),
    )
}

/// "Projects" → "project": a title of one plural word, for "Add project"; else none.
fn singular(title: &str) -> Option<String> {
    let word = title.trim();
    if word.contains(char::is_whitespace) {
        return None;
    }
    let lower = word.to_lowercase();
    if ["ss", "us", "is"].iter().any(|end| lower.ends_with(end)) {
        return None;
    }
    let one = lower.strip_suffix('s')?;
    (!one.is_empty()).then(|| one.to_owned())
}

fn get<'a>(map: &'a Map<String, Value>, path: &[String]) -> Option<&'a Value> {
    let (last, parents) = path.split_last()?;
    let mut map = map;
    for key in parents {
        map = map.get(key)?.as_object()?;
    }
    map.get(last)
}

/// Sets `path` to `value`, making the objects on the way.
fn set_value(map: &mut Map<String, Value>, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        if let Value::Object(whole) = value {
            *map = whole;
        }
        return;
    };
    let mut map = map;
    for key in parents {
        let slot = map
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        let Value::Object(inner) = slot else {
            return;
        };
        map = inner;
    }
    map.insert(last.clone(), value);
}

fn remove(map: &mut Map<String, Value>, path: &[String]) {
    let Some((first, rest)) = path.split_first() else {
        map.clear();
        return;
    };
    if rest.is_empty() {
        map.remove(first);
        return;
    }
    let Some(Value::Object(inner)) = map.get_mut(first) else {
        return;
    };
    let had = inner.len();
    remove(inner, rest);
    // A group this left with none of its keys is left out, as a key is (QA 34fbb34 r8 saved
    // `"alpha_group": {}`); one the bridge gave empty stays as it came.
    if had > 0 && inner.is_empty() {
        map.remove(first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// GitLab's schema as the frames have it, nested (GO M3-forms).
    pub fn gitlab_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "server": {"type": "object", "title": "Server", "x-order": 1, "required": ["base_url"], "properties": {
                    "base_url": {"type": "string", "format": "uri", "title": "Base URL", "x-order": 1},
                    "token": {"type": "string", "format": "secret", "title": "Access token",
                              "description": "A personal token with the api scope", "x-order": 2}
                }},
                "watching": {"type": "object", "title": "Watching", "x-order": 2, "properties": {
                    "projects": {"type": "array", "items": {"type": "string", "minLength": 1}, "title": "Projects",
                                 "uniqueItems": true, "minItems": 1, "x-order": 1},
                    "events": {"type": "array", "title": "Events", "x-order": 2, "items": {"type": "string",
                               "enum": ["merge_requests", "pipelines", "comments", "issues"],
                               "x-enum-labels": ["Merge requests", "Pipelines", "Comments", "Issues"]}},
                    "include_drafts": {"type": "boolean", "title": "Include draft MRs", "x-order": 3},
                    "review_requests": {"type": "string", "title": "Review requests", "x-order": 4,
                                        "enum": ["reviewer", "all"],
                                        "x-enum-labels": ["Only when I'm a reviewer", "All"]}
                }},
                "advanced": {"type": "object", "title": "Advanced", "x-order": 3, "properties": {
                    "ignore_authors": {"type": "string", "format": "multiline", "title": "Ignore authors",
                                       "description": "One per line", "x-order": 1},
                    "request_budget_per_min": {"type": "integer", "title": "Request budget",
                                               "minimum": 1, "maximum": 1000, "x-unit": "per minute", "x-order": 2}
                }}
            }
        })
    }

    pub fn gitlab_values() -> Value {
        json!({
            "server": {"base_url": "https://gitlab.acme.dev"},
            "watching": {"projects": ["pay/api", "pay/web"], "events": ["merge_requests", "pipelines", "comments"],
                         "include_drafts": true, "review_requests": "reviewer"},
            "advanced": {"ignore_authors": "renovate-bot\ngitlab-ci-bot", "request_budget_per_min": 600}
        })
    }

    fn form_of(schema: Value, values: Value, secrets_set: &[&str]) -> SettingsForm {
        let got: SettingsGet = serde_json::from_value(json!({
            "revision": "r9", "values": values, "secrets_set": secrets_set,
        }))
        .unwrap();
        SettingsForm::new(&SettingsSchema::read(&schema), &got, "GitLab")
    }

    #[test]
    fn a_secret_a_bridge_puts_in_values_stays_out_of_json_and_put() {
        let mut values = gitlab_values();
        values["server"]["token"] = json!("glpat-LEAKED-by-the-bridge");
        let form = form_of(gitlab_schema(), values, &[]);
        let text = form.json_text();
        assert!(
            !text.contains("glpat-LEAKED"),
            "Edit as JSON shows it:\n{text}"
        );
        let put =
            serde_json::to_string(&serde_json::to_value(&form.put(no_secret).values).unwrap())
                .unwrap();
        assert!(
            !put.contains("glpat-LEAKED"),
            "Save sends it back in values: {put}"
        );
        // Set or not is secrets_set's to say, not values'.
        let token = ix(&form, "server.token");
        assert!(matches!(
            form.fields()[token].draft,
            Draft::Secret { set: false, .. }
        ));
        assert!(!form.is_changed());
    }

    #[test]
    fn an_empty_replace_is_not_saved_silently() {
        let mut form = gitlab();
        let token = ix(&form, "server.token");
        form.secret(token, SecretEdit::Replace);
        assert!(
            messages(&form, "server.token").is_empty(),
            "not as Replace… opens"
        );
        assert!(
            !form.try_save(),
            "Save goes ahead with nothing to replace the token with"
        );
        assert!(
            !messages(&form, "server.token").is_empty(),
            "nothing says why"
        );
    }

    /// Typing lifts it; emptying the field brings it back; Cancel puts the secret back as it
    /// was.
    #[test]
    fn a_replace_needs_its_text_until_cancelled() {
        let mut form = gitlab();
        let token = ix(&form, "server.token");
        form.secret(token, SecretEdit::Replace);
        form.secret_typed(token, true);
        assert!(form.try_save());
        form.secret_typed(token, false);
        assert!(!form.try_save());
        assert_eq!(messages(&form, "server.token"), vec!["Needs a value"]);
        form.secret(token, SecretEdit::Keep);
        assert!(form.try_save());
        assert!(messages(&form, "server.token").is_empty());
    }

    fn gitlab() -> SettingsForm {
        form_of(gitlab_schema(), gitlab_values(), &["server.token"])
    }

    fn ix(form: &SettingsForm, name: &str) -> usize {
        form.find(name).unwrap_or_else(|| panic!("no field {name}"))
    }

    fn messages(form: &SettingsForm, name: &str) -> Vec<String> {
        form.problems(ix(form, name))
            .into_iter()
            .map(|p| p.message)
            .collect()
    }

    fn values(put: &SettingsPut) -> Value {
        serde_json::to_value(&put.values).unwrap()
    }

    fn no_secret(_: usize) -> Option<Secret> {
        None
    }

    #[test]
    fn gitlabs_schema_is_three_groups_of_the_frames_fields() {
        let form = gitlab();
        let groups: Vec<(Option<&str>, Vec<&str>)> = form
            .sections()
            .iter()
            .map(|s| {
                (
                    s.title.as_deref(),
                    s.fields
                        .iter()
                        .map(|&i| form.fields()[i].title.as_str())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                (Some("Server"), vec!["Base URL", "Access token"]),
                (
                    Some("Watching"),
                    vec!["Projects", "Events", "Include draft MRs", "Review requests"]
                ),
                (Some("Advanced"), vec!["Ignore authors", "Request budget"]),
            ]
        );
        let kind = |name| form.fields()[ix(&form, name)].kind.clone();
        assert_eq!(kind("server.base_url"), FieldKind::Url);
        assert_eq!(kind("server.token"), FieldKind::Secret);
        assert_eq!(
            kind("watching.projects"),
            FieldKind::List {
                singular: Some("project".into())
            }
        );
        assert!(matches!(kind("watching.events"), FieldKind::Checks(c) if c.len() == 4));
        assert_eq!(kind("watching.include_drafts"), FieldKind::Switch);
        assert!(matches!(
            kind("watching.review_requests"),
            FieldKind::Dropdown(_)
        ));
        assert_eq!(kind("advanced.ignore_authors"), FieldKind::Multiline);
        assert!(matches!(
            kind("advanced.request_budget_per_min"),
            FieldKind::Integer(_)
        ));
        assert_eq!(
            form.fields()[ix(&form, "server.token")].draft,
            Draft::Secret {
                set: true,
                edit: SecretEdit::Keep
            }
        );
        assert!(!form.is_changed());
        assert!(!form.can_save());
    }

    #[test]
    /// QA 86b5b95 note: a group sits where its `x-order` puts it (SPEC §14), and the root's
    /// fields around it are untitled sections of their own.
    fn a_group_sits_where_its_x_order_puts_it() {
        let form = form_of(
            json!({"type": "object", "properties": {
                "auth": {"type": "object", "x-order": 2, "properties": {"key": {"type": "string"}}},
                "name": {"type": "string", "x-order": 1},
                "region": {"type": "string", "x-order": 3},
                "limits": {"type": "object", "x-order": 4, "properties": {"burst": {"type": "integer"}}}
            }}),
            json!({}),
            &[],
        );
        let sections: Vec<(Option<&str>, Vec<String>)> = form
            .sections()
            .iter()
            .map(|s| {
                let names = s.fields.iter().map(|&f| form.fields()[f].name()).collect();
                (s.title.as_deref(), names)
            })
            .collect();
        assert_eq!(
            sections,
            [
                (None, vec!["name".to_owned()]),
                (Some("auth"), vec!["auth.key".to_owned()]),
                (None, vec!["region".to_owned()]),
                (Some("limits"), vec!["limits.burst".to_owned()]),
            ]
        );
    }

    #[test]
    fn the_put_has_every_value_and_only_the_secrets_that_change() {
        let mut form = gitlab();
        let budget = ix(&form, "advanced.request_budget_per_min");
        form.edit(budget, Draft::Text("300".into()));
        let put = form.put(no_secret);
        assert_eq!(put.base_revision.as_str(), "r9");
        let mut want = gitlab_values();
        want["advanced"]["request_budget_per_min"] = json!(300);
        assert_eq!(values(&put), want);
        assert!(put.secrets.is_empty());
        assert!(form.can_save());
        assert_eq!(form.changed_titles(), ["Request budget"]);
    }

    /// QA 34fbb34/03: a value the form refuses is named for Edit as JSON as an unknown key is,
    /// the first in the form's order; a field not yet edited only once Save is tried.
    #[test]
    fn the_first_refusal_is_named_by_its_key() {
        let mut form = form_of(
            json!({"type": "object", "required": ["region"], "properties": {
                "interval_minutes": {"type": "integer", "title": "Scan every", "minimum": 1,
                                     "maximum": 60, "x-unit": "min", "x-order": 1},
                "region": {"type": "string", "title": "Region", "x-order": 2},
                "retries": {"type": "integer", "title": "Retries", "maximum": 3, "x-order": 3}}}),
            json!({"interval_minutes": 5}),
            &[],
        );
        assert_eq!(form.first_problem(), None);
        form.edit_json("{\"interval_minutes\": 99, \"retries\": 9}");
        assert_eq!(form.json_error(), None);
        let interval = ix(&form, "interval_minutes");
        assert_eq!(
            form.first_problem(),
            Some((interval, "interval_minutes: At most 60 min".into()))
        );
        form.edit_json("{\"interval_minutes\": 7, \"retries\": 9}");
        assert_eq!(
            form.first_problem().map(|(_, words)| words),
            Some("retries: At most 3".into())
        );
        form.edit_json("{\"interval_minutes\": 7}");
        assert_eq!(form.first_problem(), None, "Region isn't edited yet");
        assert!(!form.try_save());
        assert_eq!(
            form.first_problem(),
            Some((ix(&form, "region"), "region: Needs a value".into()))
        );
    }

    /// A group, two plain keys and a map the bridge gave empty.
    fn grouped(values: Value) -> SettingsForm {
        form_of(
            json!({"type": "object", "properties": {
                "alpha_group": {"type": "object", "title": "Alpha", "properties": {
                    "a": {"type": "string", "title": "A"},
                    "b": {"type": "string", "title": "B"}}},
                "top": {"type": "string", "title": "Top"},
                "labels": {"type": "object", "title": "Labels",
                    "additionalProperties": {"type": "string"}}}}),
            values,
            &[],
        )
    }

    /// QA 34fbb34 (r8): a group the JSON leaves with none of its keys is sent as no key, as a
    /// key left out is, not as `{}`.
    #[test]
    fn a_group_left_empty_in_the_json_is_left_out() {
        let mut form = grouped(json!({"alpha_group": {"a": "x"}, "top": "t", "labels": {}}));
        let mut doc: Value = serde_json::from_str(&form.json_text()).unwrap();
        doc.as_object_mut().unwrap().remove("alpha_group");
        form.edit_json(&serde_json::to_string(&doc).unwrap());
        assert_eq!(form.json_error(), None);
        assert_eq!(
            values(&form.put(no_secret)),
            json!({"top": "t", "labels": {}})
        );
    }

    /// The same reached in the form: the group's only key emptied.
    #[test]
    fn a_group_left_empty_in_the_form_is_left_out() {
        let mut form = grouped(json!({"alpha_group": {"a": "x"}, "top": "t"}));
        form.edit(ix(&form, "alpha_group.a"), Draft::Text(String::new()));
        assert_eq!(values(&form.put(no_secret)), json!({"top": "t"}));
    }

    /// A group the bridge gave as `{}` comes back as it came through an edit in the JSON.
    #[test]
    fn a_group_the_bridge_gave_empty_stays() {
        let mut form = grouped(json!({"alpha_group": {}, "top": "t"}));
        form.edit_json(&form.json_text().replace("\"t\"", "\"u\""));
        assert_eq!(form.json_error(), None);
        assert_eq!(
            values(&form.put(no_secret)),
            json!({"alpha_group": {}, "top": "u"})
        );
    }

    /// A group with a key left keeps that key; the bridge's own `{}` comes back as it came.
    #[test]
    fn a_group_with_a_key_left_and_the_bridges_empty_map_stay() {
        let mut form =
            grouped(json!({"alpha_group": {"a": "x", "b": "y"}, "top": "t", "labels": {}}));
        form.edit(ix(&form, "alpha_group.a"), Draft::Text(String::new()));
        assert_eq!(
            values(&form.put(no_secret)),
            json!({"alpha_group": {"b": "y"}, "top": "t", "labels": {}})
        );
        let mut form = grouped(json!({"top": "t", "labels": {}}));
        form.edit(ix(&form, "top"), Draft::Text("u".into()));
        assert_eq!(
            values(&form.put(no_secret)),
            json!({"top": "u", "labels": {}})
        );
    }

    #[test]
    fn values_the_form_does_not_draw_are_sent_back_as_they_came() {
        let mut v = gitlab_values();
        v["server"]["legacy"] = json!({"x": 1});
        v["extra"] = json!([1, 2]);
        let mut form = form_of(gitlab_schema(), v.clone(), &[]);
        form.edit(ix(&form, "watching.include_drafts"), Draft::Bool(false));
        v["watching"]["include_drafts"] = json!(false);
        assert_eq!(values(&form.put(no_secret)), v);
    }

    #[test]
    fn an_emptied_field_is_left_out_so_it_goes_back_to_its_default() {
        let mut form = gitlab();
        form.edit(
            ix(&form, "advanced.ignore_authors"),
            Draft::Text(String::new()),
        );
        let put = values(&form.put(no_secret));
        assert!(put["advanced"].get("ignore_authors").is_none(), "{put}");
        assert_eq!(put["advanced"]["request_budget_per_min"], json!(600));
    }

    #[test]
    fn a_secret_is_replaced_cleared_or_left_and_its_text_is_read_only_at_put() {
        let mut form = gitlab();
        let token = ix(&form, "server.token");
        form.secret(token, SecretEdit::Replace);
        let read = std::cell::Cell::new(0);
        let put = form.put(|i| {
            read.set(read.get() + 1);
            (i == token).then(|| Secret::new("glpat-new"))
        });
        assert_eq!(read.get(), 1);
        let sent = put.secrets.get("server.token").cloned().flatten().unwrap();
        assert_eq!(sent.expose(), "glpat-new");
        assert!(
            !serde_json::to_string(&put.values)
                .unwrap()
                .contains("glpat")
        );
        // Replace… with nothing typed sends nothing.
        assert!(form.put(no_secret).secrets.is_empty());

        form.secret(token, SecretEdit::Clear);
        assert_eq!(form.put(no_secret).secrets.get("server.token"), Some(&None));
        form.secret(token, SecretEdit::Keep);
        assert!(form.put(no_secret).secrets.is_empty());
    }

    #[test]
    fn a_save_settles_the_form_at_the_new_revision() {
        let mut form = gitlab();
        let token = ix(&form, "server.token");
        form.secret(token, SecretEdit::Clear);
        form.edit(ix(&form, "watching.include_drafts"), Draft::Bool(false));
        let put = form.put(no_secret);
        form.saved(&put, Revision::try_from("r10").unwrap());
        assert_eq!(form.base().as_str(), "r10");
        assert!(!form.is_changed());
        assert_eq!(
            form.fields()[token].draft,
            Draft::Secret {
                set: false,
                edit: SecretEdit::Keep
            }
        );
        assert_eq!(
            values(&form.put(no_secret))["watching"]["include_drafts"],
            json!(false)
        );

        form.secret(token, SecretEdit::Replace);
        let put = form.put(|_| Some(Secret::new("t")));
        form.saved(&put, Revision::try_from("r11").unwrap());
        assert_eq!(
            form.fields()[token].draft,
            Draft::Secret {
                set: true,
                edit: SecretEdit::Keep
            }
        );
    }

    #[test]
    fn revert_drops_every_edit() {
        let mut form = gitlab();
        form.edit(
            ix(&form, "server.base_url"),
            Draft::Text("https://x".into()),
        );
        form.secret(ix(&form, "server.token"), SecretEdit::Clear);
        form.place(&[("nowhere".into(), "Bad".into())]);
        form.revert();
        assert!(!form.is_changed());
        assert!(form.top_problems().is_empty());
        assert_eq!(values(&form.put(no_secret)), gitlab_values());
    }

    #[test]
    fn the_checks_spec_names_show_once_a_field_is_edited() {
        let mut form = form_of(
            json!({"type": "object", "required": ["name", "tags", "key"], "properties": {
                "name": {"type": "string", "minLength": 3, "maxLength": 5, "pattern": "^[a-z]+$"},
                "rate": {"type": "integer", "minimum": 1, "maximum": 300, "x-unit": "per minute"},
                "ratio": {"type": "number", "minimum": 0.5},
                "tags": {"type": "array", "items": {"type": "string"}, "uniqueItems": true, "maxItems": 2},
                "key": {"type": "string", "format": "secret"}
            }}),
            json!({"name": "abc", "rate": 5, "tags": ["a"]}),
            &[],
        );
        // Nothing shows before an edit, even where a check fails (the secret isn't set).
        assert!(form.problems(ix(&form, "key")).is_empty());
        assert!(!form.passes());

        form.edit(ix(&form, "name"), Draft::Text("ab".into()));
        assert_eq!(messages(&form, "name"), ["At least 3 characters"]);
        form.edit(ix(&form, "name"), Draft::Text("abcdef".into()));
        assert_eq!(messages(&form, "name"), ["At most 5 characters"]);
        // The pattern is the daemon's to check.
        form.edit(ix(&form, "name"), Draft::Text("ABC".into()));
        assert!(messages(&form, "name").is_empty());
        form.edit(ix(&form, "name"), Draft::Text(String::new()));
        assert_eq!(messages(&form, "name"), ["Needs a value"]);

        form.edit(ix(&form, "rate"), Draft::Text("600".into()));
        assert_eq!(messages(&form, "rate"), ["At most 300 per minute"]);
        form.edit(ix(&form, "rate"), Draft::Text("0".into()));
        assert_eq!(messages(&form, "rate"), ["At least 1 per minute"]);
        form.edit(ix(&form, "rate"), Draft::Text("1.5".into()));
        assert_eq!(messages(&form, "rate"), ["A whole number"]);
        form.edit(ix(&form, "ratio"), Draft::Text("0.25".into()));
        assert_eq!(messages(&form, "ratio"), ["At least 0.5"]);
        form.edit(ix(&form, "ratio"), Draft::Text("x".into()));
        assert_eq!(messages(&form, "ratio"), ["A number"]);

        let tags = ix(&form, "tags");
        form.edit(tags, Draft::List(vec!["a".into(), "b".into(), "a".into()]));
        let problems = form.problems(tags);
        assert_eq!(
            problems,
            [
                Problem {
                    message: "At most 2 tags".into(),
                    item: None
                },
                Problem {
                    message: "Already in the list".into(),
                    item: Some(2)
                },
            ]
        );
        form.edit(tags, Draft::List(vec![String::new()]));
        assert_eq!(messages(&form, "tags"), ["At least 1 tag"]);
        assert!(!form.can_save());
    }

    #[test]
    fn save_shows_every_fields_checks() {
        let mut form = form_of(
            json!({"type": "object", "required": ["key"], "properties": {
                "key": {"type": "string", "format": "secret", "title": "Key"},
                "site": {"type": "string"}
            }}),
            json!({}),
            &[],
        );
        form.edit(ix(&form, "site"), Draft::Text("x".into()));
        assert!(form.can_save());
        assert!(!form.try_save());
        assert_eq!(messages(&form, "key"), ["Needs a value"]);
        form.secret(ix(&form, "key"), SecretEdit::Replace);
        form.secret_typed(ix(&form, "key"), true);
        assert!(form.try_save());
    }

    #[test]
    fn a_422_goes_under_its_field_its_item_or_the_top() {
        let mut form = gitlab();
        form.place(&[
            (
                "advanced.request_budget_per_min".into(),
                "This GitLab allows at most 300 per minute".into(),
            ),
            ("watching.projects[1]".into(), "No such project".into()),
            ("server.token".into(), "Expired".into()),
            ("server.port".into(), "Unknown".into()),
            ("".into(), "Something else".into()),
        ]);
        assert_eq!(
            messages(&form, "advanced.request_budget_per_min"),
            ["This GitLab allows at most 300 per minute"]
        );
        assert_eq!(
            form.problems(ix(&form, "watching.projects")),
            [Problem {
                message: "No such project".into(),
                item: Some(1)
            }]
        );
        assert_eq!(messages(&form, "server.token"), ["Expired"]);
        assert_eq!(
            form.top_problems(),
            ["server.port: Unknown", "Something else"]
        );
        assert!(!form.can_save());
        // Editing the field takes its problem away; another 422 replaces them all.
        form.edit(
            ix(&form, "advanced.request_budget_per_min"),
            Draft::Text("300".into()),
        );
        assert!(messages(&form, "advanced.request_budget_per_min").is_empty());
        form.place(&[]);
        assert!(form.top_problems().is_empty());
        assert!(messages(&form, "server.token").is_empty());
    }

    #[test]
    fn a_422_inside_a_raw_field_says_where() {
        let mut form = form_of(
            json!({"type": "object", "properties": {"map": {"anyOf": [{"type": "object"}, {"type": "null"}]}}}),
            json!({"map": {"a": [1]}}),
            &[],
        );
        assert_eq!(form.fields()[0].kind, FieldKind::Raw);
        form.place(&[("map.a[0]".into(), "Too small".into())]);
        assert_eq!(messages(&form, "map"), ["map.a[0]: Too small"]);
    }

    #[test]
    fn paths_read_as_spec_writes_them() {
        let k = |s: &str| Step::Key(s.into());
        assert_eq!(
            Path::parse("auth.token"),
            Some(Path(vec![k("auth"), k("token")]))
        );
        assert_eq!(
            Path::parse("channels[0]"),
            Some(Path(vec![k("channels"), Step::Index(0)]))
        );
        assert_eq!(
            Path::parse("a.b[2][3].c"),
            Some(Path(vec![
                k("a"),
                k("b"),
                Step::Index(2),
                Step::Index(3),
                k("c")
            ]))
        );
        assert_eq!(Path::parse(""), Some(Path(vec![])));
        for bad in ["a[x]", "a[1", "a]", "[", "a..b", "a.", ".a", "a[1]x"] {
            assert_eq!(Path::parse(bad), None, "{bad}");
        }
        for text in ["auth.token", "channels[0]", "a.b[2][3].c"] {
            assert_eq!(Path::parse(text).unwrap().to_string(), text);
        }
    }

    #[test]
    fn a_list_adds_its_singular() {
        assert_eq!(singular("Projects").as_deref(), Some("project"));
        assert_eq!(singular("Channels").as_deref(), Some("channel"));
        assert_eq!(singular("Watched projects"), None);
        assert_eq!(singular("Status"), None);
        assert_eq!(singular("Analysis"), None);
        assert_eq!(singular("Address"), None);
        assert_eq!(singular("Labels").as_deref(), Some("label"));
        assert_eq!(singular("Data"), None);
    }

    #[test]
    fn a_value_the_field_cannot_hold_is_a_json_editor_and_kept() {
        let mut form = form_of(
            json!({"type": "object", "properties": {"rate": {"type": "integer"}, "on": {"type": "boolean"}}}),
            json!({"rate": "fast", "on": true}),
            &[],
        );
        let rate = ix(&form, "rate");
        assert_eq!(form.fields()[rate].kind, FieldKind::Raw);
        assert_eq!(values(&form.put(no_secret))["rate"], json!("fast"));
        form.edit(rate, Draft::Text("{".into()));
        assert!(messages(&form, "rate")[0].starts_with("Not JSON"));
        form.edit(rate, Draft::Text("12".into()));
        assert_eq!(values(&form.put(no_secret))["rate"], json!(12));
    }

    #[test]
    fn a_read_only_field_takes_no_edit() {
        let mut form = form_of(
            json!({"type": "object", "properties": {"id": {"type": "string", "readOnly": true}}}),
            json!({"id": "a"}),
            &[],
        );
        form.edit(0, Draft::Text("b".into()));
        assert!(!form.is_changed());
        assert!(
            form.edit_json_error("{\"id\": \"b\"}")
                .contains("can't be changed")
        );
    }

    #[test]
    fn checks_keep_their_schema_order_and_a_draft_list_drops_empty_items() {
        let mut form = gitlab();
        let events = ix(&form, "watching.events");
        form.toggle(events, "issues");
        form.toggle(events, "merge_requests");
        assert_eq!(
            values(&form.put(no_secret))["watching"]["events"],
            json!(["pipelines", "comments", "issues"])
        );
        let projects = ix(&form, "watching.projects");
        form.add_item(projects);
        assert_eq!(
            values(&form.put(no_secret))["watching"]["projects"],
            json!(["pay/api", "pay/web"])
        );
        form.set_item(projects, 2, "pay/ops".into());
        form.remove_item(projects, 0);
        assert_eq!(
            values(&form.put(no_secret))["watching"]["projects"],
            json!(["pay/web", "pay/ops"])
        );
    }

    /// Edit as JSON, as frame `bridge-settings-full` has it: form order, nested, lists on a
    /// line, the set secret masked.
    #[test]
    fn edit_as_json_is_the_forms_values_with_the_secret_masked() {
        let form = gitlab();
        assert_eq!(
            form.json_text(),
            r#"{
  "server": {
    "base_url": "https://gitlab.acme.dev",
    "token": "••••••••"
  },
  "watching": {
    "projects": ["pay/api", "pay/web"],
    "events": ["merge_requests", "pipelines", "comments"],
    "include_drafts": true,
    "review_requests": "reviewer"
  },
  "advanced": {
    "ignore_authors": "renovate-bot\ngitlab-ci-bot",
    "request_budget_per_min": 600
  }
}"#
        );
        let unset = form_of(gitlab_schema(), gitlab_values(), &[]);
        assert!(!unset.json_text().contains("token"));
    }

    #[test]
    fn a_secret_never_reaches_edit_as_json() {
        let mut form = gitlab();
        let token = ix(&form, "server.token");
        form.secret(token, SecretEdit::Replace);
        assert!(form.json_text().contains(MASK));
        form.secret(token, SecretEdit::Clear);
        assert!(!form.json_text().contains("token"));
    }

    #[test]
    fn edit_as_json_sets_the_fields_and_keeps_what_they_dont_hold() {
        // `x` is the bridge's own: no field draws it, and it goes back as typed.
        let mut given = gitlab_values();
        given["watching"]["x"] = json!(1);
        let mut form = form_of(gitlab_schema(), given.clone(), &[]);
        let text = form
            .json_text()
            .replace("600", "300")
            .replace("\"include_drafts\": true", "\"include_drafts\": false")
            .replace("\"x\": 1", "\"x\": 2");
        form.edit_json(&text);
        assert_eq!(form.json_error(), None);
        assert_eq!(
            form.fields()[ix(&form, "advanced.request_budget_per_min")].draft,
            Draft::Text("300".into())
        );
        let mut want = given.clone();
        want["advanced"]["request_budget_per_min"] = json!(300);
        want["watching"]["include_drafts"] = json!(false);
        want["watching"]["x"] = json!(2);
        assert_eq!(values(&form.put(no_secret)), want);
        assert!(form.put(no_secret).secrets.is_empty());
        assert!(form.json_text().contains("\"x\": 2"));
        form.revert();
        assert_eq!(values(&form.put(no_secret)), given);
    }

    /// QA 86b5b95 note: a key neither the schema nor the bridge has is a problem on that key,
    /// and Save waits; one inside a raw field is the field's.
    #[test]
    fn a_key_that_isnt_a_setting_is_named_and_holds_save() {
        let mut form = gitlab();
        let text = form.json_text().replace(
            "\"include_drafts\": true",
            "\"include_drafts\": false, \"nope\": 1",
        );
        form.edit_json(&text);
        assert_eq!(
            form.json_error(),
            Some("watching.nope: not a setting of GitLab")
        );
        assert!(!form.can_save());
        let top = form.json_text().replacen('{', "{\"nope\": 1, ", 1);
        form.edit_json(&top);
        assert_eq!(form.json_error(), Some("nope: not a setting of GitLab"));

        let mut raw = form_of(
            json!({"type": "object", "properties": {
                "extra": {"title": "Extra", "oneOf": [{"type": "object"}, {"type": "string"}]}}}),
            json!({"extra": {"a": 1}}),
            &[],
        );
        raw.edit_json("{\"extra\": {\"a\": 1, \"b\": 2}}");
        assert_eq!(raw.json_error(), None);
    }

    /// QA 86b5b95 note: the words fit a secret's key removed as well as one typed over.
    #[test]
    fn a_secrets_key_in_edit_as_json_says_where_secrets_change() {
        let mut form = form_of(gitlab_schema(), gitlab_values(), &["server.token"]);
        let text = form
            .json_text()
            .replace(&format!(",\n    \"token\": \"{MASK}\""), "");
        assert!(!text.contains("token"), "{text}");
        form.edit_json(&text);
        assert_eq!(
            form.json_error(),
            Some("server.token: a secret is changed with Replace… or Clear, not here")
        );
    }

    /// The schema of QA 86b5b95/01: a default on a switch, a dropdown, a number and a list.
    fn defaults_schema() -> Value {
        json!({"type": "object", "properties": {
            "my_handle": {"type": "string", "title": "Your handle", "examples": ["zzz"], "x-order": 1},
            "interval_minutes": {"type": "integer", "title": "Scan every", "default": 5,
                                 "examples": [10], "x-order": 2},
            "region": {"type": "string", "enum": ["eu-1", "us-1"], "default": "eu-1", "x-order": 3},
            "channels": {"type": "array", "title": "Channels", "items": {"type": "string"},
                         "default": ["C0123"], "x-order": 4},
            "notify": {"type": "object", "title": "Notify", "x-order": 5, "properties": {
                "enabled": {"type": "boolean", "title": "Notify me", "default": true, "x-order": 1},
                "level": {"type": "string", "x-order": 2}}}}})
    }

    /// QA 86b5b95/01: a field the values leave out (or give as null) shows its default, the
    /// default of one that can be empty as its placeholder, and none of them is sent until
    /// the person sets it.
    #[test]
    fn a_field_left_out_shows_its_default_and_isnt_sent() {
        for (given, kept) in [
            (json!({"my_handle": "zzz"}), json!({"my_handle": "zed"})),
            // `notify` with its one key null is a group with none of its keys set: left out,
            // as a key is (M3-forms-json), not sent back as `{}`.
            (
                json!({"my_handle": "zzz", "interval_minutes": null, "region": null,
                       "channels": null, "notify": {"enabled": null}}),
                json!({"my_handle": "zed"}),
            ),
        ] {
            let mut form = form_of(defaults_schema(), given, &[]);
            let field = |form: &SettingsForm, name: &str| form.fields()[ix(form, name)].clone();
            let interval = field(&form, "interval_minutes");
            assert_eq!(interval.draft, Draft::Text(String::new()));
            assert_eq!(
                interval.placeholder.as_deref(),
                Some("5"),
                "the default, not the example"
            );
            assert_eq!(field(&form, "region").draft, Draft::Text("eu-1".into()));
            assert_eq!(
                field(&form, "channels").draft,
                Draft::List(vec!["C0123".into()])
            );
            assert_eq!(field(&form, "notify.enabled").draft, Draft::Bool(true));
            assert!(!form.is_changed());
            let my_handle = ix(&form, "my_handle");
            form.edit(my_handle, Draft::Text("zed".into()));
            assert_eq!(
                values(&form.put(no_secret)),
                kept,
                "nothing the person didn't set"
            );
            // Set to what it shows, it is the person's: sent.
            let enabled = ix(&form, "notify.enabled");
            form.edit(enabled, Draft::Bool(true));
            let mut set = kept.clone();
            set["notify"] = json!({"enabled": true});
            assert_eq!(values(&form.put(no_secret)), set);
            form.revert();
            assert!(field(&form, "notify.enabled").left_out);
        }
    }

    /// A secret's edit taken back (Replace… or Clear, then Keep) leaves nothing changed, set
    /// or not: a secret is never left out.
    #[test]
    fn a_secrets_edit_taken_back_leaves_nothing_changed() {
        for set in [&["server.token"][..], &[]] {
            for edit in [SecretEdit::Replace, SecretEdit::Clear] {
                let mut form = form_of(gitlab_schema(), gitlab_values(), set);
                let token = ix(&form, "server.token");
                assert!(!form.fields()[token].left_out);
                form.secret(token, edit);
                assert!(form.is_changed(), "{edit:?} is a change");
                form.secret(token, SecretEdit::Keep);
                assert_eq!(form.fields()[token].draft, form.fields()[token].original);
                assert!(!form.is_changed(), "{edit:?} then Keep, set: {set:?}");
            }
        }
    }

    /// An object the schema gives no properties is a map: a new key in Edit as JSON is the
    /// bridge's to judge, not "not a setting".
    #[test]
    fn an_open_map_takes_a_new_key_in_edit_as_json() {
        let mut form = form_of(
            json!({"type": "object", "properties": {
                "labels": {"type": "object", "title": "Labels",
                           "additionalProperties": {"type": "string"}}}}),
            json!({"labels": {"team": "pay"}}),
            &[],
        );
        form.edit_json("{\"labels\": {\"team\": \"pay\", \"tier\": \"1\"}}");
        assert_eq!(form.json_error(), None);
        assert!(form.is_changed());
    }

    /// QA 86b5b95/01: a key left out of Edit as JSON goes back to its default, and isn't sent:
    /// not `false` for a switch, not `[]` for a list.
    #[test]
    fn a_key_left_out_of_edit_as_json_goes_back_to_its_default() {
        let given = json!({"my_handle": "zzz", "interval_minutes": 7, "region": "us-1",
                           "channels": ["C0456"], "notify": {"enabled": false, "level": "all"}});
        let mut form = form_of(defaults_schema(), given, &[]);
        form.edit_json("{\"my_handle\": \"zzz\", \"notify\": {\"level\": \"all\"}}");
        assert_eq!(form.json_error(), None);
        let field = |name: &str| form.fields()[ix(&form, name)].clone();
        assert_eq!(field("notify.enabled").draft, Draft::Bool(true));
        assert_eq!(field("region").draft, Draft::Text("eu-1".into()));
        assert_eq!(field("channels").draft, Draft::List(vec!["C0123".into()]));
        assert_eq!(field("interval_minutes").draft, Draft::Text(String::new()));
        assert_eq!(
            values(&form.put(no_secret)),
            json!({"my_handle": "zzz", "notify": {"level": "all"}})
        );
        assert_eq!(
            form.json_text(),
            "{\n  \"my_handle\": \"zzz\",\n  \"notify\": {\n    \"level\": \"all\"\n  }\n}"
        );
        // The values saved, built again: the same defaults show, and nothing more is sent.
        let put = form.put(no_secret);
        form.saved(&put, Revision::try_from("r10".to_owned()).unwrap());
        assert!(!form.is_changed());
        assert_eq!(
            form.fields()[ix(&form, "notify.enabled")].draft,
            Draft::Bool(true)
        );
    }

    /// QA 86b5b95 note: a multi-select counts in its title's word, as a list does.
    #[test]
    fn a_multi_selects_count_says_its_own_word() {
        let mut form = form_of(
            json!({"type": "object", "properties": {
                "events": {"type": "array", "title": "Events", "maxItems": 1, "items":
                           {"type": "string", "enum": ["a", "b"]}},
                "pick": {"type": "array", "title": "Pick these", "maxItems": 1, "items":
                         {"type": "string", "enum": ["a", "b"]}}}}),
            json!({}),
            &[],
        );
        for (name, want) in [("events", "At most 1 event"), ("pick", "At most 1 item")] {
            let at = ix(&form, name);
            form.edit(at, Draft::Chosen(vec!["a".into(), "b".into()]));
            assert_eq!(messages(&form, name), [want]);
        }
    }

    #[test]
    fn edit_as_json_that_doesnt_read_is_kept_as_typed_and_blocks_save() {
        let mut form = gitlab();
        form.edit_json("{\"server\": ");
        assert!(form.json_error().unwrap().starts_with("Not JSON"));
        assert_eq!(form.json_text(), "{\"server\": ");
        assert!(!form.can_save());
        assert!(form.edit_json_error("[1]").contains("Not an object"));
        let typed = gitlab().json_text().replace("••••••••", "glpat-oops");
        assert!(form.edit_json_error(&typed).contains("server.token"));
        assert!(form.edit_json_error(&typed).contains("Replace…"));
        let wrong = gitlab().json_text().replace("600", "\"fast\"");
        assert!(
            form.edit_json_error(&wrong)
                .contains("advanced.request_budget_per_min")
        );
        // An edit in the form shows the form's values again.
        form.edit(ix(&form, "watching.include_drafts"), Draft::Bool(false));
        assert_eq!(form.json_error(), None);
        assert!(form.json_text().contains("\"include_drafts\": false"));
    }

    impl SettingsForm {
        fn edit_json_error(&mut self, text: &str) -> String {
            self.edit_json(text);
            self.json_error().unwrap_or_default().to_owned()
        }
    }
}
