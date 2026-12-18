//! A finished fix as a push the person can approve (SPEC §15.2). Pure: the mirror's reads come
//! in as [`Seen`], the commit's files as its [`Preview`]. Each refusal is words the person
//! reads in the job's result.
//!
//! The person's decisions (17 Dec): a plain `git push` with their own git setup, the commit in
//! their name alone, onto their MR's own source branch, never a new or stacked MR.
use armageddon_proto::{
    BranchName, Ref, RepoPath, Timestamp,
    local_action::{GitPush, RemoteUrl, Signature as Who},
    local_api::{
        AgentRole,
        proposals::{
            Claim, FileMode, LineEnding, Packet, Provenance, PushDiff, PushFile, PushHunk,
            PushLine, Source,
        },
    },
};

use super::plan::Binding;
use crate::{
    git::{
        coder::{
            changes::{Change, Ending, Line},
            commit::{Identity, Preview, Signature},
        },
        mirror::Seen,
    },
    host::coder::{Draft, Ready},
};

/// Who the commit is by: for each role, `<role>.name` and `<role>.email` over `user.*`, the
/// last value git lists winning, as `git commit` does. Never the EMAIL variable, and never
/// a guess.
pub fn identity(seen: &Seen) -> Result<Identity, String> {
    let get = |key: &str| -> Option<Option<&str>> {
        seen.config
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_deref())
    };
    let one = |role: &str| -> Result<Signature, String> {
        let mut parts = Vec::new();
        for field in ["name", "email"] {
            let value = get(&format!("{role}.{field}")).or_else(|| get(&format!("user.{field}")));
            match value {
                Some(Some(v)) => parts.push(v),
                _ => {
                    return Err(format!(
                        "Your git config has no user.{field} (or {role}.{field}), so the fix \
                         can't be committed in your name."
                    ));
                }
            }
        }
        let [name, email] = parts[..] else {
            return Err("Your git config's identity couldn't be read.".into());
        };
        Signature::new(name, email).map_err(|_| {
            format!("Your git config's {role} name or email can't be used in a commit.")
        })
    };
    Ok(Identity {
        author: one("author")?,
        committer: one("committer")?,
    })
}

/// Where the push goes: the mirror's origin, its push URL over its URL, as written in its
/// config (git applies the person's rewriting itself when it pushes). Without an origin, the
/// only remote. It must name the project.
pub fn remote(seen: &Seen, project: &Ref) -> Result<RemoteUrl, String> {
    let mut remotes: Vec<(&str, &str, Option<&str>)> = Vec::new();
    for (key, value) in &seen.config {
        let Some(rest) = key.strip_prefix("remote.") else {
            continue;
        };
        let (name, kind) = match rest.rsplit_once('.') {
            Some((name, kind @ ("url" | "pushurl"))) => (name, kind),
            _ => continue,
        };
        remotes.push((name, kind, value.as_deref()));
    }
    let mut names = remotes.iter().map(|(n, _, _)| *n).collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    let name = match names[..] {
        [] => return Err("Your repository has no remote to push the fix to.".into()),
        [one] => one,
        _ if names.contains(&"origin") => "origin",
        _ => {
            return Err(
                "Your repository has several remotes and none is called origin, so where to \
                 push the fix can't be told."
                    .into(),
            );
        }
    };
    let of = |kind: &str| {
        remotes
            .iter()
            .filter(|(n, k, _)| *n == name && *k == kind)
            .map(|(_, _, v)| *v)
            .collect::<Vec<_>>()
    };
    let pushurls = of("pushurl");
    let urls = if pushurls.is_empty() {
        of("url")
    } else {
        pushurls
    };
    let raw = match urls[..] {
        [Some(url)] => url,
        [] | [None] => return Err(format!("Your repository's remote {name} has no URL.")),
        _ => {
            return Err(format!(
                "Your repository's remote {name} has several URLs, so where to push the fix \
                 can't be told."
            ));
        }
    };
    let url = written(raw).ok_or_else(|| {
        format!("Your repository's remote {name} isn't an ssh:// or https:// URL.")
    })?;
    let remote = RemoteUrl::try_from(url.as_str())
        .map_err(|_| format!("Your repository's remote {name} isn't a URL a push can use."))?;
    let path = project_path(project).ok_or("The fix's project can't be told.")?;
    let (host, found) = host_path(remote.as_str()).ok_or("The remote's address can't be read.")?;
    if !found.eq_ignore_ascii_case(path) {
        return Err(format!(
            "Your repository's remote {name} is {host}/{found}, not the project {path}."
        ));
    }
    Ok(remote)
}

/// An ssh:// or https:// URL as written, or scp-like `user@host:path` as `ssh://user@host/path`,
/// which is what a forge means by it. A path from the home folder (`~`) isn't converted.
fn written(raw: &str) -> Option<String> {
    if raw.starts_with("https://") || raw.starts_with("ssh://") {
        return Some(raw.to_owned());
    }
    if raw.contains("://") {
        return None;
    }
    let (host, path) = raw.split_once(':')?;
    if host.is_empty() || host.contains('/') || path.is_empty() || path.starts_with('~') {
        return None;
    }
    let path = path.strip_prefix('/').unwrap_or(path);
    Some(format!("ssh://{host}/{path}"))
}

/// `gitlab:project:pay/api` is `pay/api`.
fn project_path(project: &Ref) -> Option<&str> {
    let mut parts = project.as_str().splitn(3, ':');
    let (_, kind, path) = (parts.next()?, parts.next()?, parts.next()?);
    (kind == "project" && !path.is_empty()).then_some(path)
}

/// The host, and the path without its leading `/`, a trailing `/` and `.git`.
fn host_path(url: &str) -> Option<(&str, &str)> {
    let (_, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_once('/')?;
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let path = path.trim_end_matches('/');
    Some((host, path.strip_suffix(".git").unwrap_or(path)))
}

/// The MR's own source branch, as both checked reads gave it. Never its target or the
/// project's default branch, and only a branch of the project itself, at the fix's base.
pub fn branch(binding: &Binding, seen: &Seen) -> Result<BranchName, String> {
    let c = &binding.candidate;
    onto(&c.source, &c.target, c.head.as_str(), seen).map(|()| c.source.clone())
}

fn onto(source: &BranchName, target: &BranchName, head: &str, seen: &Seen) -> Result<(), String> {
    if source == target {
        return Err("The fix would go onto the MR's target branch.".into());
    }
    let default = seen
        .head
        .as_deref()
        .and_then(|h| h.strip_prefix("refs/heads/"))
        .ok_or("Your repository doesn't say which branch is the project's default.")?;
    if default == source.as_str() {
        return Err("This MR's branch is the project's default branch.".into());
    }
    match seen.branch.as_deref() {
        None => Err("This MR's branch isn't in your repository; it may come from a fork.".into()),
        Some(at) if at != head => {
            Err("This MR's branch has moved on from the commit the fix was made on.".into())
        }
        Some(_) => Ok(()),
    }
}

fn who(s: &Signature) -> Who {
    Who {
        name: s.name().to_owned(),
        email: s.email().to_owned(),
    }
}

/// A committed fix's push, as the person will approve it. The packet rests on the recorded
/// facts alone, so a redo drafts the same push.
pub fn draft(binding: &Binding, ready: &Ready, preview: &Preview) -> Result<Draft, String> {
    let c = &binding.candidate;
    let commit = &ready.commit;
    let identity = commit.identity();
    let payload = GitPush {
        remote: ready.remote.clone(),
        branch: ready.branch.clone(),
        new: commit.sha.clone(),
        project: c.project.clone(),
        change: c.change.clone(),
        base: commit.base.clone(),
        author: who(&identity.author),
        committer: who(&identity.committer),
        message: commit.message().to_owned(),
    };
    payload
        .check()
        .map_err(|_| "The fix can't be pushed as it was committed.".to_owned())?;
    let push = card(preview)?;
    let mr = mr(&c.change);
    let pipeline = c.pipeline.as_str().rsplit_once('#').map(|(_, id)| id);
    let prepared_at: Timestamp = jiff::Timestamp::from_second(commit.at())
        .map_err(|_| "The fix's commit time can't be read.".to_owned())?
        .into();
    let packet = Packet {
        why_now: format!("The fix for {mr}'s failed pipeline."),
        summary: None,
        sources: vec![
            Source {
                r#ref: Some(c.change.clone()),
                bridge: Some(c.bridge.clone()),
                label: mr.clone(),
                note: None,
                at: None,
                url: None,
            },
            Source {
                r#ref: Some(c.pipeline.clone()),
                bridge: Some(c.bridge.clone()),
                label: pipeline
                    .map_or_else(|| "Pipeline".to_owned(), |id| format!("Pipeline #{id}")),
                note: Some("failed".into()),
                at: None,
                url: None,
            },
        ],
        checked: vec![Claim {
            text: "The checks the Coder reported weren't run here.".into(),
            verified: false,
        }],
        risk: None,
        alternatives: Vec::new(),
        provenance: Provenance::Agent {
            role: AgentRole::Coder,
            session: binding.setup.session.clone(),
        },
        prepared_at,
        finding: None,
    };
    packet
        .check()
        .map_err(|_| "The fix's card can't be made.".to_owned())?;
    Ok(Draft {
        payload,
        push,
        packet,
        pipeline: c.pipeline.clone(),
        evidence_at: ready.evidence_at,
    })
}

/// The commit's files as the card shows them, whole or not at all.
fn card(preview: &Preview) -> Result<PushDiff, String> {
    const UNFIT: &str = "The fix can't be shown whole on one push card.";
    let push = diff(preview).ok_or(UNFIT)?;
    push.check().map_err(|_| UNFIT)?;
    Ok(push)
}

/// `gitlab:mr:pay/api!120` is `!120`.
fn mr(change: &Ref) -> String {
    change
        .as_str()
        .rsplit_once('!')
        .map(|(_, iid)| iid)
        .filter(|iid| !iid.is_empty() && iid.bytes().all(|b| b.is_ascii_digit()))
        .map_or_else(|| "the MR".to_owned(), |iid| format!("!{iid}"))
}

/// Each changed file whole: its modes, and its one hunk of lines.
fn diff(preview: &Preview) -> Option<PushDiff> {
    let files = preview.files.iter().map(file).collect::<Option<Vec<_>>>()?;
    let left_out = preview
        .left_out
        .iter()
        .map(|p| RepoPath::try_from(p.as_str()).ok())
        .collect::<Option<Vec<_>>>()?;
    Some(PushDiff { files, left_out })
}

fn file(change: &Change) -> Option<PushFile> {
    let mode = |executable: bool| {
        if executable {
            FileMode::Executable
        } else {
            FileMode::Regular
        }
    };
    let lines = change.lines.iter().map(line).collect::<Vec<_>>();
    Some(PushFile {
        path: RepoPath::try_from(change.path.as_str()).ok()?,
        status: change.status,
        old_mode: change.old.map(|f| mode(f.executable)),
        new_mode: change.new.map(|f| mode(f.executable)),
        binary: false,
        hunks: if lines.is_empty() {
            Vec::new()
        } else {
            vec![PushHunk { lines }]
        },
    })
}

fn line(l: &Line) -> PushLine {
    PushLine {
        old: l.old,
        new: l.new,
        text: l.text.clone(),
        ending: match l.ending {
            Ending::Lf => LineEnding::Lf,
            Ending::CrLf => LineEnding::CrLf,
            Ending::None => LineEnding::None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(config: &[(&str, &str)]) -> Seen {
        Seen {
            config: config
                .iter()
                .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
                .collect(),
            head: Some("refs/heads/main".into()),
            branch: None,
        }
    }

    #[test]
    fn each_role_takes_its_own_config_over_user_and_the_last_value_wins() {
        let s = seen(&[
            ("user.name", "Old Name"),
            ("user.email", "dana@example.com"),
            ("user.name", "Dana Ward"),
            ("committer.email", "dana@work.example"),
        ]);
        let id = identity(&s).unwrap();
        assert_eq!(
            (id.author.name(), id.author.email()),
            ("Dana Ward", "dana@example.com")
        );
        assert_eq!(
            (id.committer.name(), id.committer.email()),
            ("Dana Ward", "dana@work.example")
        );
        let s = seen(&[
            ("author.name", "A"),
            ("author.email", "a@x"),
            ("user.email", "u@x"),
        ]);
        assert_eq!(
            identity(&s).err().unwrap(),
            "Your git config has no user.name (or committer.name), so the fix can't be committed \
             in your name."
        );
        let s = seen(&[("user.name", "Dana Ward")]);
        assert!(
            identity(&s)
                .err()
                .unwrap()
                .contains("no user.email (or author.email)")
        );
        let mut s = seen(&[
            ("user.name", "Dana Ward"),
            ("user.email", "dana@example.com"),
        ]);
        s.config.push(("user.name".into(), None));
        assert!(identity(&s).err().unwrap().contains("no user.name"));
        let s = seen(&[
            ("user.name", "Dana <x>"),
            ("user.email", "dana@example.com"),
        ]);
        assert_eq!(
            identity(&s).err().unwrap(),
            "Your git config's author name or email can't be used in a commit."
        );
    }

    #[test]
    fn only_the_mrs_own_branch_at_the_fixs_base_takes_the_fix() {
        let name = |b: &str| BranchName::try_from(b).unwrap();
        let (source, target, head) = (name("fix-tax"), name("main"), "a".repeat(40));
        let on = |head_ref: Option<&str>, at: Option<String>, target: &BranchName| {
            let seen = Seen {
                config: Vec::new(),
                head: head_ref.map(str::to_owned),
                branch: at,
            };
            onto(&source, target, &head, &seen).err()
        };
        let main = Some("refs/heads/main");
        assert_eq!(on(main, Some(head.clone()), &target), None);
        for (words, head_ref, at, target) in [
            (
                "The fix would go onto the MR's target branch.",
                main,
                Some(head.clone()),
                &source,
            ),
            (
                "Your repository doesn't say which branch is the project's default.",
                None,
                Some(head.clone()),
                &target,
            ),
            (
                "This MR's branch is the project's default branch.",
                Some("refs/heads/fix-tax"),
                Some(head.clone()),
                &target,
            ),
            (
                "This MR's branch isn't in your repository; it may come from a fork.",
                main,
                None,
                &target,
            ),
            (
                "This MR's branch has moved on from the commit the fix was made on.",
                main,
                Some("b".repeat(40)),
                &target,
            ),
        ] {
            assert_eq!(on(head_ref, at, target).as_deref(), Some(words));
        }
    }

    #[test]
    fn a_card_shows_each_file_whole_or_refuses() {
        use crate::git::coder::changes::FileIdentity;
        use armageddon_proto::requests::FileStatus;
        let id = |executable| FileIdentity {
            executable,
            bytes: 2,
            sha256: [0; 32],
        };
        let change = |path: &str| Change {
            path: path.into(),
            status: FileStatus::Modified,
            old: Some(id(false)),
            new: Some(id(true)),
            lines: vec![
                Line {
                    old: Some(1),
                    new: None,
                    text: "a".into(),
                    ending: Ending::Lf,
                },
                Line {
                    old: None,
                    new: Some(1),
                    text: "b".into(),
                    ending: Ending::None,
                },
            ],
        };
        let preview = |files: Vec<Change>, left_out: &[&str]| Preview {
            files,
            left_out: left_out.iter().map(|p| (*p).to_owned()).collect(),
        };
        let push = card(&preview(vec![change("run.sh")], &["debug.log"])).unwrap();
        let file = &push.files[0];
        assert_eq!(
            (file.old_mode, file.new_mode),
            (Some(FileMode::Regular), Some(FileMode::Executable))
        );
        assert_eq!(file.hunks.len(), 1);
        assert_eq!(
            file.hunks[0]
                .lines
                .iter()
                .map(|l| (l.old, l.new, l.ending))
                .collect::<Vec<_>>(),
            [
                (Some(1), None, LineEnding::Lf),
                (None, Some(1), LineEnding::None)
            ]
        );
        assert_eq!(push.left_out[0].as_str(), "debug.log");
        let files = |n| {
            (0..n)
                .map(|n| change(&format!("f{n:02}")))
                .collect::<Vec<_>>()
        };
        assert_eq!(card(&preview(files(64), &[])).unwrap().files.len(), 64);
        let many = files(65);
        assert_eq!(
            card(&preview(many, &[])).err().unwrap(),
            "The fix can't be shown whole on one push card."
        );
        assert_eq!(
            card(&preview(vec![change("a\u{7}b")], &[])).err().unwrap(),
            "The fix can't be shown whole on one push card."
        );
        assert_eq!(
            card(&preview(vec![change("../x")], &[])).err().unwrap(),
            "The fix can't be shown whole on one push card."
        );
    }

    #[test]
    fn the_remote_is_origins_push_url_as_written_and_names_the_project() {
        let project: Ref = "gitlab:project:pay/api".parse().unwrap();
        let ok = |config: &[(&str, &str)]| {
            remote(&seen(config), &project).map(|r| r.as_str().to_owned())
        };
        assert_eq!(
            ok(&[("remote.origin.url", "git@gitlab.example:pay/api.git")]).unwrap(),
            "ssh://git@gitlab.example/pay/api.git"
        );
        assert_eq!(
            ok(&[("remote.origin.url", "https://gitlab.example/Pay/API.git/")]).unwrap(),
            "https://gitlab.example/Pay/API.git/"
        );
        assert_eq!(
            ok(&[
                ("remote.origin.url", "https://gitlab.example/pay/api.git"),
                (
                    "remote.origin.pushurl",
                    "ssh://git@gitlab.example:2222/pay/api.git"
                ),
                ("remote.backup.url", "https://elsewhere.example/x.git"),
            ])
            .unwrap(),
            "ssh://git@gitlab.example:2222/pay/api.git"
        );
        assert_eq!(
            ok(&[("remote.upstream.url", "git@h:pay/api")]).unwrap(),
            "ssh://git@h/pay/api"
        );
        for (config, words) in [
            (vec![], "Your repository has no remote to push the fix to."),
            (
                vec![
                    ("remote.a.url", "git@h:pay/api"),
                    ("remote.b.url", "git@h:pay/api"),
                ],
                "Your repository has several remotes and none is called origin, so where to push the fix can't be told.",
            ),
            (
                vec![("remote.origin.url", "http://h/pay/api.git")],
                "Your repository's remote origin isn't an ssh:// or https:// URL.",
            ),
            (
                vec![("remote.origin.url", "/srv/git/pay/api.git")],
                "Your repository's remote origin isn't an ssh:// or https:// URL.",
            ),
            (
                vec![("remote.origin.url", "git@h:~dana/pay/api.git")],
                "Your repository's remote origin isn't an ssh:// or https:// URL.",
            ),
            (
                vec![("remote.origin.url", "https://dana:secret@h/pay/api.git")],
                "Your repository's remote origin isn't a URL a push can use.",
            ),
            (
                vec![
                    ("remote.origin.url", "git@h:pay/api.git"),
                    ("remote.origin.url", "git@h2:pay/api.git"),
                ],
                "Your repository's remote origin has several URLs, so where to push the fix can't be told.",
            ),
            (
                vec![("remote.origin.url", "git@h:pay/web.git")],
                "Your repository's remote origin is h/pay/web, not the project pay/api.",
            ),
        ] {
            assert_eq!(ok(&config).err().unwrap(), words, "{config:?}");
        }
    }
}
