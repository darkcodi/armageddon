//! mockgen: assembles the Armageddon HTML/CSS mock and exports its PNG frames.
//!
//! Zero dependencies, so it builds with plain `rustc`:
//!
//! ```sh
//! rustc -O --edition 2021 docs/design/mock/mockgen.rs -o target/mockgen
//! target/mockgen build              # src/pages/*.html -> out/<page>.<theme>.html + out/index.html
//! target/mockgen render             # build, then png/<page>.<theme>.png at 2x (headless Firefox)
//! target/mockgen render inbox bridge  # only pages whose id contains one of the words
//! target/mockgen tokens             # ../tokens/*.json from the variables in src/app.css
//! target/mockgen frames             # the frame index at the end of ../DESIGN.md
//! target/mockgen serve [port]       # build, then serve the clickable mock on http://127.0.0.1:8090/
//! ```
//!
//! Environment: `MOCK_DIR` (default: the folder of this file), `FIREFOX` (default `firefox`),
//! `JOBS` (parallel renders, default 6), `LUCIDE_DIR` (optional: a `lucide-static/icons`
//! folder; icons used by pages but missing from `vendor/lucide` are copied from it).
//!
//! A page is `src/pages/<id>.html`: a header comment of `key: value` lines, then sections
//! introduced by `<!-- @name -->` (`main`, `ask`, `overlay`, `style`, …). Keys:
//! `title`, `group`, `size` (`1440x900`), `themes` (`dark light`), `shell` (`app` or `bare`),
//! `attrs` (attributes for the window element), `from` (take missing sections from another page).
//! In the app shell, `{{name}}` is replaced by the section or key of that name.
//!
//! Macros, expanded everywhere: `@i(name extra-class…)` a Lucide or custom icon,
//! `@src(name extra…)` a source badge, `@av(handle extra…)` a person's avatar.
//! The badge and avatar colours use the hashing rule the app should use (see DESIGN.md).
//!
//! Clickable mock: `data-go="<frame id>"` on any element links it to that frame, in the same
//! theme. A button gets `formaction` (plain HTML, no script), a link gets `href`, anything else
//! gets a link stretched over it. Only `out/<frame>.<theme>.html` is linked and gets the viewer
//! bar (`src/live.css`); the `*.x2.html` files the PNGs are taken from are left as they are.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;

// The monograms and identity colours, shared with the app's agreement test (crates/app).
mod identity;
use identity::{person, person_colour, source_colour, source_names};

struct Page {
    id: String,
    meta: BTreeMap<String, String>,
    sections: BTreeMap<String, String>,
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("build");
    let filters: Vec<String> = args.iter().skip(1).cloned().collect();
    let dir = env::var("MOCK_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(file!()).parent().unwrap().to_path_buf());
    let dir = fs::canonicalize(&dir).expect("mock dir");

    let pages = load_pages(&dir);
    match cmd {
        "list" => {
            for p in &pages {
                println!("{:28} {:10} {}", p.id, meta(p, "size", "1440x900"), meta(p, "title", ""));
            }
        }
        "build" => {
            build(&dir, &pages, &filters);
        }
        "tokens" => {
            tokens::write(&dir);
        }
        "frames" => {
            write_frames(&dir, &pages);
        }
        "serve" => {
            let port: u16 = filters.first().and_then(|p| p.parse().ok()).unwrap_or(8090);
            build(&dir, &pages, &[]);
            serve(&dir, port);
        }
        "render" => {
            let jobs = build(&dir, &pages, &filters);
            render(&dir, jobs);
            write_index(&dir, &pages);
        }
        _ => {
            eprintln!("usage: mockgen [build|render|list|tokens|frames|serve] [filter…|port]");
            std::process::exit(2);
        }
    }
}

/// Rewrites the frame tables after `<!-- frames -->` in ../DESIGN.md: every line that isn't a
/// table row or the totals line — the intro, and the prose between the tables — is kept where it
/// stood, so a run takes nothing the tables don't say.
fn write_frames(dir: &Path, pages: &[Page]) {
    let doc = dir.join("../DESIGN.md");
    let text = fs::read_to_string(&doc).expect("DESIGN.md");
    let marker = "<!-- frames -->";
    let head = &text[..text.find(marker).expect("frames marker") + marker.len()];
    let out = format!("{head}{}", frame_index(pages, &text[head.len()..]));
    fs::write(&doc, out).unwrap();
    eprintln!("wrote the frame index ({} frames)", pages.len());
}

/// The index to write after the marker, over the old index's `tail`: the groups' tables and
/// the totals line are regenerated, and each group keeps whatever followed its table.
fn frame_index(pages: &[Page], tail: &str) -> String {
    // The totals line is regenerated, never kept.
    let totals = |line: &str| {
        line.starts_with(|c: char| c.is_ascii_digit()) && line.contains(" frames, ") && line.ends_with(" PNGs.")
    };
    // The old index, tables and totals dropped: the intro before the first group, then each
    // group's prose (whatever follows its last row, blanks and all).
    let mut intro: Vec<&str> = Vec::new();
    let mut kept: Vec<(&str, Vec<&str>)> = Vec::new();
    for line in tail.lines() {
        if let Some(name) = line.strip_prefix("### ") {
            kept.push((name, Vec::new()));
        } else if line.starts_with('|') || totals(line) {
            // A row (or the totals): regenerated. Prose follows the last row of a table, so a
            // row clears what a stray blank or line before the table may have gathered.
            if let Some((_, after)) = kept.last_mut() {
                after.clear();
            }
        } else if let Some((_, after)) = kept.last_mut() {
            after.push(line);
        } else {
            intro.push(line);
        }
    }
    let intro = if intro.iter().any(|l| !l.trim().is_empty()) {
        intro
    } else {
        // A first run, with nothing to keep: the standard intro. Two empty lines lead it, as
        // one kept from a file: the marker's own line ending, then the blank under it.
        vec![
            "",
            "",
            "Each frame is `mock/png/<frame>.dark.png` and `mock/png/<frame>.light.png`, at 2×.",
            "",
        ]
    };

    let mut groups: BTreeMap<String, Vec<&Page>> = BTreeMap::new();
    for p in pages {
        groups.entry(meta(p, "group", "Other").to_string()).or_default().push(p);
    }
    for ps in groups.values_mut() {
        ps.sort_by(|a, b| a.id.cmp(&b.id));
    }
    let mut lines: Vec<String> = Vec::new();
    lines.extend(intro.iter().map(|l| l.to_string()));
    let mut total = 0;
    for (g, ps) in &groups {
        let name = g.trim_start_matches(|c: char| c.is_ascii_digit()).trim();
        lines.push(format!("### {name}"));
        lines.push(String::new());
        lines.push("| Frame | Size | What it shows |".into());
        lines.push("| --- | --- | --- |".into());
        for p in ps {
            let themes = meta(p, "themes", "dark light").split_whitespace().count();
            total += themes;
            let size = meta(p, "size", "1440x900").replace('x', "×");
            let png = meta(p, "themes", "dark light").split_whitespace().next().unwrap_or("dark").to_string();
            lines.push(format!(
                "| [`{}`](mock/png/{}.{}.png) | {} | {} |",
                p.id, p.id, png, size, meta(p, "title", "").replace('|', "\\|")
            ));
        }
        if let Some((_, after)) = kept.iter().find(|(old, _)| *old == name) {
            lines.extend(after.iter().map(|l| l.to_string()));
        }
    }
    lines.push(String::new());
    lines.push(format!("{} frames, {} PNGs.", pages.len(), total));
    let mut out = String::new();
    for line in lines {
        out.push_str(&line);
        out.push('\n');
    }
    out
}

fn meta<'a>(p: &'a Page, k: &str, d: &'a str) -> &'a str {
    p.meta.get(k).map(String::as_str).unwrap_or(d)
}

fn load_pages(dir: &Path) -> Vec<Page> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir.join("src/pages"))
        .expect("src/pages")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().map_or(false, |e| e == "html"))
        .collect();
    files.sort();
    files.iter().map(|f| parse_page(f)).collect()
}

fn parse_page(path: &Path) -> Page {
    let id = path.file_stem().unwrap().to_string_lossy().to_string();
    let text = fs::read_to_string(path).expect("read page");
    let mut meta = BTreeMap::new();
    let mut rest = text.as_str();
    if let Some(start) = rest.find("<!--") {
        if rest[..start].trim().is_empty() {
            let end = rest[start..].find("-->").expect("header end") + start;
            for line in rest[start + 4..end].lines() {
                if let Some((k, v)) = line.split_once(':') {
                    meta.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
            rest = &rest[end + 3..];
        }
    }
    let mut sections = BTreeMap::new();
    let mut name = String::from("main");
    let mut buf = String::new();
    let mut s = rest;
    while let Some(pos) = s.find("<!-- @") {
        buf.push_str(&s[..pos]);
        let after = &s[pos + 6..];
        let end = after.find("-->").expect("section marker end");
        if !buf.trim().is_empty() {
            sections.insert(name.clone(), std::mem::take(&mut buf));
        }
        buf.clear();
        name = after[..end].trim().to_string();
        s = &after[end + 3..];
    }
    buf.push_str(s);
    if !buf.trim().is_empty() {
        sections.insert(name, buf);
    }
    Page { id, meta, sections }
}

/// Builds every page in every theme. Returns render jobs: (out name, html path, w, h).
fn build(dir: &Path, pages: &[Page], filters: &[String]) -> Vec<(String, PathBuf, u32, u32)> {
    let shell = fs::read_to_string(dir.join("src/shell.html")).expect("src/shell.html");
    // Partials: `src/partials/<name>.html` fill `{{name}}` unless a page gives a section of that name.
    let mut partials: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(rd) = fs::read_dir(dir.join("src/partials")) {
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().map_or(false, |x| x == "html") {
                let name = path.file_stem().unwrap().to_string_lossy().to_string();
                partials.insert(name, fs::read_to_string(&path).unwrap());
            }
        }
    }
    let by_id: BTreeMap<&str, &Page> = pages.iter().map(|p| (p.id.as_str(), p)).collect();
    let order = frame_order(pages);
    let out = dir.join("out");
    fs::create_dir_all(&out).unwrap();
    let mut jobs = Vec::new();
    let mut built = 0;

    for p in pages {
        if !filters.is_empty() && !filters.iter().any(|f| p.id.contains(f.as_str())) {
            continue;
        }
        built += 1;
        // Sections, with fallbacks from `from:` pages.
        let mut sections = BTreeMap::new();
        let mut chain = vec![p];
        let mut cur = p;
        while let Some(f) = cur.meta.get("from") {
            let next = *by_id.get(f.as_str()).unwrap_or_else(|| panic!("{}: from {} not found", p.id, f));
            chain.push(next);
            cur = next;
        }
        for page in chain.iter().rev() {
            for (k, v) in &page.sections {
                if k == "style" {
                    // Styles accumulate along the `from:` chain.
                    let prev: String = sections.get("style").cloned().unwrap_or_default();
                    sections.insert(k.clone(), prev + v);
                } else {
                    sections.insert(k.clone(), v.clone());
                }
            }
        }
        let (w, h) = parse_size(meta(p, "size", "1440x900"));
        let body = if meta(p, "shell", "app") == "app" {
            let mut s = shell.clone();
            // Keys first, then sections (sections win); unknown placeholders become empty.
            let mut vars: BTreeMap<String, String> = partials.clone();
            vars.insert("attrs".into(), String::new());
            vars.insert("count".into(), "8".into());
            vars.insert("focusleft".into(), "1 h 32 min".into());
            vars.insert("askgo".into(), "ask-chat".into());
            vars.insert("closego".into(), "inbox".into());
            for (k, v) in &p.meta {
                vars.insert(k.clone(), v.clone());
            }
            for (k, v) in &sections {
                vars.insert(k.clone(), v.clone());
            }
            for _ in 0..4 {
                let next = substitute(&s, &vars);
                if next == s {
                    break;
                }
                s = next;
            }
            s
        } else {
            // Bare pages (sheets) can still use their own sections and the partials.
            let mut s = sections.get("main").cloned().unwrap_or_default();
            let mut vars: BTreeMap<String, String> = partials.clone();
            for (k, v) in &sections {
                vars.insert(k.clone(), v.clone());
            }
            for _ in 0..4 {
                let next = substitute(&s, &vars);
                if next == s {
                    break;
                }
                s = next;
            }
            s
        };
        let body = expand_macros(&body);
        // Each page carries its own sprite: `<use href="file.svg#id">` is blocked for file:// URLs.
        let mut icons = BTreeSet::new();
        collect_icons(&body, &mut icons);
        let sprite = build_sprite(dir, &icons);
        let body = body;
        let style = sections.get("style").cloned().unwrap_or_default();
        let themes: Vec<String> = meta(p, "themes", "dark light").split_whitespace().map(String::from).collect();
        for theme in &themes {
            for x2 in [false, true] {
                let html = if x2 {
                    document(p, theme, w, h, &style, &body, None)
                } else {
                    let linked = link_up(&body, theme, &by_id, &p.id);
                    let bar = live_bar(p, theme, &themes, &order);
                    document(p, theme, w, h, &style, &linked, Some(bar))
                };
                let html = html.replace("<!--SPRITE-->", &sprite);
                let name = if x2 { format!("{}.{}.x2.html", p.id, theme) } else { format!("{}.{}.html", p.id, theme) };
                let path = out.join(&name);
                fs::write(&path, html).unwrap();
                if x2 {
                    jobs.push((format!("{}.{}", p.id, theme), path, w, h));
                }
            }
        }
    }

    write_index(dir, pages);
    eprintln!("built {built} of {} pages", pages.len());
    jobs
}

fn parse_size(s: &str) -> (u32, u32) {
    let (w, h) = s.split_once('x').expect("size WxH");
    (w.trim().parse().unwrap(), h.trim().parse().unwrap())
}

fn substitute(s: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    let mut rest = s;
    while let Some(pos) = rest.find("{{") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 2..];
        match after.find("}}") {
            Some(end) => {
                let key = after[..end].trim();
                if let Some(v) = vars.get(key) {
                    out.push_str(v);
                }
                rest = &after[end + 2..];
            }
            None => {
                out.push_str("{{");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `live` is the viewer bar for the browsable copy; `None` gives the bare frame the PNG is taken from.
fn document(p: &Page, theme: &str, w: u32, h: u32, style: &str, body: &str, live: Option<String>) -> String {
    let title = meta(p, "title", &p.id);
    let (html_attr, live_css, pre, post) = match &live {
        None => (" style=\"zoom:2\"".to_string(), String::new(), String::new(), String::new()),
        Some(bar) => (
            " class=\"live\"".to_string(),
            "<link rel=\"stylesheet\" href=\"../src/live.css\">\n".to_string(),
            "<input type=\"checkbox\" id=\"hs\" hidden>\n".to_string(),
            format!("\n{bar}\n<form id=\"go\" hidden></form>"),
        ),
    };
    let css: String = meta(p, "css", "")
        .split_whitespace()
        .map(|c| format!("<link rel=\"stylesheet\" href=\"../src/css/{c}.css\">\n"))
        .collect();
    format!(
        "<!doctype html>\n<html lang=\"en\" data-theme=\"{theme}\"{html_attr}>\n<head>\n<meta charset=\"utf-8\">\n\
         <title>{title} · {theme}</title>\n<link rel=\"stylesheet\" href=\"../src/app.css\">\n{css}<style>{style}</style>\n{live_css}</head>\n\
         <body class=\"frame\" style=\"width:{w}px;height:{h}px\">\n{pre}\
         <svg class=\"sprite\" width=\"0\" height=\"0\" aria-hidden=\"true\"><!--SPRITE--></svg>\n{body}{post}\n</body>\n</html>\n"
    )
}

/// Frames in index order: by group, then by id.
fn frame_order(pages: &[Page]) -> Vec<String> {
    let mut v: Vec<(&str, &str)> = pages.iter().map(|p| (meta(p, "group", "Other"), p.id.as_str())).collect();
    v.sort();
    v.into_iter().map(|(_, id)| id.to_string()).collect()
}

/// Turns `data-go="<frame>"` into navigation to `<frame>.<theme>.html`.
fn link_up(body: &str, theme: &str, pages: &BTreeMap<&str, &Page>, from: &str) -> String {
    const KEY: &str = " data-go=\"";
    let mut out = String::with_capacity(body.len() + 4096);
    let mut rest = body;
    while let Some(i) = rest.find(KEY) {
        let start = i + KEY.len();
        let Some(len) = rest[start..].find('"') else { break };
        let id = &rest[start..start + len];
        let attr_end = start + len + 1;
        let tag_start = rest[..i].rfind('<').unwrap_or(0);
        let tag: String = rest[tag_start + 1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if !pages.contains_key(id) {
            eprintln!("warning: {from}: data-go=\"{id}\" is not a frame");
            out.push_str(&rest[..attr_end]);
            rest = &rest[attr_end..];
            continue;
        }
        let target = format!("{id}.{theme}.html");
        out.push_str(&rest[..attr_end]);
        rest = &rest[attr_end..];
        match tag.as_str() {
            "button" => out.push_str(&format!(" form=\"go\" formaction=\"{target}\"")),
            "a" => out.push_str(&format!(" href=\"{target}\"")),
            _ => {
                let Some(gt) = rest.find('>') else { continue };
                out.push_str(&rest[..=gt]);
                out.push_str(&format!("<a class=\"go-hit\" href=\"{target}\" aria-label=\"{id}\"></a>"));
                rest = &rest[gt + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The viewer bar of the browsable copy: frame, theme, previous / next, gallery, hotspots.
fn live_bar(p: &Page, theme: &str, themes: &[String], order: &[String]) -> String {
    let pos = order.iter().position(|id| *id == p.id).unwrap_or(0);
    let prev = &order[(pos + order.len() - 1) % order.len()];
    let next = &order[(pos + 1) % order.len()];
    let mut t = String::new();
    for th in themes {
        let on = if th == theme { " class=\"on\"" } else { "" };
        t.push_str(&format!("<a{on} href=\"{}.{th}.html\">{th}</a>", p.id));
    }
    format!(
        "<nav class=\"livebar\"><a href=\"index.html\">All frames</a><a href=\"inbox.{theme}.html\">Start</a><span class=\"sep\"></span>\
         <a href=\"{prev}.{theme}.html\" title=\"{prev}\">← Prev</a><span class=\"t\">{title} <span class=\"id\">{id} · {n} of {total}</span></span>\
         <a href=\"{next}.{theme}.html\" title=\"{next}\">Next →</a><span class=\"sep\"></span>{t}<span class=\"sep\"></span>\
         <label for=\"hs\">Show clickable areas</label></nav>",
        title = meta(p, "title", &p.id),
        id = p.id,
        n = pos + 1,
        total = order.len(),
    )
}

// ---------------------------------------------------------------------------------------------
// Macros: @i(…), @src(…), @av(…)

fn expand_macros(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    let mut rest = s;
    loop {
        let next = ["@i(", "@src(", "@av("]
            .iter()
            .filter_map(|m| rest.find(m).map(|p| (p, *m)))
            .min_by_key(|(p, _)| *p);
        let Some((pos, m)) = next else { break };
        out.push_str(&rest[..pos]);
        let after = &rest[pos + m.len()..];
        let end = after.find(')').expect("macro close paren");
        let args: Vec<&str> = after[..end].split_whitespace().collect();
        let (name, extra) = (args.first().copied().unwrap_or(""), args[1.min(args.len())..].join(" "));
        match m {
            "@i(" => out.push_str(&format!(
                "<svg class=\"i{}{}\" aria-hidden=\"true\"><use href=\"#i-{}\"/></svg>",
                if extra.is_empty() { "" } else { " " },
                extra,
                name
            )),
            "@src(" => {
                let (display, mono) = source_names(name);
                let idx = source_colour(name);
                out.push_str(&format!(
                    "<span class=\"src id-{idx}{}{extra}\" title=\"{display}\">{mono}</span>",
                    if extra.is_empty() { "" } else { " " }
                ));
            }
            _ => {
                let (full, initials) = person(name);
                let idx = person_colour(name);
                out.push_str(&format!(
                    "<span class=\"av id-{idx}{}{extra}\" title=\"{full}\">{initials}</span>",
                    if extra.is_empty() { "" } else { " " }
                ));
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

// ---------------------------------------------------------------------------------------------
// Icons

fn collect_icons(html: &str, set: &mut BTreeSet<String>) {
    let mut rest = html;
    while let Some(pos) = rest.find("href=\"#i-") {
        let after = &rest[pos + 9..];
        let end = after.find('"').unwrap();
        set.insert(after[..end].to_string());
        rest = &after[end..];
    }
}

fn build_sprite(dir: &Path, icons: &BTreeSet<String>) -> String {
    let lucide_src = env::var("LUCIDE_DIR").ok().map(PathBuf::from);
    let mut out = String::new();
    let mut missing = Vec::new();
    for name in icons {
        let custom = dir.join("src/icons").join(format!("{name}.svg"));
        let vendored = dir.join("vendor/lucide").join(format!("{name}.svg"));
        let path = if custom.exists() {
            custom
        } else {
            if !vendored.exists() {
                if let Some(src) = &lucide_src {
                    let from = src.join(format!("{name}.svg"));
                    if from.exists() {
                        fs::copy(&from, &vendored).unwrap();
                    }
                }
            }
            vendored
        };
        let Ok(svg) = fs::read_to_string(&path) else {
            missing.push(name.clone());
            continue;
        };
        let start = svg.find("<svg").unwrap();
        let open_end = svg[start..].find('>').unwrap() + start + 1;
        let close = svg.rfind("</svg>").unwrap();
        let inner: String = svg[open_end..close].lines().map(str::trim).collect::<Vec<_>>().join("");
        out.push_str(&format!("<symbol id=\"i-{name}\" viewBox=\"0 0 24 24\">{inner}</symbol>"));
    }
    if !missing.is_empty() {
        eprintln!("warning: missing icons: {}", missing.join(", "));
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Index and rendering

fn write_index(dir: &Path, pages: &[Page]) {
    let mut groups: BTreeMap<String, Vec<&Page>> = BTreeMap::new();
    for p in pages {
        groups.entry(meta(p, "group", "Other").to_string()).or_default().push(p);
    }
    let mut html = String::from(
        "<!doctype html><html lang=\"en\" data-theme=\"dark\"><head><meta charset=\"utf-8\"><title>Armageddon · UI mock</title>\
         <link rel=\"stylesheet\" href=\"../src/app.css\"></head><body class=\"gallery\"><header><h1>Armageddon · UI mock</h1>\
         <p>Every frame in dark and light. Click a thumbnail to open the clickable mock at that frame. No JavaScript anywhere.</p>\
         <p class=\"start\"><a href=\"inbox.dark.html\">Start the clickable mock (dark) →</a> <a href=\"inbox.light.html\">light →</a></p></header>",
    );
    for (g, ps) in groups {
        html.push_str(&format!("<section><h2>{}</h2><div class=\"gallery-grid\">", g.trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ')));
        for p in ps {
            let themes: Vec<&str> = meta(p, "themes", "dark light").split_whitespace().collect();
            html.push_str("<figure>");
            let first = format!("{}.{}", p.id, themes[0]);
            if dir.join("png").join(format!("{first}.png")).exists() {
                html.push_str(&format!("<a href=\"{first}.html\"><img src=\"../png/{first}.png\" loading=\"lazy\" alt=\"\"></a>"));
            }
            html.push_str(&format!("<figcaption><b>{}</b> <code>{}</code> ", meta(p, "title", &p.id), p.id));
            for t in &themes {
                html.push_str(&format!("<a href=\"{}.{t}.html\">{t}</a> ", p.id));
                if dir.join("png").join(format!("{}.{t}.png", p.id)).exists() {
                    html.push_str(&format!("<a href=\"../png/{}.{t}.png\">png</a> ", p.id));
                }
            }
            html.push_str("</figcaption></figure>");
        }
        html.push_str("</div></section>");
    }
    html.push_str("</body></html>\n");
    fs::write(dir.join("out/index.html"), html).unwrap();
}

fn render(dir: &Path, jobs: Vec<(String, PathBuf, u32, u32)>) {
    let firefox = env::var("FIREFOX").unwrap_or_else(|_| "firefox".into());
    let n: usize = env::var("JOBS").ok().and_then(|s| s.parse().ok()).unwrap_or(6);
    let png_dir = dir.join("png");
    fs::create_dir_all(&png_dir).unwrap();
    let total = jobs.len();
    let queue = Arc::new(Mutex::new(jobs));
    let failed = Arc::new(Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for worker in 0..n {
        let queue = Arc::clone(&queue);
        let failed = Arc::clone(&failed);
        let firefox = firefox.clone();
        let png_dir = png_dir.clone();
        handles.push(thread::spawn(move || {
            let profile = env::temp_dir().join(format!("mockgen-firefox-{}-{worker}", std::process::id()));
            fs::create_dir_all(&profile).unwrap();
            fs::write(
                profile.join("user.js"),
                "user_pref(\"browser.shell.checkDefaultBrowser\", false);\n\
                 user_pref(\"datareporting.policy.dataSubmissionEnabled\", false);\n\
                 user_pref(\"toolkit.telemetry.reportingpolicy.firstRun\", false);\n\
                 user_pref(\"ui.prefersReducedMotion\", 1);\n",
            )
            .unwrap();
            loop {
                let job = queue.lock().unwrap().pop();
                let Some((name, html, w, h)) = job else { break };
                let png = png_dir.join(format!("{name}.png"));
                let _ = fs::remove_file(&png);
                let status = Command::new(&firefox)
                    .args(["--headless", "--no-remote", "--profile"])
                    .arg(&profile)
                    .arg("--screenshot")
                    .arg(&png)
                    .arg(format!("--window-size={},{}", w * 2, h * 2))
                    .arg(format!("file://{}", html.display()))
                    .output();
                match status {
                    Ok(o) if png.exists() => {
                        let _ = o;
                        eprintln!("  {name}.png");
                    }
                    _ => failed.lock().unwrap().push(name),
                }
            }
            let _ = fs::remove_dir_all(&profile);
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let failed = failed.lock().unwrap();
    eprintln!("rendered {}/{} frames", total - failed.len(), total);
    if !failed.is_empty() {
        eprintln!("failed: {}", failed.join(", "));
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------------------------
// Tokens: src/app.css is the single source; this writes the JSON the app loads.

mod tokens {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    /// The custom properties of the first rule whose selector starts with `selector`.
    fn block(css: &str, selector: &str) -> BTreeMap<String, String> {
        let start = css.find(selector).unwrap_or_else(|| panic!("selector {selector}"));
        let open = css[start..].find('{').unwrap() + start + 1;
        let close = css[open..].find('}').unwrap() + open;
        let mut vars = BTreeMap::new();
        for decl in css[open..close].split(';') {
            let decl = match decl.find("*/") {
                Some(i) if decl.contains("/*") || i > 0 => &decl[i + 2..],
                _ => decl,
            };
            if let Some((k, v)) = decl.trim().split_once(':') {
                let k = k.trim();
                if let Some(name) = k.strip_prefix("--") {
                    vars.insert(name.to_string(), v.trim().to_string());
                }
            }
        }
        vars
    }

    // gpui-component ThemeConfigColors key → CSS variable (or a literal starting with '#').
    const MAP: &[(&str, &str)] = &[
        ("background", "background"), ("foreground", "foreground"), ("border", "border"),
        ("input.border", "input-border"), ("ring", "ring"), ("caret", "foreground"),
        ("selection.background", "selection-background"),
        ("accent.background", "accent-background"), ("accent.foreground", "accent-foreground"),
        ("primary.background", "primary-background"), ("primary.foreground", "primary-foreground"),
        ("primary.hover.background", "primary-hover-background"), ("primary.active.background", "primary-active-background"),
        ("secondary.background", "secondary-background"), ("secondary.foreground", "secondary-foreground"),
        ("secondary.hover.background", "secondary-hover-background"), ("secondary.active.background", "secondary-active-background"),
        ("muted.background", "muted-background"), ("muted.foreground", "muted-foreground"),
        ("danger.background", "danger-background"), ("danger.foreground", "danger-foreground"),
        ("danger.hover.background", "danger-hover-background"), ("danger.active.background", "fail-solid"),
        ("success.background", "success-background"), ("success.foreground", "#ffffff"),
        ("success.hover.background", "good-solid"), ("success.active.background", "good-solid"),
        ("info.background", "info-background"), ("info.foreground", "#ffffff"),
        ("info.hover.background", "work-solid"), ("info.active.background", "work-solid"),
        ("warning.background", "warning-background"), ("warning.foreground", "#ffffff"),
        ("warning.hover.background", "degr-solid"), ("warning.active.background", "degr-solid"),
        ("popover.background", "popover-background"), ("popover.foreground", "foreground"),
        ("sidebar.background", "chrome"), ("sidebar.foreground", "sidebar-foreground"), ("sidebar.border", "border"),
        ("sidebar.accent.background", "sidebar-accent-background"), ("sidebar.accent.foreground", "foreground"),
        ("sidebar.primary.background", "sidebar-active-background"), ("sidebar.primary.foreground", "foreground"),
        ("title_bar.background", "chrome"), ("title_bar.border", "title-bar-border"),
        ("tab.background", "background"), ("tab.foreground", "muted-foreground"),
        ("tab.active.background", "background"), ("tab.active.foreground", "foreground"),
        ("tab_bar.background", "background"), ("tab_bar.segmented.background", "muted-background"),
        ("list.background", "background"), ("list.even.background", "background"), ("list.head.background", "background"),
        ("list.hover.background", "list-hover-background"), ("list.active.background", "list-active-background"),
        ("list.active.border", "list-active-border"), ("list.highlight.foreground", "foreground"),
        ("table.background", "background"), ("table.even.background", "background"),
        ("table.head.background", "background"), ("table.head.foreground", "table-head-foreground"),
        ("table.foot.background", "background"), ("table.foot.foreground", "muted-foreground"),
        ("table.hover.background", "list-hover-background"), ("table.active.background", "list-active-background"),
        ("table.active.border", "list-active-border"), ("table.row.border", "table-row-border"),
        ("chart.1", "chart-1"), ("chart.2", "chart-2"), ("chart.3", "chart-3"), ("chart.4", "chart-4"), ("chart.5", "chart-5"),
        ("chart.grid", "chart-grid"), ("chart.bullish", "good-solid"), ("chart.bearish", "fail-solid"),
        ("scrollbar.background", "#00000000"), ("scrollbar.thumb.background", "scrollbar-thumb"),
        ("scrollbar.thumb.hover.background", "border-strong"),
        ("skeleton.background", "skeleton-background"), ("progress.bar.background", "work-solid"),
        ("link", "link"), ("link.hover", "link-hover"), ("link.active", "link-hover"),
        ("overlay", "overlay"), ("window.border", "border-strong"),
        ("switch.background", "secondary-active-background"), ("switch.thumb.background", "primary-foreground"),
        ("slider.background", "primary-background"), ("slider.thumb.background", "primary-foreground"),
        ("accordion.background", "background"), ("accordion.hover.background", "list-hover-background"),
        ("group_box.background", "surface"), ("group_box.foreground", "foreground"), ("group_box.title.foreground", "muted-foreground"),
        ("description_list.label.background", "muted-background"), ("description_list.label.foreground", "muted-foreground"),
        ("drag.border", "ring"), ("drop_target.background", "selection-background"),
        ("base.blue", "work-solid"), ("base.blue.light", "work-bg"), ("base.green", "good-solid"), ("base.green.light", "good-bg"),
        ("base.red", "fail-solid"), ("base.red.light", "fail-bg"), ("base.yellow", "needs-solid"), ("base.yellow.light", "needs-bg"),
        ("base.magenta", "degr-solid"), ("base.magenta.light", "degr-bg"), ("base.cyan", "chart-2"), ("base.cyan.light", "work-bg"),
        ("terminal.cyan", "terminal-cyan"),
    ];

    const SYNTAX: &[(&str, &str)] = &[
        ("keyword", "syn-keyword"), ("function", "syn-fn"), ("type", "syn-type"), ("string", "syn-string"),
        ("number", "syn-number"), ("comment", "syn-comment"), ("punctuation", "syn-punct"), ("operator", "syn-punct"),
        ("constant", "syn-number"), ("boolean", "syn-number"), ("property", "foreground"), ("variable", "foreground"),
    ];

    const STATES: &[(&str, &str)] = &[
        ("needs_you", "needs"), ("working", "work"), ("good", "good"), ("waiting", "wait"),
        ("degraded", "degr"), ("failed", "fail"), ("quiet", "quiet"),
    ];

    fn val(vars: &BTreeMap<String, String>, key: &str) -> String {
        if key.starts_with('#') {
            return key.to_string();
        }
        let v = vars.get(key).unwrap_or_else(|| panic!("missing --{key}"));
        if v.starts_with('#') { v.to_lowercase() } else { panic!("--{key} is not a hex colour: {v}") }
    }

    fn theme(name: &str, mode: &str, vars: &BTreeMap<String, String>) -> String {
        let mut colors = Vec::new();
        for (k, v) in MAP {
            colors.push(format!("        \"{k}\": \"{}\"", val(vars, v)));
        }
        let mut syntax = Vec::new();
        for (k, v) in SYNTAX {
            let style = if *k == "comment" { ", \"font_style\": \"italic\"" } else { "" };
            syntax.push(format!("          \"{k}\": {{ \"color\": \"{}\"{style} }}", val(vars, v)));
        }
        format!(
            "    {{\n      \"name\": \"{name}\",\n      \"mode\": \"{mode}\",\n      \"font.family\": \"Inter\",\n      \"font.size\": 13,\n\
             \x20     \"mono_font.family\": \"JetBrains Mono\",\n      \"mono_font.size\": 12,\n      \"radius\": 8,\n      \"radius.lg\": 12,\n\
             \x20     \"window.radius\": 12,\n      \"shadow\": true,\n      \"colors\": {{\n{}\n      }},\n      \"highlight\": {{\n\
             \x20       \"editor.background\": \"{}\",\n        \"editor.foreground\": \"{}\",\n        \"editor.line_number\": \"{}\",\n\
             \x20       \"editor.active_line.background\": \"{}\",\n        \"syntax\": {{\n{}\n        }}\n      }}\n    }}",
            colors.join(",\n"),
            val(vars, "code-background"), val(vars, "foreground"), val(vars, "subtle-foreground"), val(vars, "line-highlight"),
            syntax.join(",\n")
        )
    }

    fn armageddon(vars: &BTreeMap<String, String>) -> String {
        let mut out = Vec::new();
        let mut states = Vec::new();
        for (name, p) in STATES {
            states.push(format!(
                "      \"state.{name}\": {{ \"background\": \"{}\", \"foreground\": \"{}\", \"border\": \"{}\", \"solid\": \"{}\", \"solid_foreground\": \"{}\" }}",
                val(vars, &format!("{p}-bg")), val(vars, &format!("{p}-fg")), val(vars, &format!("{p}-border")),
                val(vars, &format!("{p}-solid")), val(vars, &format!("{p}-solid-fg"))
            ));
        }
        out.push(states.join(",\n"));
        let extra: &[(&str, &str)] = &[
            ("chrome", "chrome"), ("surface", "surface"), ("code.background", "code-background"),
            ("foreground.subtle", "subtle-foreground"), ("border.subtle", "border-subtle"), ("border.strong", "border-strong"),
            ("input.background", "input-background"), ("status_bar.background", "chrome"), ("status_bar.foreground", "muted-foreground"),
            ("diff.add.background", "diff-add-bg"), ("diff.del.background", "diff-del-bg"),
            ("diff.add.foreground", "diff-add-fg"), ("diff.del.foreground", "diff-del-fg"), ("line.highlight", "line-highlight"),
        ];
        out.push(extra.iter().map(|(k, v)| format!("      \"{k}\": \"{}\"", val(vars, v))).collect::<Vec<_>>().join(",\n"));
        out.push(format!(
            "      \"identity\": [{}]",
            (0..8).map(|i| format!("\"{}\"", val(vars, &format!("id-{i}")))).collect::<Vec<_>>().join(", ")
        ));
        out.join(",\n")
    }

    // Composite translucent state fills in sRGB before computing relative luminance.
    fn rgb(hex: &str, base: [f64; 3]) -> [f64; 3] {
        let byte = |i| u8::from_str_radix(&hex[i..i+2], 16).unwrap() as f64 / 255.;
        let alpha = if hex.len() == 9 { byte(7) } else { 1. };
        std::array::from_fn(|i| alpha * byte(1 + 2*i) + (1. - alpha) * base[i])
    }

    fn luma(rgb: [f64; 3]) -> f64 {
        let [r, g, b] = rgb.map(|c| {
            if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    fn contrast(mode: &str, vars: &BTreeMap<String, String>, report: &mut String) {
        use std::fmt::Write;
        let base = rgb(&val(vars, "background"), [0.; 3]);
        let mut pair = |kind: &str, fg: &str, bg: &str| {
            let fill = rgb(&val(vars, bg), base);
            let a = luma(rgb(&val(vars, fg), fill));
            let b = luma(fill);
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            writeln!(report, "| {mode} | {kind} | {fg} / {bg} | {ratio:.2} |").unwrap();
            assert!(ratio >= if kind == "text" { 4.5 } else { 3.0 },
                "{mode} {fg} / {bg} contrast is {ratio:.2}");
        };
        for bg in ["background", "chrome", "surface", "muted-background", "popover-background"] {
            for fg in ["foreground", "muted-foreground", "subtle-foreground"] {
                pair("text", fg, bg);
            }
        }
        for (fg, bg) in [
            ("link", "background"), ("primary-foreground", "primary-background"),
            ("danger-foreground", "danger-background"), ("sidebar-foreground", "chrome"),
            ("terminal-cyan", "code-background"),
        ] {
            pair("text", fg, bg);
        }
        for (_, p) in STATES {
            pair("text", &format!("{p}-fg"), &format!("{p}-bg"));
            pair("text", &format!("{p}-fg"), "background");
            pair("text", &format!("{p}-solid-fg"), &format!("{p}-solid"));
            pair("ui", &format!("{p}-solid"), "background");
        }
        for i in 0..8 {
            pair("text", "#ffffff", &format!("id-{i}"));
        }
        pair("ui", "ring", "background");
    }

    pub fn write(dir: &Path) {
        let css = fs::read_to_string(dir.join("src/app.css")).expect("app.css");
        let dark = block(&css, ":root, [data-theme=\"dark\"]");
        let light = block(&css, "[data-theme=\"light\"] {");
        let mut light_full = dark.clone();
        light_full.extend(light.clone());
        let out = dir.join("../tokens");
        fs::create_dir_all(&out).unwrap();
        let mut report = String::from("# Contrast check\n\nWCAG 2.x ratios for the CSS tokens below. Text needs at least 4.5 and indicators need 3. Translucent fills are composited over the theme background. Regenerate with `mockgen tokens`.\n\n| Theme | Kind | Pair | Ratio |\n| --- | --- | --- | --- |\n");
        contrast("dark", &dark, &mut report);
        contrast("light", &light_full, &mut report);
        fs::write(out.join("contrast.md"), report).unwrap();
        let themes = format!(
            "{{\n  \"$schema\": \"https://github.com/longbridge/gpui-component/raw/refs/heads/main/.theme-schema.json\",\n  \"name\": \"Armageddon\",\n  \"author\": \"Armageddon design\",\n  \"themes\": [\n{},\n{}\n  ]\n}}\n",
            theme("Armageddon Dark", "dark", &dark),
            theme("Armageddon Light", "light", &light_full)
        );
        fs::write(out.join("armageddon-theme.json"), themes).unwrap();
        let ext = format!(
            "{{\n  \"name\": \"Armageddon extension tokens\",\n  \"note\": \"Colours gpui-component has no slot for. Generated from docs/design/mock/src/app.css by `mockgen tokens`.\",\n  \"dark\": {{\n{}\n  }},\n  \"light\": {{\n{}\n  }}\n}}\n",
            armageddon(&dark),
            armageddon(&light_full)
        );
        fs::write(out.join("armageddon-states.json"), ext).unwrap();
        eprintln!("wrote tokens/armageddon-theme.json and tokens/armageddon-states.json");
    }
}

// ---------------------------------------------------------------------------------------------
// serve: a tiny static server for the clickable mock, on 127.0.0.1 only.

fn serve(dir: &Path, port: u16) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", port))
        .unwrap_or_else(|e| panic!("can't listen on 127.0.0.1:{port}: {e} (try `mockgen serve <other port>`)"));
    eprintln!("clickable mock: http://127.0.0.1:{port}/  (Ctrl+C stops it; re-run after editing src/)");
    for stream in listener.incoming().flatten() {
        let dir = dir.to_path_buf();
        thread::spawn(move || {
            let _ = respond(&dir, stream);
        });
    }
}

fn respond(dir: &Path, mut stream: std::net::TcpStream) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut buf = vec![0u8; 16 * 1024];
    let mut n = 0;
    while n < buf.len() {
        let got = stream.read(&mut buf[n..])?;
        if got == 0 {
            break;
        }
        n += got;
        if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw = parts.next().unwrap_or("/");
    let path = raw.split(['?', '#']).next().unwrap_or("/");
    let path = percent_decode(path);

    let send = |stream: &mut std::net::TcpStream, status: &str, kind: &str, extra: &str, body: &[u8], head_only: bool| {
        let h = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n{extra}Connection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(h.as_bytes());
        if !head_only {
            let _ = stream.write_all(body);
        }
    };
    if method != "GET" && method != "HEAD" {
        send(&mut stream, "405 Method Not Allowed", "text/plain", "", b"GET only\n", false);
        return Ok(());
    }
    let head_only = method == "HEAD";
    if path == "/" || path == "/out" || path == "/out/" {
        send(&mut stream, "302 Found", "text/plain", "Location: /out/index.html\r\n", b"", head_only);
        return Ok(());
    }
    let rel = path.trim_start_matches('/');
    if rel.split('/').any(|seg| seg == ".." || seg.starts_with('.')) {
        send(&mut stream, "404 Not Found", "text/plain", "", b"not found\n", head_only);
        return Ok(());
    }
    let file = dir.join(rel);
    match fs::canonicalize(&file).ok().filter(|f| f.starts_with(dir) && f.is_file()).and_then(|f| fs::read(&f).ok().map(|b| (f, b))) {
        Some((f, bytes)) => {
            let kind = match f.extension().and_then(|e| e.to_str()).unwrap_or("") {
                "html" => "text/html; charset=utf-8",
                "css" => "text/css; charset=utf-8",
                "svg" => "image/svg+xml",
                "png" => "image/png",
                "woff2" => "font/woff2",
                "json" => "application/json",
                "md" | "txt" => "text/plain; charset=utf-8",
                _ => "application/octet-stream",
            };
            send(&mut stream, "200 OK", kind, "", &bytes, head_only);
        }
        None => send(&mut stream, "404 Not Found", "text/plain", "", b"not found\n", head_only),
    }
    Ok(())
}

fn percent_decode(s: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod frames_tests {
    use super::*;

    fn page(id: &str, group: &str, title: &str) -> Page {
        Page {
            id: id.into(),
            meta: [
                ("group".to_string(), group.to_string()),
                ("title".to_string(), title.to_string()),
            ]
            .into(),
            sections: BTreeMap::new(),
        }
    }

    /// A line between two tables survives a rewrite, and a new frame lands in its group's table.
    #[test]
    fn prose_survives_and_a_new_frame_lands_in_its_group() {
        let tail = "\n\nEach frame is `mock/png/<frame>.dark.png` and `mock/png/<frame>.light.png`, at 2×.\n\n### P0 · Inbox\n\n| Frame | Size | What it shows |\n| --- | --- | --- |\n| [`inbox`](mock/png/inbox.dark.png) | 1440×900 | Inbox |\n\nA card is one decision.\n\n### P1 · Pins\n\n| Frame | Size | What it shows |\n| --- | --- | --- |\n| [`pins`](mock/png/pins.dark.png) | 1440×900 | Pins |\n\n2 frames, 4 PNGs.\n";
        let pages = vec![
            page("inbox", "01 P0 · Inbox", "Inbox"),
            page("ask", "01 P0 · Inbox", "Ask"),
            page("pins", "07 P1 · Pins", "Pins"),
        ];
        let out = frame_index(&pages, tail);
        // The prose between the two tables stood after Inbox's rows: it stays there.
        assert!(
            out.contains(
                "| [`inbox`](mock/png/inbox.dark.png) | 1440×900 | Inbox |\n\nA card is one decision.\n\n### P1 · Pins\n"
            ),
            "{out}"
        );
        // The new frame lands in its group's table, in the group's own order, and the group
        // nobody pages any more would be gone.
        assert!(
            out.contains(
                "| [`ask`](mock/png/ask.dark.png) | 1440×900 | Ask |\n| [`inbox`](mock/png/inbox.dark.png) | 1440×900 | Inbox |"
            ),
            "{out}"
        );
        assert!(out.contains("| [`pins`](mock/png/pins.dark.png) | 1440×900 | Pins |"), "{out}");
        assert!(out.ends_with("\n3 frames, 6 PNGs.\n"), "{out}");
        // The intro is kept, not rewritten.
        assert!(out.starts_with("\n\nEach frame is `mock/png/<frame>.dark.png`"), "{out}");
    }

    /// What a rewrite writes, a rewrite of it keeps: the index is stable under itself.
    #[test]
    fn the_index_is_stable_under_a_second_run() {
        let tail = "\n\nEach frame is `mock/png/<frame>.dark.png` and `mock/png/<frame>.light.png`, at 2×.\n\n### P0 · Inbox\n\n| Frame | Size | What it shows |\n| --- | --- | --- |\n| [`inbox`](mock/png/inbox.dark.png) | 1440×900 | Inbox |\n\nA card is one decision.\n\n2 frames, 4 PNGs.\n";
        let pages = vec![page("inbox", "01 P0 · Inbox", "Inbox")];
        let once = frame_index(&pages, tail);
        assert_eq!(frame_index(&pages, &once), once);
    }

    /// A tail with nothing to keep (a first run) still gets the standard intro and one table.
    #[test]
    fn a_first_run_writes_the_intro() {
        let pages = vec![page("inbox", "01 P0 · Inbox", "Inbox")];
        let out = frame_index(&pages, "\n");
        assert!(
            out.contains("\n\nEach frame is `mock/png/<frame>.dark.png` and `mock/png/<frame>.light.png`, at 2×.\n\n### P0 · Inbox\n"),
            "{out}"
        );
    }
}
