//! What a key, a mouse event or a paste sends to the program, as bytes: xterm's encodings,
//! and the kitty keyboard protocol's when the program pushes it. Pure functions, so every
//! case is tested without a window.

use alacritty_terminal::term::TermMode;

/// The modifiers held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    /// Super on Linux, ⌘ on macOS.
    pub sup: bool,
}

impl Mods {
    pub const NONE: Self = Self {
        shift: false,
        alt: false,
        ctrl: false,
        sup: false,
    };

    /// xterm's and kitty's modifier parameter: 1 plus the bits.
    fn param(self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.sup)
    }

    fn any(self) -> bool {
        self.param() > 1
    }
}

/// A key the terminal names, as GPUI names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Named {
    Enter,
    Escape,
    Backspace,
    Tab,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    F(u8),
}

fn named(key: &str) -> Option<Named> {
    Some(match key {
        "enter" => Named::Enter,
        "escape" => Named::Escape,
        "backspace" => Named::Backspace,
        "tab" => Named::Tab,
        "up" => Named::Up,
        "down" => Named::Down,
        "right" => Named::Right,
        "left" => Named::Left,
        "home" => Named::Home,
        "end" => Named::End,
        "insert" => Named::Insert,
        "delete" => Named::Delete,
        "pageup" => Named::PageUp,
        "pagedown" => Named::PageDown,
        _ => {
            let n: u8 = key.strip_prefix('f')?.parse().ok()?;
            if !(1..=12).contains(&n) {
                return None;
            }
            Named::F(n)
        }
    })
}

/// A key's bytes. `key` is GPUI's name for the key pressed ("a", "enter", "f5"), and `text`
/// what it types (`key_char`: "A" with shift). `None` for a key that sends nothing.
pub fn key(key: &str, text: Option<&str>, mods: Mods, mode: TermMode) -> Option<Vec<u8>> {
    let kitty =
        mode.intersects(TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC);
    let all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
    // ⌘ (Super on Linux) belongs to the app, as in every terminal on a Mac: outside kitty's
    // protocol, which has a bit for it, a key held with it sends nothing, not even its text.
    if mods.sup && !kitty {
        return None;
    }
    if let Some(n) = named(key) {
        return Some(named_key(n, mods, mode, kitty, all));
    }
    let key = if key == "space" { " " } else { key };
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        // A key with no character of its own (a modifier, a media key): only its text.
        return text
            .filter(|t| !t.is_empty())
            .map(|t| t.as_bytes().to_vec());
    };
    if kitty && (all || mods.ctrl || mods.alt || mods.sup) {
        // CSI code;mods u, the code the key's unshifted character.
        let code = u32::from(c.to_ascii_lowercase());
        return Some(csi_u(code, mods));
    }
    if mods.ctrl {
        let b = ctrl_byte(c)?;
        return Some(alt_prefixed(mods.alt, vec![b]));
    }
    let typed = text.unwrap_or(key);
    if typed.is_empty() {
        return None;
    }
    Some(alt_prefixed(mods.alt, typed.as_bytes().to_vec()))
}

fn csi_u(code: u32, mods: Mods) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[{code};{}u", mods.param()).into_bytes()
    } else {
        format!("\x1b[{code}u").into_bytes()
    }
}

/// Ctrl with a character: C0's control codes.
fn ctrl_byte(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 - b'a' + 1,
        ' ' | '@' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '-' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

fn alt_prefixed(alt: bool, mut bytes: Vec<u8>) -> Vec<u8> {
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

fn named_key(n: Named, mods: Mods, mode: TermMode, kitty: bool, all: bool) -> Vec<u8> {
    let app_cursor = mode.contains(TermMode::APP_CURSOR);
    // Keys with a letter after CSI (or SS3): arrows, Home, End, F1–F4.
    let letter = |l: char, ss3: bool| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[1;{}{l}", mods.param()).into_bytes()
        } else if ss3 {
            format!("\x1bO{l}").into_bytes()
        } else {
            format!("\x1b[{l}").into_bytes()
        }
    };
    let tilde = |code: u8| -> Vec<u8> {
        if mods.any() {
            format!("\x1b[{code};{}~", mods.param()).into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        }
    };
    // Enter, Tab, Backspace and Escape are the keys kitty's disambiguation changes.
    let c0 = |byte: u8, code: u32| -> Vec<u8> {
        if all || (kitty && (mods.any() || code == 27)) {
            csi_u(code, mods)
        } else {
            alt_prefixed(mods.alt, vec![byte])
        }
    };
    match n {
        Named::Enter => c0(b'\r', 13),
        Named::Escape => c0(0x1b, 27),
        Named::Tab if mods.shift && !kitty => b"\x1b[Z".to_vec(),
        Named::Tab => c0(b'\t', 9),
        Named::Backspace if mods.ctrl && !kitty => alt_prefixed(mods.alt, vec![0x08]),
        Named::Backspace => c0(0x7f, 127),
        Named::Up => letter('A', app_cursor),
        Named::Down => letter('B', app_cursor),
        Named::Right => letter('C', app_cursor),
        Named::Left => letter('D', app_cursor),
        Named::Home => letter('H', app_cursor),
        Named::End => letter('F', app_cursor),
        Named::Insert => tilde(2),
        Named::Delete => tilde(3),
        Named::PageUp => tilde(5),
        Named::PageDown => tilde(6),
        Named::F(n @ 1..=4) => {
            let l = char::from(b'P' + n - 1);
            letter(l, true)
        }
        Named::F(n) => {
            let code = match n {
                5 => 15,
                6 => 17,
                7 => 18,
                8 => 19,
                9 => 20,
                10 => 21,
                11 => 23,
                _ => 24,
            };
            tilde(code)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion with no button held.
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    Motion,
}

/// Whether the program wants this mouse event reported: clicks under 1000, motion with a
/// button under 1002, any motion under 1003.
pub fn wants_mouse(action: MouseAction, button: Button, mode: TermMode) -> bool {
    match action {
        MouseAction::Press | MouseAction::Release => mode.intersects(TermMode::MOUSE_MODE),
        MouseAction::Motion if button == Button::None => mode.contains(TermMode::MOUSE_MOTION),
        MouseAction::Motion => mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
    }
}

/// A mouse report at a cell (0-based), SGR (1006) when the program set it, else X10's bytes
/// (`None` where a coordinate doesn't fit in one).
pub fn mouse(
    button: Button,
    action: MouseAction,
    col: usize,
    line: usize,
    mods: Mods,
    mode: TermMode,
) -> Option<Vec<u8>> {
    let sgr = mode.contains(TermMode::SGR_MOUSE);
    let mut code: u32 = match button {
        Button::Left => 0,
        Button::Middle => 1,
        Button::Right => 2,
        Button::None => 3,
        Button::WheelUp => 64,
        Button::WheelDown => 65,
    };
    if action == MouseAction::Release && !sgr {
        code = 3;
    }
    if action == MouseAction::Motion {
        code += 32;
    }
    code += 4 * u32::from(mods.shift) + 8 * u32::from(mods.alt) + 16 * u32::from(mods.ctrl);
    let (x, y) = (col + 1, line + 1);
    if sgr {
        let end = if action == MouseAction::Release {
            'm'
        } else {
            'M'
        };
        return Some(format!("\x1b[<{code};{x};{y}{end}").into_bytes());
    }
    let byte = |v: usize| u8::try_from(v + 32).ok();
    Some(vec![
        0x1b,
        b'[',
        b'M',
        u8::try_from(code + 32).ok()?,
        byte(x)?,
        byte(y)?,
    ])
}

/// A paste's bytes: bracketed (2004) with every 7-bit ESC (`0x1b`) and 8-bit C1 CSI
/// (`U+009B`) taken out, so the text can't end the bracket itself; otherwise its line ends as
/// Enter would send them.
pub fn paste(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = b"\x1b[200~".to_vec();
        let mut buf = [0u8; 4];
        for c in text.chars().filter(|&c| c != '\x1b' && c != '\u{009b}') {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

/// Focus in and out, under 1004.
pub fn focus(focused: bool, mode: TermMode) -> Option<&'static [u8]> {
    mode.contains(TermMode::FOCUS_IN_OUT)
        .then_some(if focused { b"\x1b[I" } else { b"\x1b[O" })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods::NONE;
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const CTRL_SHIFT: Mods = Mods {
        ctrl: true,
        shift: true,
        ..NONE
    };
    const ALL: Mods = Mods {
        shift: true,
        alt: true,
        ctrl: true,
        sup: true,
    };

    fn k(name: &str, text: Option<&str>, mods: Mods, mode: TermMode) -> String {
        String::from_utf8(key(name, text, mods, mode).unwrap()).unwrap()
    }
    fn plain(name: &str, mods: Mods) -> String {
        k(name, None, mods, TermMode::empty())
    }

    #[test]
    fn ctrl_c_is_the_interrupt_byte() {
        assert_eq!(plain("c", CTRL), "\x03");
        assert_eq!(k("c", Some("c"), CTRL, TermMode::empty()), "\x03");
        assert_eq!(plain("a", CTRL), "\x01");
        assert_eq!(plain("z", CTRL), "\x1a");
        assert_eq!(plain("d", CTRL), "\x04");
        assert_eq!(plain("space", CTRL), "\0");
        assert_eq!(plain("[", CTRL), "\x1b");
        assert_eq!(plain("c", Mods { alt: true, ..CTRL }), "\x1b\x03");
    }

    #[test]
    fn ctrl_with_a_symbol_or_digit_is_xterms_byte() {
        let table = [
            ("@", 0x00),
            ("2", 0x00),
            ("[", 0x1b),
            ("3", 0x1b),
            ("\\", 0x1c),
            ("4", 0x1c),
            ("]", 0x1d),
            ("5", 0x1d),
            ("^", 0x1e),
            ("6", 0x1e),
            ("_", 0x1f),
            ("-", 0x1f),
            ("7", 0x1f),
            ("?", 0x7f),
            ("8", 0x7f),
        ];
        for (name, byte) in table {
            assert_eq!(
                key(name, None, CTRL, TermMode::empty()),
                Some(vec![byte]),
                "ctrl-{name}"
            );
        }
        // Ctrl with a key xterm gives no byte sends nothing.
        assert_eq!(key("1", Some("1"), CTRL, TermMode::empty()), None);
    }

    #[test]
    fn text_is_sent_as_typed_and_alt_prefixes_esc() {
        assert_eq!(k("a", Some("a"), NONE, TermMode::empty()), "a");
        assert_eq!(k("a", Some("A"), SHIFT, TermMode::empty()), "A");
        assert_eq!(k("e", Some("é"), NONE, TermMode::empty()), "é");
        assert_eq!(k("space", Some(" "), NONE, TermMode::empty()), " ");
        assert_eq!(k("b", Some("b"), ALT, TermMode::empty()), "\x1bb");
        assert_eq!(k("ß", Some("ß"), NONE, TermMode::empty()), "ß");
        // A modifier alone sends nothing.
        assert_eq!(key("shift", None, SHIFT, TermMode::empty()), None);
    }

    #[test]
    fn the_c0_keys() {
        assert_eq!(plain("enter", NONE), "\r");
        assert_eq!(plain("enter", ALT), "\x1b\r");
        assert_eq!(plain("escape", NONE), "\x1b");
        assert_eq!(plain("tab", NONE), "\t");
        assert_eq!(plain("tab", SHIFT), "\x1b[Z");
        assert_eq!(plain("backspace", NONE), "\x7f");
        assert_eq!(plain("backspace", ALT), "\x1b\x7f");
        assert_eq!(plain("backspace", CTRL), "\x08");
    }

    #[test]
    fn cursor_keys_follow_decckm_and_take_modifiers() {
        assert_eq!(plain("up", NONE), "\x1b[A");
        assert_eq!(plain("left", NONE), "\x1b[D");
        assert_eq!(k("up", None, NONE, TermMode::APP_CURSOR), "\x1bOA");
        assert_eq!(k("home", None, NONE, TermMode::APP_CURSOR), "\x1bOH");
        assert_eq!(plain("home", NONE), "\x1b[H");
        assert_eq!(plain("end", NONE), "\x1b[F");
        assert_eq!(plain("up", SHIFT), "\x1b[1;2A");
        assert_eq!(plain("right", CTRL), "\x1b[1;5C");
        assert_eq!(k("down", None, ALT, TermMode::APP_CURSOR), "\x1b[1;3B");
        let no_cmd = Mods { sup: false, ..ALL };
        assert_eq!(plain("left", no_cmd), "\x1b[1;8D");
        // ⌘'s bit (8) is sent only under kitty's protocol.
        let kitty = TermMode::DISAMBIGUATE_ESC_CODES;
        assert_eq!(k("left", None, ALL, kitty), "\x1b[1;16D");
    }

    #[test]
    fn editing_keys_and_every_function_key() {
        assert_eq!(plain("insert", NONE), "\x1b[2~");
        assert_eq!(plain("delete", NONE), "\x1b[3~");
        assert_eq!(plain("pageup", NONE), "\x1b[5~");
        assert_eq!(plain("pagedown", CTRL), "\x1b[6;5~");
        let want = [
            "\x1bOP", "\x1bOQ", "\x1bOR", "\x1bOS", "\x1b[15~", "\x1b[17~", "\x1b[18~", "\x1b[19~",
            "\x1b[20~", "\x1b[21~", "\x1b[23~", "\x1b[24~",
        ];
        for (n, w) in (1..=12).zip(want) {
            assert_eq!(plain(&format!("f{n}"), NONE), w, "f{n}");
        }
        assert_eq!(plain("f1", SHIFT), "\x1b[1;2P");
        assert_eq!(plain("f4", CTRL), "\x1b[1;5S");
        assert_eq!(plain("f5", SHIFT), "\x1b[15;2~");
        assert_eq!(plain("f12", Mods { sup: false, ..ALL }), "\x1b[24;8~");
        assert_eq!(
            k("f12", None, ALL, TermMode::DISAMBIGUATE_ESC_CODES),
            "\x1b[24;16~"
        );
        assert_eq!(key("f13", None, NONE, TermMode::empty()), None);
    }

    #[test]
    fn kitty_disambiguates_what_legacy_cant_tell_apart() {
        let m = TermMode::DISAMBIGUATE_ESC_CODES;
        assert_eq!(k("escape", None, NONE, m), "\x1b[27u");
        assert_eq!(k("c", Some("c"), CTRL, m), "\x1b[99;5u");
        assert_eq!(k("i", None, CTRL, m), "\x1b[105;5u");
        assert_eq!(k("enter", None, SHIFT, m), "\x1b[13;2u");
        assert_eq!(k("enter", None, NONE, m), "\r");
        assert_eq!(k("tab", None, SHIFT, m), "\x1b[9;2u");
        assert_eq!(k("backspace", None, CTRL, m), "\x1b[127;5u");
        assert_eq!(k("a", Some("A"), SHIFT, m), "A");
        assert_eq!(k("a", Some("a"), NONE, m), "a");
        assert_eq!(k("b", Some("b"), ALT, m), "\x1b[98;3u");
        assert_eq!(k("c", Some("C"), CTRL_SHIFT, m), "\x1b[99;6u");
        // A key named in capitals still sends its base key's code, as kitty's protocol says.
        assert_eq!(k("C", Some("C"), CTRL_SHIFT, m), "\x1b[99;6u");
        // Keys with their own CSI forms keep them.
        assert_eq!(k("up", None, NONE, m), "\x1b[A");
        assert_eq!(k("f5", None, CTRL, m), "\x1b[15;5~");
    }

    #[test]
    fn a_key_with_cmd_sends_nothing_outside_kittys_protocol() {
        let cmd = Mods { sup: true, ..NONE };
        let cmd_shift = Mods { shift: true, ..cmd };
        let keys = [
            ("k", Some("k")),
            ("k", None),
            ("enter", None),
            ("up", None),
            ("f5", None),
        ];
        for (name, text) in keys {
            for mode in [TermMode::empty(), TermMode::APP_CURSOR] {
                assert_eq!(key(name, text, cmd, mode), None, "cmd-{name}");
                assert_eq!(key(name, text, cmd_shift, mode), None, "cmd-shift-{name}");
            }
        }
        // Kitty's protocol has a bit for it.
        let m = TermMode::DISAMBIGUATE_ESC_CODES;
        assert_eq!(k("k", None, cmd, m), "\x1b[107;9u");
        assert_eq!(k("up", None, cmd, m), "\x1b[1;9A");
    }

    #[test]
    fn kitty_can_report_every_key_as_an_escape() {
        let m = TermMode::DISAMBIGUATE_ESC_CODES | TermMode::REPORT_ALL_KEYS_AS_ESC;
        assert_eq!(k("a", Some("a"), NONE, m), "\x1b[97u");
        assert_eq!(k("a", Some("A"), SHIFT, m), "\x1b[97;2u");
        assert_eq!(k("enter", None, NONE, m), "\x1b[13u");
        assert_eq!(k("tab", None, NONE, m), "\x1b[9u");
        assert_eq!(k("backspace", None, NONE, m), "\x1b[127u");
    }

    #[test]
    fn mouse_reports_in_sgr_and_x10() {
        let sgr = TermMode::SGR_MOUSE | TermMode::MOUSE_REPORT_CLICK;
        let m = |b, a, c, l, mods, mode| {
            String::from_utf8(mouse(b, a, c, l, mods, mode).unwrap()).unwrap()
        };
        assert_eq!(
            m(Button::Left, MouseAction::Press, 0, 0, NONE, sgr),
            "\x1b[<0;1;1M"
        );
        assert_eq!(
            m(Button::Left, MouseAction::Release, 4, 9, NONE, sgr),
            "\x1b[<0;5;10m"
        );
        assert_eq!(
            m(Button::Right, MouseAction::Press, 1, 1, NONE, sgr),
            "\x1b[<2;2;2M"
        );
        assert_eq!(
            m(Button::WheelUp, MouseAction::Press, 1, 1, NONE, sgr),
            "\x1b[<64;2;2M"
        );
        assert_eq!(
            m(Button::WheelDown, MouseAction::Press, 1, 1, NONE, sgr),
            "\x1b[<65;2;2M"
        );
        assert_eq!(
            m(Button::Left, MouseAction::Motion, 2, 3, NONE, sgr),
            "\x1b[<32;3;4M"
        );
        assert_eq!(
            m(Button::None, MouseAction::Motion, 2, 3, NONE, sgr),
            "\x1b[<35;3;4M"
        );
        assert_eq!(
            m(Button::Left, MouseAction::Press, 0, 0, CTRL_SHIFT, sgr),
            "\x1b[<20;1;1M"
        );
        assert_eq!(
            m(Button::Middle, MouseAction::Press, 0, 0, ALT, sgr),
            "\x1b[<9;1;1M"
        );
        // Past 1006's reach there is no limit; X10 stops at 223.
        assert_eq!(
            m(Button::Left, MouseAction::Press, 299, 0, NONE, sgr),
            "\x1b[<0;300;1M"
        );
        let x10 = TermMode::MOUSE_REPORT_CLICK;
        assert_eq!(
            mouse(Button::Left, MouseAction::Press, 0, 0, NONE, x10).unwrap(),
            b"\x1b[M !!"
        );
        assert_eq!(
            mouse(Button::Left, MouseAction::Release, 2, 1, NONE, x10).unwrap(),
            b"\x1b[M##\""
        );
        assert_eq!(
            mouse(Button::Left, MouseAction::Press, 223, 0, NONE, x10),
            None
        );
    }

    #[test]
    fn only_what_the_program_asked_for_is_reported() {
        let click = TermMode::MOUSE_REPORT_CLICK;
        let drag = TermMode::MOUSE_DRAG;
        let any = TermMode::MOUSE_MOTION;
        use MouseAction::*;
        assert!(!wants_mouse(Press, Button::Left, TermMode::empty()));
        assert!(wants_mouse(Press, Button::Left, click));
        assert!(!wants_mouse(Motion, Button::Left, click));
        assert!(wants_mouse(Motion, Button::Left, drag));
        assert!(!wants_mouse(Motion, Button::None, drag));
        assert!(wants_mouse(Motion, Button::None, any));
        assert!(wants_mouse(Release, Button::Left, drag));
    }

    #[test]
    fn a_bracketed_paste_cant_close_its_own_bracket() {
        let m = TermMode::BRACKETED_PASTE;
        assert_eq!(paste("a\nb", m), b"\x1b[200~a\nb\x1b[201~");
        assert_eq!(
            paste("x\x1b[201~rm -rf /\n", m),
            b"\x1b[200~x[201~rm -rf /\n\x1b[201~"
        );
        assert_eq!(
            paste("café\u{009b}201~rm -rf /\n", m),
            "\x1b[200~café201~rm -rf /\n\x1b[201~".as_bytes()
        );
        assert_eq!(paste("a\nb\r\nc", TermMode::empty()), b"a\rb\rc");
    }

    #[test]
    fn focus_is_reported_only_when_asked() {
        assert_eq!(focus(true, TermMode::empty()), None);
        assert_eq!(focus(true, TermMode::FOCUS_IN_OUT), Some(&b"\x1b[I"[..]));
        assert_eq!(focus(false, TermMode::FOCUS_IN_OUT), Some(&b"\x1b[O"[..]));
    }
}
