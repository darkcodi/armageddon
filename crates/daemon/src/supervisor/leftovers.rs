//! What an earlier run of the daemon left running: ended at start, from its records (SPEC §7.2).

use armageddon_proto::local_api::bridges::DaemonEvent;

use super::{Supervisor, group, lock, record, started};

impl Supervisor {
    /// Ends the copies of bridges an earlier run of the daemon left running (SPEC §7.2), from
    /// its records: a daemon SIGKILLed outside a service manager leaves them. Called once, at
    /// start, holding the data folder and before any bridge starts; all at once, so it takes
    /// one grace period (and the wait for their reaping) however many there are.
    ///
    /// A record's process is ended only if it lives with the start time recorded, in the boot
    /// recorded: a pid that is gone, or now another process's, is never signalled, and a record
    /// of another boot, or of none, is stale (a start time counts from boot on Linux). A pid that dies and is taken again
    /// between that read and the signal, within microseconds, is the risk taken. A record whose
    /// leader is gone signals nothing, even if members of its group live: without the leader
    /// nothing proves the group is ours. Every record goes.
    pub async fn end_leftovers(&self) {
        let dir = self.cfg.records.clone();
        let (records, others) = match record::all(&dir) {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "the bridges' records can't be read");
                return;
            }
        };
        for other in others {
            let _ = std::fs::remove_file(&other);
        }
        let boot = started::boot_id().ok();
        let mut ends = tokio::task::JoinSet::new();
        for record in records {
            // Of this boot, and the pid lives with its start: a record of another boot is stale,
            // as a start time counts from boot.
            let ours = boot.as_ref() == Some(&record.boot)
                && started::start_time(record.pid).is_ok_and(|start| start == record.start);
            let (cfg, log, dir) = (self.cfg.clone(), self.log_of(&record.bridge), dir.clone());
            ends.spawn(async move {
                if ours {
                    let left = group::end(record.pid, cfg.timing.grace).await;
                    tracing::info!(bridge = %record.bridge, pid = record.pid,
                        "ended the copy the last run left");
                    if left {
                        tracing::warn!(bridge = %record.bridge, pid = record.pid,
                            "the copy the last run left was still there after SIGKILL");
                    }
                    lock(&log).push_event(
                        cfg.clock.now(),
                        DaemonEvent::LeftoverEnded { pid: record.pid },
                    );
                }
                if let Err(e) = record::remove(&dir, &record.bridge) {
                    tracing::warn!(bridge = %record.bridge, error = %e,
                        "the bridge's process record couldn't be removed");
                }
            });
        }
        while ends.join_next().await.is_some() {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use armageddon_core::bridge_run::log::LogLine;
    use armageddon_proto::local_api::bridges::Event;

    use super::super::record::Record;
    use super::super::{BridgeId, SupervisorConfig, Timing};
    use super::*;

    fn supervisor(root: &Path, grace: Duration) -> Supervisor {
        Supervisor::new(SupervisorConfig {
            daemon_url: "http://127.0.0.1:47999".to_owned(),
            state_root: root.join("bridges"),
            records: root.join("run/groups"),
            inherited_env: Vec::new(),
            timing: Timing {
                grace,
                ..Timing::default()
            },
            clock: Arc::new(armageddon_core::clock::SystemClock),
            changes: Arc::new(crate::changes::Changes::new()),
        })
    }

    fn slack() -> BridgeId {
        "slack".parse().unwrap()
    }

    /// The daemon's events in the bridge's log.
    fn events(sup: &Supervisor, id: &BridgeId) -> Vec<DaemonEvent> {
        sup.log_since(id, 0, 100)
            .into_iter()
            .filter_map(|line| match line {
                LogLine::Daemon(d) => match d.event {
                    Event::Known(e) => Some(e),
                    Event::Other(_) => None,
                },
                _ => None,
            })
            .collect()
    }

    /// A process of this test's own, leading a group of its own, as a bridge would; reaped by a
    /// thread as soon as it ends, as its new parent would reap a leftover. Its streams are
    /// none of the test's, so one that outlives a failing test holds nothing of it.
    fn leftover(script: &str) -> (u32, std::thread::JoinHandle<std::process::ExitStatus>) {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        (pid, std::thread::spawn(move || child.wait().unwrap()))
    }

    fn recorded(root: &Path, pid: u32, start: u64) {
        record::write(
            &root.join("run/groups"),
            &Record {
                bridge: slack(),
                pid,
                start,
                boot: started::boot_id().unwrap(),
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn a_copy_the_last_run_left_is_ended_with_its_group_and_said_in_its_log() {
        let root = tempfile::tempdir().unwrap();
        let sup = supervisor(root.path(), Duration::from_secs(5));
        // A leader and a child in its group.
        let (pid, reaped) = leftover("sleep 60 & wait");
        recorded(root.path(), pid, started::start_time(pid).unwrap());
        let began = Instant::now();
        sup.end_leftovers().await;
        let status = reaped.join().unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM), "{status:?}");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "SIGTERM was enough"
        );
        assert!(!group::alive(pid), "the group is empty");
        assert_eq!(events(&sup, &slack()), [DaemonEvent::LeftoverEnded { pid }]);
        assert_eq!(record::all(&root.path().join("run/groups")).unwrap().0, []);
    }

    #[tokio::test]
    async fn a_copy_that_ignores_sigterm_is_killed_at_the_grace() {
        let root = tempfile::tempdir().unwrap();
        let sup = supervisor(root.path(), Duration::from_millis(300));
        let (pid, reaped) = leftover("trap '' TERM; sleep 60 & wait; sleep 60");
        // The trap is set once the shell runs its first command.
        std::thread::sleep(Duration::from_millis(200));
        recorded(root.path(), pid, started::start_time(pid).unwrap());
        sup.end_leftovers().await;
        assert_eq!(reaped.join().unwrap().signal(), Some(libc::SIGKILL));
        assert!(!group::alive(pid));
    }

    #[tokio::test]
    async fn a_stranger_or_a_gone_pid_is_never_signalled_and_its_record_goes() {
        let root = tempfile::tempdir().unwrap();
        let sup = supervisor(root.path(), Duration::from_millis(300));
        let dir = root.path().join("run/groups");
        // A process that was, and was reaped.
        let (gone, reaped) = leftover("exit 0");
        reaped.join().unwrap();
        record::write(
            &dir,
            &Record {
                bridge: "jira".parse().unwrap(),
                pid: gone,
                start: 1,
                boot: started::boot_id().unwrap(),
            },
        )
        .unwrap();
        std::fs::write(dir.join("stray"), b"{").unwrap();
        // A live stranger, recorded with its pid and another start: a process that took a
        // recorded pid. It is this test's own child, never the test itself: a stranger
        // signalled must not take the test's runner with it.
        let (stranger, reaped) = leftover("sleep 60");
        let theirs = started::start_time(stranger).unwrap();
        record::write(
            &dir,
            &Record {
                bridge: "wiki".parse().unwrap(),
                pid: stranger,
                start: theirs + 1,
                boot: started::boot_id().unwrap(),
            },
        )
        .unwrap();

        sup.end_leftovers().await;
        let lived = group::alive(stranger);
        // Ours to end, by its pid, before any assert: a failing test leaves nothing running.
        end_ours(&[(stranger, lived)]);
        reaped.join().unwrap();
        assert!(lived, "a stranger was signalled");
        assert_eq!(events(&sup, &"wiki".parse().unwrap()), []);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "every record goes"
        );
    }

    #[tokio::test]
    async fn a_record_of_another_boot_or_none_is_stale_though_its_pid_and_start_match() {
        let root = tempfile::tempdir().unwrap();
        let sup = supervisor(root.path(), Duration::from_millis(300));
        let dir = root.path().join("run/groups");
        // Live children of the test, recorded with their very pid and start: of another boot,
        // and of no boot (a record from before boots were kept).
        let (other, other_reaped) = leftover("sleep 60");
        let (none, none_reaped) = leftover("sleep 60");
        record::write(
            &dir,
            &Record {
                bridge: slack(),
                pid: other,
                start: started::start_time(other).unwrap(),
                boot: format!("not-{}", started::boot_id().unwrap()),
            },
        )
        .unwrap();
        std::fs::write(
            dir.join("jira"),
            serde_json::to_vec(&serde_json::json!({
                "bridge": "jira", "pid": none, "start": started::start_time(none).unwrap()
            }))
            .unwrap(),
        )
        .unwrap();

        sup.end_leftovers().await;
        let (other_lived, none_lived) = (group::alive(other), group::alive(none));
        // Ours to end, by pid, before any assert: a failing test leaves nothing running.
        end_ours(&[(other, other_lived), (none, none_lived)]);
        other_reaped.join().unwrap();
        none_reaped.join().unwrap();
        assert!(
            other_lived,
            "a process of this boot was signalled for another's"
        );
        assert!(none_lived, "a record of no boot was taken as this one's");
        assert_eq!(events(&sup, &slack()), []);
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            0,
            "both records go"
        );
    }

    /// SIGKILLs the test's own children that were seen alive, by pid: a child's reaper is
    /// joined only after this, so a pid seen alive is still that child's unless it ended in
    /// between.
    fn end_ours(children: &[(u32, bool)]) {
        for (pid, lived) in children {
            if *lived {
                let _ = std::process::Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
    }
}
