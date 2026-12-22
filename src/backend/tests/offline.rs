//! The real Slack bridge program over three starts of the app, the second one without a network.
use super::*;
use std::{fs, path::PathBuf};

// Slack through Claude Code: every direct message in `messages`, unless there is no network.
const CLAUDE: &str = r####"#!/usr/bin/env python3
import json, pathlib, sys
home = pathlib.Path.home()
if "--version" in sys.argv:
    print("2.1.354 (Claude Code)")
    sys.exit()
if (home/"down").exists():
    sys.exit("Unable to connect")
sent = [line.split(" ",1) for line in (home/"messages").read_text().splitlines()]
results = []
for call in json.loads(sys.stdin.read().split(" ",1)[1])["calls"]:
    if call["tool"] == "slack_read_user_profile":
        text = "User ID: U07ZZZ0WARD\nUsername: zzz\nReal Name: Zed Ward\n"
        results.append(dict(result=dict(content=json.dumps(dict(result=text)))))
        continue
    after, before = int(call["input"]["after"]), int(call["input"]["before"])
    rows = [(at,text) for at,text in sent if after < int(at) < before]
    body = f"# Search Results for: \n\n## Messages ({len(rows)} results)\n"
    body += "".join(f"### Result {i} of {len(rows)}\nChannel: DM (ID: D0PAY00001)\nFrom: Dana (ID: U0DANA0001)\nMessage_ts: {at}.000100\nText: \n> {text}\n\n---\n\n"
                   for i,(at,text) in enumerate(rows,1))
    page = "End of results - No more pages available.\n"
    results.append(dict(result=dict(content=json.dumps(dict(results=body,pagination_info=page)))))
print(json.dumps(dict(num_turns=0,modelUsage={},result="armageddon-slack: "+json.dumps(dict(user="U07ZZZ0WARD",results=results)))))
"####;

pub(super) fn until(backend: &Backend, ready: impl Fn(&State) -> bool) -> Arc<State> {
    let end = Instant::now() + Duration::from_secs(30);
    let mut last = None;
    while Instant::now() < end {
        if let Some(view) = backend.poll() {
            if ready(&view) {
                return view;
            }
            last = Some(view);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let status = last.map(|s| s.connections[0].status.clone());
    panic!("timed out, the bridge says {status:?}")
}

#[test]
fn slack_goes_on_where_it_was_after_a_start_without_a_network() {
    if !isolated_cli(
        "backend::tests::offline::slack_goes_on_where_it_was_after_a_start_without_a_network",
        CLAUDE,
        "",
    ) {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let message = |text: &str| {
        let at = now();
        let path = home.join("messages");
        let before = fs::read_to_string(&path).unwrap_or_default();
        fs::write(path, format!("{before}{at} {text}\n")).unwrap();
        // The next scan must be later than the message.
        while now() <= at + 1 {
            thread::sleep(Duration::from_millis(20));
        }
    };
    let dir = tempfile::tempdir().unwrap();
    let open = || Backend::open(Context::default(), dir.path()).unwrap().0;
    let has = |s: &State, text: &str| s.events.iter().any(|e| e.data.body.contains(text));

    message("From before");
    let backend = open();
    assert!(backend.submit(slack_connection()).is_ok());
    let s = until(&backend, |s| {
        has(s, "From before") && !s.connections[0].coverage.is_empty()
    });
    assert!(!s.events[0].pending);
    let id = s.connections[0].id;
    let chosen = [
        ("message.react", Policy::Never),
        ("message.reply", Policy::Countdown(60)),
        ("message.send", Policy::Always),
        ("thread", Policy::Always),
    ];
    for (kind, level) in chosen {
        let command = Command::Policy(id, kind.into(), level);
        assert!(backend.submit(command).is_ok());
    }
    until(&backend, |s| s.connections[0].policies.len() == 4);
    drop(backend);

    message("While closed");
    fs::write(home.join("down"), "").unwrap();
    let backend = open();
    let s = until(&backend, |s| {
        s.connections[0].status.starts_with("Connection problem")
    });
    assert_eq!(s.connections[0].account, "U07ZZZ0WARD");
    drop(backend);

    fs::remove_file(home.join("down")).unwrap();
    let backend = open();
    let s = until(&backend, |s| has(s, "While closed"));
    let event = s
        .events
        .iter()
        .find(|e| e.data.body.contains("While closed"));
    assert!(event.unwrap().pending, "listed, but never sorted");
    let policies = &s.connections[0].policies;
    assert_eq!(
        *policies,
        chosen.map(|(kind, level)| (kind.into(), level)).into()
    );
}
