# Bugs

Open regressions from v0.3.0. What v0.3.0 did comes from its code.

When you fix a bug, add a regression test and remove its entry. The other entries keep their numbers.

### 19. Arabic, Hebrew and some emoji look wrong in a few places

The text that you approve always shows every character, in the right order. These places don't yet:

- In text fields, such as the message box or a draft that you edit, the words of an Arabic or Hebrew text run from left to right. So do those in the hover text of a workstream's name.
- In chats and titles, a keycap emoji such as 1️⃣ shows only its digit, and a combined emoji misses a part if its font can't join it.

Only the display is affected. What you type is saved and sent as you typed it.

- **Try it:** Type "שלום עולם" into the message box and send it. The box shows the words the wrong way round, the chat the right way.
- **v0.3.0:** Its text engine handled both.
- **Cause:** egui 0.38 doesn't order text that runs from right to left, and drops a part of a character that the font of its first part lacks. `src/ui/characters.rs` makes up for the order wherever text is only shown, and for the parts in what you approve.
