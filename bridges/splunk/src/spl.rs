//! A check that an SPL search only reads, before the bridge runs it (SPEC §13.1).
//!
//! SPL can write: `collect`, `outputlookup` and `sendemail` change things, and a macro, a
//! saved search or `map` can hide such a command. So each command must be on a list of
//! read-only ones, and macros are refused. Where SPL is hard to read for sure, such as `'`
//! outside a quoted string, the check refuses it.

/// Commands that only read or reshape results.
const READ_ONLY: &[&str] = &[
    "accum",
    "addcoltotals",
    "addinfo",
    "addtotals",
    "anomalydetection",
    "append",
    "appendcols",
    "appendpipe",
    "bin",
    "bucket",
    "chart",
    "cluster",
    "contingency",
    "convert",
    "correlate",
    "datamodel",
    "dbinspect",
    "dedup",
    "delta",
    "eval",
    "eventcount",
    "eventstats",
    "extract",
    "fieldformat",
    "fields",
    "fieldsummary",
    "filldown",
    "fillnull",
    "format",
    "foreach",
    "geostats",
    "head",
    "highlight",
    "inputlookup",
    "iplocation",
    "join",
    "kv",
    "lookup",
    "makemv",
    "makeresults",
    "metadata",
    "mstats",
    "multikv",
    "multisearch",
    "mvcombine",
    "mvexpand",
    "nomv",
    "outlier",
    "predict",
    "rare",
    "regex",
    "rename",
    "replace",
    "return",
    "reverse",
    "rex",
    "search",
    "set",
    "sort",
    "spath",
    "stats",
    "strcat",
    "streamstats",
    "table",
    "tags",
    "tail",
    "timechart",
    "timewrap",
    "top",
    "transaction",
    "transpose",
    "trendline",
    "tstats",
    "typer",
    "uniq",
    "untable",
    "where",
    "xmlkv",
    "xpath",
    "xyseries",
];

/// Commands that write, run code, or run SPL that the check can't see.
const WRITES: &[&str] = &[
    "apply",
    "audit",
    "collect",
    "crawl",
    "delete",
    "dump",
    "fit",
    "from",
    "history",
    "input",
    "loadjob",
    "localop",
    "map",
    "mcollect",
    "meventcollect",
    "outputcsv",
    "outputlookup",
    "outputtext",
    "rest",
    "run",
    "runshellscript",
    "savedsearch",
    "script",
    "sendalert",
    "sendemail",
    "sichart",
    "sirare",
    "sistats",
    "sitimechart",
    "sitop",
    "summaryindex",
    "tscollect",
];

/// Commands whose `[...]` holds commands, not a subsearch.
const COMMAND_BRACKETS: &[&str] = &["appendpipe", "foreach"];

/// Search terms that set a time range, in place of the one the bridge asks for.
const TIME_TERMS: &[&str] = &[
    "earliest",
    "latest",
    "_index_earliest",
    "_index_latest",
    "starttime",
    "endtime",
    "starttimeu",
    "endtimeu",
    "daysago",
    "hoursago",
    "minutesago",
    "monthsago",
    "startdaysago",
    "starthoursago",
    "startminutesago",
    "startmonthsago",
    "enddaysago",
    "endhoursago",
    "endminutesago",
    "endmonthsago",
    "searchtimespandays",
    "searchtimespanhours",
    "searchtimespanminutes",
    "searchtimespanmonths",
];

const MAX_DEPTH: usize = 8;

/// `Ok` when every command in `spl` only reads, else why not, as a phrase about the SPL.
pub fn check(spl: &str) -> Result<(), String> {
    if spl.trim().is_empty() {
        return Err("is empty".to_owned());
    }
    pipeline(spl, false, 0)
}

/// Whether `spl` sets its own time range, which would replace the scan's window.
pub fn sets_time_range(spl: &str) -> bool {
    let plain = unquoted(spl).to_ascii_lowercase();
    let bytes = plain.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    TIME_TERMS.iter().any(|term| {
        plain.match_indices(term).any(|(at, _)| {
            let before = at.checked_sub(1).and_then(|i| bytes.get(i));
            let after = plain.get(at + term.len()..).unwrap_or_default();
            !before.is_some_and(|b| is_word(*b)) && after.trim_start().starts_with('=')
        })
    })
}

/// `spl` with each quoted string blanked out.
fn unquoted(spl: &str) -> String {
    let mut plain = String::with_capacity(spl.len());
    let (mut quoted, mut escaped) = (false, false);
    for c in spl.chars() {
        if quoted {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => quoted = false,
                _ => {}
            }
            plain.push(' ');
        } else {
            quoted = c == '"';
            plain.push(if quoted { ' ' } else { c });
        }
    }
    plain
}

/// One pipeline: the whole search, or what one `[...]` holds. `commands_first` is true when
/// its first part is a command; else, unless it starts with `|`, it is search terms.
fn pipeline(text: &str, commands_first: bool, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("nests subsearches more than {MAX_DEPTH} deep"));
    }
    let trimmed = text.trim_start();
    let (body, generating) = match trimmed.strip_prefix('|') {
        Some(rest) => (rest, true),
        None => (trimmed, commands_first),
    };
    let split = split(body)?;
    for (i, segment) in split.segments.iter().enumerate() {
        let word = first_word(segment);
        if i == 0 && !generating {
            // Splunk reads it as search terms, whatever the first word is.
            if WRITES.contains(&word.as_str()) {
                return Err(writes(&word));
            }
            continue;
        }
        if segment.trim().is_empty() {
            return Err("has an empty command".to_owned());
        }
        if WRITES.contains(&word.as_str()) {
            return Err(writes(&word));
        }
        if !READ_ONLY.contains(&word.as_str()) {
            return Err(if word.is_empty() {
                "has a command the bridge can't read".to_owned()
            } else {
                format!("runs `{word}`, which is not on the bridge's list of read-only commands")
            });
        }
    }
    for (segment, inner) in split.brackets {
        let parent = split
            .segments
            .get(segment)
            .map(|s| first_word(s))
            .unwrap_or_default();
        let commands = COMMAND_BRACKETS.contains(&parent.as_str());
        pipeline(inner, commands, depth + 1)?;
    }
    Ok(())
}

fn writes(word: &str) -> String {
    format!("runs `{word}`, which can change Splunk or run SPL the bridge can't see")
}

/// The command name a part starts with, in lower case.
fn first_word(segment: &str) -> String {
    segment
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// A pipeline cut at each `|` outside quotes and brackets, and what each `[...]` holds, with
/// the part it is in.
struct Split<'a> {
    segments: Vec<&'a str>,
    brackets: Vec<(usize, &'a str)>,
}

fn split(text: &str) -> Result<Split<'_>, String> {
    let mut segments = Vec::new();
    let mut brackets = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    let mut depth = 0_usize;
    let (mut segment_start, mut bracket_start) = (0, 0);
    for (at, c) in text.char_indices() {
        if quoted {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, '"') => quoted = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => quoted = true,
            '`' => {
                return Err("uses a macro or a comment (`): the bridge runs only plain SPL".into());
            }
            '\\' => return Err("has a \\ outside quotes, which the bridge can't check".into()),
            '\'' => {
                return Err("has a ' outside double quotes, which the bridge can't check".into());
            }
            '[' => {
                if depth == 0 {
                    bracket_start = at + 1;
                }
                depth += 1;
            }
            ']' => {
                depth = depth.checked_sub(1).ok_or("has a ] with no [")?;
                if depth == 0 {
                    let inner = text.get(bracket_start..at).unwrap_or_default();
                    brackets.push((segments.len(), inner));
                }
            }
            '|' if depth == 0 => {
                segments.push(text.get(segment_start..at).unwrap_or_default());
                segment_start = at + 1;
            }
            _ => {}
        }
    }
    if quoted {
        return Err("has a \" that is not closed".to_owned());
    }
    if depth > 0 {
        return Err("has a [ with no ]".to_owned());
    }
    segments.push(text.get(segment_start..).unwrap_or_default());
    Ok(Split { segments, brackets })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(spl: &str) -> String {
        check(spl).expect_err(spl)
    }

    #[test]
    fn plain_searches_pass() {
        for spl in [
            "index=app level=ERROR",
            "error timeout",
            "search index=app | where status >= 500 | stats count by host",
            "index=app | rex field=_raw \"took (?<ms>\\d+) ms\" | where ms > 5000",
            "index=app msg=\"it's a | pipe in quotes\"",
            "| tstats count where index=app by _time span=1m",
            "| makeresults | eval x=1",
            "index=app [search index=hosts role=gw | fields host]",
            "index=app | appendpipe [stats count | eval kind=\"total\"]",
            "index=app | foreach * [eval <<FIELD>>=lower(<<FIELD>>)]",
            "index=app | LOOKUP hosts host OUTPUT dc | Table _time dc",
            "index=app | join host [| inputlookup hosts.csv | fields host dc]",
        ] {
            assert_eq!(check(spl), Ok(()), "{spl}");
        }
    }

    #[test]
    fn writing_commands_are_refused_anywhere() {
        for spl in [
            "index=app | collect index=summary",
            "index=app | stats count | outputlookup counts.csv",
            "index=app | sendemail to=x@example.com",
            "index=app | delete",
            "| savedsearch \"my search\"",
            "| from savedsearch:my_search",
            "index=app | map search=\"search index=x\"",
            "| rest /services/server/info",
            "index=app | appendpipe [collect index=summary]",
            "index=app | append [search index=b | outputcsv b.csv]",
            "index=app [| savedsearch hidden]",
            "index=app | append [search index=b | append [search index=c | script x]]",
            "collect index=summary",
        ] {
            let why = refused(spl);
            assert!(why.contains("can change Splunk"), "{spl}: {why}");
        }
    }

    #[test]
    fn commands_off_the_list_are_refused() {
        let why = refused("index=app | someappcommand x=1");
        assert_eq!(
            why,
            "runs `someappcommand`, which is not on the bridge's list of read-only commands"
        );
        let why = refused("index=app | appendpipe [someappcommand]");
        assert!(why.contains("someappcommand"), "{why}");
        assert!(refused("| noop").contains("noop"));
    }

    #[test]
    fn what_the_check_cant_read_is_refused() {
        assert!(refused("index=app | `my_macro`").contains("macro"));
        assert!(refused("index=app ```a comment```").contains("macro"));
        assert!(refused("index=app don't | stats count").contains("'"));
        assert!(refused("index=app | eval x='a b'").contains("'"));
        assert!(refused("index=app a\\\"b | collect index=x").contains("\\"));
        assert!(refused("index=app \"open | collect index=x").contains("not closed"));
        assert!(refused("index=app [search x").contains("no ]"));
        assert!(refused("index=app ] | stats count").contains("no ["));
        assert!(refused("index=app | | stats count").contains("empty command"));
        assert!(refused("index=app |").contains("empty command"));
        assert!(refused("index=app | (x)").contains("can't read"));
        assert_eq!(refused("   "), "is empty");
    }

    #[test]
    fn an_escaped_quote_stays_in_its_string() {
        assert_eq!(check("index=app msg=\"a \\\" | b\" | stats count"), Ok(()));
        let why = refused("index=app msg=\"a \\\"\" | collect index=x");
        assert!(why.contains("collect"), "{why}");
    }

    #[test]
    fn deep_nesting_is_refused() {
        let mut spl = "index=a".to_owned();
        for _ in 0..=MAX_DEPTH {
            spl = format!("index=a [search {spl}]");
        }
        assert!(refused(&spl).contains("deep"));
    }

    #[test]
    fn time_terms_are_found_outside_quotes() {
        for spl in [
            "index=app earliest=-1h",
            "index=app EARLIEST = -1h",
            "latest=now index=app",
            "index=app _index_earliest=-5m",
            "index=app (starttime=12/01/2026:00:00:00)",
        ] {
            assert!(sets_time_range(spl), "{spl}");
        }
        for spl in [
            "index=app msg=\"earliest=-1h\"",
            "index=app | stats latest(_time) as last",
            "index=app my_earliest=3",
            "index=app earliest_seen",
        ] {
            assert!(!sets_time_range(spl), "{spl}");
        }
    }
}
