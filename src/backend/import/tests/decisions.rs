//! Decisions about a text that the person had changed in v0.3.0.
use super::*;

/// The Lead had drafted it anew for another event. Then the person wrote and approved their own
/// words, which v0.3.0 stored without a context.
const EDITED: &str = r#"
    INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at)
        SELECT r.proposal_id,2,r.payload,r.preconditions,r.payload_hash,r.packet,
            (SELECT context FROM revisions WHERE context LIKE '%jira:assigned:PAY-42:1%'),r.author,r.created_at+1
        FROM revisions r JOIN proposals p ON p.id=r.proposal_id WHERE p.seq=1;
    INSERT INTO revisions(proposal_id,n,payload,preconditions,payload_hash,packet,context,author,created_at)
        SELECT r.proposal_id,3,json_set(r.payload,'$.text','In my own words'),r.preconditions,r.payload_hash,
            NULL,NULL,'{"by":"you"}',r.created_at+2
        FROM revisions r JOIN proposals p ON p.id=r.proposal_id WHERE p.seq=1 AND r.n=1;
    UPDATE proposals SET revision=3 WHERE seq=1;
"#;

#[test]
fn an_edited_decision_keeps_the_events_of_its_draft() {
    let dir = tempfile::tempdir().unwrap();
    v03(&dir.path().join("armageddon.db"), EDITED);
    let (_backend, s) = open(dir.path());
    let p = proposal(&s, "In my own words");
    assert_eq!(p.status, Status::Sent);
    assert_eq!(p.events, [event(&s, "jira:assigned:PAY-42:1").id]);
}
