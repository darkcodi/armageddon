use serde_json::{Value, json};

use super::*;

fn push() -> Value {
    json!({
        "folder": "/home/ana/src/pay/api",
        "remote": "ssh://git@gitlab.acme.dev/pay/api.git",
        "branch": "billing-minor-units",
        "base": "a".repeat(40),
        "new": "b".repeat(40),
        "author": {"name": "Ana Petrova", "email": "ana@acme.dev"},
        "committer": {"name": "Ana Petrova", "email": "ana@acme.dev"},
        "message": "Fix failing test_proration for !120\n\nCoder's report: rounds before prorating.\n",
        "change": "gitlab:mr:pay/api!120",
    })
}

fn paths(payload: Value) -> Vec<String> {
    let push: GitPush = serde_json::from_value(payload).unwrap();
    push.check()
        .map_or_else(|p| p.into_iter().map(|p| p.path).collect(), |()| vec![])
}

fn with(path: &str, value: Value) -> Value {
    let mut payload = push();
    let mut at = &mut payload;
    let mut parts = path.split('.').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            at[part] = value;
            break;
        }
        at = &mut at[part];
    }
    payload
}

#[test]
fn a_reviewed_push_is_valid_and_reads_back_as_it_came() {
    assert_eq!(paths(push()), Vec::<String>::new());
    let read: GitPush = serde_json::from_value(push()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), push());
    // SHA-256 repositories have 64-digit ids.
    let long = with("new", json!("c".repeat(64)));
    assert_eq!(
        paths(with("base", json!("d".repeat(64)))),
        Vec::<String>::new()
    );
    assert_eq!(paths(long), Vec::<String>::new());
}

#[test]
fn only_a_full_distinct_commit_on_its_base_is_allowed() {
    // A payload still naming the branch's `old` head, or anything else unknown, is refused.
    for (field, value) in [
        ("old", json!(null)),
        ("old", json!("a".repeat(40))),
        ("force", json!(true)),
    ] {
        let mut payload = push();
        payload[field] = value;
        let refused = serde_json::from_value::<GitPush>(payload).unwrap_err();
        assert!(refused.to_string().contains(field), "{refused}");
    }
    assert_eq!(paths(with("new", json!("b".repeat(12)))), ["new"]);
    assert_eq!(paths(with("new", json!("B".repeat(40)))), ["new"]);
    assert_eq!(paths(with("base", json!("a".repeat(41)))), ["base"]);
    assert_eq!(paths(with("new", json!("a".repeat(40)))), ["new"]);
}

#[test]
fn folder_is_a_bounded_absolute_path_without_traversal_or_control() {
    for bad in [
        "",
        "relative/path",
        "/home/ana/../etc",
        "/home/ana/repo\0x",
        "/home/ana/repo\nx",
        &format!("/{}", "a".repeat(MAX_FOLDER_PATH_BYTES)),
    ] {
        assert_eq!(paths(with("folder", json!(bad))), ["folder"], "{bad:?}");
    }
    let edge = format!("/{}", "a".repeat(MAX_FOLDER_PATH_BYTES - 1));
    assert_eq!(paths(with("folder", json!(edge))), Vec::<String>::new());
}

#[test]
fn base_and_change_are_optional_for_new_branches() {
    let mut payload = push();
    payload.as_object_mut().unwrap().remove("base");
    payload.as_object_mut().unwrap().remove("change");
    assert_eq!(paths(payload.clone()), Vec::<String>::new());
    let read: GitPush = serde_json::from_value(payload.clone()).unwrap();
    assert_eq!(read.base, None);
    assert_eq!(read.change, None);
    assert_eq!(serde_json::to_value(&read).unwrap(), payload);
}

#[test]
fn identities_are_plain_names_and_addresses() {
    for name in ["", " Ana", "Ana ", "Ana <a@b>", "Ana\nB", "Ana\u{7}"] {
        assert_eq!(
            paths(with("author.name", json!(name))),
            ["author.name"],
            "{name:?}"
        );
    }
    let long = "é".repeat(MAX_LABEL_CHARS);
    assert_eq!(
        paths(with("committer.name", json!(long))),
        Vec::<String>::new()
    );
    let over = "é".repeat(MAX_LABEL_CHARS + 1);
    assert_eq!(
        paths(with("committer.name", json!(over))),
        ["committer.name"]
    );
    for email in ["", "a b@c", "<a@b>", "a@b\t", "a\u{0}@b"] {
        assert_eq!(
            paths(with("committer.email", json!(email))),
            ["committer.email"],
            "{email:?}"
        );
    }
    let edge = format!("{}@b", "a".repeat(MAX_EMAIL_BYTES - 2));
    assert_eq!(
        paths(with("author.email", json!(edge))),
        Vec::<String>::new()
    );
    let over = format!("{}@b", "a".repeat(MAX_EMAIL_BYTES - 1));
    assert_eq!(paths(with("author.email", json!(over))), ["author.email"]);
}

#[test]
fn a_message_is_bounded_text_with_line_feeds() {
    for message in ["", " \n ", "a\rb", "a\u{1b}[31m", "tab\there"] {
        assert_eq!(
            paths(with("message", json!(message))),
            ["message"],
            "{message:?}"
        );
    }
    let edge = "é".repeat(MAX_COMMIT_MESSAGE_CHARS);
    assert_eq!(paths(with("message", json!(edge))), Vec::<String>::new());
    let over = "é".repeat(MAX_COMMIT_MESSAGE_CHARS + 1);
    assert_eq!(paths(with("message", json!(over))), ["message"]);
}

/// A user or host ssh would read as an option.
const LEADING_DASHES: [&str; 6] = [
    "ssh://-oProxyCommand=x@gitlab.acme.dev/pay/api.git",
    "ssh://-V/pay/api.git",
    "ssh://git@-V:22/pay/api.git",
    "ssh://git@-oProxyCommand=x/pay/api.git",
    "https://-x@gitlab.acme.dev/pay/api.git",
    "https://-gitlab.acme.dev/pay/api.git",
];

/// A dash anywhere else is a name's own.
const INNER_DASHES: [&str; 4] = [
    "ssh://my-host/pay/api.git",
    "ssh://git-bot@gitlab-1.acme.dev/pay/api.git",
    "https://a-b@h-/pay/api.git",
    "https://gitlab.acme.dev/-pay/api.git",
];

#[test]
fn a_remote_is_ssh_or_https_without_secrets() {
    for good in [
        "ssh://git@gitlab.acme.dev/pay/api.git",
        "ssh://git@gitlab.acme.dev:2222/pay/api.git",
        "https://gitlab.acme.dev/pay/api.git",
        "https://gitlab.acme.dev/pay/api%20x.git",
        "ssh://git@[2001:db8::1]:22/pay/api.git",
        "ssh://gitlab/pay/api",
    ]
    .into_iter()
    .chain(INNER_DASHES)
    {
        assert!(RemoteUrl::try_from(good).is_ok(), "{good}");
    }
    for bad in [
        "git@gitlab.acme.dev:pay/api.git",
        "file:///tmp/remote.git",
        "http://gitlab.acme.dev/pay/api.git",
        "ext::sh -c touch% /tmp/x",
        "SSH://gitlab.acme.dev/pay/api.git",
        "https://ana:token@gitlab.acme.dev/pay/api.git",
        "https://ana:@gitlab.acme.dev/pay/api.git",
        "https://:x@gitlab.acme.dev/pay/api.git",
        "https://ana%3Atoken@gitlab.acme.dev/pay/api.git",
        "https://a@b@gitlab.acme.dev/pay/api.git",
        "https://gitlab.acme.dev/pay/api.git#main",
        "https://gitlab.acme.dev/pay/api.git?private_token=x",
        "https://gitlab.acme.dev",
        "https://gitlab.acme.dev/",
        "https:///pay/api.git",
        "https://gitlab.acme.dev:0/pay/api.git",
        "https://gitlab.acme.dev:65536/pay/api.git",
        "https://gitlab.acme.dev:022/pay/api.git",
        "https://gitlab.acme.dev:/pay/api.git",
        "https://gitlab_acme.dev/pay/api.git",
        "https://[::1/pay/api.git",
        "https://gitlab.acme.dev/pay api.git",
        "https://gitlab.acme.dev/pay/\u{e9}.git",
        "https://gitlab.acme.dev\\pay/api.git",
    ]
    .into_iter()
    .chain(LEADING_DASHES)
    {
        assert!(RemoteUrl::try_from(bad).is_err(), "{bad}");
    }
    let edge = format!("https://h/{}", "a".repeat(MAX_REMOTE_URL_BYTES - 10));
    assert!(RemoteUrl::try_from(edge.as_str()).is_ok());
    assert!(RemoteUrl::try_from(format!("{edge}a").as_str()).is_err());
}

#[test]
fn git_push_takes_ask_or_never_and_checks_its_lease_itself() {
    use crate::local_api::autonomy::Level;
    use crate::vocab::{ActionKind, LocalActionKind, REMOTE_REF_AT};
    let kind = ActionKind::try_from("git.push").unwrap();
    assert_eq!(kind.local(), Some(LocalActionKind::GitPush));
    assert_eq!(kind.standard(), None);
    assert_eq!(kind.vendor(), None);
    let push = LocalActionKind::GitPush;
    assert!(push.allows(Level::Ask) && push.allows(Level::Never));
    assert!(!push.allows(Level::Auto));
    assert!(!push.allows(Level::Countdown { seconds: 30 }));
    assert_eq!(push.preconditions(), [REMOTE_REF_AT]);
    assert!(
        crate::vocab::Precondition::ALL
            .iter()
            .all(|p| p.as_str() != REMOTE_REF_AT)
    );
}

/// The schema states these limits in words.
#[test]
fn the_described_limits_are_the_checked_ones() {
    assert_eq!(
        (
            MAX_LABEL_CHARS,
            MAX_EMAIL_BYTES,
            MAX_COMMIT_MESSAGE_CHARS,
            MAX_REMOTE_URL_BYTES,
            MAX_FOLDER_PATH_BYTES
        ),
        (200, 254, 4_000, 2_048, 4_096)
    );
}

/// A user or host starting with `-` is refused in words, and the schema a model's draft meets
/// first says the same of each remote: the pattern and the check agree.
#[test]
fn a_leading_dash_is_refused_by_the_schema_and_the_check_alike() {
    let file = crate::schemas::files()
        .into_iter()
        .find(|file| file.path == "local-action/git.push.json")
        .unwrap();
    let schema = jsonschema::validator_for(&file.schema).unwrap();
    for bad in LEADING_DASHES {
        let e = RemoteUrl::try_from(bad).unwrap_err().to_string();
        assert!(
            e.contains("starts with -, which ssh would read as an option"),
            "{bad}: {e}"
        );
        assert!(
            !schema.is_valid(&with("remote", json!(bad))),
            "the schema takes {bad}"
        );
    }
    for good in INNER_DASHES
        .into_iter()
        .chain(["ssh://git@gitlab.acme.dev/pay/api.git"])
    {
        assert!(RemoteUrl::try_from(good).is_ok(), "{good}");
        assert!(
            schema.is_valid(&with("remote", json!(good))),
            "the schema refuses {good}"
        );
    }
}
