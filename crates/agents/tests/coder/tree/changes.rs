//! No shell, checkout configuration, external account or user repository.
use armageddon_agents::git::coder::{
    Parked,
    changes::{Change, Changes, Ending},
};
use armageddon_proto::requests::FileStatus;
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsString},
    os::unix::ffi::OsStringExt,
};

use super::*;

struct Case {
    f: Repo,
    r: Receipt,
    p: Parked,
}

impl Case {
    async fn new() -> Self {
        Self::from(Repo::new()).await
    }
    async fn from(f: Repo) -> Self {
        let r = f.create().await.unwrap();
        let p = r.recover(&f.root, &f.source, f.binding()).unwrap();
        Self { f, r, p }
    }
    fn file(&self, name: &str) -> PathBuf {
        self.p.cwd().join(name)
    }
    fn set(&self, name: &str, bytes: impl AsRef<[u8]>) {
        fs::write(self.file(name), bytes).unwrap();
    }
    async fn capture(&self) -> Result<Changes, Error> {
        self.r
            .changes(
                &self.f.root,
                Path::new(GIT),
                &self.f.source,
                self.f.binding(),
                &self.p,
            )
            .await
    }
    async fn id(&self) -> [u8; 32] {
        self.capture().await.unwrap().identity()
    }
}

fn change<'a>(list: &'a Changes, name: &str) -> &'a Change {
    list.files().iter().find(|c| c.path == name).unwrap()
}

#[tokio::test]
async fn raw_bytes_and_ignored_paths_are_reviewed_without_changing_the_checkout() {
    let c = Case::new().await;
    let empty = c.capture().await.unwrap();
    assert!(empty.files().is_empty());
    c.set(".gitignore", "ignored*\n");
    c.set("ignored draft", "do not publish\n");
    c.set("plain", "exact\nnew\r\nbytes");
    fs::remove_file(c.file("src/run")).unwrap();
    c.set("-empty", "");

    let admin = c.f.dir().join("meta");
    let index = fs::read(admin.join("index")).unwrap();
    let refs = git(&c.f.src, &["show-ref"], "");
    let list = c.capture().await.unwrap();
    assert_ne!(list.identity(), empty.identity());
    assert_eq!(
        list.files()
            .iter()
            .map(|c| c.path.as_str())
            .collect::<Vec<_>>(),
        ["-empty", ".gitignore", "ignored draft", "plain", "src/run"]
    );
    let added = change(&list, "-empty");
    assert_eq!(added.status, FileStatus::Added);
    assert!(added.lines.is_empty() && added.old.is_none() && added.new.unwrap().bytes == 0);
    let draft = change(&list, "ignored draft");
    assert_eq!(draft.status, FileStatus::Added);
    assert_eq!(draft.lines[0].text, "do not publish");
    let deleted = change(&list, "src/run");
    assert_eq!(deleted.status, FileStatus::Deleted);
    assert!(deleted.old.unwrap().executable && deleted.new.is_none());
    assert_eq!(deleted.lines[1].old, Some(2));
    assert_eq!(deleted.lines[1].new, None);
    let plain = change(&list, "plain");
    assert_eq!(plain.status, FileStatus::Modified);
    assert_eq!(
        plain.old.unwrap().sha256,
        <[u8; 32]>::from(Sha256::digest(CONTENT))
    );
    assert_eq!(
        plain.new.unwrap().sha256,
        <[u8; 32]>::from(Sha256::digest(b"exact\nnew\r\nbytes"))
    );
    assert_eq!(
        plain
            .lines
            .iter()
            .map(|l| (l.old, l.new, l.text.as_str()))
            .collect::<Vec<_>>(),
        [
            (Some(1), Some(1), "exact"),
            (Some(2), None, "bytes"),
            (None, Some(2), "new"),
            (None, Some(3), "bytes")
        ]
    );
    assert!(plain.lines[1].ending == Ending::Lf);
    assert!(plain.lines[2].ending == Ending::CrLf);
    assert!(plain.lines[3].ending == Ending::None);
    assert_eq!(c.id().await, list.identity());
    assert_eq!(
        fs::read_to_string(c.file("plain")).unwrap(),
        "exact\nnew\r\nbytes"
    );
    assert!(!c.file("src/run").exists());
    assert_eq!(fs::read(admin.join("index")).unwrap(), index);
    assert_eq!(git(&c.f.src, &["show-ref"], ""), refs);
    assert_eq!(git(c.p.cwd(), &["show", "HEAD:plain"], ""), "exact\nbytes");
    c.set("ignored draft", "do not include\n");
    assert_ne!(c.id().await, list.identity());
    c.set(".gitattributes", "* -diff -text\n");
    assert_eq!(
        change(&c.capture().await.unwrap(), ".gitattributes").status,
        FileStatus::Modified
    );
}

#[tokio::test]
async fn file_and_full_identities_track_modes_names_content_and_lease_generation() {
    let c = Case::from(Repo::make("sha256", "100755")).await;
    let clean = c.id().await;
    fs::set_permissions(c.file("plain"), fs::Permissions::from_mode(0o755)).unwrap();
    let diff = c.capture().await.unwrap();
    let mode = change(&diff, "plain");
    assert!(!mode.old.unwrap().executable && mode.new.unwrap().executable);
    assert!(mode.lines.is_empty());
    assert_ne!(clean, diff.identity());
    fs::set_permissions(c.file("plain"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(clean, c.id().await);
    c.set("plain", "exact\nbytes");
    let missing = c.id().await;
    c.set("plain", "exact\nbytes\r\n");
    let crlf = c.id().await;
    assert_ne!(missing, crlf);
    assert_ne!(clean, missing);
    assert_ne!(clean, crlf);
    c.set("plain", CONTENT);
    fs::rename(c.file("plain"), c.file("日本語 + :[1]")).unwrap();
    let renamed = c.capture().await.unwrap();
    assert_eq!(renamed.files().len(), 2);
    assert_eq!(change(&renamed, "日本語 + :[1]").status, FileStatus::Added);
    assert_eq!(change(&renamed, "plain").status, FileStatus::Deleted);
    fs::rename(c.file("日本語 + :[1]"), c.file("other")).unwrap();
    assert_ne!(c.id().await, renamed.identity());
    fs::rename(c.file("other"), c.file("plain")).unwrap();
    assert_eq!(clean, c.id().await);
    // Change only the private checkout generation, keeping the exact
    // source, session, commit and file contents.
    let root = c.f.root.with_file_name("second");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let program = Path::new(GIT);
    let binding = c.f.binding();
    let source = &c.f.source;
    let r = coder::create(&root, program, source.clone(), binding, |_| async { true })
        .await
        .unwrap();
    let other = r.recover(&root, source, binding).unwrap();
    let fresh = r
        .changes(&root, program, source, binding, &other)
        .await
        .unwrap();
    assert_ne!(clean, fresh.identity());
    assert!(
        c.r.changes(
            &c.f.root,
            Path::new(GIT),
            &c.f.source,
            c.f.binding(),
            &other
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn an_untrusted_entry_cannot_hide_beside_an_ordinary_edit() {
    let c = Case::new().await;
    c.set("plain", "ordinary\n");
    let plain = c.id().await;
    let special = c.file("extra");
    symlink("../meta/config", &special).unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Changes));
    fs::remove_file(&special).unwrap();
    fs::hard_link(c.file("plain"), &special).unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Changes));
    fs::remove_file(&special).unwrap();
    let name = CString::new(special.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a live, NUL-terminated path inside this test's private tree.
    #[allow(unsafe_code)]
    let result = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
    assert_eq!(result, 0);
    assert_eq!(c.capture().await.err(), Some(Error::Changes));
    fs::remove_file(&special).unwrap();
    fs::create_dir(c.file("src/.git")).unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Changes));
    fs::remove_dir(c.file("src/.git")).unwrap();
    for name in ["path\nline", "foo\\bar", "trailing ", ".GIT.", "a\u{202e}b"] {
        c.set(name, "ignored?");
        assert_eq!(c.capture().await.err(), Some(Error::Changes));
        fs::remove_file(c.file(name)).unwrap();
    }
    let invalid = c.p.cwd().join(OsString::from_vec(vec![0xff]));
    if fs::write(&invalid, b"data").is_ok() {
        assert_eq!(c.capture().await.err(), Some(Error::Changes));
        fs::remove_file(invalid).unwrap();
    }
    for bytes in [
        &b"x\0y"[..],
        b"bad\xff",
        b"bare\rreturn",
        b"\x1b[0m",
        "\u{202e}".as_bytes(),
    ] {
        c.set("extra", bytes);
        assert_eq!(c.capture().await.err(), Some(Error::Changes));
    }
    fs::remove_file(&special).unwrap();
    assert_eq!(c.id().await, plain);
    fs::rename(c.file("plain"), c.file("PLAIN")).unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Changes));
}

#[tokio::test]
async fn limits_reject_the_entire_review_including_newline_dense_input() {
    let c = Case::new().await;
    c.set("extra", "\n".repeat(1000));
    assert_eq!(c.capture().await.unwrap().files()[0].lines.len(), 1000);
    c.set("extra", "\n".repeat(1 << 20));
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
    c.set("extra", "x".repeat(501));
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
    c.set("extra", format!("{}\n", "\t".repeat(400)).repeat(500));
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
    fs::File::create(c.file("extra"))
        .unwrap()
        .set_len((8 << 20) + 1)
        .unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
    c.set("extra", vec![b'a'; (1 << 20) + 1]);
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
    fs::remove_file(c.file("extra")).unwrap();
    for i in 0..64 {
        c.set(&format!("new-{i}"), "");
    }
    assert_eq!(c.capture().await.unwrap().files().len(), 64);
    c.set("one-more", "");
    assert_eq!(c.capture().await.err(), Some(Error::Limit));
}

#[tokio::test]
async fn drift_in_registration_or_private_administration_invalidates_review() {
    let mut c = Case::new().await;
    c.set("plain", "review\n");
    let clean = c.id().await;
    c.f.source.current.registration[0] ^= 1;
    assert_eq!(c.capture().await.err(), Some(Error::Binding));
    c.f.source.current.registration[0] ^= 1;
    let index = c.f.dir().join("meta/index");
    let bytes = fs::read(&index).unwrap();
    fs::write(&index, b"staged").unwrap();
    assert_eq!(c.capture().await.err(), Some(Error::Directory));
    assert_eq!(fs::read(&index).unwrap(), b"staged");
    fs::write(&index, bytes).unwrap();
    assert_eq!(c.id().await, clean);
    c.set(".git", "gitdir: somewhere else\n");
    assert_eq!(c.capture().await.err(), Some(Error::Directory));
}
