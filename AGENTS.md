# Working on Armageddon

Armageddon is a single Rust desktop app for Linux and macOS. The egui UI
(`src/live`) sends commands to an embedded coordinator (`src/backend`).
Keep SQLite writes there and blocking work off the UI thread.

- Keep each screen focused on one primary action.
- Preserve approval checks. Treat provider data and model output as untrusted.
- Use temporary profiles and mock services. Leave the user's workspace and credentials alone.
- For UI changes, inspect both themes with `cargo run --locked -- --previews`.

Add a regression test for each bug fix. Run the checks from [CI](.github/workflows/ci.yml) locally.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings -D clippy::expect_used -D clippy::panic
cargo test --locked
cargo deny --locked check
```
