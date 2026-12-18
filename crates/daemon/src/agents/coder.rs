//! The local Coder's host in the daemon: its private root made before anything reads it, a
//! recovery before it takes a job, and a shutdown on every way out once it was built.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::git::coder::push::Transport;
use armageddon_agents::governor::{Admit, Wall};
use armageddon_agents::host::coder::{CoderHost, CoderStore, Config};

/// Git, by its full path: a Coder never finds it on PATH.
const GIT: &str = "/usr/bin/git";

/// How long one git that reaches a remote may run: long enough for the person to answer their
/// own askpass or key dialog, short enough that a hung remote never holds a Coder.
const GIT_DEADLINE: Duration = Duration::from_secs(120);

/// How the daemon's git reaches the person's remote, for the Coder and for an approved push:
/// with the daemon's own environment.
pub(crate) fn transport() -> Transport {
    Transport::new(GIT.into(), std::env::vars_os(), GIT_DEADLINE)
}

/// The Coder's root under `data`, the folder [`private_root`] makes: what an approved push
/// runs from. None while `data` can't be found.
pub(crate) fn root(data: &Path) -> Option<PathBuf> {
    Some(data.canonicalize().ok()?.join("coder"))
}

/// `<data>/coder`, only ours: made 0700, or an existing folder (never a link) set to 0700.
pub(in crate::agents) fn private_root(data: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let root = data.join("coder");
    match std::fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("Coder folder: {e}")),
    }
    let meta = std::fs::symlink_metadata(&root).map_err(|e| format!("Coder folder: {e}"))?;
    if !meta.is_dir() {
        return Err("Coder folder: not a folder.".into());
    }
    if meta.permissions().mode() & 0o7777 != 0o700 {
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("Coder folder: {e}"))?;
    }
    Ok(root)
}

/// Builds the host over `store`, then recovers what a crash left before any offer.
pub(super) async fn start(
    data: &Path,
    store: Arc<dyn CoderStore>,
    runtime: Arc<dyn Admit>,
    wall: Arc<dyn Wall>,
    transport: Transport,
) -> Result<CoderHost, String> {
    let data = data
        .canonicalize()
        .map_err(|_| "Coder folder unavailable.")?;
    let config = Config {
        root: private_root(&data)?,
        claude_tmp: data.join("claude-tmp"),
        git: transport.git().to_path_buf(),
        mask: armageddon_core::token::mask_all,
        transport,
    };
    recovered(CoderHost::new(store, runtime, wall, config)).await
}

/// Once built, the host is shut down on every way out: here when recovery fails.
async fn recovered(host: CoderHost) -> Result<CoderHost, String> {
    match host.recover().await {
        Ok(r) => {
            tracing::info!(
                interrupted = r.interrupted,
                settled = r.settled,
                killed = r.killed,
                uncertain = r.uncertain,
                discarded = r.discarded,
                unknown = r.unknown,
                "Coder recovered"
            );
            Ok(host)
        }
        Err(e) => {
            shutdown(&host).await;
            Err(format!("Coder recovery: {e}"))
        }
    }
}

pub(super) async fn shutdown(host: &CoderHost) {
    if let Err(e) = host.shutdown().await {
        tracing::warn!("Coder shutdown: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use armageddon_agents::governor::{Admitted, SystemWall, Ticket, Waiting};
    use armageddon_agents::host::coder::{
        Claim, Claimed, Draft, Editor, Error, Finish, Job, Kept, Key, Proposed, Snapshot, Write,
    };
    use armageddon_agents::host::{HostSessionId, StoreError};
    use armageddon_agents::runtime::{BoxFuture, RuntimeError};
    use armageddon_agents::{SessionId, governor::RunId};
    use std::time::Duration;

    /// A store whose recovery read fails; any other call fails the same way.
    struct Unreadable;

    fn no<T: Send + 'static>() -> Write<'static, T> {
        Box::pin(async { Err(StoreError::Failed("Coder unavailable.".into())) })
    }

    impl CoderStore for Unreadable {
        fn existing(&self, _: Key) -> Write<'_, Option<Claim>> {
            no()
        }
        fn claim(&self, _: Key, _: SessionId) -> Write<'_, Claimed> {
            no()
        }
        fn checkpoint(&self, _: Claim, _: Snapshot) -> Write<'_, bool> {
            no()
        }
        fn fresh(&self, _: Claim) -> Write<'_, Option<Job>> {
            no()
        }
        fn begin(
            &self,
            _: Claim,
            _: RunId,
        ) -> Write<'_, Option<armageddon_agents::governor::Reservation>> {
            no()
        }
        fn cancel(&self, _: Claim) -> Write<'_, ()> {
            no()
        }
        fn finish(&self, _: Finish) -> Write<'_, ()> {
            no()
        }
        fn kept(&self, _: Option<HostSessionId>, _: usize) -> Write<'_, Vec<Kept>> {
            no()
        }
        fn interrupt(&self, _: Claim) -> Write<'_, bool> {
            no()
        }
        fn retire(&self, _: Claim, _: jiff::Timestamp, _: Duration) -> Write<'_, bool> {
            no()
        }
        fn cleaned(&self, _: Claim) -> Write<'_, ()> {
            no()
        }
        fn spawned(&self, _: Claim, _: RunId, _: Editor) -> Write<'_, bool> {
            no()
        }
        fn settle(&self, _: Claim, _: Option<RunId>) -> Write<'_, bool> {
            no()
        }
        fn propose_push(&self, _: Claim, _: Draft) -> Write<'_, Proposed> {
            no()
        }
        fn refuse_draft(&self, _: Claim, _: String) -> Write<'_, Proposed> {
            no()
        }
    }

    struct Closed;

    impl Admit for Closed {
        fn admit(&self, _: Ticket) -> BoxFuture<'_, Result<Admitted, RuntimeError>> {
            Box::pin(async { Err(RuntimeError::Gone) })
        }
        fn waiting(&self, _: &str) -> Option<Waiting> {
            None
        }
    }

    /// A start that fails after the host was built shuts it down: nothing it kept takes an
    /// offer.
    #[tokio::test]
    async fn a_failed_recovery_shuts_the_host_it_built() {
        let data = tempfile::tempdir().unwrap();
        let config = Config {
            root: private_root(data.path()).unwrap(),
            claude_tmp: data.path().join("claude-tmp"),
            git: GIT.into(),
            mask: armageddon_core::token::mask_all,
            transport: transport(),
        };
        let host = CoderHost::new(
            Arc::new(Unreadable),
            Arc::new(Closed),
            Arc::new(SystemWall::new(jiff::tz::TimeZone::UTC)),
            config,
        );
        let kept = host.clone();
        let refused = recovered(host).await.err().unwrap();
        assert_eq!(
            refused,
            "Coder recovery: The local Coder job needs reconciliation."
        );
        let key = Key {
            bridge: "gitlab".parse().unwrap(),
            registration: [1; 16],
            pipeline: "gitlab:pipeline:pay/api#5531".parse().unwrap(),
            change: "gitlab:mr:pay/api!120".parse().unwrap(),
            generation: 1,
        };
        assert!(matches!(kept.offer(key).await, Err(Error::Closed)));
    }

    #[test]
    fn the_private_root_is_made_or_narrowed_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let root = private_root(data.path()).unwrap();
        assert_eq!(mode(&root), 0o700);
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(private_root(data.path()).unwrap(), root);
        assert_eq!(mode(&root), 0o700);
        std::fs::remove_dir(&root).unwrap();
        std::os::unix::fs::symlink(data.path(), &root).unwrap();
        assert!(private_root(data.path()).is_err());
    }
}
