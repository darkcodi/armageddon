use super::*;

// Support a deliberately small subset of SPL. Reject brackets, escaping and
// macros even inside quoted strings so a second command cannot be hidden.
fn query(spl: &str) -> Result<String, String> {
    let spl = spl.trim();
    let unsupported = "Use simple read-only SPL without macros, subsearches or time overrides";
    if spl.is_empty()
        || spl.len() > 4096
        || spl.contains(['[', ']', '`', '\'', '\\', ';'])
        || spl.chars().any(char::is_control)
    {
        return Err(unsupported.into());
    }
    let lower = spl.to_ascii_lowercase();
    for token in lower.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if token.ends_with("ago")
            || matches!(
                token,
                "earliest"
                    | "latest"
                    | "_index_earliest"
                    | "_index_latest"
                    | "starttime"
                    | "endtime"
                    | "starttimeu"
                    | "endtimeu"
            )
        {
            return Err(unsupported.into());
        }
    }
    let mut commands = lower.split('|');
    let first = commands.next().unwrap_or_default();
    if first.trim().is_empty() || !first.matches('"').count().is_multiple_of(2) {
        return Err(unsupported.into());
    }
    for command in commands {
        let name = command.split_whitespace().next().ok_or(unsupported)?;
        if !command.matches('"').count().is_multiple_of(2)
            || !matches!(
                name,
                "search"
                    | "where"
                    | "fields"
                    | "sort"
                    | "table"
                    | "stats"
                    | "timechart"
                    | "chart"
                    | "head"
                    | "tail"
                    | "dedup"
                    | "rename"
                    | "top"
                    | "rare"
                    | "bin"
                    | "eval"
            )
        {
            return Err(unsupported.into());
        }
    }
    Ok(if first.starts_with("search ") {
        spl.to_string()
    } else {
        format!("search {spl}")
    })
}

fn watch(scope: &str) -> Result<(&str, &str), String> {
    scope
        .split_once('=')
        .filter(|(name, _)| simple(name.trim()))
        .ok_or_else(|| "Use name=SPL for each watch".into())
}

impl Api<'_> {
    fn logs(&self, spl: &str, start: Time, end: Time, count: usize) -> Result<Value, String> {
        let search = query(spl)?;
        let mut form = vec![
            ("search", search),
            ("earliest_time", start.to_string()),
            ("latest_time", end.to_string()),
            ("count", count.to_string()),
            ("exec_mode", "oneshot".into()),
            ("output_mode", "json".into()),
        ];
        for f in ["*", "_time", "_raw", "_bkt", "_cd"] {
            form.push(("f", f.into()));
        }
        let request = self
            .request(Method::POST, "services/search/jobs")
            .form(&form);
        let mut data = self.http.send(request)?.data;
        if data["messages"].as_array().is_some_and(|messages| {
            messages
                .iter()
                .any(|m| matches!(s(m, "type"), "WARN" | "ERROR" | "FATAL"))
        }) {
            return Err("Splunk reported incomplete or failed search results".into());
        }
        rows(&data["results"])?;
        Ok(data["results"].take())
    }

    pub(super) fn splunk_scan(
        &self,
        scope: &str,
        window: Window,
        out: &mut Vec<Delivery>,
    ) -> Result<(), String> {
        let (name, spl) = watch(scope)?;
        let results = self.logs(spl, window.from, window.to, 501)?;
        let records = rows(&results)?;
        for line in records.iter().take(500) {
            let at = timestamp(s(line, "_time")).map_err(
                |_| "Watches require log lines with _time. Use a table read for aggregates",
            )?;
            if !window.contains(at) {
                continue;
            }
            let bucket = id(line, "_bkt")?;
            let offset = id(line, "_cd")?;
            let object = format!("{bucket}/{offset}");
            emit(
                out,
                Delivery {
                    key: format!("{scope}/{object}"),
                    at,
                    target: json!({"object":object, "host":line["host"], "index":line["index"],
                        "source":line["source"], "sourcetype":line["sourcetype"]}),
                    title: format!("{name} · {}", s(line, "host")),
                    body: s(line, "_raw").into(),
                    ..Default::default()
                },
            )?;
        }
        if records.len() > 500 {
            return Err(PARTIAL.into());
        }
        Ok(())
    }

    pub(super) fn splunk_read(&self, e: &Delivery, a: &Action) -> Result<Value, String> {
        match a.kind.as_str() {
            "object" => Ok(json!({"record":e.body,"watch":e.scope,"time":e.at})),
            "thread" => self.logs(watch(&e.scope)?.1, e.at - 30, e.at + 31, 30),
            _ => self.logs(&a.body, e.at - 300, e.at + 301, 50),
        }
    }
}
