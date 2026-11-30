//! Encoding keys and text to the bytes a terminal would send.

use super::{single_uppercase, Input, Key, KeyCode, KeyError, KeyboardModes};

/// Bracketed-paste policy for [`encode_literal_text`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
#[serde(rename_all = "snake_case")]
pub enum PasteMode {
    /// Wrap iff the program enabled bracketed paste and the text contains a
    /// newline or another control character.
    #[default]
    Auto,
    /// Wrap iff the program enabled bracketed paste.
    Always,
    /// Never wrap.
    Never,
}

const ESC: u8 = 0x1b;
const PASTE_START: &str = "\x1b[200~";
const PASTE_END: &str = "\x1b[201~";

/// Encode one key for the program's current keyboard modes.
///
/// The key is [normalized](Key::normalized) first. Selection of the encoding:
///
/// 1. kitty keyboard protocol when `kitty_flags & 1` ("disambiguate"). Only
///    this flag bit is implemented; other kitty flags are ignored, and when
///    bit 1 is clear the legacy/modifyOtherKeys path is used;
/// 2. otherwise legacy xterm encoding;
/// 3. when legacy cannot express the key and `modify_other_keys >= 1`, the
///    xterm form `\e[27;{m};{codepoint}~`. The codepoint is the character as
///    typed (xterm reports the shifted keysym, e.g. `C-S-c` → 67). Level 1
///    does not report ctrl+shift+letter (as in xterm), level 2 does.
///
/// Keys the selected encoding cannot express are rejected with
/// [`KeyError::UnsupportedCombination`]; modifiers are never dropped.
///
/// Deviation from the spec's §2.4 table ("S-other printable → the char
/// itself"): shift on a character with no uppercase form (`<S-1>`,
/// `<S-Space>`, `Shift+1`, `<M-S-1>`) is rejected in legacy mode, because the
/// result would be indistinguishable from the unshifted key. It is encoded as
/// `\e[27;2;49~` with modifyOtherKeys (level ≥ 1) and `\e[49;2u` with kitty.
pub fn encode_key(key: &Key, modes: &KeyboardModes) -> Result<Vec<u8>, KeyError> {
    let key = key.normalized();
    if let KeyCode::F(n) = key.code {
        if !(1..=12).contains(&n) {
            return Err(KeyError::InvalidToken {
                token: format!("F{n}"),
                reason: "function keys are F1..F12".into(),
            });
        }
    }
    if modes.kitty_flags & 1 != 0 {
        return Ok(encode_kitty(&key, modes));
    }
    match encode_legacy(&key, modes) {
        Err(KeyError::UnsupportedCombination { key: name, reason })
            if modes.modify_other_keys >= 1 =>
        {
            if modes.modify_other_keys == 1 && is_ctrl_shift_letter(&key) {
                return Err(KeyError::UnsupportedCombination {
                    key: name,
                    reason: "modifyOtherKeys level 1 does not report ctrl+shift+letter \
                             (level 2 or the kitty keyboard protocol is required)"
                        .into(),
                });
            }
            modify_other_keys(&key).ok_or(KeyError::UnsupportedCombination { key: name, reason })
        }
        other => other,
    }
}

/// Encode a sequence of inputs, one byte chunk per input.
///
/// Text is UTF-8 with `\r\n` and `\n` sent as `\r` (what the Enter key
/// sends); keys go through [`encode_key`].
pub fn encode_inputs(inputs: &[Input], modes: &KeyboardModes) -> Result<Vec<Vec<u8>>, KeyError> {
    inputs
        .iter()
        .map(|input| match input {
            Input::Text(text) => Ok(normalize_newlines(text).into_bytes()),
            Input::Key(key) => encode_key(key, modes),
        })
        .collect()
}

/// Encode literal text for `type`.
///
/// No backslash-escape processing is done. `\r\n` and `\n` become `\r`.
/// The text is wrapped in `\e[200~ … \e[201~` according to `mode` when the
/// program enabled bracketed paste (`bracketed_paste`); when wrapping, any
/// embedded `\e[201~` is removed so the payload cannot end the paste early.
pub fn encode_literal_text(text: &str, bracketed_paste: bool, mode: PasteMode) -> Vec<u8> {
    let wrap = bracketed_paste
        && match mode {
            PasteMode::Auto => text.chars().any(char::is_control),
            PasteMode::Always => true,
            PasteMode::Never => false,
        };
    let mut payload = normalize_newlines(text);
    if !wrap {
        return payload.into_bytes();
    }
    while payload.contains(PASTE_END) {
        payload = payload.replace(PASTE_END, "");
    }
    format!("{PASTE_START}{payload}{PASTE_END}").into_bytes()
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\r").replace('\n', "\r")
}

fn unsupported(key: &Key, reason: impl Into<String>) -> KeyError {
    KeyError::UnsupportedCombination {
        key: key.to_string(),
        reason: reason.into(),
    }
}

fn is_ctrl_shift_letter(key: &Key) -> bool {
    matches!(key.code, KeyCode::Char(c) if c.is_ascii_alphabetic())
        && key.mods.ctrl
        && key.mods.shift
}

/// Cursor, navigation and function keys: identical in legacy and kitty
/// "disambiguate" mode. Alt is folded into the modifier parameter (xterm).
fn encode_special(key: &Key, modes: &KeyboardModes) -> Option<Vec<u8>> {
    let m = key.mods.param();
    let ss3_or_csi = |final_byte: char, app: bool| {
        if m > 1 {
            format!("\x1b[1;{m}{final_byte}")
        } else if app {
            format!("\x1bO{final_byte}")
        } else {
            format!("\x1b[{final_byte}")
        }
    };
    let tilde = |n: u8| {
        if m > 1 {
            format!("\x1b[{n};{m}~")
        } else {
            format!("\x1b[{n}~")
        }
    };
    let app = modes.application_cursor;
    let s = match key.code {
        KeyCode::Up => ss3_or_csi('A', app),
        KeyCode::Down => ss3_or_csi('B', app),
        KeyCode::Right => ss3_or_csi('C', app),
        KeyCode::Left => ss3_or_csi('D', app),
        KeyCode::Home => ss3_or_csi('H', app),
        KeyCode::End => ss3_or_csi('F', app),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        KeyCode::F(n @ 1..=4) => ss3_or_csi(char::from(b'P' + (n - 1)), true),
        KeyCode::F(n) => tilde(match n {
            5 => 15,
            6 => 17,
            7 => 18,
            8 => 19,
            9 => 20,
            10 => 21,
            11 => 23,
            _ => 24,
        }),
        _ => return None,
    };
    Some(s.into_bytes())
}

fn encode_legacy(key: &Key, modes: &KeyboardModes) -> Result<Vec<u8>, KeyError> {
    if let Some(bytes) = encode_special(key, modes) {
        return Ok(bytes);
    }
    let mods = key.mods;
    if mods.alt {
        let mut inner = *key;
        inner.mods.alt = false;
        return match encode_legacy(&inner, modes) {
            Ok(bytes) => Ok([&[ESC][..], &bytes].concat()),
            Err(KeyError::UnsupportedCombination { reason, .. }) => Err(unsupported(key, reason)),
            Err(e) => Err(e),
        };
    }
    if mods.super_ {
        return Err(unsupported(
            key,
            "the super modifier has no legacy encoding",
        ));
    }
    match key.code {
        KeyCode::Char(c) => legacy_char(key, c),
        KeyCode::Enter if !mods.shift && !mods.ctrl => Ok(b"\r".to_vec()),
        KeyCode::Tab => match (mods.shift, mods.ctrl) {
            (false, false) => Ok(b"\t".to_vec()),
            (true, false) => Ok(b"\x1b[Z".to_vec()),
            _ => Err(unsupported(
                key,
                "indistinguishable from <Tab> in legacy encoding",
            )),
        },
        KeyCode::Escape if !mods.shift && !mods.ctrl => Ok(vec![ESC]),
        KeyCode::Backspace => match (mods.shift, mods.ctrl) {
            (false, false) => Ok(vec![0x7f]),
            (false, true) => Ok(vec![0x08]),
            _ => Err(unsupported(
                key,
                "indistinguishable from <BS> in legacy encoding",
            )),
        },
        code => Err(unsupported(
            key,
            format!(
                "indistinguishable from {} in legacy encoding",
                Key::plain(code)
            ),
        )),
    }
}

fn legacy_char(key: &Key, c: char) -> Result<Vec<u8>, KeyError> {
    // `key` is normalized: shift without ctrl only remains on characters
    // without a single-character uppercase form, and ctrl letters are
    // lowercase ASCII.
    let mods = key.mods;
    if mods.shift {
        let reason = if !mods.ctrl {
            format!("indistinguishable from {} in legacy encoding", Key::char(c))
        } else if c.is_ascii_alphabetic() {
            let plain = Key::new(
                KeyCode::Char(c),
                super::Mods {
                    ctrl: true,
                    ..super::Mods::NONE
                },
            );
            format!("indistinguishable from {plain} in legacy encoding")
        } else {
            "ctrl+shift on a non-letter has no legacy encoding".to_string()
        };
        return Err(unsupported(key, reason));
    }
    if !mods.ctrl {
        return Ok(c.to_string().into_bytes());
    }
    let byte = match c {
        'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' | ' ' => 0x00,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' | '~' => 0x1e,
        '_' | '7' | '/' | '-' => 0x1f,
        '?' | '8' => 0x7f,
        _ => {
            return Err(unsupported(
                key,
                format!("ctrl+'{c}' has no legacy encoding"),
            ))
        }
    };
    Ok(vec![byte])
}

/// xterm modifyOtherKeys form `\e[27;{m};{codepoint}~`, for keys legacy
/// encoding rejects. `None` for keys that have no such form.
fn modify_other_keys(key: &Key) -> Option<Vec<u8>> {
    let mut mods = key.mods;
    let cp = match key.code {
        KeyCode::Char(c) => {
            if c.is_uppercase() {
                mods.shift = true;
            }
            let typed = if mods.shift {
                single_uppercase(c).unwrap_or(c)
            } else {
                c
            };
            u32::from(typed)
        }
        KeyCode::Enter => 13,
        KeyCode::Tab => 9,
        KeyCode::Backspace => 127,
        KeyCode::Escape => 27,
        _ => return None,
    };
    Some(format!("\x1b[27;{};{cp}~", mods.param()).into_bytes())
}

/// kitty keyboard protocol, "disambiguate escape codes" (flag 1). The other
/// progressive-enhancement flags (report event types, alternate keys, all
/// keys as escape codes, associated text) are not implemented.
fn encode_kitty(key: &Key, modes: &KeyboardModes) -> Vec<u8> {
    if let Some(bytes) = encode_special(key, modes) {
        return bytes;
    }
    let mut mods = key.mods;
    let csi_u = |cp: u32, mods: super::Mods| {
        if mods.is_empty() {
            format!("\x1b[{cp}u").into_bytes()
        } else {
            format!("\x1b[{cp};{}u", mods.param()).into_bytes()
        }
    };
    match key.code {
        KeyCode::Escape => csi_u(27, mods),
        KeyCode::Char(c) if !mods.is_empty() => {
            let base = kitty_base(c);
            if base != c {
                mods.shift = true;
            }
            csi_u(u32::from(base), mods)
        }
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter | KeyCode::Tab | KeyCode::Backspace if !mods.is_empty() => {
            let cp = match key.code {
                KeyCode::Enter => 13,
                KeyCode::Tab => 9,
                _ => 127,
            };
            csi_u(cp, mods)
        }
        KeyCode::Enter => b"\r".to_vec(),
        KeyCode::Tab => b"\t".to_vec(),
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Up
        | KeyCode::Down
        | KeyCode::Left
        | KeyCode::Right
        | KeyCode::Home
        | KeyCode::End
        | KeyCode::Insert
        | KeyCode::Delete
        | KeyCode::PageUp
        | KeyCode::PageDown
        | KeyCode::F(_) => {
            unreachable!("navigation and function keys are handled by encode_special")
        }
    }
}

/// The unshifted key for kitty's key code: lowercase of an uppercase
/// character (when it lowercases to a single character).
fn kitty_base(c: char) -> char {
    if !c.is_uppercase() {
        return c;
    }
    let mut lower = c.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(l), None) => l,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{parse_notation, Mods};

    const LEGACY: KeyboardModes = KeyboardModes {
        application_cursor: false,
        application_keypad: false,
        kitty_flags: 0,
        modify_other_keys: 0,
    };
    const APP: KeyboardModes = KeyboardModes {
        application_cursor: true,
        ..LEGACY
    };
    const MOK1: KeyboardModes = KeyboardModes {
        modify_other_keys: 1,
        ..LEGACY
    };
    const MOK2: KeyboardModes = KeyboardModes {
        modify_other_keys: 2,
        ..LEGACY
    };
    const KITTY: KeyboardModes = KeyboardModes {
        kitty_flags: 1,
        ..LEGACY
    };

    fn key(s: &str) -> Key {
        match parse_notation(s).unwrap().as_slice() {
            [Input::Key(k)] => *k,
            [Input::Text(t)] if t.chars().count() == 1 => Key::char(t.chars().next().unwrap()),
            other => panic!("{s:?} -> {other:?}"),
        }
    }

    fn enc(s: &str, modes: &KeyboardModes) -> Result<Vec<u8>, KeyError> {
        encode_key(&key(s), modes)
    }

    fn check(modes: &KeyboardModes, cases: &[(&str, &[u8])]) {
        for (s, want) in cases {
            match enc(s, modes) {
                Ok(got) => assert_eq!(
                    got,
                    want.to_vec(),
                    "{s} in {modes:?}: got {:?} want {:?}",
                    String::from_utf8_lossy(&got),
                    String::from_utf8_lossy(want)
                ),
                Err(e) => panic!("{s} in {modes:?}: unexpected error {e}"),
            }
        }
    }

    fn unsupported(modes: &KeyboardModes, cases: &[&str]) {
        for s in cases {
            match enc(s, modes) {
                Err(KeyError::UnsupportedCombination { .. }) => {}
                other => panic!("{s} in {modes:?}: expected UnsupportedCombination, got {other:?}"),
            }
        }
    }

    #[test]
    fn legacy_chars() {
        check(
            &LEGACY,
            &[
                ("a", b"a"),
                ("A", b"A"),
                ("<S-a>", b"A"),
                ("<S-\u{e9}>", "\u{c9}".as_bytes()),
                ("<M-S-\u{e9}>", "\x1b\u{c9}".as_bytes()),
                ("<Space>", b" "),
                ("<x>", b"x"),
                ("\u{e9}", "\u{e9}".as_bytes()),
            ],
        );
    }

    #[test]
    fn legacy_ctrl_letters() {
        for (i, c) in ('a'..='z').enumerate() {
            let want = [i as u8 + 1];
            assert_eq!(enc(&format!("<C-{c}>"), &LEGACY).unwrap(), want, "C-{c}");
            let upper = c.to_ascii_uppercase();
            assert_eq!(
                enc(&format!("<C-{upper}>"), &LEGACY).unwrap(),
                want,
                "C-{upper}"
            );
        }
    }

    #[test]
    fn legacy_ctrl_symbols() {
        check(
            &LEGACY,
            &[
                ("<C-@>", b"\x00"),
                ("<C-2>", b"\x00"),
                ("<C-Space>", b"\x00"),
                ("<Nul>", b"\x00"),
                ("<C-[>", b"\x1b"),
                ("<C-3>", b"\x1b"),
                ("<C-\\>", b"\x1c"),
                ("<C-Bslash>", b"\x1c"),
                ("<C-4>", b"\x1c"),
                ("<C-]>", b"\x1d"),
                ("<C-5>", b"\x1d"),
                ("<C-^>", b"\x1e"),
                ("<C-6>", b"\x1e"),
                ("<C-~>", b"\x1e"),
                ("<C-_>", b"\x1f"),
                ("<C-7>", b"\x1f"),
                ("<C-/>", b"\x1f"),
                ("<C-->", b"\x1f"),
                ("<C-?>", b"\x7f"),
                ("<C-8>", b"\x7f"),
            ],
        );
    }

    #[test]
    fn legacy_alt_prefix() {
        check(
            &LEGACY,
            &[
                ("<M-a>", b"\x1ba"),
                ("<M-A>", b"\x1bA"),
                ("<M-S-a>", b"\x1bA"),
                ("<M-.>", b"\x1b."),
                ("<M-C-a>", b"\x1b\x01"),
                ("<M-Enter>", b"\x1b\r"),
                ("<M-Tab>", b"\x1b\t"),
                ("<M-S-Tab>", b"\x1b\x1b[Z"),
                ("<M-Esc>", b"\x1b\x1b"),
                ("<M-BS>", b"\x1b\x7f"),
                ("<M-C-BS>", b"\x1b\x08"),
                ("<M-Space>", b"\x1b "),
                ("<A-x>", b"\x1bx"),
            ],
        );
    }

    #[test]
    fn legacy_named() {
        check(
            &LEGACY,
            &[
                ("<Enter>", b"\r"),
                ("<Tab>", b"\t"),
                ("<Esc>", b"\x1b"),
                ("<BS>", b"\x7f"),
                ("<C-BS>", b"\x08"),
                ("<S-Tab>", b"\x1b[Z"),
                ("<Up>", b"\x1b[A"),
                ("<Down>", b"\x1b[B"),
                ("<Right>", b"\x1b[C"),
                ("<Left>", b"\x1b[D"),
                ("<Home>", b"\x1b[H"),
                ("<End>", b"\x1b[F"),
                ("<Insert>", b"\x1b[2~"),
                ("<Del>", b"\x1b[3~"),
                ("<PageUp>", b"\x1b[5~"),
                ("<PageDown>", b"\x1b[6~"),
                ("<F1>", b"\x1bOP"),
                ("<F2>", b"\x1bOQ"),
                ("<F3>", b"\x1bOR"),
                ("<F4>", b"\x1bOS"),
                ("<F5>", b"\x1b[15~"),
                ("<F6>", b"\x1b[17~"),
                ("<F7>", b"\x1b[18~"),
                ("<F8>", b"\x1b[19~"),
                ("<F9>", b"\x1b[20~"),
                ("<F10>", b"\x1b[21~"),
                ("<F11>", b"\x1b[23~"),
                ("<F12>", b"\x1b[24~"),
            ],
        );
    }

    #[test]
    fn app_cursor() {
        check(
            &APP,
            &[
                ("<Up>", b"\x1bOA"),
                ("<Down>", b"\x1bOB"),
                ("<Right>", b"\x1bOC"),
                ("<Left>", b"\x1bOD"),
                ("<Home>", b"\x1bOH"),
                ("<End>", b"\x1bOF"),
                ("<C-Up>", b"\x1b[1;5A"),
                ("<S-Home>", b"\x1b[1;2H"),
                ("<Del>", b"\x1b[3~"),
                ("<F1>", b"\x1bOP"),
                ("<Enter>", b"\r"),
            ],
        );
    }

    #[test]
    fn legacy_modified_nav_and_function_keys() {
        check(
            &LEGACY,
            &[
                ("<S-Up>", b"\x1b[1;2A"),
                ("<M-Up>", b"\x1b[1;3A"),
                ("<M-S-Up>", b"\x1b[1;4A"),
                ("<C-Up>", b"\x1b[1;5A"),
                ("<C-S-Up>", b"\x1b[1;6A"),
                ("<C-M-Up>", b"\x1b[1;7A"),
                ("<C-M-S-Up>", b"\x1b[1;8A"),
                ("<D-Up>", b"\x1b[1;9A"),
                ("<C-S-M-D-Up>", b"\x1b[1;16A"),
                ("<C-Down>", b"\x1b[1;5B"),
                ("<C-Right>", b"\x1b[1;5C"),
                ("<C-Left>", b"\x1b[1;5D"),
                ("<C-Home>", b"\x1b[1;5H"),
                ("<S-End>", b"\x1b[1;2F"),
                ("<M-Home>", b"\x1b[1;3H"),
                ("<S-Insert>", b"\x1b[2;2~"),
                ("<C-Del>", b"\x1b[3;5~"),
                ("<M-PageUp>", b"\x1b[5;3~"),
                ("<C-S-PageDown>", b"\x1b[6;6~"),
                ("<S-F1>", b"\x1b[1;2P"),
                ("<M-F2>", b"\x1b[1;3Q"),
                ("<C-F3>", b"\x1b[1;5R"),
                ("<C-F4>", b"\x1b[1;5S"),
                ("<C-F5>", b"\x1b[15;5~"),
                ("<S-F6>", b"\x1b[17;2~"),
                ("<M-F12>", b"\x1b[24;3~"),
                ("<D-F11>", b"\x1b[23;9~"),
            ],
        );
    }

    #[test]
    fn legacy_rejections() {
        unsupported(
            &LEGACY,
            &[
                "<C-S-c>",
                "<C-S-A>",
                "<M-C-S-c>",
                "<S-Enter>",
                "<C-Enter>",
                "<D-Enter>",
                "<C-Tab>",
                "<C-S-Tab>",
                "<C-1>",
                "<C-.>",
                "<C-\u{e9}>",
                "<D-x>",
                "<M-D-x>",
                "<S-Esc>",
                "<C-Esc>",
                "<S-BS>",
                "<C-S-BS>",
                "<C-S-2>",
                "<S-1>",
                "<S-Space>",
                "<M-S-1>",
                "<S-.>",
                "<S-\u{df}>",
            ],
        );
    }

    #[test]
    fn rejection_message_names_key_and_hint() {
        let err = enc("<C-S-c>", &LEGACY).unwrap_err();
        assert_eq!(err.code(), "UNSUPPORTED_KEY");
        let msg = err.to_string();
        assert!(msg.contains("<C-S-c>"), "{msg}");
        assert!(msg.contains("indistinguishable from <C-c>"), "{msg}");
        assert!(err.hint().unwrap().contains("kitty"));
        let err = enc("<M-C-S-c>", &LEGACY).unwrap_err();
        assert!(err.to_string().contains("<C-S-M-c>"), "{err}");
    }

    #[test]
    fn modify_other_keys_level1() {
        check(
            &MOK1,
            &[
                ("<S-Enter>", b"\x1b[27;2;13~"),
                ("<C-Enter>", b"\x1b[27;5;13~"),
                ("<M-S-Enter>", b"\x1b[27;4;13~"),
                ("<C-Tab>", b"\x1b[27;5;9~"),
                ("<C-S-Tab>", b"\x1b[27;6;9~"),
                ("<C-1>", b"\x1b[27;5;49~"),
                ("<C-.>", b"\x1b[27;5;46~"),
                ("<D-x>", b"\x1b[27;9;120~"),
                ("<C-Esc>", b"\x1b[27;5;27~"),
                ("<S-BS>", b"\x1b[27;2;127~"),
                ("<C-\u{e9}>", b"\x1b[27;5;233~"),
                ("<S-1>", b"\x1b[27;2;49~"),
                ("<M-S-1>", b"\x1b[27;4;49~"),
                ("<S-Space>", b"\x1b[27;2;32~"),
                ("<D-A>", b"\x1b[27;10;65~"),
                // accepted by legacy: unchanged
                ("<C-a>", b"\x01"),
                ("<M-a>", b"\x1ba"),
                ("<Enter>", b"\r"),
                ("<S-Tab>", b"\x1b[Z"),
                ("<C-BS>", b"\x08"),
                ("<C-Up>", b"\x1b[1;5A"),
            ],
        );
        // level 1 does not report ctrl+shift+letter
        unsupported(&MOK1, &["<C-S-c>", "<M-C-S-c>"]);
    }

    #[test]
    fn modify_other_keys_level2() {
        check(
            &MOK2,
            &[
                ("<C-S-c>", b"\x1b[27;6;67~"),
                ("<C-S-A>", b"\x1b[27;6;65~"),
                ("<M-C-S-c>", b"\x1b[27;8;67~"),
                ("<S-1>", b"\x1b[27;2;49~"),
                ("<C-a>", b"\x01"),
                ("<S-Enter>", b"\x1b[27;2;13~"),
            ],
        );
    }

    #[test]
    fn kitty_disambiguate() {
        check(
            &KITTY,
            &[
                ("<Esc>", b"\x1b[27u"),
                ("<M-Esc>", b"\x1b[27;3u"),
                ("<C-a>", b"\x1b[97;5u"),
                ("<C-A>", b"\x1b[97;5u"),
                ("<C-S-a>", b"\x1b[97;6u"),
                ("<C-S-c>", b"\x1b[99;6u"),
                ("<M-a>", b"\x1b[97;3u"),
                ("<M-A>", b"\x1b[97;4u"),
                ("<D-x>", b"\x1b[120;9u"),
                ("<C-1>", b"\x1b[49;5u"),
                ("<C-Space>", b"\x1b[32;5u"),
                ("<C-\u{c9}>", b"\x1b[233;6u"),
                ("<Enter>", b"\r"),
                ("<Tab>", b"\t"),
                ("<BS>", b"\x7f"),
                ("<S-Enter>", b"\x1b[13;2u"),
                ("<C-Enter>", b"\x1b[13;5u"),
                ("<M-Enter>", b"\x1b[13;3u"),
                ("<S-Tab>", b"\x1b[9;2u"),
                ("<C-Tab>", b"\x1b[9;5u"),
                ("<C-BS>", b"\x1b[127;5u"),
                ("<M-BS>", b"\x1b[127;3u"),
                ("a", b"a"),
                ("<S-a>", b"A"),
                ("<S-1>", b"\x1b[49;2u"),
                ("<M-S-1>", b"\x1b[49;4u"),
                ("<S-Space>", b"\x1b[32;2u"),
                ("<S-\u{e9}>", "\u{c9}".as_bytes()),
                ("<Space>", b" "),
                ("<Up>", b"\x1b[A"),
                ("<C-Up>", b"\x1b[1;5A"),
                ("<M-Up>", b"\x1b[1;3A"),
                ("<F5>", b"\x1b[15~"),
                ("<C-F1>", b"\x1b[1;5P"),
            ],
        );
        let app_kitty = KeyboardModes {
            application_cursor: true,
            ..KITTY
        };
        check(&app_kitty, &[("<Up>", b"\x1bOA")]);
        // kitty wins over modifyOtherKeys
        let both = KeyboardModes {
            modify_other_keys: 2,
            ..KITTY
        };
        check(&both, &[("<C-S-c>", b"\x1b[99;6u")]);
        // only the disambiguate bit switches to kitty encoding
        let no_disambiguate = KeyboardModes {
            kitty_flags: 2,
            ..LEGACY
        };
        check(&no_disambiguate, &[("<Esc>", b"\x1b")]);
    }

    #[test]
    fn function_key_out_of_range() {
        let err = encode_key(&Key::plain(KeyCode::F(13)), &LEGACY).unwrap_err();
        assert!(matches!(err, KeyError::InvalidToken { .. }));
        assert!(encode_key(&Key::plain(KeyCode::F(0)), &KITTY).is_err());
    }

    #[test]
    fn control_chars_encode_as_their_keys() {
        assert_eq!(encode_key(&Key::char('\n'), &LEGACY).unwrap(), b"\r");
        assert_eq!(encode_key(&Key::char('\t'), &LEGACY).unwrap(), b"\t");
        assert_eq!(encode_key(&Key::char('\x01'), &LEGACY).unwrap(), b"\x01");
        assert_eq!(
            encode_key(&Key::char('\x01'), &KITTY).unwrap(),
            b"\x1b[97;5u"
        );
        assert_eq!(encode_key(&Key::char('\x1b'), &KITTY).unwrap(), b"\x1b[27u");
        assert_eq!(encode_key(&Key::char('\x7f'), &LEGACY).unwrap(), b"\x7f");
    }

    #[test]
    fn unnormalized_keys_are_normalized() {
        let ca = Key::new(
            KeyCode::Char('A'),
            Mods {
                ctrl: true,
                ..Mods::NONE
            },
        );
        assert_eq!(encode_key(&ca, &LEGACY).unwrap(), b"\x01");
        let sa = Key::new(
            KeyCode::Char('a'),
            Mods {
                shift: true,
                ..Mods::NONE
            },
        );
        assert_eq!(encode_key(&sa, &LEGACY).unwrap(), b"A");
    }

    #[test]
    fn inputs_one_chunk_each() {
        let inputs = parse_notation("a\nb\r\nc<CR><C-c>").unwrap();
        let chunks = encode_inputs(&inputs, &LEGACY).unwrap();
        assert_eq!(
            chunks,
            vec![b"a\rb\rc".to_vec(), b"\r".to_vec(), b"\x03".to_vec()]
        );
        let bad = parse_notation("x<C-S-c>").unwrap();
        assert!(matches!(
            encode_inputs(&bad, &LEGACY),
            Err(KeyError::UnsupportedCombination { .. })
        ));
    }

    #[test]
    fn literal_text_plain() {
        assert_eq!(
            encode_literal_text("hello", true, PasteMode::Auto),
            b"hello"
        );
        assert_eq!(encode_literal_text("a\nb", false, PasteMode::Auto), b"a\rb");
        assert_eq!(
            encode_literal_text("a\r\nb", false, PasteMode::Never),
            b"a\rb"
        );
        assert_eq!(encode_literal_text("a\nb", true, PasteMode::Never), b"a\rb");
        assert_eq!(encode_literal_text("hi", false, PasteMode::Always), b"hi");
        // no backslash-escape processing
        assert_eq!(
            encode_literal_text(r"a\nb\x41\\", true, PasteMode::Auto),
            br"a\nb\x41\\"
        );
        // embedded paste-end is only stripped when wrapping
        assert_eq!(
            encode_literal_text("x\x1b[201~", false, PasteMode::Auto),
            b"x\x1b[201~"
        );
    }

    #[test]
    fn literal_text_bracketed() {
        assert_eq!(
            encode_literal_text("a\nb", true, PasteMode::Auto),
            b"\x1b[200~a\rb\x1b[201~"
        );
        assert_eq!(
            encode_literal_text("a\r\nb", true, PasteMode::Auto),
            b"\x1b[200~a\rb\x1b[201~"
        );
        assert_eq!(
            encode_literal_text("a\tb", true, PasteMode::Auto),
            b"\x1b[200~a\tb\x1b[201~"
        );
        assert_eq!(
            encode_literal_text("hi", true, PasteMode::Always),
            b"\x1b[200~hi\x1b[201~"
        );
        assert_eq!(
            encode_literal_text("x\x1b[201~y\n", true, PasteMode::Auto),
            b"\x1b[200~xy\r\x1b[201~"
        );
        assert_eq!(
            encode_literal_text("\x1b[20\x1b[201~1~z", true, PasteMode::Always),
            b"\x1b[200~z\x1b[201~"
        );
    }

    #[test]
    fn paste_mode_default_is_auto() {
        assert_eq!(PasteMode::default(), PasteMode::Auto);
    }
}
