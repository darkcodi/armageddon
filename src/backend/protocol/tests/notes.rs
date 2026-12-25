//! Which notes of its workstream an agent gets, turn by turn.
use super::{lab::*, *};

fn change(lab: &mut Lab, text: &str, to: Option<&str>) {
    let mut notes = lab.app.state.notes(lab.stream);
    let id = notes.find(|m| m.text == text).unwrap().id;
    drop(notes);
    let command = Command::Note(id, to.map(Into::into));
    assert!(lab.app.change(|s| s.command(command)));
}

#[test]
fn a_session_gets_all_notes_whenever_it_does_not_have_them() {
    if !child("notes::a_session_gets_all_notes_whenever_it_does_not_have_them") {
        return;
    }
    let mut lab = Lab::new(World::default());
    lab.plan(
        r##"
task = data["task"]
given = [n["text"] for n in data["notes"]] if "notes" in data else "none"
new = [m["text"] for m in data["history"] if m["author"] == "Note"]
note(role, json.dumps([given, new, data.get("other_notes", 0)]))
if task.startswith("Note "): call("workstream_note", workstream=data["workstream"], text=task[5:])
if task == "Long": send(type="system", subtype="compact_boundary", session_id=sid)
if task == "Delegate": call("spawn_subagent", label="Look", task="Look", capability="read_only")
"##,
    );
    // What the turn for this message got: all notes, new ones, and how many more there are.
    let turn = |lab: &mut Lab, text: &str| -> Value {
        lab.say(text);
        assert_eq!(lab.settle(|_| None), []);
        serde_json::from_str(&lab.last("Lead")).unwrap()
    };
    assert_eq!(turn(&mut lab, "Note First"), json!([[], [], 0]));
    assert_eq!(turn(&mut lab, "Note Second"), json!(["none", ["First"], 0]));
    assert_eq!(turn(&mut lab, "Go on"), json!(["none", ["Second"], 1]));
    assert_eq!(turn(&mut lab, "Go on"), json!(["none", [], 2]));

    // The person changes one, and the app is started again before the next turn.
    change(&mut lab, "First", Some("  Better  "));
    lab.restart();
    let all = json!([["Better", "Second"], [], 0]);
    assert_eq!(turn(&mut lab, "Go on"), all);
    assert_eq!(turn(&mut lab, "Go on"), json!(["none", [], 2]));

    // Claude Code compacts the session when the person asks for it, or by itself in a turn.
    lab.say("/compact");
    lab.settle(|_| None);
    assert_eq!(turn(&mut lab, "Go on"), all);
    assert_eq!(turn(&mut lab, "Long"), json!(["none", [], 2]));
    assert_eq!(turn(&mut lab, "Go on"), all);

    // The Lead hears that a note is gone, also if it was the last one. A new agent gets them all.
    change(&mut lab, "Second", None);
    turn(&mut lab, "Delegate");
    let started = json!([["Better"], [], 0]).to_string();
    assert_eq!(lab.last("Subagent").replace(' ', ""), started);
    change(&mut lab, "Better", None);
    assert_eq!(turn(&mut lab, "Go on"), json!([[], [], 0]));
}
