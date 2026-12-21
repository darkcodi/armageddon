use super::*;

fn path(target: &Value) -> Result<String, String> {
    Ok(format!(
        "projects/{}/merge_requests/{}",
        num(target, "project_id")?,
        num(target, "iid")?
    ))
}
fn state(mr: &Value) -> Result<Value, String> {
    Ok(json!({
        "project":num(mr,"project_id")?, "iid":num(mr,"iid")?,
        "sha":id(mr,"sha")?, "updated":id(mr,"updated_at")?,
        "state":id(mr,"state")?, "notes":mr["user_notes_count"],
        "source":mr["source_branch"],"target":mr["target_branch"]
    }))
}

impl Api<'_> {
    pub(super) fn gitlab_scan(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        // The parent list is bounded by the MR's latest update. Notes
        // from earlier windows become visible when we reach that parent.
        let activity = self.c.watches[scope].activity_window(window);
        let after = iso(window.from)?;
        let before = iso(window.to)?;
        let mut filters = vec![
            ("updated_after", after.as_str()),
            ("updated_before", before.as_str()),
            ("order_by", "created_at"),
            ("sort", "asc"),
            ("scope", "all"),
            ("per_page", "100"),
        ];
        let list = match scope {
            "@mine" | "@review" => {
                filters.push((
                    if scope == "@mine" {
                        "author_id"
                    } else {
                        "reviewer_id"
                    },
                    &self.user,
                ));
                "merge_requests".to_owned()
            }
            project
                if project.contains('/')
                    && project.split('/').all(|p| {
                        !p.trim_matches('.').is_empty()
                            && p.bytes()
                                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                    }) =>
            {
                format!("projects/{}/merge_requests", project.replace('/', "%2F"))
            }
            _ => return Err("Enter a GitLab project path like group/repository".into()),
        };
        for page in 1..=5 {
            let reply = self.get(&format!("{list}?page={page}"), &filters)?;
            for mr in rows(&reply.data)? {
                let endpoint = path(mr)?;
                let title = format!("{} · {}", s(&mr["references"], "full"), s(mr, "title"));
                let url = s(mr, "web_url");
                let at = timestamp(s(mr, "updated_at"))?;
                let target = json!({"object":endpoint,"project_id":mr["project_id"],"iid":mr["iid"],"state":state(mr)?});
                let start = out.len();
                if mr["user_notes_count"] != 0 {
                    self.notes(&endpoint, activity, &target, &title, url, out)?;
                }
                if window.contains(at) && out[start..].iter().all(|d| d.at < at) {
                    emit(
                        out,
                        Delivery {
                            key: format!("{endpoint}/{}", s(mr, "updated_at")),
                            at,
                            title,
                            body: format!(
                                "{} · @{}\n{}",
                                s(mr, "state"),
                                s(&mr["author"], "username"),
                                s(mr, "description")
                            ),
                            url: url.into(),
                            target,
                            urgent: scope == "@review",
                            ..Default::default()
                        },
                    )?;
                }
                if scope == "@review" {
                    for d in &mut out[start..] {
                        d.urgent = true;
                    }
                }
            }
            if !more(&reply)? {
                return Ok(());
            }
        }
        Err(PARTIAL.into())
    }

    fn notes(
        &self,
        endpoint: &str,
        window: Window,
        target: &Value,
        title: &str,
        url: &str,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        for page in 1..=5 {
            let reply = self.get(
                &format!("{endpoint}/notes?page={page}"),
                &[
                    ("order_by", "updated_at"),
                    ("sort", "desc"),
                    ("per_page", "100"),
                ],
            )?;
            for note in rows(&reply.data)? {
                let at = timestamp(s(note, "updated_at"))?;
                if at < window.from {
                    return Ok(());
                }
                if at >= window.to || note["system"] == true {
                    continue;
                }
                let n = num(note, "id")?;
                let mut target = target.clone();
                target["note"] = json!({"id":n,"updated_at":note["updated_at"]});
                target["own"] = json!(num(&note["author"], "id").as_ref() == Ok(&self.user));
                emit(
                    out,
                    Delivery {
                        key: format!("{endpoint}/notes/{n}/{}", s(note, "updated_at")),
                        title: title.into(),
                        url: format!("{url}#note_{n}"),
                        at,
                        target,
                        body: format!("@{} · {}", s(&note["author"], "username"), s(note, "body")),
                        ..Default::default()
                    },
                )?;
            }
            if !more(&reply)? {
                return Ok(());
            }
        }
        Err(PARTIAL.into())
    }

    pub(super) fn gitlab_read(&self, e: &Delivery, a: &Action) -> Result<Value, String> {
        let endpoint = path(&e.target)?;
        let reply = match a.kind.as_str() {
            "thread" => self.get(&format!("{endpoint}/discussions"), &[("per_page", "50")]),
            "pipeline" => self.get(&format!("{endpoint}/pipelines"), &[("per_page", "10")]),
            "change.diff" => self.get(&format!("{endpoint}/diffs"), &[("per_page", "20")]),
            "search" => self.get(
                "merge_requests",
                &[("scope", "all"), ("search", &a.body), ("per_page", "10")],
            ),
            _ => self.get(&endpoint, &[]),
        }?;
        Ok(reply.data)
    }
    pub(super) fn gitlab_action(&self, e: &Delivery, a: &Action) -> Write {
        let endpoint = path(&e.target)?;
        let current = self.get(&endpoint, &[])?.data;
        fresh(e, state(&current)?)?;
        if let Some(note) = e.target.get("note") {
            let id = num(note, "id")?;
            let latest = self.get(&format!("{endpoint}/notes/{id}"), &[])?.data;
            if num(&latest, "id")? != id || latest["updated_at"] != note["updated_at"] {
                return Err(outdated(
                    "GitLab comment changed. Scan again and review a new proposal",
                ));
            }
        }
        match a.kind.as_str() {
            "change.comment" => Ok((
                Method::POST,
                format!("{endpoint}/notes"),
                json!({"body":a.body}),
            )),
            "change.approve"
                if current["state"] == "opened" && matches!(a.body.as_str(), "approve" | "") =>
            {
                Ok((
                    Method::POST,
                    format!("{endpoint}/approve"),
                    json!({"sha":current["sha"]}),
                ))
            }
            _ => Err("To approve an open MR use 'approve' as the entire draft".into()),
        }
    }
}

fn more(reply: &Reply) -> Result<bool, String> {
    match reply.headers.get("x-next-page") {
        Some(v) => Ok(!v.is_empty()),
        None => Ok(rows(&reply.data)?.len() == 100),
    }
}
