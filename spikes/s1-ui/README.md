# Spike S1: the UI stack (and S4's GUI half)

Throwaway code. The answers are in `docs/IMPLEMENTATION_PLAN.md`, §4 M0.

A Cargo workspace of its own (excluded from the main one), on GPUI 0.3.0 and
gpui-component 1.0.0, drawing frame `inbox-linux`, a dialog and a settings page
from fixtures, with `armageddon-theme.json` and `armageddon-states.json`, Inter
and JetBrains Mono, Lucide and our own icons.

```sh
oa slot exec build -- cargo build --locked            # Wayland only
oa slot exec build -- cargo build --locked -F x11     # needs libxkbcommon-x11-devel
cargo run -- --show inbox|settings|dialog
cargo run --release -- --bench 1000 --seconds 30 [--scroll]
```

| Variable | Does |
| --- | --- |
| `S1_APPEARANCE=light\|dark` | pins the mode; without it the app follows the system |
| `S1_CONTROLS=always` | draws the Linux window controls even when the compositor decorates the window (Olo's Agent Screens do) |

`--bench RATE` sends RATE pushes a second (about 1 KB of NDJSON each) through
a Unix socket pair. A reader thread parses them and feeds a bounded
`flume` channel; a GPUI task drains it with `recv_async` and inserts the cards
into a 10,000-row virtual list. At the end it prints one JSON line: frame
intervals, each frame's main-thread work, and push-to-view latency.

`cargo check --target aarch64-apple-darwin` from Linux needs one placeholder:
`gpui_platform_apple`'s build script tests `cfg(target_os = "macos")`, which
in a build script is the host, so it writes no `stitched_shaders.metal`. Put
any file of that name in its `OUT_DIR`; a check doesn't read it.
