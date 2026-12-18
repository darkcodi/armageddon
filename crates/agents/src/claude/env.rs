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
const STRIPPED_PREFIXES: [&str; 8] = [
    "CLAUDE",
    "ANTHROPIC_",
    "OLO_ARMADA_",
    // The daemon's own: an agent's tools have no business with them.
    "ARMAGEDDON_",
    "AWS_",
    "AZURE_",
    "GOOGLE_APPLICATION_CREDENTIALS",
    // Never resolve a git helper or config relative to untrusted checkout contents.
    "GIT_",
];

/// Suffixes of credential-like names, removed whatever comes before them.
const STRIPPED_SUFFIXES: [&str; 12] = [
    "_TOKEN",
    "_SECRET",
    "_SECRET_KEY",
    "_PASSWORD",
    "_API_KEY",
    "_ACCESS_KEY",
    "_CREDENTIALS",
    "_KEY",
    "_PASS",
    "_PWD",
    "_AUTH",
    "_DSN",
];

/// Names removed whole (session buses, loader/interpreter hooks, credentials, exact secret names).
const STRIPPED_NAMES: [&str; 22] = [
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GPG_AGENT_INFO",
    "GNUPGHOME",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "LD_PRELOAD",
    "DYLD_INSERT_LIBRARIES",
    "BASH_ENV",
    "ENV",
    "NODE_OPTIONS",
    "PYTHONPATH",
    "PGPASSWORD",
    "MYSQL_PWD",
    "DATABASE_URL",
    "REDIS_URL",
    "KUBECONFIG",
    "DOCKER_CONFIG",
    "NETRC",
    "TOKEN",
    "SECRET",
    "PASSWORD",
];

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

/// The child's whole environment: the parent's, less what is stripped, with relative `PATH`
/// entries removed, plus [`ADDED`]. The child gets exactly this (`env_clear` first).
pub fn clean_env<I>(parent: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut env: Vec<(OsString, OsString)> = parent
        .into_iter()
        .filter(|(k, _)| !is_stripped(k))
        .map(|(k, v)| {
            if k == "PATH" {
                let cleaned =
                    std::env::join_paths(std::env::split_paths(&v).filter(|p| p.is_absolute()))
                        .ok()
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
                (k, cleaned)
            } else {
                (k, v)
            }
        })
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

    #[test]
    fn strips_session_buses_loader_hooks_credentials_git_and_relative_path() {
        let stripped = [
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "BASH_ENV",
            "ENV",
            "NODE_OPTIONS",
            "PYTHONPATH",
            "PGPASSWORD",
            "MYSQL_PWD",
            "DATABASE_URL",
            "REDIS_URL",
            "SSH_AGENT_PID",
            "GNUPGHOME",
            "KUBECONFIG",
            "DOCKER_CONFIG",
            "NETRC",
            "TOKEN",
            "SECRET",
            "PASSWORD",
            "GIT_DIR",
            "GIT_SSH_COMMAND",
            "MY_KEY",
            "SMTP_PASS",
            "ADMIN_PWD",
            "PROXY_AUTH",
            "SENTRY_DSN",
        ];
        let mut parent: Vec<(OsString, OsString)> = stripped
            .iter()
            .map(|k| (OsString::from(k), OsString::from("v")))
            .collect();
        parent.push((
            OsString::from("PATH"),
            OsString::from(".:/usr/bin:rel:/bin"),
        ));
        parent.push((OsString::from("HOME"), OsString::from("/home/dana")));
        let env = clean_env(parent);
        for k in stripped {
            assert!(
                !env.iter().any(|(ek, _)| ek == k),
                "{k} should have been stripped"
            );
        }
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.to_str().unwrap());
        assert_eq!(path, Some("/usr/bin:/bin"));

        // PATH with only relative entries falls back to /usr/bin:/bin.
        let fallback = clean_env([(OsString::from("PATH"), OsString::from(".:./bin"))]);
        let fpath = fallback
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.to_str().unwrap());
        assert_eq!(fpath, Some("/usr/bin:/bin"));
    }
}
