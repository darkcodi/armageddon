//! Whether Claude Code is there and signed in, as far as it says so itself. That is free, and
//! tells nothing about usage limits. The answer names the account, so nothing of it is kept.
use crate::{
    runtime::{NOT_STARTED, TIMED_OUT, cli, pump},
    setup::Readiness,
};
use std::{ffi::OsStr, sync::atomic::AtomicBool, time::Duration};

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ANSWER: usize = 64 * 1024;

pub(in crate::backend) fn check(cancelled: &AtomicBool) -> Readiness {
    ask("claude".as_ref(), TIMEOUT, cancelled)
}

fn ask(program: &OsStr, timeout: Duration, cancelled: &AtomicBool) -> Readiness {
    let mut said = vec![];
    let ended = (|| {
        // Away from any project, whose settings could change what it does.
        let dir = tempfile::tempdir().map_err(|_| "Could not create a temporary folder.")?;
        let mut command = cli::signed_in(program, dir.path())?;
        command
            .current_dir(dir.path())
            .args(["auth", "status", "--json"]);
        Ok(pump(
            &mut command,
            &[],
            cancelled,
            timeout,
            MAX_ANSWER,
            |part| {
                said.extend_from_slice(part);
                Ok(())
            },
        ))
    })();
    let ended = match ended {
        Ok(ended) => ended,
        Err(why) => return Readiness::Not(why),
    };
    let answer: Option<serde_json::Value> = serde_json::from_slice(&said).ok();
    let signed_in = answer.and_then(|a| a.get("loggedIn")?.as_bool());
    let why = ended.as_ref().err().map(String::as_str);
    match (why, signed_in) {
        // It also fails then.
        (_, Some(false)) => Readiness::Not(sign_in().into()),
        (None, Some(true)) => Readiness::Ready,
        (Some(NOT_STARTED), _) => {
            Readiness::Not("Claude Code isn't installed. Install it, then try again.".into())
        }
        (Some(TIMED_OUT), _) => Readiness::Not(
            "Claude Code didn't answer. Check that claude starts in a terminal, then try again."
                .into(),
        ),
        _ => Readiness::Unsure(
            "Claude Code didn't say whether you are signed in. If the analysis fails, update it."
                .into(),
        ),
    }
}

fn sign_in() -> &'static str {
    if matches!(cli::profile(), Ok(Some(_))) {
        "Claude Code isn't signed in. Run claude auth login with Armageddon's CLAUDE_CONFIG_DIR, then try again."
    } else {
        "Claude Code isn't signed in. Run claude auth login in a terminal, then try again."
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::tests::isolated_cli, runtime::tests::program};

    fn not(found: Readiness, words: &str) {
        let Readiness::Not(why) = found else {
            panic!("{words}: {found:?}");
        };
        assert!(why.contains(words), "{why}");
    }

    #[test]
    fn claude_code_says_whether_it_can_be_used() {
        // It has to be the free question, asked in an empty folder with nothing but the login.
        const ASKED: &str = r#"#!/bin/sh
[ "$*" = "auth status --json" ] || exit 9
[ -z "$(ls -A)" ] && [ "$PWD" != "$HOME" ] || exit 9
[ -z "$ANTHROPIC_API_KEY$CLAUDE_CODE_OAUTH_TOKEN" ] || exit 9
"#;
        if !isolated_cli(
            "backend::claude::ready::tests::claude_code_says_whether_it_can_be_used",
            ASKED,
            "",
        ) {
            return;
        }
        let claude = cli::home().unwrap().join("claude");
        let go = AtomicBool::new(false);
        let says = |rest: &str| {
            program(&claude, &format!("{ASKED}{rest}\n"));
            check(&go)
        };
        let answer = r#"echo '{"loggedIn":true,"email":"me@example.com","orgName":"Example"}'"#;
        assert_eq!(says(answer), Readiness::Ready);
        // The real one also fails when it is signed out.
        let out = r#"echo '{"loggedIn":false,"authMethod":"none"}'"#;
        not(says(out), "claude auth login");
        not(says(&format!("{out}; exit 1")), "claude auth login");

        // From before there was such a question, or an answer that can't be trusted.
        for rest in [
            "echo \"error: unknown option '--json'\" >&2; exit 1",
            "echo '{\"loggedIn\":\"true\"}'",
            "echo '{\"loggedIn\":true'",
            "echo '[true]'",
            "echo 'Signed in as me@example.com'",
            "echo '{\"loggedIn\":true}'; exit 1",
            "kill -9 $$",
            "head -c 100000 /dev/zero",
            "",
        ] {
            let found = says(rest);
            let Readiness::Unsure(why) = &found else {
                panic!("{rest}: {found:?}");
            };
            // Nothing of what it said is passed on.
            assert!(why.contains("didn't say") && !why.contains("example"));
        }

        let asks = |name: &str, seconds| ask(name.as_ref(), Duration::from_secs(seconds), &go);
        program(&claude, "#!/bin/sh\nsleep 60\n");
        not(asks("claude", 1), "didn't answer");
        not(asks("claude-that-nobody-has", 20), "isn't installed");
        // The app is closing.
        go.store(true, std::sync::atomic::Ordering::Release);
        assert_ne!(asks("claude", 20), Readiness::Ready);
    }
}
