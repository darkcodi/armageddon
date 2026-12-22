# Bugs

Open regressions from v0.3.0. What v0.3.0 did comes from its code.

When you fix a bug, add a regression test and remove its entry. The other entries keep their numbers.

### 19. Some emoji look wrong in chats and titles

In chats and titles, a keycap emoji such as 1️⃣ shows only its digit, and a combined emoji misses a part if its font can't join it. The text that you approve always shows every character.

Only the display is affected. What you type is saved and sent as you typed it.

- **Try it:** Type 1️⃣ into the message box and send it. The chat shows only a 1.
- **v0.3.0:** Its text engine handled both.
- **Cause:** egui 0.38 drops a part of a character that the font of its first part lacks. `src/ui/characters.rs` makes up for that only in what you approve.
