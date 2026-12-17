//! The editor runs only once its identity is durable. A restart can then
//! prove of every started job either who its editor is, or that none ran.

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, PipeWriter, Read as _, Write as _},
    os::fd::{AsRawFd as _, OwnedFd},
};

/// Why a shell stands in front of the editor: its pid, process group and
/// start time must be recorded before it runs. A hook between fork and exec
/// can't wait for that, because spawn itself waits for the exec. So the
/// leader execs this stub, which waits on fd 3 for one line and then execs
/// the editor in its own place: the same pid, group and start time. EOF or
/// a read error, as when the daemon dies first, exits 126 without exec'ing.
pub const STUB: &str = r#"IFS= read -r _ <&3 || exit 126; exec 3<&-; exec "$@""#;
const SHELL: &str = "/bin/sh";

/// The child's side: the read end, close-on-exec in this process.
pub struct Gate(OwnedFd);

/// The parent's side. Dropping it without release closes the gate for good.
pub struct Release(Option<PipeWriter>);

pub fn gate() -> io::Result<(Gate, Release)> {
    let (read, write) = io::pipe()?;
    Ok((Gate(read.into()), Release(Some(write))))
}

impl Gate {
    /// The leader's command: the stub, then `program`. Add the program's
    /// own arguments after this. The launcher must start it in a process
    /// group of its own and report its pid.
    pub fn command(self, program: impl AsRef<OsStr>) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(SHELL);
        command.arg("-c").arg(STUB).arg("sh").arg(program);
        let fd = self.0;
        // SAFETY: between fork and exec this only calls dup2 or fcntl, both
        // async-signal-safe, and neither allocates, locks or blocks. The fd
        // is owned by the closure, so it stays open until the Command drops.
        #[allow(unsafe_code)]
        unsafe {
            command.pre_exec(move || {
                let raw = fd.as_raw_fd();
                // dup2 clears close-on-exec on its copy; fd 3 itself needs fcntl.
                let ok = if raw == 3 {
                    libc::fcntl(3, libc::F_SETFD, 0) != -1
                } else {
                    libc::dup2(raw, 3) != -1
                };
                if ok {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        command
    }

    /// For scripts that stand in for a launcher: true once released,
    /// false when the release was dropped. Blocks.
    pub fn opened(self) -> bool {
        let mut byte = [0; 1];
        matches!(File::from(self.0).read(&mut byte), Ok(1))
    }
}

impl Release {
    pub fn release(mut self) -> io::Result<()> {
        self.0.take().map_or(Ok(()), |mut w| w.write_all(b"\n"))
    }
}
