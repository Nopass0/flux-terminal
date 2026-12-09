//! Mapping from GPUI physical/text events to interactive terminal input.

use crate::terminal::Navigation;
use gpui::Keystroke;

/// A terminal keystroke is either literal input or mode-sensitive navigation.
pub enum Input {
    /// UTF-8 or standard ASCII control bytes to write directly.
    Bytes(Vec<u8>),
    /// A cursor or editing key interpreted using terminal mode.
    Navigate(Navigation),
}

/// Convert a GPUI keystroke into shell input.
///
/// Returns None for non-input events; the view handles its own shortcuts
/// before calling this. Control letters map to ASCII control characters.
/// Alt prefixes ordinary terminal input with ESC.
pub fn terminal_input(key: &Keystroke) -> Option<Input> {
    let g = &key.modifiers;
    let name = key.key.as_str();
    if g.platform {
        return None;
    }
    // AltGr is reported as Ctrl+Alt on Windows. Prefer the platform text.
    if g.control && g.alt {
        return key
            .key_char
            .as_ref()
            .filter(|s| !s.chars().any(char::is_control))
            .map(|s| Input::Bytes(s.as_bytes().to_vec()));
    }
    if g.control {
        let bytes = name.as_bytes();
        let value = match bytes {
            [letter @ b'a'..=b'z'] => *letter - b'a' + 1,
            [b'['] => 27,
            [b'\\'] => 28,
            [b']'] => 29,
            [b'2'] | [b' '] => 0,
            _ => return None,
        };
        return Some(Input::Bytes(vec![value]));
    }
    let nav = match name {
        "up" => Some(Navigation::Up),
        "down" => Some(Navigation::Down),
        "left" => Some(Navigation::Left),
        "right" => Some(Navigation::Right),
        "home" => Some(Navigation::Home),
        "end" => Some(Navigation::End),
        "delete" => Some(Navigation::Delete),
        "pageup" => Some(Navigation::PageUp),
        "pagedown" => Some(Navigation::PageDown),
        _ => None,
    };
    if let Some(nav) = nav {
        return Some(Input::Navigate(nav));
    }
    let fallback = (name.chars().count() == 1).then_some(name);
    let value = match name {
        "enter" | "return" => "\r",
        "backspace" => "\u{7f}",
        "escape" => "\u{1b}",
        "tab" if g.shift => "\u{1b}[Z",
        "tab" => "\t",
        "space" => " ",
        "f1" => "\u{1b}OP",
        "f2" => "\u{1b}OQ",
        "f3" => "\u{1b}OR",
        "f4" => "\u{1b}OS",
        "f5" => "\u{1b}[15~",
        "f6" => "\u{1b}[17~",
        "f7" => "\u{1b}[18~",
        "f8" => "\u{1b}[19~",
        "f9" => "\u{1b}[20~",
        "f10" => "\u{1b}[21~",
        "f11" => "\u{1b}[23~",
        "f12" => "\u{1b}[24~",
        _ if g.shift && key.key_char.is_none() && name.len() == 1 => {
            return Some(Input::Bytes(vec![name.as_bytes()[0].to_ascii_uppercase()]));
        }
        _ => key.key_char.as_deref().or(fallback)?,
    };
    let mut out = Vec::with_capacity(value.len() + usize::from(g.alt));
    if g.alt {
        out.push(27);
    }
    out.extend_from_slice(value.as_bytes());
    Some(Input::Bytes(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Return the encoded bytes for a binding that must not use navigation.
    fn encoded(source: &str) -> Vec<u8> {
        let key = Keystroke::parse(source).unwrap();
        match terminal_input(&key).unwrap() {
            Input::Bytes(bytes) => bytes,
            Input::Navigate(_) => panic!("expected literal input"),
        }
    }

    /// Shell interrupt, history, and completion remain terminal commands.
    #[test]
    fn sends_control_and_tab_without_ui_capture() {
        assert_eq!(encoded("ctrl-c"), [3]);
        assert_eq!(encoded("ctrl-r"), [18]);
        assert_eq!(encoded("tab"), b"\t");
        assert_eq!(encoded("shift-tab"), b"\x1b[Z");
        assert_eq!(encoded("enter"), b"\r");
    }
}
