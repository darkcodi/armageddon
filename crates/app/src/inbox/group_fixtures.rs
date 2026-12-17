//! The Inbox-many snapshot and the strict method example on a private socket.
use super::FakeDaemon;
use armageddon_proto::local_api::{proposals::Proposal, wire::Response};
use serde_json::Value;

fn load(name: &str) -> Value {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api");
    serde_json::from_slice(&std::fs::read(root.join(name)).unwrap()).unwrap()
}

pub struct Many {
    pub inbox: Value,
    pub bridges: Value,
    pub auth: Value,
    pub details: Vec<Proposal>,
    pub method: Value,
}

impl Many {
    pub fn new(mut details: Vec<Proposal>) -> Self {
        let inbox = load("objects/inbox-many.json");
        let bridges = load("topics/bridges.json")["response"]["result"]["snapshot"].take();
        let mut auth = load("methods/autonomy.get.json")["response"]["result"].take();
        let mut method = load("methods/proposals.approve_workstream.json");
        auth["revision"] = method["request"]["params"]["revision"].clone();
        // No proposals.get fixture for the third proposal. Supply an explicit
        // exists precondition and its independently calculated canonical hash.
        let mut reply = details
            .iter()
            .find(|p| p.brief.id.as_str().ends_with("013"))
            .unwrap()
            .clone();
        reply.brief = serde_json::from_value(inbox["rows"][3].clone()).unwrap();
        let d = reply.action.as_mut().unwrap();
        d.payload = inbox["rows"][3]["what"]["gist"].clone();
        d.revisions.clear();
        d.context = Default::default();
        let hash = "5a19136528cb722cea963ff09989764d858a890740921edace6f46eca752e0b8";
        d.payload_hash = hash.parse().unwrap();
        method["request"]["params"]["items"][2]["payload_hash"] = hash.into();
        details.push(reply);
        Self {
            inbox,
            bridges,
            auth,
            details,
            method,
        }
    }

    /// Two members of PAY-42 break through Focus. The third stays held.
    pub fn mixed_focus(&mut self) -> Value {
        let flag = self.inbox["rows"][0]["breaks_through"].clone();
        for row in &mut self.inbox["rows"].as_array_mut().unwrap()[1..=2] {
            row["breaks_through"] = flag.clone();
            let p = self
                .details
                .iter_mut()
                .find(|p| p.brief.id.as_str() == row["id"])
                .unwrap();
            p.brief.breaks_through = Some(serde_json::from_value(flag.clone()).unwrap());
        }
        let mut summary = self.inbox.clone();
        summary.as_object_mut().unwrap().remove("rows");
        summary.as_object_mut().unwrap().remove("asks");
        summary["focus"] = serde_json::json!({
            "started_at":"2026-12-15T11:24:00Z", "until":"2026-12-15T13:24:00Z", "held":51
        });
        summary
    }

    pub fn broadcast(&mut self) {
        use armageddon_proto::local_api::{bounds::gist, proposals::What};
        let p = self
            .details
            .iter_mut()
            .find(|p| p.brief.id.as_str().ends_with("001"))
            .unwrap();
        let d = p.action.as_mut().unwrap();
        d.payload["broadcast"] = true.into();
        d.payload["text"] = format!(
            "Please check {} before posting.\nSecond line.",
            "x".repeat(160)
        )
        .into();
        if let What::Action(a) = &mut p.brief.what {
            (a.gist, a.gist_cut) = gist(&d.payload);
        }
        let hash = p.payload_hash().unwrap().unwrap();
        p.action.as_mut().unwrap().payload_hash = hash;
        self.inbox["rows"][1] = serde_json::to_value(&p.brief).unwrap();
        self.method["request"]["params"]["items"][0]["payload_hash"] = hash.to_string().into();
        self.method["response"]["result"]["rows"][0]["what"] =
            self.inbox["rows"][1]["what"].clone();
    }

    /// Replace the third member (an ordinary GitLab reply) with the !118 line review.
    pub fn inline(&mut self) {
        let mut p = self
            .details
            .iter()
            .find(|p| p.brief.id.as_str().ends_with("003"))
            .unwrap()
            .clone();
        let third = self
            .details
            .iter_mut()
            .find(|p| p.brief.id.as_str().ends_with("009"))
            .unwrap();
        p.brief.id = third.brief.id.clone();
        p.brief.workstream = third.brief.workstream.clone();
        self.inbox["rows"][3] = serde_json::to_value(&p.brief).unwrap();
        self.method["request"]["params"]["items"][2]["payload_hash"] =
            p.action.as_ref().unwrap().payload_hash.to_string().into();
        let result = &mut self.method["response"]["result"]["rows"][2];
        for key in ["what", "place", "cause", "why_now"] {
            result[key] = self.inbox["rows"][3][key].clone();
        }
        *third = p;
    }

    pub fn serve(self, f: &FakeDaemon) {
        let mut topic = load("topics/inbox.json")["response"]["result"].take();
        topic["snapshot"] = self.inbox;
        let mut bridges = load("topics/bridges.json")["response"]["result"].take();
        bridges["snapshot"] = self.bridges.clone();
        f.handle("subscribe", move |r| {
            let data = match r.params["topic"].as_str()? {
                "inbox" => &topic,
                "bridges" => &bridges,
                _ => return None,
            };
            Some((Response::ok(r.id, data).ok()?, vec![]))
        });
        f.handle("bridges.get", move |r| {
            let b = self
                .bridges
                .as_array()?
                .iter()
                .find(|b| b["id"] == r.params["id"])?;
            Some((Response::ok(r.id, b).ok()?, vec![]))
        });
        f.handle("proposals.get", move |r| {
            let p = self
                .details
                .iter()
                .find(|p| p.brief.id.as_str() == r.params["id"])?;
            Some((Response::ok(r.id, p).ok()?, vec![]))
        });
        f.answer_with("autonomy.get", Response::ok(0, &self.auth).unwrap());
        f.answer_with(
            "proposals.approve_workstream",
            Response::ok(0, &self.method["response"]["result"]).unwrap(),
        );
    }
}
