# Armageddon UI mock

The visual reference for [`../DESIGN.md`](../DESIGN.md). The PNGs in [`png/`](png/) are the
deliverable. This folder is how they're made. **It contains no JavaScript**: the pages are
static HTML and CSS, put together by `mockgen.rs`, a zero-dependency Rust program.

```sh
# from the repository root
rustc -O --edition 2021 docs/design/mock/mockgen.rs -o target/mockgen

target/mockgen build             # out/<frame>.<theme>.html and out/index.html (a gallery)
target/mockgen render            # build, then png/<frame>.<theme>.png at 2× (headless Firefox)
target/mockgen render inbox ask  # only frames whose id contains "inbox" or "ask"
target/mockgen list              # frames, sizes and titles
target/mockgen tokens            # ../tokens/*.json from the CSS variables in src/app.css
target/mockgen frames            # the frame index at the end of ../DESIGN.md
target/mockgen serve             # build, then serve the clickable mock on http://127.0.0.1:8090/
target/mockgen serve 9000        # … on another port
```

**Clickable mock.** `serve` listens on 127.0.0.1 only. Open <http://127.0.0.1:8090/> for the
gallery, or *Start* for the Inbox. Buttons, rows, tabs, nav items and workstreams go to the frame
that shows what happens next. All of it is plain links: buttons use `formaction`, and there is
no script.
- **Viewer bar** (above the window, not part of the design): previous / next frame, dark ↔
  light, and **Show clickable areas**, which outlines every hotspot.
- **Adding links**: in `src/`, put `data-go="<frame id>"` on an element. `build` warns about
  ids that aren't frames.
- **After editing**: re-run `serve` (or `build` and reload).

The PNGs come from the `*.x2.html` copies, which have no links and no bar.

`render` needs Firefox. Each worker uses its own throwaway profile, and frames are captured at
twice their size with `zoom: 2`. Set `JOBS` to change the number of parallel workers (default
6), and `FIREFOX` to use another binary.

Without a server, `out/index.html` also works straight from disk after `build`.

## Layout

| Path | What |
| --- | --- |
| `src/app.css` | Tokens (CSS variables, dark and light) and every shared component. **The source of the token JSON** |
| `src/css/*.css` | Styles for one area: bridges, work (workstreams, board, briefing, first run), agents and pins, global (palette, settings, overlays) |
| `src/shell.html` | The window: title bar, sidebar, main view, Ask panel, status bar |
| `src/partials/` | Pieces several frames share (`{{name}}`) |
| `src/pages/` | One file per frame. A header (`title`, `group`, `size`, `attrs`, `from`, `css`, `shell`), then `<!-- @main -->`, `<!-- @ask -->`, `<!-- @overlay -->`, `<!-- @style -->` sections |
| `src/icons/` | The custom icons (24 px grid, 2 px stroke, like Lucide) |
| `vendor/fonts/` | Inter 4.1 and JetBrains Mono 2.304, both SIL OFL (licences beside them) |
| `vendor/lucide/` | The Lucide icons the frames use (ISC licence) |
| `out/` | Generated HTML (ignored by git) |
| `png/` | The exported frames |

Window state is set with attributes on the window element. That way one page can show focus
mode, the offline state, a rail sidebar or Linux window controls without copying markup:

| Attribute | Values |
| --- | --- |
| `data-nav` | The active nav item |
| `data-ws` | The active workstream |
| `data-sel` | The selected Inbox row |
| `data-focus` | `on` |
| `data-ask` | `open` |
| `data-os` | `mac` / `linux` |
| `data-sidebar` | `rail` |
| `data-service` | `offline` |
| `data-needs` | `none` |

Sample data follows BRIEF.md §10. "Now" is Tue 15 Dec 2026, 11:24.
