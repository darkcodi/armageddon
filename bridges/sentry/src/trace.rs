//! An event's exception and stack trace as markdown: what an agent needs to find the bug.
//!
//! Only the exception and its frames go in. Requests, breadcrumbs and user tags can hold
//! personal data, and the bridge leaves them out.

use serde::Deserialize;
use serde_json::Value;

use crate::model::IssueEvent;

/// The frames of each exception, from the one that crashed back.
const MAX_FRAMES: usize = 30;

#[derive(Deserialize)]
struct Exceptions {
    #[serde(default)]
    values: Vec<Exception>,
}

#[derive(Deserialize)]
struct Exception {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    value: Option<String>,
    #[serde(default)]
    stacktrace: Option<Stacktrace>,
}

#[derive(Deserialize)]
struct Stacktrace {
    #[serde(default)]
    frames: Vec<Frame>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    abs_path: Option<String>,
    #[serde(default)]
    module: Option<String>,
    #[serde(default)]
    function: Option<String>,
    #[serde(default)]
    line_no: Option<u64>,
    #[serde(default)]
    in_app: Option<bool>,
    /// `[line number, line]` pairs around the frame's line.
    #[serde(default)]
    context: Vec<Value>,
}

/// The event's exceptions with their frames, else its message. `None` when it has neither.
pub fn render(event: &IssueEvent) -> Option<String> {
    let exceptions = event
        .entries
        .iter()
        .find(|e| e.kind == "exception")
        .and_then(|e| serde_json::from_value::<Exceptions>(e.data.clone()).ok())
        .map(|e| e.values)
        .unwrap_or_default();
    // Sentry lists a chain from the first cause to the exception that was raised last.
    let parts: Vec<String> = exceptions.iter().map(exception).collect();
    if !parts.is_empty() {
        return Some(parts.join("\n\n"));
    }
    let message = event.entries.iter().find(|e| e.kind == "message")?;
    let text = message.data.get("formatted")?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

fn exception(exception: &Exception) -> String {
    let kind = exception.kind.as_deref().unwrap_or("Error");
    let mut text = match exception.value.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => format!("**{kind}**: {value}"),
        _ => format!("**{kind}**"),
    };
    let frames = exception
        .stacktrace
        .as_ref()
        .map(|s| s.frames.as_slice())
        .unwrap_or_default();
    // A trace with frames of the app shows only those: the rest is libraries.
    let ours: Vec<&Frame> = frames.iter().filter(|f| f.in_app == Some(true)).collect();
    let shown: Vec<&Frame> = if ours.is_empty() {
        frames.iter().collect()
    } else {
        ours
    };
    if shown.is_empty() {
        return text;
    }
    let skip = shown.len().saturating_sub(MAX_FRAMES);
    text.push_str("\n\n```\n");
    if skip > 0 {
        text.push_str(&format!("({skip} older frames)\n"));
    }
    for frame in shown.iter().skip(skip) {
        text.push_str(&self::frame(frame));
    }
    text.push_str("```");
    text
}

fn frame(frame: &Frame) -> String {
    let place = [&frame.filename, &frame.abs_path, &frame.module]
        .into_iter()
        .flatten()
        .find(|p| !p.is_empty())
        .map_or("?", String::as_str);
    let mut text = place.to_owned();
    if let Some(line) = frame.line_no {
        text.push_str(&format!(":{line}"));
    }
    if let Some(function) = frame.function.as_deref().filter(|f| !f.is_empty()) {
        text.push_str(&format!(" in {function}"));
    }
    text.push('\n');
    if let Some(code) = frame
        .line_no
        .and_then(|line| code_line(&frame.context, line))
    {
        text.push_str(&format!("    {code}\n"));
    }
    text
}

fn code_line(context: &[Value], line: u64) -> Option<&str> {
    context.iter().find_map(|pair| {
        let pair = pair.as_array()?;
        if pair.first()?.as_u64()? != line {
            return None;
        }
        let code = pair.get(1)?.as_str()?.trim();
        (!code.is_empty()).then_some(code)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(entries: Value) -> IssueEvent {
        serde_json::from_value(json!({"eventID": "e1", "entries": entries})).unwrap()
    }

    #[test]
    fn a_chain_shows_each_exception_with_the_app_frames() {
        let frames = json!([
            {"filename": "lib/http.py", "function": "send", "lineNo": 7, "inApp": false},
            {"filename": "payments/api.py", "function": "handle", "lineNo": 10, "inApp": true,
             "context": [[9, "def handle(payload):"], [10, "    return charge(payload)"]]},
            {"filename": "payments/billing.py", "function": "charge", "lineNo": 42, "inApp": true,
             "context": [[42, "    amount = payload['amount']"]]}
        ]);
        let text = render(&event(json!([
            {"type": "breadcrumbs", "data": {"values": []}},
            {"type": "exception", "data": {"values": [
                {"type": "ValueError", "value": "bad payload"},
                {"type": "KeyError", "value": "'amount'", "stacktrace": {"frames": frames}}
            ]}}
        ])))
        .unwrap();
        assert_eq!(
            text,
            "**ValueError**: bad payload\n\n\
             **KeyError**: 'amount'\n\n```\n\
             payments/api.py:10 in handle\n    return charge(payload)\n\
             payments/billing.py:42 in charge\n    amount = payload['amount']\n```"
        );
    }

    #[test]
    fn library_frames_show_when_no_frame_is_the_apps() {
        let text = render(&event(json!([{"type": "exception", "data": {"values": [
            {"type": "Panic", "stacktrace": {"frames": [
                {"module": "std::panicking", "function": "begin_panic"}
            ]}}
        ]}}])))
        .unwrap();
        assert_eq!(text, "**Panic**\n\n```\nstd::panicking in begin_panic\n```");
    }

    #[test]
    fn long_traces_keep_the_newest_frames() {
        let frames: Vec<Value> = (1..=35)
            .map(|n| json!({"filename": "a.py", "lineNo": n, "inApp": true}))
            .collect();
        let text = render(&event(json!([{"type": "exception", "data": {"values": [
            {"type": "RecursionError", "stacktrace": {"frames": frames}}
        ]}}])))
        .unwrap();
        assert!(text.contains("(5 older frames)\na.py:6\n"), "{text}");
        assert!(text.ends_with("a.py:35\n```"), "{text}");
    }

    #[test]
    fn a_message_stands_in_for_a_missing_exception() {
        let message = json!([{"type": "message", "data": {"formatted": "Payment failed "}}]);
        assert_eq!(render(&event(message)).as_deref(), Some("Payment failed"));
        assert_eq!(render(&event(json!([]))), None);
    }
}
