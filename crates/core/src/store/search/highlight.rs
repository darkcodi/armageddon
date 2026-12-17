//! The store's FTS index is contentless. Re-index just one retained event
//! in memory with the same tokenizer to recover the spelling of its hits.

use armageddon_proto::Event;
use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
use armageddon_proto::local_api::search::MAX_MATCHED;
use rusqlite::{Connection, params_from_iter};
use std::borrow::Cow;

use crate::store::{StoreError, events::searchable};

pub(super) struct Highlight(Connection);

impl Highlight {
    pub fn new() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "PRAGMA temp_store=MEMORY;
             CREATE VIRTUAL TABLE hit USING fts5(title,text,subject_title,actor,location,
                 tokenize='unicode61 remove_diacritics 2')",
        )?;
        Ok(Self(conn))
    }

    pub fn pieces(&mut self, event: &Event, fts: &str) -> Result<Vec<String>, StoreError> {
        let tx = self.0.transaction()?;
        let fields = searchable(event);
        // FTS5 tokenizes NUL as a separator but highlight truncates a
        // source fragment there. Use a one-byte separator in its place,
        // then read the matched ranges from the unmodified source below.
        let indexed = fields.iter().map(|field| {
            field.as_deref().map(|s| {
                if s.contains('\0') {
                    Cow::Owned(s.replace('\0', " "))
                } else {
                    Cow::Borrowed(s)
                }
            })
        });
        tx.execute(
            "INSERT INTO hit VALUES (?1,?2,?3,?4,?5)",
            params_from_iter(indexed),
        )?;
        let mut pieces = Vec::new();
        // Text first so an occurrence in the snippet survives the piece cap.
        for column in [1, 0, 2, 3, 4] {
            let Some(original) = &fields[column] else {
                continue;
            };
            let mut stmt = tx.prepare_cached(
                "SELECT highlight(hit,?1,'[',']'),highlight(hit,?1,'{','}')
                 FROM hit WHERE hit MATCH ?2",
            )?;
            let (a, b): (String, String) =
                stmt.query_row((column as i64, fts), |row| Ok((row.get(0)?, row.get(1)?)))?;
            extract(original, &a, &b, &mut pieces);
            if pieces.len() == MAX_MATCHED {
                break;
            }
        }
        // Rolling back also discards FTS shadow rows and index segments.
        tx.rollback()?;
        Ok(pieces)
    }
}

// Only bytes that differ between two otherwise identical highlights can
// be inserted markers. Even an exact copy of either delimiter in the
// source is identical in both outputs and cannot open or close a match.
fn extract(original: &str, a: &str, b: &str, pieces: &mut Vec<String>) {
    let mut offset = 0;
    let mut start = None;
    for (left, right) in a.bytes().zip(b.bytes()) {
        match (left, right) {
            (b'[', b'{') => start = Some(offset),
            (b']', b'}') => {
                if let Some(piece) = start.take().and_then(|i| original.get(i..offset)) {
                    let piece: String = piece.chars().take(MAX_LABEL_CHARS).collect();
                    if !piece.is_empty() && !pieces.contains(&piece) {
                        pieces.push(piece);
                        if pieces.len() == MAX_MATCHED {
                            break;
                        }
                    }
                }
            }
            _ => offset += 1,
        }
    }
}
