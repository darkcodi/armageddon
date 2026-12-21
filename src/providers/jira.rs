use super::*;

const FIELDS: &str = "summary,status,assignee,updated,description";
fn state(v: &Value) -> Result<Value, String> {
    Ok(
        json!({"key":id(v,"key")?, "id":num(v,"id")?, "updated":id(&v["fields"],"updated")?,"status":v["fields"]["status"]["id"],"assignee":v["fields"]["assignee"]["accountId"]}),
    )
}

fn plain(value: &Value) -> String {
    match &value["content"] {
        Value::Array(parts) => parts.iter().map(plain).collect::<Vec<_>>().join(" "),
        _ => s(value, "text").into(),
    }
}

impl Api<'_> {
    pub(super) fn jira_scan(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        let filter = match scope {
            "@assigned" => "assignee = currentUser()".into(),
            "@watching" => "watcher = currentUser()".into(),
            key if simple(key) => format!("project = \"{key}\""),
            _ => return Err("Invalid Jira project key".into()),
        };
        // A later edit can move the parent issue beyond earlier windows.
        let activity = self.c.watches[scope].activity_window(window);
        // Absolute JQL dates are evaluated in the account's time zone.
        // Round outwards and filter the exact second locally.
        let clock = now();
        let from = (clock - window.from).max(0) / 60 + 2;
        let to = (clock - window.to).max(0) / 60 - 1;
        let mut jql = format!("{filter} AND updated >= \"-{from}m\"");
        if to > 0 {
            jql.push_str(&format!(" AND updated < \"-{to}m\""));
        }
        jql.push_str(" ORDER BY created ASC");
        let mut cursor = String::new();
        for _ in 0..5 {
            let mut query = vec![
                ("jql", jql.as_str()),
                (
                    "fields",
                    "summary,status,assignee,updated,description,comment",
                ),
                ("expand", "changelog"),
                ("maxResults", "100"),
            ];
            if !cursor.is_empty() {
                query.push(("nextPageToken", &cursor));
            }
            let data = self.get("search/jql", &query)?.data;
            for issue in rows(&data["issues"])? {
                let f = &issue["fields"];
                let at = timestamp(s(f, "updated"))?;
                if at < window.from {
                    continue;
                }
                let number = num(issue, "id")?;
                let key = id(issue, "key")?;
                if !simple(&key) {
                    return Err(INVALID.into());
                }
                let event = Delivery {
                    key: format!("issue/{number}/{}", s(f, "updated")),
                    title: format!("{key} · {}", s(f, "summary")),
                    body: format!(
                        "{} · {}\n{}",
                        s(&f["status"], "name"),
                        s(&f["assignee"], "displayName"),
                        plain(&f["description"])
                    ),
                    at,
                    urgent: scope == "@assigned",
                    target: json!({"object":number,"state":state(issue)?}),
                    url: format!("{}/browse/{key}", self.c.address.trim_end_matches('/')),
                    ..Default::default()
                };
                let mut seen_latest = false;
                let mut add = |item: &Value,
                               time: &str,
                               kind: &str,
                               body: String,
                               author: &Value|
                 -> Result<(), String> {
                    let changed = timestamp(s(item, time))?;
                    if !activity.contains(changed) {
                        return Ok(());
                    }
                    let mut target = event.target.clone();
                    target["own"] = json!(s(author, "accountId") == self.user);
                    seen_latest |= changed == at;
                    emit(
                        out,
                        Delivery {
                            key: format!(
                                "issue/{number}/{kind}/{}/{}",
                                num(item, "id")?,
                                s(item, time)
                            ),
                            target,
                            at: changed,
                            body: format!("{} · {body}", s(author, "displayName")),
                            ..event.clone()
                        },
                    )?;
                    Ok(())
                };
                for item in f["comment"]["comments"].as_array().into_iter().flatten() {
                    add(
                        item,
                        "updated",
                        "comment",
                        plain(&item["body"]),
                        &item["updateAuthor"],
                    )?;
                }
                for item in issue["changelog"]["histories"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let changes = rows(&item["items"])?
                        .iter()
                        .map(|v| {
                            format!(
                                "{}: {} → {}",
                                s(v, "field"),
                                s(v, "fromString"),
                                s(v, "toString")
                            )
                        })
                        .collect::<Vec<_>>();
                    add(
                        item,
                        "created",
                        "history",
                        changes.join("\n"),
                        &item["author"],
                    )?;
                }
                if at < window.to && !seen_latest {
                    emit(out, event)?;
                }
            }
            cursor = s(&data, "nextPageToken").into();
            if data["isLast"] == true || (data["isLast"] != false && cursor.is_empty()) {
                return Ok(());
            }
            if cursor.is_empty() {
                return Err(INVALID.into());
            }
        }
        Err(PARTIAL.into())
    }

    pub(super) fn jira_read(&self, e: &Delivery, a: &Action) -> Result<Value, String> {
        let path = format!("issue/{}", num(&e.target, "object")?);
        match a.kind.as_str() {
            "thread" => Ok(json!({
                "comments":self.get(&format!("{path}/comment"),&[("orderBy","-created"),("maxResults","20")])?.data["comments"],
                "history":self.get(&format!("{path}/changelog"),&[("maxResults","20")])?.data["values"]
            })),
            "search" => {
                let text = a.body.replace('\\', "\\\\").replace('"', "\\\"");
                Ok(self
                    .get(
                        "search/jql",
                        &[
                            ("jql", &format!("text ~ \"{text}\"")),
                            ("fields", FIELDS),
                            ("maxResults", "10"),
                        ],
                    )?
                    .data)
            }
            _ => Ok(
                json!({"issue":self.get(&path,&[("fields",FIELDS)])?.data, "transitions":self.get(&format!("{path}/transitions"),&[])?.data["transitions"]}),
            ),
        }
    }

    pub(super) fn jira_action(&self, e: &Delivery, a: &Action) -> Write {
        let path = format!("issue/{}", num(&e.target, "object")?);
        let current = self.get(&path, &[("fields", FIELDS)])?.data;
        fresh(e, state(&current)?)?;
        match a.kind.as_str() {
            "ticket.comment" => {
                let paragraphs: Vec<_> = a
                    .body
                    .split('\n')
                    .map(|line| {
                        if line.is_empty() {
                            json!({"type":"paragraph","content":[]})
                        } else {
                            json!({"type":"paragraph","content":[{"type":"text","text":line}]})
                        }
                    })
                    .collect();
                Ok((
                    Method::POST,
                    format!("{path}/comment"),
                    json!({"body":{"version":1,"type":"doc","content":paragraphs}}),
                ))
            }
            "ticket.transition" if a.body.bytes().all(|c| c.is_ascii_digit()) => Ok((
                Method::POST,
                format!("{path}/transitions"),
                json!({"transition":{"id":a.body}}),
            )),
            "ticket.assign" => Ok((
                Method::PUT,
                format!("{path}/assignee"),
                json!({"accountId":a.body}),
            )),
            _ => Err("Enter a numeric Jira transition ID".into()),
        }
    }
}
