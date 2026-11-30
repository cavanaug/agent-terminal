//! Key tokens used by `press`: vim (`<C-x>`), tmux (`C-x`), Playwright
//! (`Control+Shift+ArrowUp`), bare names (`Enter`) and single characters.

use super::names::{is_word, lookup, resolve, split_mods, with_mods};
use super::{Key, KeyError, Mods};

/// Parse a single key token.
///
/// Accepted forms:
/// - vim token `<C-x>`, `<lt>`;
/// - tmux style `C-x`, `M-x`, `S-Tab`, `C-M-x` (single-letter modifiers
///   `C`/`M`/`A`/`S`/`D`, case-insensitive, each followed by `-`); the
///   Playwright modifier words work with `-` too (`Ctrl-c`, `Shift-Tab`,
///   `Control-Alt-Delete`);
/// - Playwright style `Control+Shift+ArrowUp` with modifiers
///   `Control|Ctrl`, `Alt|Option|Meta`, `Shift`, `Super|Cmd|Command|Win`
///   (case-insensitive); `Plus` or a trailing `++` (`Control++`) is the `+` key;
/// - bare names (`Enter`, `PgDn`, `ArrowUp`, `F5`, `Space`, `Plus`, …);
/// - a single character (`a`, `:`, `/`, `+`).
///
/// Errors are never silent: unknown modifiers, several non-modifier parts,
/// a missing key, unknown names and multi-character text (`:wq`).
pub fn parse_key_token(token: &str) -> Result<Key, KeyError> {
    if token.is_empty() {
        return Err(KeyError::Empty);
    }
    let invalid = |reason: String| KeyError::InvalidToken {
        token: token.to_string(),
        reason,
    };
    if token.chars().any(char::is_whitespace) {
        return Err(invalid("a key token cannot contain whitespace".into()));
    }
    let mut chars = token.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(Key::char(c));
    }

    // vim: <…>
    if let Some(content) = token.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
        if content.is_empty() || content.contains('<') {
            return Err(invalid("malformed <…> token".into()));
        }
        let (mods, name) = split_mods(content);
        return match resolve(name, true, token)? {
            Some(key) => Ok(with_mods(key, mods)),
            None => Err(invalid(format!("'{name}' is not a key name"))),
        };
    }

    // tmux / dash style: C-x, S-Tab, C-M-x, Ctrl-c, Control-Shift-x
    let (mods, rest) = split_dash_mods(token);
    if !mods.is_empty() {
        return match resolve(rest, true, token)? {
            Some(key) => Ok(with_mods(key, mods)),
            None => Err(invalid(format!("'{rest}' is not a key name"))),
        };
    }
    if let Some(prefix) = token.strip_suffix('-') {
        if prefix.split('-').all(|part| dash_mod(part).is_some()) {
            return Err(invalid("modifier without a key".into()));
        }
    }
    if let Some((word, key)) = token.split_once('-') {
        if is_word(word) && !key.is_empty() && !token.contains('+') {
            return Err(invalid(format!(
                "unknown modifier '{word}' (expected C, M, S, D, Ctrl, Alt, Shift or Super)"
            )));
        }
    }

    // Playwright: Control+Shift+x, Control++
    if token.contains('+') {
        return parse_playwright(token);
    }

    // bare name
    if is_word(token) {
        if let Some(key) = lookup(token, true) {
            return Ok(key);
        }
        if playwright_mod(token).is_some() {
            return Err(invalid("modifier without a key".into()));
        }
    }
    resolve(token, true, token)?;
    Err(KeyError::UnknownKey {
        token: token.to_string(),
        suggestion: None,
    })
}

fn parse_playwright(token: &str) -> Result<Key, KeyError> {
    let invalid = |reason: String| KeyError::InvalidToken {
        token: token.to_string(),
        reason,
    };
    let (mod_part, key_part) = match token.strip_suffix("++") {
        Some(prefix) => (prefix, "+"),
        None => match token.rsplit_once('+') {
            Some(split) => split,
            None => return Err(invalid("expected Modifier+Key".into())),
        },
    };
    if key_part.is_empty() {
        return Err(invalid("empty key after '+'".into()));
    }
    let mut mods = Mods::NONE;
    for part in mod_part.split('+') {
        if part.is_empty() {
            return Err(invalid("empty modifier before '+'".into()));
        }
        match playwright_mod(part) {
            Some(m) => {
                mods.ctrl |= m.ctrl;
                mods.alt |= m.alt;
                mods.shift |= m.shift;
                mods.super_ |= m.super_;
            }
            None if part.chars().count() == 1 || lookup(part, true).is_some() => {
                return Err(invalid(format!(
                    "more than one non-modifier key ('{part}' and '{key_part}')"
                )));
            }
            None => {
                return Err(invalid(format!(
                    "unknown modifier '{part}' (expected Control, Alt, Shift or Super)"
                )));
            }
        }
    }
    if key_part.chars().count() > 1 && playwright_mod(key_part).is_some() {
        return Err(invalid("modifiers without a key".into()));
    }
    match resolve(key_part, true, token)? {
        Some(key) => Ok(with_mods(key, mods)),
        None => Err(invalid(format!("'{key_part}' is not a key name"))),
    }
}

/// Split leading dash-separated modifiers: single letters (`C`, `M`, `A`,
/// `S`, `D`) or words (`Ctrl`, `Control`, `Alt`, `Shift`, `Super`, …), all
/// case-insensitive. A modifier is consumed only when a non-empty key
/// follows, so `C--` and `Ctrl--` are ctrl + `-`.
fn split_dash_mods(token: &str) -> (Mods, &str) {
    let mut mods = Mods::NONE;
    let mut rest = token;
    while let Some(i) = rest.get(1..).and_then(|r| r.find('-')).map(|i| i + 1) {
        let after = &rest[i + 1..];
        let Some(m) = dash_mod(&rest[..i]).filter(|_| !after.is_empty()) else {
            break;
        };
        mods.ctrl |= m.ctrl;
        mods.alt |= m.alt;
        mods.shift |= m.shift;
        mods.super_ |= m.super_;
        rest = after;
    }
    (mods, rest)
}

/// A dash-style modifier: a single letter or a Playwright modifier word.
fn dash_mod(part: &str) -> Option<Mods> {
    let mut m = Mods::NONE;
    match part.to_ascii_lowercase().as_str() {
        "c" => m.ctrl = true,
        "m" | "a" => m.alt = true,
        "s" => m.shift = true,
        "d" => m.super_ = true,
        word => return playwright_mod(word),
    }
    Some(m)
}

fn playwright_mod(name: &str) -> Option<Mods> {
    let mut m = Mods::NONE;
    match name.to_ascii_lowercase().as_str() {
        "control" | "ctrl" => m.ctrl = true,
        "alt" | "option" | "meta" => m.alt = true,
        "shift" => m.shift = true,
        "super" | "cmd" | "command" | "win" => m.super_ = true,
        _ => return None,
    }
    Some(m)
}

/// Parse `press` arguments: each argument is split on ASCII whitespace and
/// every piece is a key token (so `press Tab Tab Enter` and
/// `press "Tab Tab Enter"` are equivalent). No keys at all is
/// [`KeyError::Empty`]; use `Space` for the space key.
pub fn parse_press_args<S: AsRef<str>>(args: &[S]) -> Result<Vec<Key>, KeyError> {
    let keys = args
        .iter()
        .flat_map(|a| a.as_ref().split_ascii_whitespace())
        .map(parse_key_token)
        .collect::<Result<Vec<_>, _>>()?;
    if keys.is_empty() {
        return Err(KeyError::Empty);
    }
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KeyCode;

    fn k(code: KeyCode, ctrl: bool, alt: bool, shift: bool, super_: bool) -> Key {
        Key::new(
            code,
            Mods {
                ctrl,
                alt,
                shift,
                super_,
            },
        )
    }

    fn p(s: &str) -> Key {
        parse_key_token(s).unwrap_or_else(|e| panic!("{s:?}: {e}"))
    }

    fn invalid(s: &str) {
        assert!(
            matches!(parse_key_token(s), Err(KeyError::InvalidToken { .. })),
            "{s:?} -> {:?}",
            parse_key_token(s)
        );
    }

    #[test]
    fn single_chars() {
        assert_eq!(p("a"), Key::char('a'));
        assert_eq!(p("A"), Key::char('A'));
        assert_eq!(p(":"), Key::char(':'));
        assert_eq!(p("/"), Key::char('/'));
        assert_eq!(p("+"), Key::char('+'));
        assert_eq!(p("-"), Key::char('-'));
        assert_eq!(p("<"), Key::char('<'));
    }

    #[test]
    fn bare_names() {
        assert_eq!(p("Enter"), Key::plain(KeyCode::Enter));
        assert_eq!(p("enter"), Key::plain(KeyCode::Enter));
        assert_eq!(p("Tab"), Key::plain(KeyCode::Tab));
        assert_eq!(p("ArrowUp"), Key::plain(KeyCode::Up));
        assert_eq!(p("arrowdown"), Key::plain(KeyCode::Down));
        assert_eq!(p("ArrowLeft"), Key::plain(KeyCode::Left));
        assert_eq!(p("ArrowRight"), Key::plain(KeyCode::Right));
        assert_eq!(p("PgDn"), Key::plain(KeyCode::PageDown));
        assert_eq!(p("F5"), Key::plain(KeyCode::F(5)));
        assert_eq!(p("Space"), Key::char(' '));
        assert_eq!(p("Plus"), Key::char('+'));
        assert_eq!(p("lt"), Key::char('<'));
        assert_eq!(p("Nul"), k(KeyCode::Char('@'), true, false, false, false));
    }

    #[test]
    fn vim_tokens() {
        assert_eq!(p("<C-x>"), k(KeyCode::Char('x'), true, false, false, false));
        assert_eq!(p("<C-X>"), p("<C-x>"));
        assert_eq!(p("<lt>"), Key::char('<'));
        assert_eq!(p("<S-Tab>"), k(KeyCode::Tab, false, false, true, false));
        assert_eq!(p("<ArrowUp>"), Key::plain(KeyCode::Up));
        invalid("<>");
        invalid("<foo-bar>");
        assert!(matches!(
            parse_key_token("<Foo>"),
            Err(KeyError::UnknownKey { .. })
        ));
    }

    #[test]
    fn tmux_style() {
        assert_eq!(p("C-x"), k(KeyCode::Char('x'), true, false, false, false));
        assert_eq!(p("M-x"), k(KeyCode::Char('x'), false, true, false, false));
        assert_eq!(p("A-x"), p("M-x"));
        assert_eq!(p("S-Tab"), k(KeyCode::Tab, false, false, true, false));
        assert_eq!(p("C-M-x"), k(KeyCode::Char('x'), true, true, false, false));
        assert_eq!(p("D-x"), k(KeyCode::Char('x'), false, false, false, true));
        assert_eq!(p("C-Up"), k(KeyCode::Up, true, false, false, false));
        assert_eq!(p("C--"), k(KeyCode::Char('-'), true, false, false, false));
        assert_eq!(p("C-+"), k(KeyCode::Char('+'), true, false, false, false));
        assert_eq!(p("S-a"), Key::char('A'));
        assert_eq!(p("M-A"), k(KeyCode::Char('A'), false, true, false, false));
        invalid("C-");
        invalid("C-S-");
        invalid("Ctrl-");
        invalid("C-foo+bar");
        assert!(matches!(
            parse_key_token("C-Foo"),
            Err(KeyError::UnknownKey { .. })
        ));
    }

    #[test]
    fn dash_style_word_modifiers() {
        assert_eq!(p("Ctrl-c"), p("C-c"));
        assert_eq!(p("ctrl-C"), p("C-c"));
        assert_eq!(p("Control-x"), p("C-x"));
        assert_eq!(p("Shift-Tab"), p("S-Tab"));
        assert_eq!(p("SHIFT-tab"), p("S-Tab"));
        assert_eq!(p("Alt-x"), p("M-x"));
        assert_eq!(p("Option-x"), p("M-x"));
        assert_eq!(p("Cmd-s"), p("D-s"));
        assert_eq!(p("Control-Alt-Delete"), p("Ctrl+Alt+Delete"));
        assert_eq!(p("Ctrl-S-x"), p("C-S-x"));
        assert_eq!(p("Ctrl--"), p("C--"));
        invalid("Hyper-x");
    }

    #[test]
    fn playwright_style() {
        assert_eq!(
            p("Control+Shift+ArrowUp"),
            k(KeyCode::Up, true, false, true, false)
        );
        assert_eq!(
            p("Ctrl+Alt+Delete"),
            k(KeyCode::Delete, true, true, false, false)
        );
        assert_eq!(
            p("ctrl+c"),
            k(KeyCode::Char('c'), true, false, false, false)
        );
        assert_eq!(p("Option+x"), p("M-x"));
        assert_eq!(p("Meta+x"), p("M-x"));
        assert_eq!(p("Cmd+s"), p("D-s"));
        assert_eq!(p("Command+s"), p("D-s"));
        assert_eq!(p("Win+s"), p("D-s"));
        assert_eq!(p("Super+s"), p("D-s"));
        assert_eq!(p("Shift+a"), Key::char('A'));
        assert_eq!(
            p("Shift+1"),
            k(KeyCode::Char('1'), false, false, true, false)
        );
        assert_eq!(p("Shift+Tab"), p("S-Tab"));
        assert_eq!(
            p("Control++"),
            k(KeyCode::Char('+'), true, false, false, false)
        );
        assert_eq!(p("Control+Plus"), p("Control++"));
        assert_eq!(
            p("Control+Space"),
            k(KeyCode::Char(' '), true, false, false, false)
        );
    }

    #[test]
    fn playwright_errors() {
        invalid("Hyper+x");
        invalid("a+b");
        invalid("Enter+x");
        invalid("Control+");
        invalid("+x");
        invalid("Control++x");
        invalid("Control+Shift");
        invalid("Shift");
        invalid("Control");
        assert!(matches!(
            parse_key_token("Control+Foo"),
            Err(KeyError::UnknownKey { .. })
        ));
    }

    #[test]
    fn unknown_and_text() {
        assert_eq!(
            parse_key_token(":wq"),
            Err(KeyError::UnknownKey {
                token: ":wq".into(),
                suggestion: None
            })
        );
        assert_eq!(
            parse_key_token("Esx"),
            Err(KeyError::UnknownKey {
                token: "Esx".into(),
                suggestion: Some("Esc".into())
            })
        );
        assert_eq!(
            parse_key_token("ArowUp"),
            Err(KeyError::UnknownKey {
                token: "ArowUp".into(),
                suggestion: Some("ArrowUp".into())
            })
        );
        assert!(matches!(
            parse_key_token("hello"),
            Err(KeyError::UnknownKey { .. })
        ));
        assert_eq!(parse_key_token(""), Err(KeyError::Empty));
    }

    #[test]
    fn press_args_split_on_whitespace() {
        let want = vec![
            Key::plain(KeyCode::Tab),
            Key::plain(KeyCode::Tab),
            Key::plain(KeyCode::Enter),
        ];
        assert_eq!(parse_press_args(&["Tab Tab Enter"]).unwrap(), want);
        assert_eq!(parse_press_args(&["Tab", "Tab", "Enter"]).unwrap(), want);
        let owned: Vec<String> = vec!["Tab  Tab".into(), "\tEnter ".into()];
        assert_eq!(parse_press_args(&owned).unwrap(), want);
    }

    #[test]
    fn press_args_errors() {
        let none: [&str; 0] = [];
        assert_eq!(parse_press_args(&none), Err(KeyError::Empty));
        assert_eq!(parse_press_args(&["  "]), Err(KeyError::Empty));
        assert!(matches!(
            parse_press_args(&["Enter", ":wq"]),
            Err(KeyError::UnknownKey { .. })
        ));
    }
}
