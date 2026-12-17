//! Translate the checked findings together. The store still owns the original
//! object and diff, the job and session identity, and the final head check.
//! Nothing from the response can add a source, a URL or a verified claim.
use armageddon_proto::{
    BridgeId, CommitSha, Ref, Timestamp,
    local_api::{
        SessionId,
        proposals::{AgentRole, Claim, Packet, Provenance, Source},
    },
    payloads::{ChangeComment, Position, Side},
};

use super::{Prepared, Review, ReviewError};

/// One pending draft in response order. Keep its packet and payload together
/// even when another comment belongs to the same file and line.
pub struct InlineCard {
    pub comment: ChangeComment,
    pub packet: Packet,
}

impl Prepared {
    /// The session and time come from the host. Only after all the packets
    /// fit may the caller submit the batch for a single store transaction.
    pub fn finish_cards(
        self,
        bytes: &[u8],
        session: &SessionId,
        prepared_at: Timestamp,
    ) -> Result<Review<InlineCard>, ReviewError> {
        let base = self.base.clone();
        let diff_at = self.diff_at;
        let Review {
            bridge,
            request,
            object_read,
            diff_read,
            change,
            head,
            findings,
            held,
        } = self.finish(bytes)?;
        let count = summary(findings.len(), held);
        let mut drafts = Vec::with_capacity(findings.len());
        for finding in findings {
            let position = finding
                .comment
                .position
                .as_ref()
                .ok_or(ReviewError::Findings)?;
            let sources = std::iter::once(position)
                .chain(finding.support.as_ref())
                .map(|p| source(p, &change, &bridge, diff_at, &base, &head))
                .collect();
            let packet = Packet {
                why_now: "A review was requested".into(),
                summary: Some(count.clone()),
                sources,
                checked: vec![Claim {
                    text: finding.uncertainty,
                    verified: false,
                }],
                risk: None,
                alternatives: Vec::new(),
                provenance: Provenance::Agent {
                    role: AgentRole::Reviewer,
                    session: session.clone(),
                },
                prepared_at,
                finding: None,
            };
            packet.check().map_err(|_| ReviewError::Limit)?;
            drafts.push(InlineCard {
                comment: finding.comment,
                packet,
            });
        }
        Ok(Review {
            bridge,
            request,
            object_read,
            diff_read,
            change,
            head,
            findings: drafts,
            held,
        })
    }
}

fn source(
    p: &Position,
    change: &Ref,
    bridge: &BridgeId,
    at: Timestamp,
    base: &CommitSha,
    head: &CommitSha,
) -> Source {
    let (side, commit) = match p.side {
        Side::Old => ("Old", base),
        Side::New => ("New", head),
    };
    Source {
        bridge: Some(bridge.clone()),
        r#ref: Some(change.clone()),
        label: format!("{}:{}", p.path.as_str(), p.line),
        note: Some(format!("{side} side · {}", commit.as_str())),
        at: Some(at),
        url: None,
    }
}

impl Review<InlineCard> {
    pub(crate) fn summary(&self) -> String {
        summary(self.findings.len(), self.held)
    }
}

fn summary(count: usize, held: usize) -> String {
    let findings = if count == 1 {
        "1 finding".into()
    } else {
        format!("{count} findings")
    };
    match held {
        0 => findings,
        1 => format!("{findings}, 1 nitpick held back"),
        n => format!("{findings}, {n} nitpicks held back"),
    }
}
