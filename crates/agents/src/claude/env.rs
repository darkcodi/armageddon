//! The environment every `claude` the daemon starts gets (plan §3.5, the env line).

use std::ffi::{OsStr, OsString};

/// Set on every `claude`.
pub const ADDED: [(&str, &str); 3] = [
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
];

/// Kept although it starts with `CLAUDE`: it says where the sign-in lives.
pub const KEPT: &str = "CLAUDE_CONFIG_DIR";

/// Prefixes of the variables removed.
const STRIPPED_PREFIXES: [&str; 7] = [
    "CLAUDE",
    "ANTHROPIC_",
    "OLO_ARMADA_",
    // The daemon's own: an agent's tools have no business with them.
    "ARMAGEDDON_",
    "AWS_",
    "AZURE_",
    "GOOGLE_APPLICATION_CREDENTIALS",
];

/// Suffixes of credential-like names, removed whatever comes before them.
const STRIPPED_SUFFIXES: [&str; 7] = [
    "_TOKEN",
    "_SECRET",
    "_SECRET_KEY",
    "_PASSWORD",
    "_API_KEY",
    "_ACCESS_KEY",
    "_CREDENTIALS",
];

/// Names removed whole.
const STRIPPED_NAMES: [&str; 2] = ["SSH_AUTH_SOCK", "GPG_AGENT_INFO"];

/// Whether a variable of the parent's is removed before `claude` starts.
pub fn is_stripped(name: &OsStr) -> bool {
    let Some(name) = name.to_str() else {
        // A name that isn't UTF-8 is nothing claude needs.
        return true;
    };
    if name == KEPT {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    STRIPPED_PREFIXES.iter().any(|p| upper.starts_with(p))
        || STRIPPED_SUFFIXES.iter().any(|s| upper.ends_with(s))
        || STRIPPED_NAMES.contains(&upper.as_str())
}

/// The child's whole environment: the parent's, less what is stripped, plus [`ADDED`].
/// The child gets exactly this (`env_clear` first).
pub fn clean_env<I>(parent: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut env: Vec<(OsString, OsString)> = parent
        .into_iter()
        .filter(|(k, _)| !is_stripped(k))
        .collect();
    for (k, v) in ADDED {
        env.push((k.into(), v.into()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(env: &[(OsString, OsString)]) -> Vec<&str> {
        env.iter().filter_map(|(k, _)| k.to_str()).collect()
    }

    #[test]
    fn strips_and_keeps_as_the_plan_says() {
        let parent = [
            "PATH",
            "HOME",
            "LANG",
            "HTTPS_PROXY",
            "SSL_CERT_FILE",
            "CLAUDE_CONFIG_DIR",
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "OLO_ARMADA_TREE",
            "ARMAGEDDON_TOKEN",
            "SSH_AUTH_SOCK",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "GITLAB_TOKEN",
            "OPENAI_API_KEY",
            "AWS_SECRET_ACCESS_KEY",
            "NPM_TOKEN",
            "DB_PASSWORD",
            "my_secret",
        ]
        .map(|k| (OsString::from(k), OsString::from("x")));
        let env = clean_env(parent);
        let mut got = names(&env);
        got.sort_unstable();
        let mut want = vec![
            "PATH",
            "HOME",
            "LANG",
            "HTTPS_PROXY",
            "SSL_CERT_FILE",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_DISABLE_AUTO_MEMORY",
            "CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS",
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
        ];
        want.sort_unstable();
        assert_eq!(got, want);
        // The parent's own CLAUDE_CODE_DISABLE_AUTO_MEMORY went; ours is "1".
        for (k, v) in &env {
            if k.to_str().is_some_and(|k| k.starts_with("CLAUDE_CODE_")) {
                assert_eq!(v, "1");
            }
        }
    }
}
