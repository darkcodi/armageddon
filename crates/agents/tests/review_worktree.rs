#![allow(clippy::unwrap_used)]
use armageddon_agents::git::review::{Error, repository};
use armageddon_proto::local_api::agents::review::ReviewDirectory;
use std::{
    fs,
    os::unix::fs::{MetadataExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

const GIT: &str = "/usr/bin/git";
fn git(dir: &Path) -> Command {
    let mut c = Command::new(GIT);
    c.current_dir(dir)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
        ]);
    c
}

fn output(c: &mut Command) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "fixture git failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn directory(path: &Path) -> ReviewDirectory {
    path.to_str().unwrap().to_owned().try_into().unwrap()
}

struct Repo {
    _temp: tempfile::TempDir,
    src: PathBuf,
    files: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let src = root.join("private source.git");
        let files = root.join("fixture");
        fs::create_dir(&files).unwrap();
        output(git(&root).args(["init", "--bare", "--template="]).arg(&src));
        Self {
            _temp: temp,
            src,
            files,
        }
    }

    fn diagnostic(&self) -> Result<[u8; 32], Error> {
        repository(&directory(&self.src))
    }
}
#[test]
fn settings_identity_is_the_two_directories_only_and_diagnostics_are_private() {
    let r = Repo::new();
    let mut bytes = Vec::new();
    for path in [&r.src, &r.src.join("objects")] {
        let m = path.metadata().unwrap();
        bytes.extend(m.dev().to_be_bytes());
        bytes.extend(m.ino().to_be_bytes());
    }
    assert_eq!(r.diagnostic().unwrap().as_slice(), bytes);
    assert!(repository(&directory(&r.files)).is_err());
    let link = r.src.with_file_name("private-name");
    symlink(&r.src, &link).unwrap();
    let err = repository(&directory(&link)).unwrap_err();
    assert!(!format!("{err:?} {err}").contains("private"));
    assert!(repository(&directory(&r.src.join("objects"))).is_err());
}

#[test]
fn rejects_indirect_stores_and_special_object_entries() {
    let r = Repo::new();
    for name in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
        "objects/pack/local.promisor",
    ] {
        let path = r.src.join(name);
        fs::write(&path, "private").unwrap();
        assert_eq!(r.diagnostic(), Err(Error::Repository));
        fs::remove_file(path).unwrap();
    }
    symlink(&r.files, r.src.join("objects/not-a-fanout")).unwrap();
    assert_eq!(r.diagnostic(), Err(Error::Repository));
}

#[test]
fn replacing_the_repo_or_its_objects_changes_identity() {
    let r = Repo::new();
    let original = r.diagnostic().unwrap();
    fs::rename(r.src.join("objects"), r.src.join("old")).unwrap();
    symlink("old", r.src.join("objects")).unwrap();
    assert!(r.diagnostic().is_err());
    fs::remove_file(r.src.join("objects")).unwrap();
    fs::create_dir(r.src.join("objects")).unwrap();
    let changed = r.diagnostic().unwrap();
    assert_ne!(original, changed);
    fs::rename(&r.src, r.src.with_file_name("first")).unwrap();
    output(
        git(&r.files)
            .args(["init", "--bare", "--template="])
            .arg(&r.src),
    );
    assert_ne!(r.diagnostic().unwrap(), changed);
}
