# Font sources

The terminal's JetBrains Mono faces beside the app's Regular
(`crates/app/assets/fonts/`): Bold, Italic and Bold Italic, which a program's
SGR 1 and 3 ask for. Each file is copied unchanged from the upstream release zip
below, which was checked against its SHA-256 before anything was taken from it.
It is the zip the app's `SOURCES.md` pins, and the one Homebrew's cask
`font-jetbrains-mono` 2.304 pins.

| Zip | SHA-256 |
| --- | --- |
| <https://github.com/JetBrains/JetBrainsMono/releases/download/v2.304/JetBrainsMono-2.304.zip> | `6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf` |

| File | Path in the zip | SHA-256 |
| --- | --- | --- |
| `JetBrainsMono-Bold.ttf` | `fonts/ttf/JetBrainsMono-Bold.ttf` | `5590990c82e097397517f275f430af4546e1c45cff408bde4255dad142479dcb` |
| `JetBrainsMono-Italic.ttf` | `fonts/ttf/JetBrainsMono-Italic.ttf` | `9d0a1f7a708e6af183f1193b7e81d40da294f5c67682c085d8401c60aac8ded4` |
| `JetBrainsMono-BoldItalic.ttf` | `fonts/ttf/JetBrainsMono-BoldItalic.ttf` | `4039d5ce0ed225bf9c8b2c8c6436290ae2f356b7e90d70fa666227238324aa3b` |
| `JetBrainsMono-OFL.txt` | `OFL.txt` | the same bytes as `crates/app/assets/fonts/JetBrainsMono-OFL.txt` |

JetBrains Mono is under the SIL Open Font License 1.1, which allows bundling it
as long as the licence goes with it.

Static faces, as the app's: GPUI 0.3.0 can't set a variable font's axes.
