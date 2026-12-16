# S2: a terminal in our own GPUI element

Throwaway code for spike S2 (plan §4, M0): can our own GPUI element host a full-screen TUI through
`alacritty_terminal`, or is another candidate better? It is answered when `claude --resume <id>`
is usable in the app.

Run on 2026-12-16 on the Fedora host (Linux 7.2, AMD Radeon through RADV, Wayland), on an Agent
Screen at 1×, with Claude Code 2.1.348 and Haiku.

## The answer

**Yes: `alacritty_terminal` =0.26.0 under our own GPUI element.** `claude --resume <id>` runs in it
in full: the trust prompt, the transcript, streaming, its own mouse selection, the mode cycle,
paste, `/exit`. All nine items below work. It costs under 1 ms of main-thread work a frame and
0.2% of a core while Claude Code streams.

| Candidate | Licence | Verdict |
| --- | --- | --- |
| `alacritty_terminal` 0.26.0 under our own element | Apache-2.0 (its graph passes our `deny.toml`) | **The answer.** It is Alacritty's own parser, grid, scrollback, selection and PTY. Keys, mouse reports, paste and drawing are ours: 2,305 lines in `src/` here, tests and palette included |
| `gpui-libghostty` 0.4.1 | MIT | Out. It loads libghostty (Zig and C) at run time and draws into an EGL Wayland surface of its own, not through GPUI. It has no macOS |
| `boltz-terminal` 0.3.3 | Apache-2.0 | Out. It is built on `gpui` ^0.2.2, and we pin =0.3.0 |
| `bezel-terminal` 0.3.1 | MIT | Out as a dependency. It is `alacritty_terminal` 0.26 on `bezel-gpui` 0.4.0, a repackaged Zed GPUI, a second copy beside ours. Its element was read as a reference; nothing was copied |

## How it's built

- **The PTY is alacritty's own:** `tty::new`, and `EventLoop::spawn` reads it on a thread of
  its own and parses into `Arc<FairMutex<Term>>`. Nothing runs on GPUI's executor except draining
  a `flume` channel of events (new content, the title, OSC 52, the exit) and calling `notify`.
- **Answers to the program's queries never wait for a frame.** Device attributes, the cursor's
  position, OSC 4/10/11/12 colours and the text area's size are written back on the reader's
  side.
- **The element** (`src/view.rs`) paints from `renderable_content()` each frame:
  - one quad per run of equal background;
  - one shaped line per run of equal style, with every glyph at its cell (`force_width`);
  - a wide character on its own;
  - the selection, and the cursor.
- **The bytes** (`src/input.rs`, pure functions, table-tested):
  - xterm's keys;
  - the kitty keyboard protocol when the program pushes it;
  - SGR (1006) and X10 mouse reports for 1000, 1002 and 1003;
  - bracketed paste with ESC stripped;
  - focus reports (1004).
- **The app keeps a few keys:** Ctrl-Shift-C, Ctrl-Shift-V and Ctrl-Shift-Q (⌘C, ⌘V and ⌘Q on a
  Mac), and Shift-PageUp and Shift-PageDown. Everything else goes to the program, Ctrl-C and
  Ctrl-Q included.
- **Committed text** (an IME's, compose's, a dead key's, or text the keymap can't type) comes
  through an `EntityInputHandler`. Without one GPUI drops it (finding 2).
- **The font** is JetBrains Mono 12/20 with ligatures off.
- **Colours:** the palette below, from the theme's tokens.

## Item by item

| Item | Result | How it was checked |
| --- | --- | --- |
| Colours, 256 and true colour | Works | A script with the 16, the 216 cube, the 24 greys, a true-colour ramp, and bold, italic, underline, curly underline, dim, inverse and strikethrough. Pictures in both modes. Claude Code's own colours are right |
| Cursor: shapes and blinking | Works | DECSCUSR 1–6 in turn, three pictures each: block, underline and beam, blinking and steady. Claude Code shows a steady block. The cursor goes hollow when the window is inactive |
| Resize: reflow and SIGWINCH | Works | Claude Code redraws at each width and wraps its reply. In a PTY test, a WINCH trap prints the new `stty size` |
| Scrollback: wheel and keyboard | Works | In a shell, the wheel scrolls back and Shift-PageUp pages back; typing returns to the bottom. In Claude Code (alternate screen, mouse on), the wheel and PageUp scroll its transcript, and Ctrl-End jumps back |
| Selection and copy | Works | In a shell: drag, double-click for a word, triple-click for a line, then Ctrl-Shift-C; `wl-paste` gives the text, and the primary selection has it on release. In Claude Code, which takes the mouse, its own selection copies through OSC 52, which reaches the clipboard. Shift-drag (our selection over a program's mouse) is built but wasn't tried on the screen: the screen can't hold Shift through a drag |
| Paste, bracketed | Works | Three lines pasted into Claude Code show as one "[Pasted text #1 +3 lines]". A PTY test reads `ESC[200~a␊b ESC[201~` through `od`. An ESC inside pasted text is taken out, so it can't end the bracket |
| Mouse, where the TUI asks | Works | Claude Code turns on 1003 and 1006. Its drag-to-select and wheel work. A script with 1000, 1002 and 1006 shows press, release, right button, drag motion and the wheel, all as SGR reports |
| Alternate screen | Works | A shell line before Claude Code, Claude Code on the alternate screen, `/exit`, and the shell's lines are back as they were |
| Keyboard: modifiers, function keys, kitty | Works | A key-echo script shows F1–F12, Shift-F5, arrows with Ctrl and Alt, Home, End, PageUp, Delete, Alt-x, Ctrl-a, Escape, Backspace, Ctrl-Backspace, Shift-Tab and Enter, each as xterm sends it. Claude Code pushes kitty flags 1 and 4: there Ctrl-C arrives as `CSI 99;5u` and clears the prompt, and Shift-Tab cycles its modes. **Ctrl-C reaches the program, and the app stays open.** `é`, `ü` and `日` arrive as UTF-8 |

**What Claude Code asks for**, logged as it starts and quits:
- first: bracketed paste (2004), focus reports (1004), and kitty flags 1 and 4;
- then: the alternate screen (1049), any-motion mouse (1003) with SGR (1006), and the cursor
  shown;
- on `/exit`: all of it popped.

It sets the window title (OSC 0) with a spinner, and copies through OSC 52.

**Dead keys:** the screen's keymap has none, so none was pressed. A dead key's letter, like an IME's
or compose's, comes as committed text through the input handler, the same path that `é` from
the screen took. A preedit shows underlined at the cursor. Full IME is outside S2.

## The cost

All runs:
- use release builds, a 1100×753 window, and a 147×36 grid;
- run on an Agent Screen, which paces frames at 30 Hz, so the 33.3 ms interval is the screen's
  pacing (as in S1);
- have two modes: "every frame" asks for a frame every frame, as S1 measured, and "natural" draws
  only when something changed, as in use;
- count the CPU of our process only: the window and the reader thread, not Claude Code.

| Case | Mode | Frames | Interval p50 / p99 (ms) | Work a frame p50 / p99 / max (ms) | CPU |
| --- | --- | --- | --- | --- | --- |
| Claude Code idle, 30 s | every frame | 900 | 33.3 / 35.3 | 0.26 / 0.79 / 29.9 | 0.69 s, 2.3% of a core |
| Claude Code idle, 30 s | natural | 8 | n/a | 0.28 / 7.9 / 7.9 | 0.03 s, 0.1% |
| Claude Code streaming a 900-word answer, 40 s | every frame | 1,201 | 33.3 / 34.0 | 0.51 / 0.71 / 8.9 | 1.17 s, 2.9% |
| The same, 75 s | natural | 73 | 210 (Claude Code redraws about 5 times a second) | 0.54 / 7.0 / 7.0 | 0.12 s, 0.2% |
| `cat` of a 50 MB log, coloured, 30 s | every frame | 900 | 33.3 / 41.0 | 0.78 / 7.3 / 61.6 | 2.28 s, 7.6%. 50 MB in 1.29 s |
| The same | natural | 17 | n/a | 3.2 / 37.9 / 37.9 | 0.63 s, 2.1%. 50 MB in 0.64 s |

- **No frame misses the screen's refresh while Claude Code streams.** Idle had one slow frame
  (the 15th, 30 ms), as Claude Code drew its first full screen, whose glyphs were all new. The
  flood's slow frame is its first.
- **Under the flood**, a frame can wait up to 38 ms for the terminal's lock while the reader
  parses. Alacritty itself shares this `FairMutex` design. The flood runs at 40–80 MB/s, and the
  text is never more than a frame behind.

## Findings for the product

1. **Alacritty's PTY passes on our whole environment, and adds to it.** `tty::Options.env` only
   adds; the child inherits the parent's variables plus `ALACRITTY_WINDOW_ID`, `WINDOWID`, `USER`
   and `HOME`. The spike runs the program as `/usr/bin/env -i KEY=VALUE… program`, with:
   - only `PATH`, `HOME`, `USER`, `LANG`, `LC_*`, `TMPDIR`, `CLAUDE_CONFIG_DIR` and the display's
     variables kept;
   - `TERM=xterm-256color` and `COLORTERM=truecolor` added.

   A PTY test checks that nothing else arrives. Open live must do the same, so a `CLAUDE*`,
   `OLO_ARMADA_*`, `ARMAGEDDON_*` or `ANTHROPIC_*` variable never reaches the resumed session.
2. **Text that comes as text needs an input handler.** Without an `EntityInputHandler`, GPUI drops
   committed text: here, `é` typed by the screen. That is also the path for an IME, compose and
   dead keys.
3. **Emoji don't draw.** `🚀✅` draw blank. Naming Noto Emoji (monochrome) as a fallback didn't
   help, any more than the system's COLRv1 Noto Color Emoji did. §7 already has this risk; it
   holds for the terminal too.
4. **Box-drawing and block characters should be drawn as shapes.** At a 20 px line, JetBrains
   Mono's glyphs leave a gap between rows: Claude Code's logo shows stripes, and a vertical line
   breaks at each row. Alacritty, WezTerm and Ghostty draw U+2500–U+259F themselves. The spike
   doesn't.
5. **The app ships JetBrains Mono Regular only.** Bold and italic came from the host's system
   fonts here. The product should bundle Bold, Italic and Bold Italic.
6. **Ligatures off:** `!=` shows as two characters (`FontFeatures::disable_ligatures`).
7. **The primary selection is Linux's alone** in GPUI. The macOS check caught a call to it, now
   behind `cfg`.
8. **A focus handle stays focused when its window goes inactive.** The hollow cursor and the
   1004 focus reports follow `observe_window_activation`.
9. **Claude Code takes a burst as typing.** Text with its Enter in one write doesn't submit; Enter
   as a write of its own does. That only matters for automation (the bench), never for a person.
10. **The kitty flag 4 (alternate keys) isn't encoded.** Claude Code asks for it, and it only adds
    the shifted key to `CSI u`. Nothing seen needed it.
11. **OSC 52 reads are refused**, so a program can't read the person's clipboard. Writes are
    taken.
12. **Answering the trust prompt** in the app's terminal works, as the plan says (§3.5, Trust for
    Open live).

## The palette

Proposed from the tokens. DESIGN decides.
- Dark: background `code-background` #1f1f21, foreground #ececee.
- Light: background #f7f7f9, foreground #1d1d1f.
- Selection: the accent at the selection token's alpha, over the background.
- 16–255: xterm's cube and greys.
- Dim: the colour a third of the way to the background (two-thirds the colour).
- A program's OSC 4/10/11 colours win.

Contrast is against the background (`s2-term --palette` prints this table).

| # | Colour | Dark | Contrast | Light | Contrast |
| --- | --- | --- | --- | --- | --- |
| 0 | black | `#3c3c40` | 1.50 | `#1d1d1f` | 15.73 |
| 1 | red: base.red | `#ff453a` | 4.83 | `#e0281f` | 4.37 |
| 2 | green: base.green | `#30d158` | 8.14 | `#1f8238` | 4.56 |
| 3 | yellow: base.yellow | `#ff9f0a` | 8.00 | `#d97e00` | 2.83 |
| 4 | blue: base.blue | `#0a6cf0` | 3.46 | `#0071e3` | 4.39 |
| 5 | magenta: base.magenta | `#bf5af2` | 4.67 | `#9a45c4` | 4.88 |
| 6 | cyan: base.cyan | `#66d4cf` | 9.31 | `#0f9488` | 3.50 |
| 7 | white | `#a0a0a6` | 6.33 | `#8a8a8f` | 3.21 |
| 8 | bright black | `#6e6e73` | 3.24 | `#626267` | 5.67 |
| 9 | bright red: fail-fg | `#ff6961` | 5.83 | `#d70015` | 5.03 |
| 10 | bright green: good-fg | `#4cd471` | 8.59 | `#1d7a34` | 5.05 |
| 11 | bright yellow: needs-fg | `#ffb340` | 9.23 | `#a05300` | 5.26 |
| 12 | bright blue: work-fg (link) | `#5ea2ff` | 6.34 | `#0066cc` | 5.20 |
| 13 | bright magenta: degr-fg | `#cf8cff` | 6.93 | `#8944ab` | 5.64 |
| 14 | bright cyan: base.cyan | `#66d4cf` | 9.31 | `#0f9488` | 3.50 |
| 15 | bright white | `#ececee` | 13.95 | `#d2d2d6` | 1.41 |
| | foreground | `#ececee` | 13.95 | `#1d1d1f` | 15.73 |
| | selection (behind foreground) | `#193660` | 10.24 | `#c6dcf5` | 11.99 |

- **Low by convention, as in every palette:** black on dark (0) and the whites on light (7 and
  15).
- **Under 4.5 and worth a second look:**
  - dark 4 (blue, 3.46) and 8 (3.24);
  - light 1 (4.37), 3 (yellow, 2.83), 4 (4.39) and 6 and 14 (cyan, 3.50).

  Claude Code uses the brights and true colour for nearly everything, so none of these showed in
  its screens.

## Pictures

`target/s2/` (not committed), all from the Agent Screen:
- in light and dark: `colours-*`, `claude-*`;
- in light: `alt-screen-back-light`, `claude-wheel-light`;
- in dark: `claude-streaming-dark`, `claude-selection-osc52-dark`, `resize-narrow-dark`,
  `paste-dark`, `keys-dark`, `cursor-shapes-dark` (the six styles, three pictures each),
  `cursor-hollow-unfocused-dark`, `mouse-sgr-dark`, `selection-dark`, `scrollback-dark`.

## Running it

```sh
cargo build --release
S2_APPEARANCE=dark target/release/s2-term --cwd DIR -- claude --resume ID --model haiku
target/release/s2-term --bench 30 -- PROGRAM…          # every frame for 30 s, then one JSON line
target/release/s2-term --bench-natural 30 --send-after 4 'TEXT' --send-after 4.6 '\r' -- PROGRAM…
target/release/s2-term --palette                         # the table above
cargo test --release                                     # 32 tests, 9 of them through a real PTY
```

`S2_APPEARANCE` pins the mode; otherwise it follows the system. Every PTY test waits at most
10 s, and each child prints a few lines.

**macOS:** `cargo check` and clippy pass for `aarch64-apple-darwin` with S1's placeholder. From
Linux, `gpui_platform_apple`'s build script writes no `stitched_shaders.metal`, so put an empty
file of that name in its `OUT_DIR`. Not run on a Mac.

**X11:** not run, for the same reason as S1 (the host lacks `libxkbcommon-x11-devel`). The
element has no Wayland-only code; the clipboard and the primary selection are GPUI's.

**Crates:** S1's pins, plus:
- `alacritty_terminal` =0.26.0 (default features off);
- `anyhow`, `serde_json` and `libc` (for `getrusage`).

`cargo deny check licenses bans sources` with the repository's `deny.toml` passes.
