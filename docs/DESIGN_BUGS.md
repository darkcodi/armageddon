# Design & UI Review

Audit and resolution log of the desktop UI across light and dark themes (`cargo run --locked -- --previews`), verified by an independent design audit and regression tests.

---

## P0 — Visual & Interaction Bugs

### 1. Collapsed sidebar unread dots collide with workstream sprites — **Fixed**
- **Where:** `src/live.rs`
- **Previews:** `previews/waiting-narrow.png`, `previews/waiting-narrow-dark.png`
- **Fix:** Positioned collapsed workstream waiting dots at `pos2(47., cy - 9.)` with radius `3.` when `!full` (keeping `pos2(w - 25., cy)` radius `3.5` when expanded), and unified collapsed Settings dirty dots to radius `3.`.
- **Regression test:** `live::tests::unread::collapsed_sidebar_workstream_waiting_dot_avoids_sprite`.

### 2. Password/token input placeholders render in the wrong font size — **Fixed**
- **Where:** `src/ui.rs`, `src/live/bridge.rs`, `src/live/bridge/protocol.rs`
- **Previews:** `previews/bridge-gitlab.png`, `previews/bridge-splunk.png`
- **Fix:** Extracted `Theme::password_input` using `RichText::new(hint).font(font(16., "R")).color(self.subtle)`, focus-ring border, and `clear_undoer()` + `store()`. Wired both built-in and protocol secret fields to use it.

### 3. Left-aligned ghost buttons indented off the left grid — **Fixed**
- **Where:** `src/ui.rs`, `src/live/bridge/builtin.rs`, `src/live/bridge.rs`, `src/live/review.rs`, `src/live/settings.rs`
- **Previews:** `previews/bridge-gitlab.png`, `previews/bridge-splunk.png`, `previews/edit.png`, `previews/workstream.png`
- **Fix:** Added `Theme::ghost_button` with dynamic measured width aligned cleanly to `x`, replacing fixed-width centered ghost buttons across `Advanced settings`, `Reject`, `Cancel`, `Put aside`, `Disconnect bridge`, and `Remove`.

### 4. Workstream picker popup clips "New workstream" in half — **Fixed**
- **Where:** `src/live/events.rs`
- **Previews:** `previews/relink.png`
- **Fix:** Snapped the scrollable list `max_height` to `272.` (`8 * 34px` rows) and pinned `"Send to Sorting Hat"` (when applicable) and `"New workstream"` outside the `ScrollArea` below a hairline divider.

### 5. Disabled buttons still display a pointing-hand cursor — **Fixed**
- **Where:** `src/ui.rs`
- **Fix:** `ButtonStyle::Disabled` uses `Sense::hover()` without `CursorIcon::PointingHand`, preventing misleading hover cursors and keyboard focus on disabled actions.
- **Regression test:** `ui::tests::disabled_button_does_not_fire_clicks_or_show_pointer_cursor`.

### 6. Workstream settings gear button lacks active state and wipes folder edits on repeat click — **Fixed**
- **Where:** `src/live.rs`, `src/live/events.rs`
- **Previews:** `previews/workstream-settings.png`, `previews/linked-events.png`
- **Fix:** Filled the gear button with `t.side` when `screen == Workspace(id)`, toggled back to `Chat(id)` on repeat click without overwriting `self.v.folder`, and added `|| has_focus()` + focus ring on both the gear button and the unlink button.
- **Regression test:** `live::tests::unread::workstream_settings_gear_toggles_back_without_wiping_folder`.

---

## P1 — Accessibility, Contrast & Semantic Color

### 7. WCAG AA contrast failures (< 4.5:1 for normal text) — **Fixed**
- **Where:** `src/ui.rs`, `src/live/bridge/coverage.rs`
- **Fix:** Updated palette tokens to AA-verified values:
  - Primary button: `#d14111` (4.69:1 with white) / hover `#b8370d` (5.85:1).
  - Light `orange`: `#bc380a` (5.47:1 on `bg`, 4.55:1 on `warm`).
  - Light `subtle`: `#66686b` (5.17:1 on `side`, 4.81:1 on `hover`).
  - Light `warning_text`: `#9a6300` (5.05:1 on `bg`) for `"Incomplete"` / `"Partial"` text labels while keeping `warning` (`#d89319`) for bar/dot fills.
  - Light `danger`: `#c42b38` (> 5.0:1 on `bg` and with white text on `ButtonStyle::Danger`).
- **Regression tests:** `ui::tests::wcag_aa_contrast_passes_for_both_themes`, `live::bridge::coverage::tests::slot_colors_use_semantic_tokens_and_pass_aa_text_contrast`.

### 8. Semantic overload of `orange` and ad-hoc status colors outside `Theme` — **Fixed**
- **Where:** `src/ui.rs`, `src/live.rs`, `src/live/chat.rs`, `src/live/review.rs`, `src/live/bridge.rs`, `src/live/bridge/coverage.rs`
- **Fix:** Added `Theme::danger`, `Theme::warning`, and `Theme::warning_text`. Switched failed proposals, failed tasks, offline/failed/sign-in-error bridge states, and sidebar bridge trouble dots to `t.danger`, and replaced ad-hoc coverage colors with theme tokens.
- **Regression tests:** `live::review::tests::failed_waiting_proposal_uses_danger_color`, `live::bridge::tests::connection_status_uses_danger_for_offline_failed_and_sign_in_errors`.

### 9. Missing focus rings on text inputs and keyboard-focused controls — **Fixed**
- **Where:** `src/ui.rs`, `src/live/chat.rs`, `src/live.rs`, `src/live/events.rs`
- **Fix:** Painted `(1.5, t.orange)` inside focus strokes after `editor()` on `Theme::input`, `Theme::password_input`, and the chat composer (zero 1-frame lag), and added focus rings to `Theme::hit`, `Theme::button`, the workstream gear button, and the unlink button.

---

## P2 — Interaction & Pattern Consistency

### 10. Inconsistent destructive confirmation patterns — **Fixed**
- **Where:** `src/live/settings.rs`, `src/live/bridge.rs`
- **Fix:** Standardized Archive workstream, Disconnect bridge, and Remove guideline confirmations on `ButtonStyle::Danger` for the confirm action paired with a left-aligned ghost `Cancel` button (adding `Cancel` to Remove guideline).

### 11. Segmented controls reuse `t.warm` for neutral selections — **Fixed**
- **Where:** `src/ui.rs`
- **Previews:** `previews/mcp-tools.png`, `previews/mcp-tools-dark.png`, `previews/workstream-settings.png`, `previews/models-sessions.png`
- **Fix:** Styled selected segments as elevated `t.pop` pills with a `1px t.line` inside stroke (and subtle light-mode shadow), keeping neutral settings distinct from alert/brand warmth.

### 12. Security-critical verbatim approval payloads lack a monospace code well — **Fixed**
- **Where:** `src/ui.rs`, `src/live/review.rs`
- **Previews:** `previews/permission.png`, `previews/push.png`
- **Fix:** Added `Theme::code_box` rendering `FontFamily::Monospace` text with `characters::separate` inside a recessed `t.side` container (`RADIUS_MD`, `1px t.line`), scoped to `exact` payload blocks (`q.body` / `q.original`) while preserving `visible()` escaping and keeping metadata (`q.target`, `q.note`) unboxed.
- **Regression tests:** `ui::tests::code_box_renders_recessed_monospace_block`, `live::review::tests::permission_card_draws_recessed_code_box_with_escaped_command`.

### 13. Hardcoded horizontal offsets for paired buttons — **Fixed**
- **Where:** `src/live/layout.rs`, `src/live/review.rs`, `src/live/bridge.rs`
- **Fix:** Added `Page::action_width` and `Page::action_at` right-to-left button layout helpers and replaced fixed X offsets for `Edit` + `Approve`, `Edit` + `Try again`, `Reject` + `Merge into…`, and `Cancel` + `Confirm always allow` / `Save countdown` with exact `10px` gaps.
- **Regression test:** `live::review::tests::edit_and_approve_buttons_have_exact_ten_pixel_gap`.

---

## P3 — Design System Architecture & Polish

### 14. Consolidate ad-hoc radii, button heights, and type scale — **Fixed**
- **Where:** `src/ui.rs`, `src/live/*.rs`
- **Fix:** Added named `RADIUS_SM/MD/LG/XL` (`4/8/12/16`) and `BTN_SM/MD/LG` (`32/36/40`) constants, replaced fractional `12.5` font size in `src/live/bridge/coverage.rs` with `12.`, and adopted tokens across live views.

### 15. Replace stringly-typed button styles and icon names with enums — **Fixed**
- **Where:** `src/ui.rs`, `src/art.rs`, `src/live/*.rs`
- **Fix:** Introduced `ButtonStyle` and `Icon` enums (with `Icon::from_source` and `Icon::key`) across all callers.

### 16. Dark-mode active sidebar item elevation is very low — **Fixed**
- **Where:** `src/ui.rs`
- **Previews:** `previews/workstream-dark.png`, `previews/mcp-tools-dark.png`
- **Fix:** Lifted dark `pop` from `#252628` to `#2a2b2e` (and `hover` to `#343538`) for clear surface separation against `side` (`#202123`) and `bg` (`#191a1c`).

### 17. Sidebar footer separation when bridge troubles are visible — **Fixed**
- **Where:** `src/live.rs`
- **Previews:** `previews/waiting.png`, `previews/undelivered.png`
- **Fix:** Added a hairline `t.rule` above the `Settings` footer when bridge trouble rows are visible (`full && lines > 0`).

### 18. Unlink icon legibility at 17px — **Fixed**
- **Where:** `src/art.rs`
- **Previews:** `previews/linked-events.png`
- **Fix:** Redesigned `Icon::Unlink` as two clean diagonal chain-link halves with a clear diagonal strike-through slash.
- **Regression test:** `art::unlink_icon_renders_two_chain_halves_and_slash`.
