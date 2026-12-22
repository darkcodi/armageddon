//! What a Lead had asked in v0.3.0, and what the person had answered.
use super::*;
use crate::live::tests::notices::proposals;

/// As v0.3.0's own store writes it. An ended question is also in the transcript, at the time it
/// was asked. The last one waited for an answer over the end of its run.
const ASKED: &str = r#"
    INSERT INTO agent_entries VALUES
        (1,5,1797328800000000000,'{"entry":"you","text":"Can you finish it today?"}'),
        (1,6,1797328860000000000,'{"entry":"words","text":"There are two ways."}'),
        (1,7,1797328920000000000,'{"entry":"ask","ask":{"id":"ask_1","session":"ses_01JFQ000000000000000000001","kind":"lead","asked_at":"2026-12-15T10:02:00Z","what":{"ask":"question","question":"Round per line or on the total?","choices":[{"title":"Per line","detail":"As the old code does"},{"title":"Once on the total"}]},"state":{"state":"answered","answer":{"answer":"choice","index":1},"at":"2026-12-15T10:20:00Z"}}}'),
        (1,8,1797330060000000000,'{"entry":"words","text":"Then only the total changes."}'),
        (1,9,1797330120000000000,'{"entry":"ask","ask":{"id":"ask_2","session":"ses_01JFQ000000000000000000001","kind":"lead","asked_at":"2026-12-15T10:22:00Z","what":{"ask":"question","question":"Who signs this off?"},"state":{"state":"answered","answer":{"answer":"words","text":"Dana, but only after Thursday"},"at":"2026-12-15T10:40:00Z"}}}'),
        (1,10,1797331260000000000,'{"entry":"words","text":"I will ask her on Friday."}'),
        (3,2,1797329100000000000,'{"entry":"ask","ask":{"id":"ask_4","session":"ses_01JFQ000000000000000000003","kind":"lead","asked_at":"2026-12-15T10:05:00Z","what":{"ask":"question","question":"Never mind this one?"},"state":{"state":"withdrawn","at":"2026-12-15T10:06:00Z"}}}');
    INSERT INTO agent_asks(id,session_seq,run_seq,ask_key,kind,what,asked_at,state_name,answer,answered_by,ended_at) VALUES
        ('ask_1',1,1,'k1','question','{"ask":"question","question":"Round per line or on the total?","choices":[{"title":"Per line","detail":"As the old code does"},{"title":"Once on the total"}]}',1797328920000000000,'answered','{"answer":"choice","index":1}','you',1797330000000000000),
        ('ask_2',1,1,'k2','question','{"ask":"question","question":"Who signs this off?"}',1797330120000000000,'answered','{"answer":"words","text":"Dana, but only after Thursday"}','you',1797331200000000000),
        ('ask_3',1,1,'k3','question','{"ask":"question","question":"Shall the refund wait for the audit?","choices":[{"title":"Yes"},{"title":"No"}]}',1797331320000000000,'waiting',NULL,NULL,NULL),
        ('ask_4',3,2,'k1','question','{"ask":"question","question":"Never mind this one?"}',1797329100000000000,'withdrawn',NULL,NULL,1797329160000000000);
"#;

#[test]
fn questions_and_answers_are_part_of_the_chat() {
    let dir = tempfile::tempdir().unwrap();
    // A permission isn't a question, and neither ends what a Lead writes in one go nor shows up.
    // A subagent's transcript stays behind, and so does what it asked.
    let more = r#"
        INSERT INTO agent_asks(id,session_seq,run_seq,ask_key,kind,what,asked_at,state_name,answer,answered_by,ended_at) VALUES
            ('ask_5',1,1,'k5','permission','{"ask":"permission","tool":{"text":"Bash","chars":4},"call":{"call":"bash","command":"cargo test"}}',1796898750000000000,'answered','{"choice":"allow_once"}','you',1796898755000000000),
            ('ask_6',2,3,'k1','question','{"ask":"question","question":"Which tests?"}',1796899270000000000,'answered','{"answer":"words","text":"All of them"}','you',1796899280000000000);
    "#;
    v03(&dir.path().join("armageddon.db"), &[ASKED, more].concat());
    let (backend, s) = open(dir.path());
    let pay = stream(&s, PAY).id;
    assert_eq!(
        said(&s, pay)[2..],
        [
            ("You", "What is the smallest fix?"),
            (
                "Lead",
                "Round once on the total, half to even.\n\nI also drafted a reply to Dana."
            ),
            ("You", "Can you finish it today?"),
            ("Lead", "There are two ways."),
            (
                "Lead",
                "Round per line or on the total?\n• Per line\n• Once on the total"
            ),
            ("You", "Once on the total"),
            ("Lead", "Then only the total changes."),
            ("Lead", "Who signs this off?"),
            ("You", "Dana, but only after Thursday"),
            ("Lead", "I will ask her on Friday."),
            ("Lead", "Shall the refund wait for the audit?\n• Yes\n• No"),
            (
                "Note",
                "Goal: Round partial refunds half to even, per currency."
            ),
        ]
    );
    let at = |text: &str| s.messages.iter().find(|m| m.text == text).unwrap().at;
    assert_eq!(at("Once on the total"), 1_797_330_000);
    // Taken back before an answer. v0.3.0 didn't show what it had been about either.
    let review = said(&s, stream(&s, "Review: pay/api!118").id);
    assert_eq!(
        review[..1],
        [("Lead", "The retry loop has no upper bound.")]
    );
    assert!(!review.iter().any(|(_, text)| text.contains("Never mind")));
    ordered(&s);
    quiet(&s);
    drop(backend);
}

#[test]
fn a_question_that_still_waited_asks_for_nothing_here() {
    let dir = tempfile::tempdir().unwrap();
    let only = "DELETE FROM proposals; DELETE FROM revisions; DELETE FROM workstream_proposals;";
    v03(&dir.path().join("armageddon.db"), &[ASKED, only].concat());
    let (backend, s) = open(dir.path());
    let pay = stream(&s, PAY).id;
    let waited = ("Lead", "Shall the refund wait for the audit?\n• Yes\n• No");
    assert!(said(&s, pay).contains(&waited));
    let look = proposals(&s);
    assert!(look.visible("All caught up"));
    assert_eq!(look.count(), 0);
    assert!(!look.dot(PAY));
    quiet(&s);
    drop(backend);
    // Not at the next start either.
    let (backend, s) = open(dir.path());
    assert!(said(&s, pay).contains(&waited));
    assert!(proposals(&s).visible("All caught up"));
    quiet(&s);
    drop(backend);
}
