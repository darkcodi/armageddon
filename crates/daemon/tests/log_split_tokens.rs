//! The daemon's log writer masks a token split by characters drawn as nothing: in an event's
//! message and in a field, whatever invisible character stands inside it, nothing of its body is
//! written.

#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

use std::io;
use std::sync::{Arc, Mutex};

use armageddond::log::subscriber;
use tracing::Level;

/// What the writer was given.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl io::Write for Written {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

const BODY: &str = "QAFAKESECRETq8HkvXyZwPpLmNbVcXzQwErTyUiOpAs";

#[test]
fn a_split_token_is_written_without_its_body() {
    let token = format!("armb_{BODY}");
    for ins in ['\u{200B}', '\u{2060}', '\u{FEFF}', '\u{202E}'] {
        // After each of a, r, m, b; before the body; inside it.
        for at in [1, 2, 3, 4, 5, 6, 30] {
            let split: String = token
                .chars()
                .enumerate()
                .flat_map(|(i, c)| (i == at).then_some(ins).into_iter().chain([c]))
                .collect();
            let written = Written::default();
            let sink = written.clone();
            let log = subscriber(Level::INFO, move || sink.clone());
            tracing::subscriber::with_default(log, || {
                tracing::info!(state = %split, "a bridge said {split}");
            });
            let text = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
            assert_eq!(text.matches("armb_[redacted]").count(), 2, "{text:?}");
            let shown = armageddon_proto::text::without_escaped(&text);
            let chars: Vec<char> = BODY.chars().collect();
            for window in chars.windows(4) {
                let window: String = window.iter().collect();
                assert!(
                    !shown.contains(&window),
                    "U+{:04X} at {at}: {text:?}",
                    u32::from(ins)
                );
            }
        }
    }
}
