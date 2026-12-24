//! What agents and the person see of an event. All of it comes from a provider: it stays data, and
//! each part has a limit, so that one event can't crowd out the others.
use crate::{
    domain::{Event, Id},
    splunk,
};
use armageddon_proto::text::{cleaned, is_escaped};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Explains the rows to every agent that gets them.
pub const ABOUT: &str = "Of an event, actor says who did it (is_me marks the user), subject and subject_title are the item it belongs to, ref is its own reference and refs are other items it names. fields has details like path, line and resolved. context has what was said before it, oldest first. An entry with only a ref is elsewhere in this message. shortened, omitted and more say that something was left out: get it if it matters, or say that you have not seen it. A lookup's note says whether asking for a smaller part can help. ";

const CUT: &str = "… [truncated]";
/// No text gets less than this when many events share a turn.
const LEAST: usize = 256;

pub type Row = Map<String, Value>;

/// How much a character takes in the JSON for an agent. It spells out those that nobody sees.
fn width(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
        ' '..='~' => 1,
        _ if is_escaped(c) => 6 * c.len_utf16(),
        _ => c.len_utf8(),
    }
}
pub fn length(text: &str) -> usize {
    text.chars().map(width).sum()
}
/// The length of a value's JSON.
pub fn size(v: &Value) -> usize {
    match v {
        Value::Null => 4,
        Value::Bool(yes) => 5 - usize::from(*yes),
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => 2 + length(s),
        Value::Array(list) => list.iter().map(|v| size(v) + 1).sum::<usize>().max(1) + 1,
        Value::Object(map) => row_size(map),
    }
}
pub fn row_size(row: &Row) -> usize {
    let parts = row.iter().map(|(key, v)| length(key) + size(v) + 4);
    parts.sum::<usize>().max(1) + 1
}
/// The beginning of a text that takes more than `limit` bytes in JSON, or nothing when it fits.
/// Ends with a whole line where that costs little: half a line of a diff can mislead.
pub fn cut(text: &str, limit: usize) -> Option<String> {
    if text.len() <= limit && length(text) <= limit {
        return None;
    }
    let mut room = limit.saturating_sub(CUT.len());
    let end = text.char_indices().find(|(_, c)| {
        let fits = width(*c) <= room;
        room = room.saturating_sub(width(*c));
        !fits
    });
    let kept = text.split_at(end.map_or(text.len(), |(end, _)| end)).0;
    let line = kept.rfind('\n').map(|n| n + 1);
    let end = line.filter(|n| kept.len() - n <= kept.len() / 8);
    let kept = kept.split_at(end.unwrap_or(kept.len())).0;
    Some(format!("{kept}{CUT}"))
}

/// Makes the JSON of a value fit into `limit` bytes. The longest texts are shortened first, all to
/// the same length. If that is not enough, the longest list loses its last items. Tells whether
/// texts were shortened, and how many items are gone.
pub fn fit(value: &mut Value, limit: usize) -> (bool, usize) {
    fn lengths(v: &Value, all: &mut Vec<usize>) {
        match v {
            Value::String(s) => all.push(length(s)),
            Value::Array(list) => list.iter().for_each(|v| lengths(v, all)),
            Value::Object(map) => map.values().for_each(|v| lengths(v, all)),
            _ => {}
        }
    }
    fn shorten(v: &mut Value, most: usize) {
        match v {
            Value::String(s) => {
                if let Some(text) = cut(s, most) {
                    *s = text;
                }
            }
            Value::Array(list) => list.iter_mut().for_each(|v| shorten(v, most)),
            Value::Object(map) => map.values_mut().for_each(|v| shorten(v, most)),
            _ => {}
        }
    }
    /// Where the longest list is. One with a single item stays: it says what the rest was about.
    fn longest(v: &Value, path: String, best: &mut (usize, String)) {
        match v {
            Value::Array(list) if list.len() > 1 => {
                let size = size(v);
                if size > best.0 {
                    *best = (size, path);
                }
            }
            Value::Array(list) => {
                for v in list {
                    longest(v, format!("{path}/0"), best);
                }
            }
            Value::Object(map) => {
                for (key, v) in map {
                    let key = key.replace('~', "~0").replace('/', "~1");
                    longest(v, format!("{path}/{key}"), best);
                }
            }
            _ => {}
        }
    }

    let over = size(value).saturating_sub(limit);
    if over == 0 {
        return (false, 0);
    }
    let mut texts = vec![];
    lengths(value, &mut texts);
    let saved = |most: usize| -> usize { texts.iter().map(|n| n.saturating_sub(most)).sum() };
    let (mut low, mut high) = ((limit / 64).clamp(16, 128), limit);
    while low + 1 < high {
        let middle = low.midpoint(high);
        if saved(middle) >= over {
            low = middle;
        } else {
            high = middle;
        }
    }
    let mut shortened = saved(low) > 0;
    if shortened {
        shorten(value, low);
    }
    let mut omitted = 0;
    for _ in 0..4 {
        let mut over = size(value).saturating_sub(limit);
        let mut list = (0, String::new());
        longest(value, String::new(), &mut list);
        let Some(Value::Array(list)) = value.pointer_mut(&list.1) else {
            break;
        };
        while over > 0 && list.len() > 1 {
            over = over.saturating_sub(list.pop().map_or(0, |v| size(&v) + 1));
            omitted += 1;
        }
    }
    if size(value) > limit {
        *value = json!(cut(&value.to_string(), limit - 2));
        shortened = true;
    }
    (shortened, omitted)
}

/// An identifier. A part of one would name something else, so an oversized one is left out.
fn name(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| (1..=512).contains(&s.len()))
}
fn actor(v: &Value) -> Option<Value> {
    let mut row = Row::new();
    for key in ["id", "name", "display_name"] {
        let text = v[key].as_str().unwrap_or_default().trim();
        if !text.is_empty() && (key != "display_name" || v[key] != v["name"]) {
            row.insert(key.into(), json!(cut(text, 200).as_deref().unwrap_or(text)));
        }
    }
    for key in ["is_me", "is_bot"] {
        if v[key] == true {
            row.insert(key.into(), json!(true));
        }
    }
    (!row.is_empty()).then_some(Value::Object(row))
}
/// A detail in `limit` bytes. A list keeps its first items.
fn detail(v: &Value, limit: usize) -> (Value, bool) {
    match v {
        Value::String(text) => match cut(text, limit) {
            Some(text) => (json!(text), true),
            None => (v.clone(), false),
        },
        Value::Array(list) => {
            let (mut room, mut rows, mut short) = (limit, vec![], false);
            for v in list {
                if short || room < 32 {
                    return (json!(rows), true);
                }
                let (row, cut) = detail(v, room);
                room = room.saturating_sub(size(&row) + 1);
                rows.push(row);
                short = cut;
            }
            (json!(rows), short)
        }
        _ => (v.clone(), false),
    }
}
/// The details of an event in `limit` bytes. The small ones come first: they say where it is.
fn fields(v: &Value, limit: usize) -> (Row, bool) {
    let parts = v.as_object().into_iter().flatten();
    let parts = parts.filter(|(_, v)| !v.is_null() && **v != json!("") && **v != json!([]));
    let mut parts: Vec<_> = parts
        .map(|(key, v)| (key, detail(v, limit / 4)))
        .map(|(key, (v, cut))| (length(key) + size(&v) + 4, key, v, cut))
        .collect();
    parts.sort_by_key(|part| part.0);
    let (mut room, mut row, mut shortened) = (limit, Row::new(), false);
    for (size, key, v, cut) in parts {
        shortened |= cut || size > room;
        if size > room {
            break;
        }
        room -= size;
        row.insert(key.clone(), v);
    }
    (row, shortened)
}

type Given = BTreeSet<(Id, String)>;

/// What was said before an event in `limit` bytes: how it began, and then the newest. A text that
/// the same message has elsewhere is not repeated.
fn context(e: &Event, limit: usize, given: &mut Given) -> (Vec<Value>, bool) {
    let items = e.data.target["v1"]["context"].as_array();
    let items: Vec<_> = items.into_iter().flatten().collect();
    let (mut room, mut rows, mut shortened) = (limit, vec![], false);
    for n in (0..items.len().min(1)).chain((1..items.len()).rev()) {
        let item = items[n];
        let key = name(&item["id"]).map(|id| (e.connection, id.to_owned()));
        let known = key.as_ref().is_some_and(|key| given.contains(key));
        if known && n > 0 {
            continue;
        }
        let mut row = Row::new();
        if let Some((_, id)) = &key {
            row.insert("ref".into(), json!(id));
        }
        if !known {
            if let Some(who) = actor(&item["actor"]) {
                row.insert("actor".into(), who);
            }
            if let Some(at) = name(&item["occurred_at"]) {
                row.insert("occurred_at".into(), json!(at));
            }
            let text = item["text"].as_str().unwrap_or_default();
            let part = cut(text, limit / items.len().clamp(2, 4));
            shortened |= part.is_some();
            row.insert("text".into(), json!(part.as_deref().unwrap_or(text)));
        }
        let row = Value::Object(row);
        if size(&row) > room {
            shortened = true;
            break;
        }
        room -= size(&row);
        rows.push(row);
        given.extend(key);
    }
    if rows.len() > 1 {
        rows[1..].reverse();
    }
    (rows, shortened)
}

/// What an agent gets of an event, without empty parts. The text has at most `limit` bytes. Only
/// a full view has the details and what came before.
fn view(e: &Event, limit: usize, full: bool, given: &mut Given) -> Row {
    let v = &e.data.target["v1"];
    let item = v["subject_title"].as_str().unwrap_or_default();
    let title = Some(e.data.title.as_str()).filter(|title| *title != item);
    let line = limit.min(1024);
    let mut row = Row::new();
    let mut shortened = vec![];
    row.insert("id".into(), json!(e.id));
    row.insert("source".into(), json!(e.source));
    row.insert("at".into(), json!(e.data.at));
    for (key, text, limit) in [
        ("scope", e.data.scope.as_str(), line),
        ("title", title.unwrap_or_default(), line),
        ("subject_title", item, line),
        ("body", &e.data.body, limit),
    ] {
        let part = cut(text, limit);
        if part.is_some() || key == "body" && v["truncated"] == true {
            shortened.push(key);
        }
        if !text.is_empty() {
            row.insert(key.into(), json!(part.as_deref().unwrap_or(text)));
        }
    }
    for (key, part) in [("kind", &v["kind"]), ("subject", &v["subject"])] {
        if let Some(text) = name(part) {
            row.insert(key.into(), json!(text));
        }
    }
    if let Some(who) = actor(&v["actor"]) {
        row.insert("actor".into(), who);
    }
    let mut place = Row::new();
    if let Some(label) = v["location"]["label"].as_str().filter(|s| !s.is_empty()) {
        place.insert(
            "label".into(),
            json!(cut(label, 200).as_deref().unwrap_or(label)),
        );
    }
    if let Some(name) = name(&v["location"]["ref"]) {
        place.insert("ref".into(), json!(name));
    }
    if !place.is_empty() {
        row.insert("location".into(), Value::Object(place));
    }
    let refs = v["refs"].as_array().into_iter().flatten();
    let refs: Vec<_> = refs
        .filter_map(name)
        .filter(|r| v["subject"] != **r)
        .collect();
    let mut room = limit.min(2048);
    let some = refs.iter().take_while(|r| {
        let fits = room > r.len() + 3;
        room = room.saturating_sub(r.len() + 3);
        fits
    });
    let some: Vec<_> = some.collect();
    if some.len() < refs.len() {
        shortened.push("refs");
    }
    if !some.is_empty() {
        row.insert("refs".into(), json!(some));
    }
    if full {
        for (key, part) in [("ref", &v["id"]), ("occurred_at", &v["occurred_at"])] {
            if let Some(text) = name(part) {
                row.insert(key.into(), json!(text));
            }
        }
        // Only a link that intake accepts. An older version could store others.
        if e.data.url.starts_with("https://") && e.data.url.len() <= 2048 {
            row.insert("url".into(), json!(e.data.url));
        }
        let (fields, cut) = fields(&v["fields"], limit / 2);
        if !fields.is_empty() {
            row.insert("fields".into(), Value::Object(fields));
        }
        if cut {
            shortened.push("fields");
        }
        let (before, cut) = context(e, 2 * limit, given);
        if !before.is_empty() {
            row.insert("context".into(), json!(before));
        }
        if cut {
            shortened.push("context");
        }
    }
    if !shortened.is_empty() {
        row.insert("shortened".into(), json!(shortened));
    }
    row
}

/// What an agent gets of these events, in about `budget` bytes of JSON and with at most `limit`
/// for one text. All long texts are shortened alike, those of log lines first, as they resemble
/// each other. No event is left out.
pub fn views(events: &[&Event], limit: usize, budget: usize, full: bool) -> Vec<Row> {
    let limit = limit.max(LEAST);
    let build = |n: usize| -> Vec<Row> {
        let logs = n.saturating_sub(limit).max(LEAST);
        let rest = n.saturating_sub(logs).clamp(LEAST, limit);
        let refs = events.iter().map(|e| (e, &e.data.target["v1"]["id"]));
        let mut given: Given = refs
            .filter_map(|(e, id)| Some((e.connection, name(id)?.to_owned())))
            .collect();
        let limit = |e: &Event| if splunk::is_log(e) { logs } else { rest };
        let rows = events.iter().map(|e| view(e, limit(e), full, &mut given));
        rows.collect()
    };
    let fits = |rows: &[Row]| rows.iter().map(|row| row_size(row) + 1).sum::<usize>() <= budget;
    let rows = build(2 * limit);
    if fits(&rows) {
        return rows;
    }
    let (mut low, mut high) = (2 * LEAST, 2 * limit);
    while low + low / 16 < high {
        let middle = low.midpoint(high);
        if fits(&build(middle)) {
            low = middle;
        } else {
            high = middle;
        }
    }
    build(low)
}
/// Whether an event is about all of these words, given in lower case: in its texts, or by who did
/// it, its item, other items it names, the place or the file.
pub fn mentions(e: &Event, words: &[&str]) -> bool {
    let v = &e.data.target["v1"];
    let parts = [
        &v["subject"],
        &v["subject_title"],
        &v["actor"]["name"],
        &v["actor"]["display_name"],
        &v["location"]["label"],
        &v["fields"]["path"],
    ];
    let refs = v["refs"].as_array().into_iter().flatten();
    let parts = parts.into_iter().chain(refs).filter_map(Value::as_str);
    let texts = parts.chain([e.data.title.as_str(), &e.data.body]);
    let texts: Vec<_> = texts.map(str::to_lowercase).collect();
    let mut words = words.iter();
    words.all(|word| texts.iter().any(|text| text.contains(word)))
}

/// Whether the source has deleted it. Such an event is kept, and it says nothing any more.
pub fn gone(e: &Event) -> bool {
    e.data.target["deleted"] == true
}

/// The title that an event came with. Without one its kind is stored, which doesn't name it.
fn own_title<'a>(title: &'a str, kind: &Value) -> Option<&'a str> {
    Some(title).filter(|title| !title.is_empty() && kind != title)
}

/// The item that an event is about, and then what else it names.
pub fn names(e: &Event) -> impl Iterator<Item = &str> {
    let v = &e.data.target["v1"];
    let refs = v["refs"].as_array().into_iter().flatten();
    std::iter::once(&v["subject"]).chain(refs).filter_map(name)
}
/// How close an event is to these names: 2 when it is about one of them, 1 when it only has one
/// in its refs.
pub fn nearness(e: &Event, names: &BTreeSet<&str>) -> u8 {
    let v = &e.data.target["v1"];
    let known = |v: &Value| v.as_str().is_some_and(|name| names.contains(name));
    if names.is_empty() {
        0
    } else if known(&v["subject"]) {
        2
    } else {
        v["refs"]
            .as_array()
            .is_some_and(|refs| refs.iter().any(known))
            .into()
    }
}

/// An item that events belong to.
pub struct Item<'a> {
    name: Option<&'a str>,
    title: String,
    refs: Vec<&'a str>,
}
impl Item<'_> {
    pub fn row(&self) -> Value {
        let mut row = json!({"title":self.title});
        if let Some(name) = self.name {
            row["ref"] = json!(name);
        }
        if !self.refs.is_empty() {
            row["refs"] = json!(self.refs);
        }
        row
    }
}
/// Adds the item that an event belongs to, with what is known to be related to it, `names` first.
/// Up to eight items, each titled as the first of its events has it.
pub fn add_item<'a>(items: &mut Vec<Item<'a>>, e: &'a Event, names: &BTreeSet<&str>) {
    let v = &e.data.target["v1"];
    let subject = name(&v["subject"]);
    let title = || {
        let title = v["subject_title"].as_str().filter(|s| !s.is_empty());
        let title = title.or_else(|| own_title(&e.data.title, &v["kind"]));
        let title = title.or(Some(e.data.body.as_str()).filter(|s| !s.is_empty()));
        line(title.unwrap_or(&e.data.title), 200)
    };
    // An event of an older version can have no more than its title.
    let own = subject.is_none().then(title);
    let at = items.iter().position(|item| match &own {
        Some(title) => item.title == *title,
        None => item.name == subject,
    });
    let at = match at {
        Some(at) => at,
        None if items.len() < 8 => {
            items.push(Item {
                name: subject,
                title: own.unwrap_or_else(title),
                refs: vec![],
            });
            items.len() - 1
        }
        None => return,
    };
    let known = &mut items[at].refs;
    let refs = || v["refs"].as_array().into_iter().flatten().filter_map(name);
    for name in refs().filter(|name| names.contains(name)).chain(refs()) {
        if known.len() < 8 && subject != Some(name) && !known.contains(&name) {
            known.push(name);
        }
    }
}

/// A provider's text on one line.
pub fn line(text: &str, most: usize) -> String {
    let mut line = String::new();
    for part in text.split(['\n', '\r', '\t']).map(str::trim) {
        if !line.is_empty() && !part.is_empty() {
            line.push(' ');
        }
        line.push_str(part);
        if line.len() > most {
            line.truncate(line.floor_char_boundary(most));
            line.push('…');
            break;
        }
    }
    line
}
/// Whether a name reads like the app's word for the user.
pub(crate) fn is_you(name: &str) -> bool {
    cleaned(name, 60).eq_ignore_ascii_case("you")
}
/// What somebody is called. Only the user is “You”, whatever others call themselves.
pub(crate) fn called(actor: &Value) -> Option<String> {
    let name = |key: &str| {
        let name = line(actor[key].as_str()?, 60);
        (!cleaned(&name, 60).is_empty()).then_some(name)
    };
    let names = [name("display_name"), name("name")].into_iter();
    let mut names = names.flatten().peekable();
    names.peek()?;
    names.chain(name("id")).find(|name| !is_you(name))
}
fn person(actor: &Value) -> Option<String> {
    if actor["is_me"] == true {
        return Some("You".into());
    }
    called(actor)
}
fn said(actor: &Value, text: &str, most: usize) -> String {
    let text = Some(line(text, most)).filter(|text| !text.is_empty());
    let parts: Vec<_> = person(actor).into_iter().chain(text).collect();
    parts.join("  ·  ")
}
fn titled(title: &str, item: &str) -> String {
    let (title, item) = (line(title, 300), line(item, 300));
    // A new item is titled like the event itself, after its number.
    let own = item.strip_suffix(title.as_str()).map(str::trim_end);
    if title.is_empty() || own.is_some_and(|number| !number.contains(' ')) {
        item
    } else if item.is_empty() || title.contains(&item) {
        title
    } else {
        format!("{title}  ·  {item}")
    }
}

/// Who did it, if the service says so.
pub fn who(e: &Event) -> Option<String> {
    person(&e.data.target["v1"]["actor"])
}
/// What happened to which item: "Merged  ·  !121 Remove the old retry flag".
pub fn headline(e: &Event) -> String {
    let item = e.data.target["v1"]["subject_title"].as_str();
    titled(&e.data.title, item.unwrap_or_default())
}
/// A text of the event after the name of who did it.
pub fn byline(e: &Event, text: &str) -> String {
    said(&e.data.target["v1"]["actor"], text, 300)
}
/// Where it was: the project or channel, and the line of a file.
pub fn place(e: &Event) -> String {
    let v = &e.data.target["v1"];
    let label = v["location"]["label"].as_str().filter(|s| !s.is_empty());
    let mut place = line(label.unwrap_or(&e.data.scope), 200);
    if let Some(path) = v["fields"]["path"].as_str() {
        place = format!("{place}  ·  {}", line(path, 300));
        if let Some(line) = v["fields"]["line"].as_u64() {
            place = format!("{place}:{line}");
        }
    }
    place
}
/// An event in a few words for the sorter.
pub fn snippet(e: &Event) -> String {
    let mut text: String = headline(e).chars().take(90).collect();
    let who = who(e).map(|name| format!("{name}: "));
    let body = line(&e.data.body, 160);
    if who.is_some() || !body.is_empty() {
        text = format!("{text} · {}{body}", who.unwrap_or_default());
    }
    let text = format!("{} · {text}", e.source.name());
    text.chars().take(160).collect()
}

/// How the answer to a lookup begins, in plain words. A short text stays as it is.
pub fn digest(text: &str) -> String {
    const MOST: usize = 160;
    fn list(v: &Value) -> &[Value] {
        v.as_array().map_or(&[], |list| list)
    }
    fn part<'a>(v: &'a Value, key: &str) -> &'a str {
        v[key].as_str().unwrap_or_default()
    }
    fn text_of(row: &Value) -> &str {
        let body = Some(part(row, "body")).filter(|text| !text.is_empty());
        body.unwrap_or(part(row, "title"))
    }
    let answer: Value = serde_json::from_str(text).unwrap_or_default();
    let (rows, result) = (list(&answer["events"]), &answer["result"]);
    let mut lines = vec![];
    if rows.iter().all(|row| row["subject"] == rows[0]["subject"]) {
        // One discussion. An error or the first message is also what it is called: say it once.
        let item = rows.first().map_or("", |row| part(row, "subject_title"));
        let itself = |row: &&Value| {
            row["ref"] == row["subject"] && !item.is_empty() && item.contains(text_of(row).trim())
        };
        let by = rows.iter().find(itself).map(|row| &row["actor"]);
        lines.push(said(by.unwrap_or(&Value::Null), item, MOST));
        let others = rows.iter().filter(|row| !itself(row));
        lines.extend(others.map(|row| said(&row["actor"], text_of(row), MOST)));
    } else {
        lines.extend(rows.iter().map(|row| {
            let title = own_title(part(row, "title"), &row["kind"]);
            let title = titled(title.unwrap_or_default(), part(row, "subject_title"));
            // A search for logs has the same name for each of its lines.
            let text = Some(title.as_str());
            let text = text.filter(|title| !title.is_empty() && row["kind"] != "query.result");
            said(&row["actor"], text.unwrap_or(text_of(row)), MOST)
        }));
    }
    lines.push(line(part(result, "title"), MOST));
    let files = list(&result["files"]).iter();
    lines.extend(files.map(|file| line(part(file, "path"), MOST)));
    let rows = list(&result["rows"]).iter();
    lines.extend(rows.map(|row| line(&row.to_string(), MOST)));
    lines.retain(|line| !line.is_empty());
    if answer["events"] == json!([]) && result.is_null() {
        lines.push(match answer["omitted"].as_u64() {
            Some(_) => "Nothing arrived".into(),
            None => "Nothing found".into(),
        });
    }
    if lines.is_empty() {
        if text.len() <= 600 {
            return text.into();
        }
        lines.extend(text.lines().map(|text| line(text, MOST)));
    }
    let more = lines.len().saturating_sub(5);
    if more > 0 {
        lines.truncate(5);
        lines.push(format!("… {more} more"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests;
