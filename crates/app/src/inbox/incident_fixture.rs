//! Private Inbox data mirroring agents/tests/incident/draft.rs. No query or routing
//! inputs are needed here. A coverage gap is independent of sampling cadence.
use super::FakeDaemon;
use armageddon_proto::local_api::{
    bounds::gist,
    proposals::{Proposal, What},
    wire::Response,
};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub enum Case {
    Latency,
    Percent,
    Midnight,
}

impl Case {
    pub fn now(self) -> &'static str {
        if matches!(self, Self::Midnight) {
            "2026-12-16T00:15:00Z"
        } else {
            "2026-12-15T11:24:00Z"
        }
    }

    pub fn prepare(self, p: &mut Proposal) {
        let midnight = matches!(self, Self::Midnight);
        let (from, first, last, to, read, alert, measurements, coverage) = if midnight {
            (
                "2026-12-15T23:45:00Z",
                "2026-12-15T23:59:00Z",
                "2026-12-16T00:00:00Z",
                "2026-12-16T00:10:00Z",
                "2026-12-16T00:11:00Z",
                "2026-12-15 23:59 UTC",
                "910 ms at 2026-12-15 23:59 UTC and 905.25 ms at 2026-12-16 00:00 UTC.",
                "Partial scan coverage from 2026-12-15 23:58 UTC to 2026-12-16 00:10 UTC. No scan data from 2026-12-16 00:10 UTC to 2026-12-16 00:15 UTC. Scan coverage has been stale since 2026-12-16 00:09 UTC.",
            )
        } else {
            (
                "2026-12-15T10:55:00Z",
                "2026-12-15T11:02:00Z",
                "2026-12-15T11:03:00Z",
                "2026-12-15T11:15:00Z",
                "2026-12-15T11:16:00Z",
                "2026-12-15 11:02 UTC",
                "910 ms at 11:02 UTC and 905.25 ms at 11:03 UTC.",
                "Partial scan coverage from 2026-12-15 10:59 UTC to 2026-12-15 11:15 UTC. No scan data from 2026-12-15 11:15 UTC to 2026-12-15 11:24 UTC. Scan coverage has been stale since 2026-12-15 11:14 UTC.",
            )
        };
        let (metric, unit, facts, samples, measurements) = if matches!(self, Self::Percent) {
            (
                "Errors",
                "%",
                "value 1.4, threshold 1",
                [1.4, 1.25],
                "1.4% at 11:02 UTC and 1.25% at 11:03 UTC.",
            )
        } else {
            (
                "Checkout p95",
                "ms",
                "value 910, threshold 800",
                [910., 905.25],
                measurements,
            )
        };
        let why = format!("Splunk reported an alert at {alert}");
        // The draft shortens same-day times only in the outgoing message.
        let risk = format!("Current status is unknown. {coverage}");
        let coverage = if midnight {
            coverage.to_owned()
        } else {
            coverage.replace("2026-12-15 ", "")
        };
        let text = format!(
            "{why} ({facts}). Current status is unknown. Samples for {metric} measured {measurements} {coverage}"
        );
        let end = if midnight {
            "2026-12-16 00:00 UTC"
        } else {
            "2026-12-15 11:03 UTC"
        };
        let cite = |label: &str, note: &str, at: &str| {
            json!({"bridge":"splunk","ref":"splunk:search:search/checkout-p95",
                   "label":label,"note":note,"at":at})
        };
        let d = p.action.as_mut().unwrap();
        d.payload = json!({"to":"slack:channel:C0456","text":text});
        d.packet = serde_json::from_value(json!({
            "why_now":why,"risk":risk,"prepared_at":self.now(),
            "sources":[cite("Splunk alert",facts,first),cite(metric,&format!("2 samples from {alert} to {end}"),read)],
            "provenance":{"by":"agent","role":"investigator","session":"ses_00000000000000000000000001"}
        })).unwrap();
        d.context = serde_json::from_value(json!({"charts":[{
            "bridge":"splunk","title":metric,"unit":unit,"from":from,"to":to,
            "points":[{"at":first,"value":samples[0]},{"at":last,"value":samples[1]}]
        }]}))
        .unwrap();
        p.brief.why_now = Some(why);
        p.brief.created_at = self.now().parse().unwrap();
        // A past alert doesn't establish a continuing incident or a Focus exception.
        p.brief.cause = None;
        p.brief.breaks_through = None;
        if let What::Action(a) = &mut p.brief.what {
            (a.gist, a.gist_cut) = gist(&d.payload);
        }
        let hash = p.payload_hash().unwrap().unwrap();
        let d = p.action.as_mut().unwrap();
        d.payload_hash = hash;
        d.revisions[0].payload = d.payload.clone();
        d.revisions[0].payload_hash = hash;
        d.revisions[0].at = p.brief.created_at;
    }
}

pub fn serve(fake: &FakeDaemon, post: &Proposal) {
    let mut topic: Value = serde_json::from_str(include_str!(
        "../../../../fixtures/local_api/topics/inbox.json"
    ))
    .unwrap();
    let mut topic = topic["response"]["result"].take();
    // This search already finished. Drop the original permission prompt and
    // unrelated countdown, whose deadline can precede the frozen clock.
    let snapshot = &mut topic["snapshot"];
    snapshot["asks"] = json!([]);
    let rows = snapshot["rows"].as_array_mut().unwrap();
    rows.retain(|row| row["needs_you"] == true);
    for row in rows.iter_mut() {
        if row["id"] == post.brief.id.as_str() {
            *row = json!(post.brief);
        }
    }
    snapshot["needs_you"] = json!(rows.len());
    fake.handle("subscribe", move |r| {
        (r.params["topic"] == "inbox").then(|| (Response::ok(r.id, &topic).unwrap(), vec![]))
    });
}
