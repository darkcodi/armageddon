//! The test itself stands in for the editor. No model or project code runs.
use super::*;
use armageddon_agents::{
    git::coder::Parked,
    governor::RunId,
    playbook::coder::{
        plan::{Change, Coverage, Outcome},
        result::{Assessment, Current, Editor, Error as Refusal, Exit, NoReport, Proof, Run, bind},
    },
};

pub(super) struct Case {
    pub(super) f: Repo,
    pub(super) receipt: Receipt,
    id: RunId,
}

impl Case {
    pub(super) async fn new() -> Self {
        Self::with(Repo::new()).await
    }
    pub(super) async fn with(f: Repo) -> Self {
        let receipt = f.create().await.unwrap();
        Self {
            f,
            receipt,
            id: RunId::random(),
        }
    }
    pub(super) fn current(&self) -> Current<'_> {
        Current {
            root: &self.f.root,
            git: Path::new(GIT),
            source: &self.f.source,
            binding: self.f.binding(),
            receipt: &self.receipt,
            run: &self.id,
        }
    }
    fn lease(&self) -> Lease {
        let c = self.current();
        c.receipt
            .acquire(
                c.root,
                c.source,
                c.binding,
                RunRef(format!("{}/{}", c.binding.setup.session, c.run.as_str())),
            )
            .unwrap()
    }
    pub(super) fn start(&self) -> (Run, Editor) {
        bind(
            Repo::plan(&self.f.source.current),
            self.lease(),
            self.current(),
        )
        .unwrap()
    }
    pub(super) fn parked(&self) -> Result<Parked, Error> {
        let c = self.current();
        c.receipt.recover(c.root, c.source, c.binding)
    }
}

pub(super) fn answer(editor: &Editor, state: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "task":editor.prompt().nonce(),"change":state,"summary":"Private claim",
        "checks":[{"kind":"tests","outcome":"passed"},{"kind":"build","outcome":"failed"}]
    }))
    .unwrap()
}

#[tokio::test]
async fn claims_never_substitute_for_the_parked_files_or_verify_checks() {
    use Assessment::*;
    for (claim, edits, expected) in [
        ("changed", true, Edits),
        ("changed", false, ClaimedEditsOnly),
        ("unchanged", true, EditsDespiteUnchanged),
        ("unchanged", false, NoEdits),
        ("blocked", true, Blocked { edits: true }),
        ("blocked", false, Blocked { edits: false }),
    ] {
        let c = Case::new().await;
        let (run, editor) = c.start();
        let output = answer(&editor, claim);
        let path = editor.cwd().join("plain");
        if edits {
            fs::write(&path, "local change\n").unwrap();
        }
        editor.exited(Exit::Completed(&output));
        assert_eq!(c.parked().err(), Some(Error::Busy));
        let review = run.finish(c.current()).await.unwrap();
        assert_eq!(review.assessment(), expected);
        let report = review.claim().unwrap();
        assert!(report.binding == *c.f.binding());
        assert_eq!(report.summary, "Private claim");
        assert_eq!(report.coverage, Coverage::PartialUnverified);
        assert_eq!(report.reported_checks[0].outcome, Outcome::Passed);
        assert_eq!(report.reported_checks[1].outcome, Outcome::Failed);
        assert_eq!(review.observed().unwrap().files().len(), usize::from(edits));
        let parked = c.parked().unwrap();
        review
            .proof()
            .unwrap()
            .recheck(c.current(), &parked)
            .await
            .unwrap();
        assert_eq!(
            fs::read_to_string(path).unwrap(),
            if edits { "local change\n" } else { CONTENT }
        );
    }
}

#[tokio::test]
async fn replay_failure_or_missing_output_can_never_hide_edits() {
    for (expected, edits) in [
        (NoReport::Missing, false),
        (NoReport::Invalid, true),
        (NoReport::Failed, true),
        (NoReport::Stopped, true),
    ] {
        let c = Case::new().await;
        let (run, editor) = c.start();
        if edits {
            fs::write(editor.cwd().join("new"), "kept").unwrap();
        }
        let replay = serde_json::to_vec(&json!({
            "task":c.f.prepared.prompt().nonce(),"change":"changed","summary":"Earlier","checks":[]
        }))
        .unwrap();
        editor.exited(match expected {
            NoReport::Missing => Exit::Missing,
            NoReport::Invalid => Exit::Completed(&replay),
            NoReport::Failed => Exit::Failed,
            NoReport::Stopped => Exit::Stopped,
        });
        let review = run.finish(c.current()).await.unwrap();
        assert_eq!(review.claim().err(), Some(expected));
        assert_eq!(review.assessment(), Assessment::NoReport { edits });
        assert_eq!(review.observed().unwrap().files().len(), usize::from(edits));
    }
}

#[tokio::test]
async fn unsupported_and_over_limit_are_never_clean_or_reusable() {
    for (bytes, reason) in [(vec![0], Error::Changes), (vec![b'x'; 501], Error::Limit)] {
        let c = Case::new().await;
        let (run, editor) = c.start();
        let out = answer(&editor, "blocked");
        fs::write(editor.cwd().join("local"), &bytes).unwrap();
        editor.exited(Exit::Completed(&out));
        let review = run.finish(c.current()).await.unwrap();
        assert_eq!(review.assessment(), Assessment::Unavailable);
        assert_eq!(review.claim().unwrap().reported_change, Change::Blocked);
        assert_eq!(review.observed().err(), Some(reason));
        assert!(review.proof().is_none());
        assert_eq!(
            fs::read(c.parked().unwrap().cwd().join("local")).unwrap(),
            bytes
        );
    }
}

#[tokio::test]
async fn a_missing_exit_or_cancelled_consumer_cannot_release_an_editor() {
    for early in [false, true] {
        let c = Case::new().await;
        let (run, editor) = c.start();
        if early {
            let result =
                tokio::time::timeout(std::time::Duration::from_secs(2), run.finish(c.current()))
                    .await
                    .unwrap();
            assert_eq!(result.err(), Some(Refusal::Unconfirmed));
        } else {
            drop(run);
        }
        assert_eq!(c.parked().err(), Some(Error::Busy));
        fs::write(editor.cwd().join("local"), "still editing").unwrap();
        editor.exited(Exit::Stopped);
        assert_eq!(
            fs::read(c.parked().unwrap().cwd().join("local")).unwrap(),
            b"still editing"
        );
    }
    let c = Case::new().await;
    let (run, editor) = c.start();
    drop(editor);
    assert_eq!(
        run.finish(c.current()).await.err(),
        Some(Refusal::Unconfirmed)
    );
}

#[tokio::test]
async fn a_different_reservation_or_already_edited_checkout_cannot_bind() {
    let c = Case::new().await;
    let mut other = c.f.source.current.clone();
    other.selection[0] ^= 1;
    assert_eq!(
        bind(Repo::plan(&other), c.lease(), c.current()).err(),
        Some(Refusal::Authority)
    );
    let wrong = Current {
        run: &RunId::random(),
        ..c.current()
    };
    assert_eq!(
        bind(Repo::plan(&c.f.source.current), c.lease(), wrong).err(),
        Some(Refusal::Authority)
    );
    let lease = c.lease();
    fs::write(lease.cwd().join("earlier"), "preserve").unwrap();
    assert_eq!(
        bind(Repo::plan(&c.f.source.current), lease, c.current()).err(),
        Some(Refusal::Authority)
    );
    assert_eq!(
        fs::read(c.parked().unwrap().cwd().join("earlier")).unwrap(),
        b"preserve"
    );
}

#[tokio::test]
async fn the_writer_must_still_own_the_same_run_and_opt_in_after_exit() {
    for drift in ["run", "opt-in", "evidence", "generation"] {
        let c = Case::new().await;
        let (run, editor) = c.start();
        let out = answer(&editor, "changed");
        fs::write(editor.cwd().join("plain"), "preserve").unwrap();
        editor.exited(Exit::Completed(&out));
        let mut source = c.f.source.clone();
        let mut binding = c.f.binding().clone();
        let mut receipt = json!(c.receipt);
        let mut id = c.id.clone();
        match drift {
            "run" => id = RunId::random(),
            "opt-in" => source.current.opted_in = false,
            "evidence" => binding.candidate.revision += 1,
            _ => receipt["owner"]["generation"] = json!([0u8; 32].to_vec()),
        }
        let receipt = serde_json::from_value(receipt).unwrap();
        let current = Current {
            source: &source,
            binding: &binding,
            run: &id,
            receipt: &receipt,
            ..c.current()
        };
        assert_eq!(
            run.finish(current).await.err(),
            Some(Refusal::Authority),
            "{drift}"
        );
        assert_eq!(
            fs::read(c.parked().unwrap().cwd().join("plain")).unwrap(),
            b"preserve"
        );
    }
}

#[tokio::test]
async fn a_saved_observation_rechecks_authorities_and_every_ignored_edit() {
    let c = Case::new().await;
    let (run, editor) = c.start();
    let output = serde_json::to_vec(&json!({
        "task":editor.prompt().nonce(),"change":"changed","summary":"Private claim","checks":[]
    }))
    .unwrap();
    fs::write(editor.cwd().join(".gitignore"), "hidden\n").unwrap();
    fs::write(editor.cwd().join("hidden"), "private bytes").unwrap();
    editor.exited(Exit::Completed(&output));
    let result = run.finish(c.current()).await.unwrap();
    assert_eq!(result.claim().unwrap().coverage, Coverage::NoChecksReported);
    assert_eq!(result.observed().unwrap().files().len(), 2);
    let encoded = serde_json::to_string(result.proof().unwrap()).unwrap();
    assert!(
        encoded.len() < 512
            && !encoded.contains("hidden")
            && !encoded.contains("private")
            && !encoded.contains("claim")
    );
    let proof: Proof = serde_json::from_str(&encoded).unwrap();
    let parked = c.parked().unwrap();
    let current = c.current();
    proof.recheck(current, &parked).await.unwrap();
    let wrong = RunId::random();
    assert_eq!(
        proof
            .recheck(
                Current {
                    run: &wrong,
                    ..current
                },
                &parked
            )
            .await,
        Err(Refusal::Authority)
    );
    let mut source = c.f.source.clone();
    source.current.opted_in = false;
    assert_eq!(
        proof
            .recheck(
                Current {
                    source: &source,
                    ..current
                },
                &parked
            )
            .await,
        Err(Refusal::Authority)
    );
    let mut source = c.f.source.clone();
    source.current.registration[0] ^= 1;
    assert_eq!(
        proof
            .recheck(
                Current {
                    source: &source,
                    ..current
                },
                &parked
            )
            .await,
        Err(Refusal::Authority)
    );
    fs::write(parked.cwd().join("hidden"), "private edits").unwrap();
    assert_eq!(proof.recheck(current, &parked).await, Err(Refusal::Changed));
    fs::write(parked.cwd().join("hidden"), [0]).unwrap();
    assert_eq!(
        proof.recheck(current, &parked).await,
        Err(Refusal::Unavailable)
    );
}
