# gpui_platform_linux 0.3.0, with Wayland fixes

This is gpui_platform_linux 0.3.0 as crates.io ships it, plus two changes. The workspace's
`[patch.crates-io]` builds it in place of the published crate. The first commit that adds this
folder is the copy unchanged, so `git diff` against that commit shows the whole change.

## What changed

`src/linux/wayland/client.rs`:

- `drop_window` stops the key repeat when the closed window had the keyboard, as Leave does.
  A destroyed surface gets no Leave.
- A key release that arrives while no window has the keyboard still ends that key's repeat.
  Before, it returned before the repeat bookkeeping.
- Bind `xdg_toplevel_icon_manager_v1` when advertised by the compositor.

`src/linux/wayland/window.rs`:

- When `WindowParams::icon` is provided on an `xdg_toplevel` and the compositor advertises
  `xdg_toplevel_icon_manager_v1`, attach the square ARGB8888 icon (plus halved mip levels down to
  16 px and `app_id` as the icon name) via `xdg_toplevel_icon_v1` so Wayland taskbars and window
  switchers show the icon even for uninstalled runs.
- Skip redundant `xdg_toplevel::set_app_id` requests when `app_id` is unchanged.

## Why

1. On Wayland, Ctrl+W in Settings closes Settings. The release of W can then come before the
   compositor focuses main. The repeat timer, still running, sends the held Ctrl+W to main once it
   has the keyboard, 300 ms later at Olo's delay, and main closes too, so the app quits.
   `olo-screen key m3 Ctrl+W` in Settings did that every time; with the fix, main stays.
   gpui gives `is_held` to key listeners only, which run after bindings, so the app can't tell a
   repeat from a press.
2. Upstream GPUI 0.3.0 only forwards `WindowOptions::icon` to X11 `_NET_WM_ICON` and ignores it on
   Wayland.

## When this goes

Once a gpui_platform_linux release fixes key repeat after a window closes and implements
`xdg_toplevel_icon_v1`: remove this folder and its line in `[patch.crates-io]`, and re-verify both
Ctrl+W in Settings and the Wayland window icon.
