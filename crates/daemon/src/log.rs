//! The daemon's own log, through `tracing` (plan §3.1). Every line goes through
//! [`mask_all`] before it is written, so no bridge's token reaches a log (SPEC §4, §19),
//! whichever field, message or span it came in, and whichever crate wrote it.

use std::io::{self, Write};

use armageddon_core::token::mask_all;
use tracing::Level;
use tracing::subscriber::SetGlobalDefaultError;
use tracing_subscriber::fmt::MakeWriter;

/// The subscriber the daemon logs through: one line per event, at `level` and above, written to
/// `writer` with every token masked.
pub fn subscriber<W>(level: Level, writer: W) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_target(false)
        .with_writer(Redacting(writer))
        .finish()
}

/// Installs [`subscriber`] for the whole process. Fails if one is installed already.
pub fn init<W>(level: Level, writer: W) -> Result<(), SetGlobalDefaultError>
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    tracing::subscriber::set_global_default(subscriber(level, writer))
}

/// A [`MakeWriter`] that masks tokens: each event is gathered whole, masked, and written in one
/// call, so a token split across the formatter's writes is still found.
pub struct Redacting<W>(pub W);

impl<'a, W: MakeWriter<'a>> MakeWriter<'a> for Redacting<W> {
    type Writer = RedactingWriter<W::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingWriter {
            inner: self.0.make_writer(),
            buffer: Vec::new(),
        }
    }
}

/// One event's text, held until it is complete.
pub struct RedactingWriter<W: Write> {
    inner: W,
    buffer: Vec<u8>,
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(buf);
        Ok(buf.len())
    }

    /// Nothing goes out before the event is whole: a flush mid-event would let half a token
    /// through unmasked.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        if self.buffer.is_empty() {
            return;
        }
        let text = String::from_utf8_lossy(&self.buffer);
        // A log that can't be written has nowhere to say so.
        let _ = self.inner.write_all(mask_all(&text).as_bytes());
        let _ = self.inner.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_token_split_across_writes_is_masked() {
        let capture = Capture::default();
        let make = Redacting(move || capture.clone());
        let token = armageddon_core::token::Token::generate().unwrap();
        let (a, b) = token.expose().split_at(20);
        {
            let mut writer = make.make_writer();
            writer.write_all(b"token=").unwrap();
            writer.write_all(a.as_bytes()).unwrap();
            writer.flush().unwrap();
            writer.write_all(b.as_bytes()).unwrap();
            writer.write_all(b" end\n").unwrap();
        }
        let Redacting(make) = make;
        let written = String::from_utf8(make().0.lock().unwrap().clone()).unwrap();
        assert_eq!(written, "token=armb_[redacted] end\n");
    }

    #[test]
    fn every_field_message_and_span_is_masked() {
        let capture = Capture::default();
        let sink = capture.clone();
        let token = armageddon_core::token::Token::generate().unwrap();
        let t = token.expose();
        tracing::subscriber::with_default(subscriber(Level::INFO, move || sink.clone()), || {
            let span = tracing::info_span!("push", header = t);
            let _entered = span.enter();
            tracing::info!(path = %format!("/v1/{t}"), "got {t}");
            tracing::warn!(?token, debug = ?t, "debug");
        });
        let written = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert!(written.contains("armb_[redacted]"), "{written}");
        assert!(!written.contains(t.get(5..).unwrap()), "{written}");
        assert_eq!(written.lines().count(), 2, "{written}");
    }
}
