//! Key model, key-name parsing and terminal key encoding.
//!
//! This module is pure (no I/O). It provides:
//!
//! - the [`Key`] / [`Input`] model,
//! - [`parse_notation`]: vim-style notation used by `send` (`"ihello<Esc>:wq<CR>"`),
//! - [`parse_key_token`] / [`parse_press_args`]: one key per `press`
//!   argument, in the same notation with optional brackets (`Enter`, `C-x`,
//!   `<C-S-Up>`),
//! - [`encode_key`] / [`encode_inputs`]: bytes for the program's current
//!   [`KeyboardModes`] (legacy, xterm modifyOtherKeys, kitty "disambiguate"),
//! - [`encode_literal_text`]: text for `type`, with bracketed paste.
//!
//! Every key is either encoded faithfully or rejected with a [`KeyError`];
//! modifiers are never silently dropped.

use std::fmt;

mod encode;
mod names;
mod notation;
mod token;

pub use encode::{encode_inputs, encode_key, encode_literal_text, PasteMode};
pub use notation::parse_notation;
pub use token::{parse_key_token, parse_press_args};

/// Modifier state of a key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_: bool,
}

impl Mods {
    /// No modifiers.
    pub const NONE: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        super_: false,
    };

    /// True when no modifier is set.
    pub fn is_empty(&self) -> bool {
        !(self.ctrl || self.alt || self.shift || self.super_)
    }

    /// xterm/kitty modifier parameter: `1 + shift + 2*alt + 4*ctrl + 8*super`.
    pub fn param(&self) -> u8 {
        1 + u8::from(self.shift)
            + 2 * u8::from(self.alt)
            + 4 * u8::from(self.ctrl)
            + 8 * u8::from(self.super_)
    }
}

/// A physical key (without modifiers). `Space` is `Char(' ')`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    Char(char),
    Enter,
    Tab,
    Escape,
    Backspace,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    /// Function key `F1`..=`F12`.
    F(u8),
}

/// A key press: key code plus modifiers.
///
/// Keys produced by the parsers are [normalized](Key::normalized), so
/// `<C-a>` and `<C-A>` compare equal while `<M-a>` and `<M-A>` do not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub code: KeyCode,
    pub mods: Mods,
}

impl Key {
    /// Create a key from a code and modifiers.
    pub fn new(code: KeyCode, mods: Mods) -> Self {
        Key { code, mods }
    }

    /// An unmodified key.
    pub fn plain(code: KeyCode) -> Self {
        Key {
            code,
            mods: Mods::NONE,
        }
    }

    /// An unmodified character key.
    pub fn char(c: char) -> Self {
        Key::plain(KeyCode::Char(c))
    }

    /// Canonical form of the key, matching the bytes terminals really send:
    ///
    /// - ASCII control characters become the key that sends them: `\t` → Tab,
    ///   `\r`/`\n` → Enter, ESC → Escape, DEL → Backspace, NUL → `<C-@>`,
    ///   0x01..=0x1A → `<C-a>`..`<C-z>`, 0x1C..=0x1F → `<C-\>` `<C-]>` `<C-^>` `<C-_>`.
    /// - ctrl + ASCII letter: the letter is lowercased (`<C-A>` == `<C-a>`);
    ///   an explicit shift is kept (`<C-S-a>`).
    /// - shift + a cased letter (any script) without ctrl: the letter is
    ///   uppercased and the shift flag cleared (`<S-a>` == `A`,
    ///   `<S-é>` == `É`, `<M-S-a>` == `<M-A>`). Letters whose uppercase is not a
    ///   single character (`ß`) keep the shift flag.
    /// - everything else is unchanged (shift on a non-letter is kept and is
    ///   rejected by the legacy encoder).
    pub fn normalized(self) -> Key {
        let mut key = self;
        if let KeyCode::Char(c) = key.code {
            if let Some((code, ctrl)) = control_char_key(c) {
                key.code = code;
                key.mods.ctrl |= ctrl;
            }
        }
        if let KeyCode::Char(c) = key.code {
            if key.mods.ctrl {
                if c.is_ascii_alphabetic() {
                    key.code = KeyCode::Char(c.to_ascii_lowercase());
                }
            } else if key.mods.shift {
                if let Some(upper) = single_uppercase(c) {
                    key.code = KeyCode::Char(upper);
                    key.mods.shift = false;
                }
            }
        }
        key
    }

    fn name(&self) -> String {
        match self.code {
            KeyCode::Char('<') => "lt".into(),
            KeyCode::Char('>') => "gt".into(),
            KeyCode::Char(' ') => "Space".into(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "Enter".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::Escape => "Esc".into(),
            KeyCode::Backspace => "BS".into(),
            KeyCode::Delete => "Del".into(),
            KeyCode::Insert => "Insert".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::PageUp => "PageUp".into(),
            KeyCode::PageDown => "PageDown".into(),
            KeyCode::Up => "Up".into(),
            KeyCode::Down => "Down".into(),
            KeyCode::Left => "Left".into(),
            KeyCode::Right => "Right".into(),
            KeyCode::F(n) => format!("F{n}"),
        }
    }
}

/// Renders the [normalized](Key::normalized) key in canonical vim notation:
/// `a`, `A`, `<lt>`, `<Space>`, `<Enter>`, `<Esc>`, `<BS>`, `<C-S-Up>`;
/// ASCII control characters render as their key (`\t` → `<Tab>`, 0x01 →
/// `<C-a>`). Modifier order is `C`, `S`, `M`, `D`. The output parses back to
/// the same normalized key with [`parse_notation`], except for non-ASCII
/// whitespace/control characters combined with modifiers, which have no
/// notation.
impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = self.normalized();
        if key.mods.is_empty() {
            if let KeyCode::Char(c) = key.code {
                if c != '<' && c != ' ' {
                    return write!(f, "{c}");
                }
            }
        }
        f.write_str("<")?;
        if key.mods.ctrl {
            f.write_str("C-")?;
        }
        if key.mods.shift {
            f.write_str("S-")?;
        }
        if key.mods.alt {
            f.write_str("M-")?;
        }
        if key.mods.super_ {
            f.write_str("D-")?;
        }
        write!(f, "{}>", key.name())
    }
}

/// The key that sends ASCII control character `c`, and whether ctrl is
/// implied.
fn control_char_key(c: char) -> Option<(KeyCode, bool)> {
    let byte = u8::try_from(c).ok()?;
    Some(match byte {
        b'\t' => (KeyCode::Tab, false),
        b'\r' | b'\n' => (KeyCode::Enter, false),
        0x1b => (KeyCode::Escape, false),
        0x7f => (KeyCode::Backspace, false),
        0x00 => (KeyCode::Char('@'), true),
        0x01..=0x1a => (KeyCode::Char(char::from(b'a' + byte - 1)), true),
        0x1c => (KeyCode::Char('\\'), true),
        0x1d => (KeyCode::Char(']'), true),
        0x1e => (KeyCode::Char('^'), true),
        0x1f => (KeyCode::Char('_'), true),
        _ => return None,
    })
}

/// Uppercase of a cased letter, when it is a single character.
pub(crate) fn single_uppercase(c: char) -> Option<char> {
    if !(c.is_lowercase() || c.is_uppercase()) {
        return None;
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => Some(u),
        _ => None,
    }
}

/// One unit of input: literal text or a single key press.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Input {
    Text(String),
    Key(Key),
}

/// Keyboard-related modes the program has enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyboardModes {
    /// DECCKM (`\e[?1h`): cursor keys send `\eO…`.
    pub application_cursor: bool,
    /// DECKPAM (`\e=`). Currently informational: no keypad keys are modelled.
    pub application_keypad: bool,
    /// Kitty keyboard protocol flags. Only bit 1 ("disambiguate") is
    /// implemented; other bits are ignored.
    pub kitty_flags: u8,
    /// xterm `modifyOtherKeys` level (0, 1 or 2).
    pub modify_other_keys: u8,
}

/// Errors from key parsing and encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// A key name that is not known (e.g. `<Foo>`, `:wq`).
    UnknownKey {
        token: String,
        /// Closest known name, if any (e.g. `Esc` for `Esx`).
        suggestion: Option<String>,
    },
    /// A valid key that cannot be encoded in the program's keyboard mode.
    UnsupportedCombination { key: String, reason: String },
    /// A syntactically invalid token (e.g. `C-`, `Tab Tab`, `Ctrl+x`).
    InvalidToken { token: String, reason: String },
    /// No keys / no input given.
    Empty,
}

impl KeyError {
    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            KeyError::UnknownKey { .. } => "UNKNOWN_KEY",
            KeyError::UnsupportedCombination { .. } => "UNSUPPORTED_KEY",
            KeyError::InvalidToken { .. } | KeyError::Empty => "INVALID_INPUT",
        }
    }

    /// Actionable advice for the caller.
    pub fn hint(&self) -> Option<String> {
        match self {
            KeyError::UnknownKey { token, suggestion } => {
                let mut parts = Vec::new();
                if let Some(s) = suggestion {
                    parts.push(format!("Did you mean `{s}`?"));
                }
                if token.starts_with('<') {
                    parts.push("To send a literal '<', write `<lt>`.".to_string());
                } else if suggestion.is_none() && token.chars().count() > 1 {
                    parts.push(format!(
                        "Multi-character text is not a key; use `send '{token}'` or `type '{token}'`."
                    ));
                }
                if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" "))
                }
            }
            KeyError::UnsupportedCombination { .. } => Some(
                "The program has not enabled the kitty keyboard protocol or xterm \
                 modifyOtherKeys, so this combination cannot be sent distinctly."
                    .to_string(),
            ),
            KeyError::InvalidToken { .. } => Some(
                "Keys use vim notation, one per argument: `Enter`, `C-x`, `S-Tab`, `C-S-Up`."
                    .to_string(),
            ),
            KeyError::Empty => Some("Give at least one key, e.g. `press Enter`.".to_string()),
        }
    }
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::UnknownKey { token, .. } => write!(f, "unknown key '{token}'"),
            KeyError::UnsupportedCombination { key, reason } => {
                write!(f, "cannot encode {key}: {reason}")
            }
            KeyError::InvalidToken { token, reason } => {
                write!(f, "invalid key '{token}': {reason}")
            }
            KeyError::Empty => f.write_str("no keys given"),
        }
    }
}

impl std::error::Error for KeyError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(ctrl: bool, alt: bool, shift: bool, super_: bool) -> Mods {
        Mods {
            ctrl,
            alt,
            shift,
            super_,
        }
    }

    #[test]
    fn mods_param() {
        assert_eq!(Mods::NONE.param(), 1);
        assert_eq!(m(false, false, true, false).param(), 2);
        assert_eq!(m(false, true, false, false).param(), 3);
        assert_eq!(m(true, false, false, false).param(), 5);
        assert_eq!(m(true, false, true, false).param(), 6);
        assert_eq!(m(false, false, false, true).param(), 9);
        assert_eq!(m(true, true, true, true).param(), 16);
    }

    #[test]
    fn normalization() {
        let ca = Key::new(KeyCode::Char('A'), m(true, false, false, false)).normalized();
        assert_eq!(
            ca,
            Key::new(KeyCode::Char('a'), m(true, false, false, false))
        );
        let sa = Key::new(KeyCode::Char('a'), m(false, false, true, false)).normalized();
        assert_eq!(sa, Key::char('A'));
        let msa = Key::new(KeyCode::Char('a'), m(false, true, true, false)).normalized();
        assert_eq!(
            msa,
            Key::new(KeyCode::Char('A'), m(false, true, false, false))
        );
        let csa = Key::new(KeyCode::Char('A'), m(true, false, true, false)).normalized();
        assert_eq!(
            csa,
            Key::new(KeyCode::Char('a'), m(true, false, true, false))
        );
        let s1 = Key::new(KeyCode::Char('1'), m(false, false, true, false)).normalized();
        assert!(s1.mods.shift);
    }

    #[test]
    fn normalization_non_ascii_shift() {
        let shift = m(false, false, true, false);
        assert_eq!(
            Key::new(KeyCode::Char('\u{e9}'), shift).normalized(),
            Key::char('\u{c9}')
        );
        assert_eq!(
            Key::new(KeyCode::Char('\u{c9}'), shift).normalized(),
            Key::char('\u{c9}')
        );
        // no single-char uppercase: shift is kept
        let sz = Key::new(KeyCode::Char('\u{df}'), shift).normalized();
        assert!(sz.mods.shift);
        // ctrl keeps non-ASCII case as is
        let ce = Key::new(KeyCode::Char('\u{c9}'), m(true, false, false, false)).normalized();
        assert_eq!(ce.code, KeyCode::Char('\u{c9}'));
    }

    #[test]
    fn normalization_control_chars() {
        let ctrl = m(true, false, false, false);
        let cases = [
            ('\t', Key::plain(KeyCode::Tab)),
            ('\r', Key::plain(KeyCode::Enter)),
            ('\n', Key::plain(KeyCode::Enter)),
            ('\x1b', Key::plain(KeyCode::Escape)),
            ('\x7f', Key::plain(KeyCode::Backspace)),
            ('\0', Key::new(KeyCode::Char('@'), ctrl)),
            ('\x01', Key::new(KeyCode::Char('a'), ctrl)),
            ('\x08', Key::new(KeyCode::Char('h'), ctrl)),
            ('\x1a', Key::new(KeyCode::Char('z'), ctrl)),
            ('\x1c', Key::new(KeyCode::Char('\\'), ctrl)),
            ('\x1d', Key::new(KeyCode::Char(']'), ctrl)),
            ('\x1e', Key::new(KeyCode::Char('^'), ctrl)),
            ('\x1f', Key::new(KeyCode::Char('_'), ctrl)),
        ];
        for (c, want) in cases {
            assert_eq!(Key::char(c).normalized(), want, "{c:?}");
        }
        let alt_tab = Key::new(KeyCode::Char('\t'), m(false, true, false, false));
        assert_eq!(alt_tab.to_string(), "<M-Tab>");
        let ctrl_tab = Key::new(KeyCode::Char('\t'), ctrl);
        assert_eq!(ctrl_tab.to_string(), "<C-Tab>");
        assert_eq!(Key::char('\x01').to_string(), "<C-a>");
    }

    #[test]
    fn display_canonical() {
        let cases = [
            (Key::char('a'), "a"),
            (Key::char('A'), "A"),
            (Key::char('<'), "<lt>"),
            (Key::char('>'), ">"),
            (Key::char(' '), "<Space>"),
            (Key::plain(KeyCode::Enter), "<Enter>"),
            (Key::plain(KeyCode::Escape), "<Esc>"),
            (Key::plain(KeyCode::F(5)), "<F5>"),
            (
                Key::new(KeyCode::Up, m(true, false, true, false)),
                "<C-S-Up>",
            ),
            (
                Key::new(KeyCode::Char('x'), m(true, true, true, true)),
                "<C-S-M-D-x>",
            ),
            (
                Key::new(KeyCode::Char('>'), m(false, true, false, false)),
                "<M-gt>",
            ),
            (
                Key::new(KeyCode::Char('<'), m(true, false, false, false)),
                "<C-lt>",
            ),
            (
                Key::new(KeyCode::Char('-'), m(true, false, false, false)),
                "<C-->",
            ),
        ];
        for (key, want) in cases {
            assert_eq!(key.to_string(), want, "{key:?}");
        }
    }

    #[test]
    fn display_round_trips_through_notation() {
        let keys = [
            Key::char('a'),
            Key::char('<'),
            Key::char(' '),
            Key::new(KeyCode::Up, m(true, false, true, false)),
            Key::new(KeyCode::Char('x'), m(true, true, true, true)),
            Key::new(KeyCode::Char('>'), m(false, true, false, false)),
            Key::new(KeyCode::Char('-'), m(true, false, false, false)),
            Key::new(KeyCode::Char('A'), m(false, true, false, false)),
            Key::new(KeyCode::Backspace, m(true, false, false, false)),
            Key::new(KeyCode::F(12), m(false, false, false, true)),
        ];
        for key in keys {
            let parsed = parse_notation(&key.to_string()).unwrap();
            let got = match &parsed[..] {
                [Input::Key(k)] => *k,
                [Input::Text(t)] if t.chars().count() == 1 => Key::char(t.chars().next().unwrap()),
                other => panic!("{key:?} -> {other:?}"),
            };
            assert_eq!(got, key, "{key}");
        }
    }

    /// Property-style: for every key code (including ASCII control and
    /// tricky characters) under all 16 modifier combinations, `Display`
    /// parses back to the normalized key with both parsers.
    #[test]
    fn display_round_trip_all_modifier_combinations() {
        let mut codes: Vec<KeyCode> = vec![
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::Escape,
            KeyCode::Backspace,
            KeyCode::Delete,
            KeyCode::Insert,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
        ];
        codes.extend((1..=12).map(KeyCode::F));
        codes.extend((0u8..0x20).map(|b| KeyCode::Char(char::from(b))));
        codes.extend((0x20u8..0x7f).map(|b| KeyCode::Char(char::from(b))));
        codes.push(KeyCode::Char('\x7f'));
        codes.extend(
            [
                '\u{e9}', '\u{c9}', '\u{df}', '\u{3b1}', '\u{2713}', '\u{3042}',
            ]
            .map(KeyCode::Char),
        );
        let mut checked = 0;
        for code in codes {
            for bits in 0u8..16 {
                let mods = m(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
                let key = Key::new(code, mods);
                let want = key.normalized();
                let shown = key.to_string();
                let parsed =
                    parse_notation(&shown).unwrap_or_else(|e| panic!("{key:?} -> {shown:?}: {e}"));
                let got = match &parsed[..] {
                    [Input::Key(k)] => *k,
                    [Input::Text(t)] if t.chars().count() == 1 => {
                        Key::char(t.chars().next().unwrap())
                    }
                    other => panic!("{key:?} -> {shown:?} -> {other:?}"),
                };
                assert_eq!(got, want, "notation: {key:?} -> {shown:?}");
                let pressed = parse_key_token(&shown)
                    .unwrap_or_else(|e| panic!("press {key:?} -> {shown:?}: {e}"));
                assert_eq!(pressed, want, "press: {key:?} -> {shown:?}");
                checked += 1;
            }
        }
        assert!(checked > 2000);
    }

    #[test]
    fn error_codes_and_hints() {
        let unknown = KeyError::UnknownKey {
            token: "<Esx>".into(),
            suggestion: Some("Esc".into()),
        };
        assert_eq!(unknown.code(), "UNKNOWN_KEY");
        let hint = unknown.hint().unwrap();
        assert!(hint.contains("Esc") && hint.contains("<lt>"), "{hint}");

        let wq = KeyError::UnknownKey {
            token: ":wq".into(),
            suggestion: None,
        };
        let hint = wq.hint().unwrap();
        assert!(
            hint.contains("send ':wq'") && hint.contains("type"),
            "{hint}"
        );

        let unsup = KeyError::UnsupportedCombination {
            key: "<C-S-c>".into(),
            reason: "x".into(),
        };
        assert_eq!(unsup.code(), "UNSUPPORTED_KEY");
        assert!(unsup.hint().unwrap().contains("kitty"));
        assert_eq!(unsup.to_string(), "cannot encode <C-S-c>: x");

        let inv = KeyError::InvalidToken {
            token: "a+b".into(),
            reason: "y".into(),
        };
        assert_eq!(inv.code(), "INVALID_INPUT");
        assert_eq!(KeyError::Empty.code(), "INVALID_INPUT");
        let _: &dyn std::error::Error = &inv;
    }
}
