use super::*;

fn state(v: &Value) -> Result<Value, String> {
    Ok(
        json!({"id":num(v,"id")?, "last":id(v,"lastSeen")?, "status":id(v,"status")?,
        "assignedTo":v["assignedTo"]["id"],"type":v["assignedTo"]["type"],"comments":v["numComments"]}),
    )
}

// Only use the continuation token from Link. Never follow a URL from a response.
fn next(reply: &Reply) -> Result<Option<String>, String> {
    let Some(value) = reply.headers.get("link") else {
        return Ok(None);
    };
    for item in value.to_str().map_err(|_| INVALID)?.split(',') {
        if item.contains("rel=\"next\"") && item.contains("results=\"true\"") {
            let cursor = item
                .split(';')
                .find_map(|p| p.trim().strip_prefix("cursor=\"")?.strip_suffix('"'))
                .ok_or(INVALID)?;
            return Ok(Some(cursor.into()));
        }
    }
    Ok(None)
}

impl Api<'_> {
    fn issues(&self) -> String {
        format!("organizations/{}/issues/", self.org)
    }
    pub(super) fn sentry_scan(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        let assigned = scope == "@assigned";
        let mut filters = vec![("sort", "new"), ("statsPeriod", "90d"), ("limit", "100")];
        let project;
        let query = if assigned {
            "assigned:[me,my_teams]".to_string()
        } else {
            if !simple(scope) {
                return Err("Enter a Sentry project slug".into());
            }
            let info = self
                .get(&format!("projects/{}/{scope}/", self.org), &[])?
                .data;
            project = num(&info, "id")?;
            filters.push(("project", &project));
            format!(
                "lastSeen:>={} lastSeen:<{}",
                iso(window.from)?,
                iso(window.to)?
            )
        };
        filters.push(("query", &query));
        let mut cursor = String::new();
        for _ in 0..5 {
            let mut args = filters.clone();
            if !cursor.is_empty() {
                args.push(("cursor", &cursor));
            }
            let reply = self.get(&self.issues(), &args)?;
            for issue in rows(&reply.data)? {
                let number = num(issue, "id")?;
                let at = timestamp(s(issue, "lastSeen"))?;
                let title = format!("{} · {}", s(issue, "shortId"), s(issue, "title"));
                let target = json!({"object":number,"state":state(issue)?});
                let event = Delivery {
                    key: format!("{number}/{}", s(issue, "lastSeen")),
                    at,
                    title,
                    url: s(issue, "permalink").into(),
                    urgent: assigned,
                    body: format!(
                        "{} · {}\n{}",
                        s(issue, "status"),
                        s(issue, "level"),
                        s(issue, "culprit")
                    ),
                    target,
                    ..Default::default()
                };
                if window.contains(at) {
                    emit(out, event.clone())?;
                }
                if assigned {
                    // Comments and changes to assignment don't bump lastSeen.
                    let activity = self
                        .get(&format!("{}{number}/activities/", self.issues()), &[])?
                        .data;
                    for item in rows(&activity["activity"])? {
                        let at = timestamp(s(item, "dateCreated"))?;
                        if !window.contains(at) {
                            continue;
                        }
                        let mut target = event.target.clone();
                        target["own"] = json!(id(&item["user"], "id").as_ref() == Ok(&self.user));
                        emit(
                            out,
                            Delivery {
                                target,
                                key: format!("{number}/activity/{}", id(item, "id")?),
                                at,
                                body: format!(
                                    "{} · {}\n{}",
                                    s(item, "type"),
                                    s(&item["user"], "name"),
                                    s(&item["data"], "text")
                                ),
                                ..event.clone()
                            },
                        )?;
                    }
                }
            }
            match next(&reply)? {
                Some(c) => cursor = c,
                None => return Ok(()),
            }
        }
        Err(PARTIAL.into())
    }
    pub(super) fn sentry_read(&self, e: &Delivery, a: &Action) -> Result<Value, String> {
        let path = format!("{}{}/", self.issues(), num(&e.target, "object")?);
        match a.kind.as_str() {
            "thread" => Ok(self.get(&format!("{path}activities/"), &[])?.data),
            "search" => Ok(self
                .get(&self.issues(), &[("query", &a.body), ("limit", "10")])?
                .data),
            _ => {
                let detail = self.get(&path, &[])?.data;
                let event = self.get(&format!("{path}events/latest/"), &[])?.data;
                let exceptions: Vec<_> = rows(&event["entries"])?
                    .iter()
                    .filter(|e| e["type"] == "exception")
                    .collect();
                Ok(
                    json!({"title":detail["title"], "status":detail["status"],"culprit":detail["culprit"], "exceptions":exceptions}),
                )
            }
        }
    }
    pub(super) fn sentry_action(&self, e: &Delivery, a: &Action) -> Write {
        let path = format!("{}{}/", self.issues(), num(&e.target, "object")?);
        fresh(e, state(&self.get(&path, &[])?.data)?)?;
        match a.kind.as_str() {
            "ticket.comment" => Ok((
                Method::POST,
                format!("{path}comments/"),
                json!({"text":a.body}),
            )),
            "ticket.transition"
                if matches!(a.body.as_str(), "resolved" | "unresolved" | "ignored") =>
            {
                Ok((Method::PUT, path, json!({"status":a.body})))
            }
            "ticket.assign"
                if a.body.split_once(':').is_some_and(|(kind, n)| {
                    matches!(kind, "team" | "user")
                        && !n.is_empty()
                        && n.bytes().all(|b| b.is_ascii_digit())
                }) =>
            {
                Ok((Method::PUT, path, json!({"assignedTo":a.body})))
            }
            _ => Err("Use resolved, unresolved, ignored or a user:ID or team:ID assignee".into()),
        }
    }
}
