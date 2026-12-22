//! What agents and the person see of an event. All of it comes from a provider: it stays data, and
//! each part has a limit, so that one event can't crowd out the others.
use crate::domain::{Event, Id, Source};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

/// Explains the rows to every agent that gets them.
pub const ABOUT: &str = "Of an event, actor says who did it (is_me marks the user), subject and subject_title are the item it belongs to, ref is its own reference and refs are other items it names. fields has details like path, line and resolved. context has what was said before it, oldest first. An entry with only a ref is elsewhere in this message. shortened and omitted say that something was left out: ask for a smaller part if it matters, or say that you have not seen it. ";

const CUT: &str = "… [truncated]";
/// No text gets less than this when many events share a turn.
const LEAST: usize = 256;

pub type Row = Map<String, Value>;

/// How much a byte of text takes in JSON.
fn width(b: u8) -> usize {
    match b {
        b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
        0..32 => 6,
        _ => 1,
    }
}
fn length(text: &str) -> usize {
    text.bytes().map(width).sum()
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
    let (mut room, mut end) = (limit.saturating_sub(CUT.len()), 0);
    for b in text.bytes() {
        if width(b) > room {
            break;
        }
        room -= width(b);
        end += 1;
    }
    let kept = text.split_at(text.floor_char_boundary(end)).0;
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
    (!row.is_empty()).then(|| Value::Object(row))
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
        let limit = |e: &Event| {
            if e.source == Source::Splunk {
                logs
            } else {
                rest
            }
        };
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
/// Whether an event is about these words, given in lower case: in its texts, or by who did it,
/// its item, other items it names, the place or the file.
pub fn mentions(e: &Event, words: &str) -> bool {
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
    let mut texts = parts.chain([e.data.title.as_str(), &e.data.body]);
    texts.any(|text| text.to_lowercase().contains(words))
}

/// Adds the item that an event belongs to, with what is known to be related to it. For events
/// taken from the newest to the oldest, up to eight items.
pub fn add_item(items: &mut Vec<Value>, e: &Event) {
    let v = &e.data.target["v1"];
    let title = v["subject_title"].as_str().filter(|s| !s.is_empty());
    let title = line(title.unwrap_or(&e.data.title), 200);
    let same = |item: &Value| match name(&v["subject"]) {
        Some(subject) => item["ref"] == subject,
        None => item["title"] == title.as_str(),
    };
    let at = match items.iter().position(same) {
        Some(at) => at,
        None if items.len() < 8 => {
            let mut item = json!({"title":title});
            if let Some(subject) = name(&v["subject"]) {
                item["ref"] = json!(subject);
            }
            items.push(item);
            items.len() - 1
        }
        None => return,
    };
    for name in v["refs"].as_array().into_iter().flatten().filter_map(name) {
        let known = items[at]["refs"].as_array().map_or(&[][..], |refs| refs);
        if known.len() < 8 && v["subject"] != name && !known.iter().any(|r| r == name) {
            let refs = [known, &[json!(name)]].concat();
            items[at]["refs"] = json!(refs);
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
fn person(actor: &Value) -> Option<String> {
    if actor["is_me"] == true {
        return Some("You".into());
    }
    let names =
        [&actor["display_name"], &actor["name"]].map(|v| line(v.as_str().unwrap_or(""), 60));
    names.into_iter().find(|name| !name.is_empty())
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
    let answer: Value = serde_json::from_str(text).unwrap_or_default();
    let (rows, result) = (list(&answer["events"]), &answer["result"]);
    let mut lines = vec![];
    if rows.iter().all(|row| row["subject"] == rows[0]["subject"]) {
        // One discussion.
        lines.extend(
            rows.first()
                .map(|row| line(part(row, "subject_title"), MOST)),
        );
        lines.extend(rows.iter().map(|row| {
            let body = Some(part(row, "body")).filter(|text| !text.is_empty());
            said(&row["actor"], body.unwrap_or(part(row, "title")), MOST)
        }));
    } else {
        lines.extend(rows.iter().map(|row| {
            let title = titled(part(row, "title"), part(row, "subject_title"));
            said(&row["actor"], &title, MOST)
        }));
    }
    lines.push(line(part(result, "title"), MOST));
    let files = list(&result["files"]).iter();
    lines.extend(files.map(|file| line(part(file, "path"), MOST)));
    let rows = list(&result["rows"]).iter();
    lines.extend(rows.map(|row| line(&row.to_string(), MOST)));
    lines.retain(|line| !line.is_empty());
    if answer["events"] == json!([]) && result.is_null() {
        lines.push("Nothing found".into());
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
