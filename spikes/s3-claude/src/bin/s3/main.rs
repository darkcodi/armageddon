//! The S3 checks. `s3 <check>... | all [--run NAME]`. Each check runs claude in
//! a fresh folder under `$TMPDIR/s3/<run>/<check>/work`, keeps both directions
//! of the wire next to it, and prints PASS or FAIL with its evidence.

mod more;

use s3_claude::*;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MIN: Duration = Duration::from_secs(60);

struct Ctx {
    run: PathBuf,
    bins: PathBuf,
}

/// One check's folders: `work` is claude's cwd, `out` keeps the evidence.
struct Dirs {
    work: PathBuf,
    out: PathBuf,
}

impl Ctx {
    fn dirs(&self, name: &str) -> Res<Dirs> {
        let out = self.run.join(name);
        let work = out.join("work");
        fs::create_dir_all(&work)?;
        Ok(Dirs { work, out })
    }

    fn mcp_config(&self, out: &Path) -> Res<PathBuf> {
        let cfg = json!({"mcpServers": {"s3": {
            "type": "stdio",
            "command": self.bins.join("s3-mcp"),
            "args": [],
            "env": {"S3_LOG": out.join("mcp.log"), "S3_WIRE_LOG": out.join("mcp-wire.log")}
        }}});
        fs::create_dir_all(out)?;
        let path = out.join("mcp.json");
        fs::write(&path, serde_json::to_string_pretty(&cfg)?)?;
        Ok(path)
    }
}

/// The flags a role runs with, as plan §3.5 has them, before S3's findings.
struct Role {
    tools: &'static str,
    mcp: bool,
    settings: Value,
    extra: Vec<String>,
    budget: &'static str,
}

impl Role {
    fn new(tools: &'static str) -> Self {
        Role {
            tools,
            mcp: true,
            settings: json!({}),
            extra: vec![],
            budget: "0.50",
        }
    }

    fn args(&self, ctx: &Ctx, d: &Dirs) -> Res<Vec<String>> {
        let mut settings = json!({"autoMemoryEnabled": false});
        if let (Some(base), Some(add)) = (settings.as_object_mut(), self.settings.as_object()) {
            for (k, v) in add {
                base.insert(k.clone(), v.clone());
            }
        }
        let mut a: Vec<String> = vec![
            "--restricted".into(),
            "--strict-mcp-config".into(),
            "--tools".into(),
            self.tools.into(),
            "--settings".into(),
            settings.to_string(),
            "--permission-prompts".into(),
            "host".into(),
            "--permission-prompt-tool".into(),
            "stdio".into(),
            "--model".into(),
            "haiku".into(),
            "--max-budget-usd".into(),
            self.budget.into(),
            "--debug-file".into(),
            d.out.join("debug.log").display().to_string(),
        ];
        if self.mcp {
            a.push("--mcp-config".into());
            a.push(ctx.mcp_config(&d.out)?.display().to_string());
        }
        a.extend(self.extra.iter().cloned());
        Ok(a)
    }
}

struct Report {
    name: String,
    lines: Vec<String>,
    ok: bool,
}

impl Report {
    fn new(name: &str) -> Self {
        Report {
            name: name.into(),
            lines: vec![],
            ok: true,
        }
    }
    fn note(&mut self, s: impl Into<String>) {
        self.lines.push(s.into());
    }
    fn expect(&mut self, cond: bool, what: impl Into<String>) {
        let what = what.into();
        self.lines
            .push(format!("{} {what}", if cond { "ok  " } else { "FAIL" }));
        self.ok &= cond;
    }
}

fn short(v: &Value, n: usize) -> String {
    let s = v.to_string();
    s.chars().take(n).collect()
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

fn result_usage(r: &mut Report, res: &Value) {
    r.note(format!(
        "result: subtype={} is_error={} cost_usd={} turns={} usage={} modelUsage={}",
        res["subtype"],
        res["is_error"],
        res["total_cost_usd"],
        res["num_turns"],
        short(&res["usage"], 400),
        short(&res["modelUsage"], 400)
    ));
}

// ---- 1. Our MCP tool ----------------------------------------------------------

fn check_mcp(ctx: &Ctx) -> Res<Report> {
    let mut r = Report::new("mcp");
    let d = ctx.dirs("mcp")?;
    let mut role = Role::new("");
    role.settings = json!({"permissions": {"allow": ["mcp__s3__note"]}});
    let mut c = Claude::spawn(&d.work, &role.args(ctx, &d)?, &clean_env(false), &d.out)?;
    c.user("Call the note tool once with the text \"s3-mcp-canary\", then reply DONE.")?;
    let res = c.result(3 * MIN)?;
    let init = c.init().cloned().unwrap_or(Value::Null);
    r.note(format!(
        "init.tools={} init.mcp_servers={}",
        init["tools"], init["mcp_servers"]
    ));
    let uses = c.tool_uses();
    r.expect(
        uses.iter().any(|u| u["name"] == "mcp__s3__note"),
        format!("model called mcp__s3__note: {}", short(&json!(uses), 300)),
    );
    r.expect(
        read(&d.out.join("mcp.log")).contains("s3-mcp-canary"),
        "our server logged the call",
    );
    r.expect(
        c.tool_results()
            .iter()
            .any(|t| t.to_string().contains("note saved")),
        "the tool_result came back to the model",
    );
    r.expect(
        c.permission_requests.is_empty(),
        "no prompt for a tool allowed in --settings",
    );
    result_usage(&mut r, &res);
    c.finish(MIN)?;
    Ok(r)
}

// ---- 2. Permission prompts answered by our host ------------------------------

fn check_permission(ctx: &Ctx) -> Res<Report> {
    let mut r = Report::new("permission");
    let d = ctx.dirs("permission")?;
    let mut role = Role::new("");
    role.settings = json!({"permissions": {"allow": ["mcp__s3__note"]}});
    let mut c = Claude::spawn(&d.work, &role.args(ctx, &d)?, &clean_env(false), &d.out)?;
    let mut n = 0;
    c.on_permission = Box::new(move |req| {
        n += 1;
        if n == 1 {
            json!({"behavior": "allow", "updatedInput": req["input"]})
        } else {
            json!({"behavior": "deny", "message": "The person said no: s3-deny-canary."})
        }
    });
    c.user(
        "Call write_note with the text \"first\". Then call write_note again with the text \"second\". \
         Then tell me exactly what each call returned.",
    )?;
    let res = c.result(3 * MIN)?;
    let reqs = c.permission_requests.clone();
    for q in &reqs {
        r.note(format!("can_use_tool request: {}", short(q, 900)));
    }
    r.expect(
        reqs.len() >= 2,
        format!("host got {} can_use_tool requests", reqs.len()),
    );
    r.expect(
        reqs.iter()
            .all(|q| q["request"]["tool_name"] == "mcp__s3__write_note"),
        "each names mcp__s3__write_note",
    );
    let log = read(&d.out.join("mcp.log"));
    r.expect(
        log.contains("first") && !log.contains("second"),
        "allowed call ran, denied call didn't",
    );
    let results = c.tool_results();
    r.note(format!("tool_results: {}", short(&json!(results), 700)));
    r.expect(
        results
            .iter()
            .any(|t| t.to_string().contains("s3-deny-canary")),
        "the model was given our deny message",
    );
    result_usage(&mut r, &res);
    r.note(format!(
        "result.permission_denials={}",
        short(&res["permission_denials"], 400)
    ));
    c.finish(MIN)?;
    Ok(r)
}

// ---- 7. Exactly the tools --tools names ---------------------------------------

fn check_tools(ctx: &Ctx) -> Res<Report> {
    let mut r = Report::new("tools");
    for (i, set) in ["", "Read,Grep,Glob", "Read,Grep,Glob,Edit,Write,Bash"]
        .iter()
        .enumerate()
    {
        let d = ctx.dirs(&format!("tools-{i}"))?;
        let role = Role::new(set);
        let mut c = Claude::spawn(&d.work, &role.args(ctx, &d)?, &clean_env(false), &d.out)?;
        c.user("List the names of every tool you can call, one per line, and nothing else.")?;
        let res = c.result(3 * MIN)?;
        let init = c.init().cloned().unwrap_or(Value::Null);
        let tools: Vec<String> = init["tools"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let builtin: Vec<&String> = tools.iter().filter(|t| !t.starts_with("mcp__")).collect();
        let want: Vec<&str> = set.split(',').filter(|s| !s.is_empty()).collect();
        r.note(format!("--tools {set:?}: init.tools={tools:?}"));
        r.expect(
            builtin.len() == want.len() && want.iter().all(|w| builtin.iter().any(|b| b == w)),
            format!("--tools {set:?}: built-ins are exactly {want:?}"),
        );
        r.expect(
            tools
                .iter()
                .filter(|t| t.starts_with("mcp__"))
                .all(|t| t.starts_with("mcp__s3__")),
            "MCP tools are only ours",
        );
        r.note(format!("  mcp_servers={}", init["mcp_servers"]));
        r.note(format!("  plugins={}", short(&init["plugins"], 600)));
        r.note(format!("  skills={}", short(&init["skills"], 600)));
        r.note(format!("  agents={}", init["agents"]));
        r.note(format!("  model says: {}", c.text().replace('\n', " | ")));
        result_usage(&mut r, &res);
        c.finish(MIN)?;
    }
    Ok(r)
}

// ---- runner --------------------------------------------------------------------

type CheckFn = fn(&Ctx) -> Res<Report>;

fn checks() -> Vec<(&'static str, CheckFn)> {
    vec![
        ("mcp", check_mcp),
        ("permission", check_permission),
        ("schema", more::check_schema),
        ("interrupt", more::check_interrupt),
        ("resume", more::check_resume),
        ("budget", more::check_budget),
        ("tools", check_tools),
        ("memory", more::check_memory),
        ("sandbox", more::check_sandbox),
        ("instructions", more::check_instructions),
        ("hooks", more::check_hooks),
        ("confine", more::check_confine),
    ]
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut run = format!("r{}", now_ms());
    if let Some(i) = args.iter().position(|a| a == "--run") {
        if let Some(name) = args.get(i + 1).cloned() {
            run = name;
        }
        args.drain(i..(i + 2).min(args.len()));
    }
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/tmp".into());
    let ctx = match bin_dir() {
        Ok(bins) => Ctx {
            run: PathBuf::from(tmp).join("s3").join(&run),
            bins,
        },
        Err(e) => {
            eprintln!("{e}");
            return;
        }
    };
    let all = checks();
    let wanted: Vec<&str> = if args.iter().any(|a| a == "all") || args.is_empty() {
        all.iter().map(|(n, _)| *n).collect()
    } else {
        args.iter().map(String::as_str).collect()
    };
    println!("run folder: {}", ctx.run.display());
    let mut summary = vec![];
    for name in wanted {
        let Some((_, f)) = all.iter().find(|(n, _)| *n == name) else {
            println!("no check {name}");
            continue;
        };
        let report = f(&ctx).unwrap_or_else(|e| {
            let mut r = Report::new(name);
            r.expect(false, format!("error: {e}"));
            r
        });
        let text = format!(
            "== {} {}\n{}\n",
            if report.ok { "PASS" } else { "FAIL" },
            report.name,
            report.lines.join("\n")
        );
        println!("{text}");
        let _ = fs::create_dir_all(ctx.run.join(name));
        let _ = fs::write(ctx.run.join(name).join("report.txt"), &text);
        summary.push(format!(
            "{} {}",
            if report.ok { "PASS" } else { "FAIL" },
            report.name
        ));
    }
    println!("{}", summary.join("\n"));
}
