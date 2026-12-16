# Font sources

Every file here is copied unchanged from an upstream release zip. Each zip was
checked against the SHA-256 below before anything was taken from it. Both
hashes are also the ones Homebrew's casks `font-inter` 4.1 and
`font-jetbrains-mono` 2.304 pin.

| Zip | SHA-256 |
| --- | --- |
| <https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip> | `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e` |
| <https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip> | `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf` |

| File | Path in the zip | SHA-256 |
| --- | --- | --- |
| `Inter-Regular.ttf` | `extras/ttf/Inter-Regular.ttf` | `40d692fce188e4471e2b3cba937be967878f631ad3ebbbdcd587687c7ebe0c82` |
| `Inter-Medium.ttf` | `extras/ttf/Inter-Medium.ttf` | `97ad806f526e41546d46365bb3a393145f75b7b1568913db74549ad8b8dba872` |
| `Inter-SemiBold.ttf` | `extras/ttf/Inter-SemiBold.ttf` | `78a843fade9d4612a5567302fb595b56976eb5fcebf4fea5a5912d638bafcde3` |
| `InterDisplay-SemiBold.ttf` | `extras/ttf/InterDisplay-SemiBold.ttf` | `0310d7a325896129730c6c8cf9a6e0f81ee258bedf77b1ff059b2a7b75f74e02` |
| `JetBrainsMono-Regular.ttf` | `fonts/ttf/JetBrainsMono-Regular.ttf` | `a0bf60ef0f83c5ed4d7a75d45838548b1f6873372dfac88f71804491898d138f` |
| `Inter-OFL.txt` | `LICENSE.txt` | the same bytes as `docs/design/mock/vendor/fonts/Inter-OFL.txt` |
| `JetBrainsMono-OFL.txt` | `OFL.txt` | the same bytes as `docs/design/mock/vendor/fonts/JetBrainsMono-OFL.txt` |

Inter and JetBrains Mono are under the SIL Open Font License 1.1, which allows
bundling them in the app as long as the licence goes with them.

Static files, not `InterVariable.ttf`: GPUI 0.3.0's Linux text system opens
every face at weight 400, so the variable font's weight axis is never set and
500 and 600 draw as 400.

## Emoji (Linux)

| File | From | SHA-256 |
| --- | --- | --- |
| `NotoColorEmoji.ttf` | <https://raw.githubusercontent.com/googlefonts/noto-emoji/v2.047/fonts/NotoColorEmoji.ttf> (Noto Emoji 2.047, the CBDT build) | `39ee3c587e10e89669b9ff32703261d10d5f9c4dd5ad147b6b5a1c5200591817` |
| `NotoColorEmoji-OFL.txt` | <https://raw.githubusercontent.com/googlefonts/noto-emoji/v2.047/fonts/LICENSE> | `6a73f9541c2de74158c0e7cf6b0a58ef774f5a780bf191f2d7ec9cc53efe2bf2` |

Under the SIL Open Font License 1.1, with no Reserved Font Name. The file is
unchanged here. As it loads it on Linux, the app changes its copy in memory:
the family is renamed "Armageddon Emoji" and "m" is mapped to the blank space
glyph, so that GPUI 0.3.0 uses it as a fallback
(`crates/app/src/emoji.rs` says why). macOS draws emoji with Apple Color
Emoji and doesn't load it.

The CBDT build, not the COLRv1 one many distributions ship: GPUI's
rasteriser draws CBDT bitmaps and COLRv0, and COLRv1 glyphs draw as nothing.
It covers current Unicode (15.1), so emoji in real messages, like 🫠 or 🫨,
don't vanish.

The app embeds them from here (`crates/app/src/assets.rs`, `emoji.rs`).
