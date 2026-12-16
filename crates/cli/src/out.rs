//! What armctl prints on stdout. A reader that stops reading (`armctl events search | head -1`)
//! ends armctl quietly, exit 0; any other stdout error is said once on stderr, exit 74.

use std::fmt;
use std::io::{self, Write as _};

/// Prints its arguments and a newline, as `println!` does, through [`write`].
macro_rules! outln {
    ($($arg:tt)*) => {
        $crate::out::write(format_args!("{}\n", format_args!($($arg)*)))
    };
}

/// Prints its arguments, as `print!` does, through [`write`].
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::out::write(format_args!($($arg)*))
    };
}

/// Writes `args` to stdout and flushes it. A closed pipe ends armctl, exit 0, saying nothing;
/// another error is named on stderr, once, and ends it, exit 74 (`EX_IOERR`).
// Ending here is the point: whatever a command would print next has nowhere to go, and nothing
// it holds needs more than the kernel's closing.
#[allow(clippy::exit)]
pub(crate) fn write(args: fmt::Arguments<'_>) {
    let mut stdout = io::stdout().lock();
    if let Err(e) = stdout.write_fmt(args).and_then(|()| stdout.flush()) {
        if e.kind() == io::ErrorKind::BrokenPipe {
            std::process::exit(0);
        }
        let _ = writeln!(io::stderr(), "armctl: stdout: {e}");
        std::process::exit(74);
    }
}
