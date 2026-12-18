//! A preview's text as pieces with a look: plain, or a body written as Markdown for a target that
//! renders it (DESIGN §Behaviour, Previews). Only bold, italic, inline code and code blocks are
//! read; everything else, links and HTML included, stays as written. Your own @handle is tinted
//! wherever it stands; no other mention is read.

/// How a piece is drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub bold: bool,
    pub italic: bool,
    pub code: bool,
    /// Your own @handle.
    pub you: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub text: String,
    pub look: Look,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// Running text; a line break is a `\n` in a piece.
    Text(Vec<Piece>),
    /// A fenced code block, as written between its fences.
    Code(String),
}

/// `src` as written: one block, its line breaks kept, nothing read in it.
pub fn plain(src: &str) -> Vec<Block> {
    vec![Block::Text(vec![Piece {
        text: src.to_owned(),
        look: Look::default(),
    }])]
}

/// `src` read as Markdown's subset: paragraphs split at blank lines, a single line break joined
/// as a space (as GitLab and Jira draw it), fenced code blocks kept whole.
pub fn markdown(src: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut fence: Option<Vec<&str>> = None;
    let flush = |para: &mut Vec<&str>, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            blocks.push(Block::Text(inline(&para.join(" "))));
            para.clear();
        }
    };
    for line in src.lines() {
        let fenced = line.trim_start().starts_with("```");
        match &mut fence {
            Some(code) if fenced => {
                blocks.push(Block::Code(code.join("\n")));
                fence = None;
            }
            Some(code) => code.push(line),
            None if fenced => {
                flush(&mut para, &mut blocks);
                fence = Some(Vec::new());
            }
            None if line.trim().is_empty() => flush(&mut para, &mut blocks),
            None => para.push(line.trim_end()),
        }
    }
    // An unclosed fence is no fence: its lines are text, the fence's own line included.
    if let Some(code) = fence {
        let mut lines = vec!["```"];
        lines.extend(code);
        para.extend(lines);
    }
    flush(&mut para, &mut blocks);
    if blocks.len() > 1 {
        // Paragraphs one blank line apart, as one block of text where that's all there is.
        let mut merged: Vec<Block> = Vec::new();
        for block in blocks {
            match (merged.last_mut(), block) {
                (Some(Block::Text(pieces)), Block::Text(more)) => {
                    pieces.push(Piece {
                        text: "\n\n".to_owned(),
                        look: Look::default(),
                    });
                    pieces.extend(more);
                }
                (_, block) => merged.push(block),
            }
        }
        return merged;
    }
    blocks
}

/// A paragraph's inline marks: `code`, **bold**, *italic* and _italic_. A mark without its
/// closing twin is text.
pub(crate) fn inline(src: &str) -> Vec<Piece> {
    let chars: Vec<char> = src.chars().collect();
    let mut pieces: Vec<Piece> = Vec::new();
    let mut look = Look::default();
    let mut run = String::new();
    let push = |run: &mut String, look: Look, pieces: &mut Vec<Piece>| {
        if !run.is_empty() {
            pieces.push(Piece {
                text: std::mem::take(run),
                look,
            });
        }
    };
    // CommonMark's flanking: a mark opens before a non-space and closes after one.
    let solid = |j: Option<usize>| {
        j.and_then(|j| chars.get(j))
            .is_some_and(|c| !c.is_whitespace())
    };
    let closes = |from: usize, mark: &[char]| -> bool {
        (from..chars.len())
            .any(|j| chars.get(j..j + mark.len()) == Some(mark) && solid(j.checked_sub(1)))
    };
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        if c == '`' {
            if let Some(end) = (i + 1..chars.len()).find(|&j| chars.get(j) == Some(&'`')) {
                push(&mut run, look, &mut pieces);
                let code: String = chars.get(i + 1..end).unwrap_or_default().iter().collect();
                pieces.push(Piece {
                    text: code,
                    look: Look { code: true, ..look },
                });
                i = end + 1;
                continue;
            }
        } else if c == '*' && chars.get(i + 1) == Some(&'*') {
            let toggles = if look.bold {
                solid(i.checked_sub(1))
            } else {
                solid(Some(i + 2)) && closes(i + 3, &['*', '*'])
            };
            if toggles {
                push(&mut run, look, &mut pieces);
                look.bold = !look.bold;
                i += 2;
                continue;
            }
        } else if c == '*' || (c == '_' && at_word_edge(&chars, i)) {
            let toggles = if look.italic {
                solid(i.checked_sub(1))
            } else {
                solid(Some(i + 1)) && closes(i + 2, &[c])
            };
            if toggles {
                push(&mut run, look, &mut pieces);
                look.italic = !look.italic;
                i += 1;
                continue;
            }
        }
        run.push(c);
        i += 1;
    }
    push(&mut run, look, &mut pieces);
    pieces
}

/// An underscore opens or closes italic only at a word's edge: `snake_case` stays as it is.
fn at_word_edge(chars: &[char], i: usize) -> bool {
    let word = |c: Option<&char>| c.is_some_and(|c| c.is_alphanumeric());
    let before = i.checked_sub(1).and_then(|j| chars.get(j));
    !(word(before) && word(chars.get(i + 1)))
}

/// `blocks` with each exact `@handle` of yours marked: the token alone, not a longer handle it
/// starts, nor an email address it ends.
pub fn tint(blocks: Vec<Block>, handle: Option<&str>) -> Vec<Block> {
    let Some(handle) = handle.filter(|h| !h.is_empty()) else {
        return blocks;
    };
    let token = format!("@{handle}");
    blocks
        .into_iter()
        .map(|block| match block {
            Block::Text(pieces) => Block::Text(
                pieces
                    .into_iter()
                    .flat_map(|p| split_token(p, &token))
                    .collect(),
            ),
            code => code,
        })
        .collect()
}

fn split_token(piece: Piece, token: &str) -> Vec<Piece> {
    if piece.look.code {
        return vec![piece];
    }
    let handle_char = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-');
    let text = piece.text;
    let mut out = Vec::new();
    let mut from = 0;
    let mut search = 0;
    while let Some(found) = text.get(search..).and_then(|rest| rest.find(token)) {
        let at = search + found;
        let end = at + token.len();
        let before_ok = text
            .get(..at)
            .and_then(|s| s.chars().next_back())
            .is_none_or(|c| !handle_char(c));
        let after_ok = text
            .get(end..)
            .and_then(|s| s.chars().next())
            .is_none_or(|c| !handle_char(c));
        if before_ok && after_ok {
            if let Some(lead) = text.get(from..at).filter(|s| !s.is_empty()) {
                out.push(Piece {
                    text: lead.to_owned(),
                    look: piece.look,
                });
            }
            out.push(Piece {
                text: token.to_owned(),
                look: Look {
                    you: true,
                    ..piece.look
                },
            });
            from = end;
        }
        search = end;
    }
    if let Some(rest) = text.get(from..).filter(|s| !s.is_empty()) {
        out.push(Piece {
            text: rest.to_owned(),
            look: piece.look,
        });
    }
    out
}

/// The text the blocks draw, joined: for a test, what a person would read.
#[cfg(test)]
pub fn read(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|b| match b {
            Block::Text(pieces) => pieces.iter().map(|p| p.text.as_str()).collect(),
            Block::Code(code) => code.clone(),
        })
        .collect::<Vec<String>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn looks(blocks: &[Block]) -> Vec<(String, Look)> {
        blocks
            .iter()
            .flat_map(|b| match b {
                Block::Text(pieces) => pieces.iter().map(|p| (p.text.clone(), p.look)).collect(),
                Block::Code(code) => vec![(
                    code.clone(),
                    Look {
                        code: true,
                        ..Look::default()
                    },
                )],
            })
            .collect()
    }

    const BOLD: Look = Look {
        bold: true,
        italic: false,
        code: false,
        you: false,
    };
    const CODE: Look = Look {
        bold: false,
        italic: false,
        code: true,
        you: false,
    };
    const YOU: Look = Look {
        bold: false,
        italic: false,
        code: false,
        you: true,
    };
    const PLAIN: Look = Look {
        bold: false,
        italic: false,
        code: false,
        you: false,
    };

    #[test]
    fn event_text_is_drawn_as_text() {
        let src = "<b>Approve</b> **now** [docs](https://x.test) `rm -rf` @zzz, not @zzzz or a@zzz";
        let blocks = tint(plain(src), Some("zzz"));
        assert_eq!(read(&blocks), src, "every character as written");
        assert_eq!(
            looks(&blocks),
            [
                (
                    "<b>Approve</b> **now** [docs](https://x.test) `rm -rf` ".to_owned(),
                    PLAIN
                ),
                ("@zzz".to_owned(), YOU),
                (", not @zzzz or a@zzz".to_owned(), PLAIN),
            ]
        );
    }

    #[test]
    fn markdown_is_read_only_where_the_body_is_markdown() {
        let src = "The fix is in **pay/api!123**. Refunds now round\nhalf-even, and the\n`0.005` cases have tests.";
        assert_eq!(
            looks(&markdown(src)),
            [
                ("The fix is in ".to_owned(), PLAIN),
                ("pay/api!123".to_owned(), BOLD),
                (". Refunds now round half-even, and the ".to_owned(), PLAIN),
                ("0.005".to_owned(), CODE),
                (" cases have tests.".to_owned(), PLAIN),
            ]
        );
        // The same body, plain: as written.
        assert_eq!(looks(&plain(src)), [(src.to_owned(), PLAIN)]);
    }

    #[test]
    fn links_html_and_unclosed_marks_stay_literal() {
        let src = "See [the MR](https://x.test) <i>now</i>, 2 * 3 and snake_case_name **open";
        assert_eq!(looks(&markdown(src)), [(src.to_owned(), PLAIN)]);
        let italic = looks(&markdown("an _aside_ and *more*"));
        assert_eq!(
            italic.iter().filter(|(_, l)| l.italic).count(),
            2,
            "{italic:?}"
        );
    }

    #[test]
    fn a_fence_is_a_code_block() {
        let blocks = markdown("Run:\n```\ncargo test\n  -p x\n```\nThen look.");
        assert_eq!(
            blocks,
            [
                Block::Text(vec![Piece {
                    text: "Run:".into(),
                    look: PLAIN
                }]),
                Block::Code("cargo test\n  -p x".into()),
                Block::Text(vec![Piece {
                    text: "Then look.".into(),
                    look: PLAIN
                }]),
            ]
        );
    }
}
