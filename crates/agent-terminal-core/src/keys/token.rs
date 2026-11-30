//! Key tokens used by `press`: one key per token, in the same vim notation
//! `send` uses inside `<…>`, with the angle brackets optional.

use super::names::{is_bare_mod, resolve, split_mods, with_mods};
use super::{Key, KeyError};

/// Parse a single key token.
///
/// A token is `(MOD-)*NAME`, optionally wrapped in `<…>`: exactly what `send`
/// accepts between angle brackets. MOD is `C`, `S`, `M`/`A` or `D`
/// (case-insensitive); NAME is a single character or a key name (`Enter`,
/// `Esc`, `Tab`, `Up`, `PageDown`, `F5`, `Space`, …). So `Tab`, `<Tab>`,
/// `C-c`, `<C-c>`, `S-Tab`, `M-x`, `C-S-Up` and `:` are all keys.
///
/// Errors are never silent: whitespace, a modifier without a key, unknown
/// names, multi-character text (`:wq`), and other spellings such as
/// `Ctrl+C` (the error suggests the notation form).
pub fn parse_key_token(token: &str) -> Result<Key, KeyError> {
    if token.is_empty() {
        return Err(KeyError::Empty);
    }
    let invalid = |reason: String| KeyError::InvalidToken {
        token: token.to_string(),
        reason,
    };
    if token.chars().any(char::is_whitespace) {
        return Err(invalid(
            "a key cannot contain whitespace; pass each key as its own argument".into(),
        ));
    }
    let content = match token.strip_prefix('<').and_then(|t| t.strip_suffix('>')) {
        Some(inner) if !inner.is_empty() => inner,
        Some(_) => return Err(invalid("empty <> key".into())),
        None => token,
    };
    if is_bare_mod(content) {
        return Err(invalid("modifier without a key".into()));
    }
    let (mods, name) = split_mods(content);
    match resolve(name, token)? {
        Some(key) => Ok(with_mods(key, mods)),
        None => Err(match notation_hint(content) {
            Some(hint) => invalid(hint),
            None => KeyError::UnknownKey {
                token: token.to_string(),
                suggestion: None,
            },
        }),
    }
}

/// Explain spellings from other tools (`Ctrl+C`, `Control-x`, `Shift+Tab`)
/// in terms of the notation.
fn notation_hint(token: &str) -> Option<String> {
    let mut parts: Vec<&str> = token.split(['+', '-']).collect();
    let key = parts.pop()?;
    if parts.is_empty() || key.is_empty() {
        return None;
    }
    let mut prefix = String::new();
    for part in parts {
        let letter = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => 'C',
            "alt" | "meta" | "option" => 'M',
            "shift" => 'S',
            "super" | "cmd" | "command" | "win" => 'D',
            _ => return None,
        };
        prefix.push(letter);
        prefix.push('-');
    }
    Some(format!("write modifiers in vim notation: {prefix}{key}"))
}

/// Parse `press` arguments: one key per argument. No keys at all is
/// [`KeyError::Empty`].
pub fn parse_press_args<S: AsRef<str>>(args: &[S]) -> Result<Vec<Key>, KeyError> {
    if args.is_empty() {
        return Err(KeyError::Empty);
    }
    args.iter().map(|a| parse_key_token(a.as_ref())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{KeyCode, Mods};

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

    fn invalid(s: &str) -> String {
        match parse_key_token(s) {
            Err(KeyError::InvalidToken { reason, .. }) => reason,
            other => panic!("{s:?} -> {other:?}"),
        }
    }

    fn unknown(s: &str) {
        assert!(
            matches!(parse_key_token(s), Err(KeyError::UnknownKey { .. })),
            "{s:?} -> {:?}",
            parse_key_token(s)
        );
    }

    #[test]
    fn single_chars() {
        for c in ["a", "A", ":", "/", "+", "-", "<", ">"] {
            assert_eq!(p(c), Key::char(c.chars().next().unwrap()));
        }
    }

    #[test]
    fn names() {
        assert_eq!(p("Enter"), Key::plain(KeyCode::Enter));
        assert_eq!(p("cr"), Key::plain(KeyCode::Enter));
        assert_eq!(p("Esc"), Key::plain(KeyCode::Escape));
        assert_eq!(p("Up"), Key::plain(KeyCode::Up));
        assert_eq!(p("PgDn"), Key::plain(KeyCode::PageDown));
        assert_eq!(p("F5"), Key::plain(KeyCode::F(5)));
        assert_eq!(p("Space"), Key::char(' '));
        assert_eq!(p("lt"), Key::char('<'));
        assert_eq!(p("Nul"), k(KeyCode::Char('@'), true, false, false, false));
    }

    #[test]
    fn brackets_are_optional() {
        for (bare, wrapped) in [("Tab", "<Tab>"), ("C-c", "<C-c>"), ("S-Tab", "<S-Tab>")] {
            assert_eq!(p(bare), p(wrapped));
        }
        assert_eq!(p("<lt>"), Key::char('<'));
        assert_eq!(p("<C->>"), k(KeyCode::Char('>'), true, false, false, false));
    }

    #[test]
    fn modifiers() {
        assert_eq!(p("C-x"), k(KeyCode::Char('x'), true, false, false, false));
        assert_eq!(p("C-X"), p("C-x"));
        assert_eq!(p("c-x"), p("C-x"));
        assert_eq!(p("M-x"), k(KeyCode::Char('x'), false, true, false, false));
        assert_eq!(p("A-x"), p("M-x"));
        assert_eq!(p("D-x"), k(KeyCode::Char('x'), false, false, false, true));
        assert_eq!(p("S-Tab"), k(KeyCode::Tab, false, false, true, false));
        assert_eq!(p("C-S-Up"), k(KeyCode::Up, true, false, true, false));
        assert_eq!(p("C--"), k(KeyCode::Char('-'), true, false, false, false));
        assert_eq!(p("S-a"), Key::char('A'));
        assert_eq!(p("M-A"), k(KeyCode::Char('A'), false, true, false, false));
    }

    #[test]
    fn errors() {
        assert_eq!(parse_key_token(""), Err(KeyError::Empty));
        invalid("<>");
        assert!(invalid("C-").contains("without a key"));
        assert!(invalid("Tab Tab").contains("own argument"));
        unknown("C-S-");
        unknown("C-Foo");
        unknown("<Foo>");
        unknown(":wq");
        unknown("hello");
        assert_eq!(
            parse_key_token("Esx"),
            Err(KeyError::UnknownKey {
                token: "Esx".into(),
                suggestion: Some("Esc".into())
            })
        );
    }

    #[test]
    fn other_tools_spellings_are_rejected_with_the_notation_form() {
        for (token, want) in [
            ("Ctrl+C", "C-C"),
            ("Control+Shift+Up", "C-S-Up"),
            ("Shift-Tab", "S-Tab"),
            ("Alt+x", "M-x"),
            ("Cmd+s", "D-s"),
        ] {
            assert!(invalid(token).ends_with(want), "{token}");
        }
        unknown("ArrowUp");
        unknown("Plus");
        unknown("Hyper+x");
    }

    #[test]
    fn press_args_are_one_key_each() {
        let want = vec![
            Key::plain(KeyCode::Tab),
            Key::plain(KeyCode::Tab),
            Key::plain(KeyCode::Enter),
        ];
        assert_eq!(parse_press_args(&["Tab", "<Tab>", "CR"]).unwrap(), want);
        let none: [&str; 0] = [];
        assert_eq!(parse_press_args(&none), Err(KeyError::Empty));
        assert!(parse_press_args(&["Tab Tab"]).is_err());
        assert!(parse_press_args(&["Enter", ":wq"]).is_err());
    }
}
