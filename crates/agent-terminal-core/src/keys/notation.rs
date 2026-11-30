//! Vim-style key notation used by `send`.

use super::names::{is_bare_mod, is_word, resolve, split_mods, with_mods};
use super::{Input, KeyError};

/// Maximum length of a `<…>` token, including the angle brackets.
const MAX_TOKEN_CHARS: usize = 32;

/// Parse vim-style notation into a sequence of [`Input`]s.
///
/// Text outside `<…>` is literal (consecutive characters coalesce into one
/// [`Input::Text`]). A `<` starts a key token only when the text up to the
/// next `>` (at most 32 characters in total) has the form `<(MOD-)*NAME>`
/// with no whitespace, where MOD is `C`, `S`, `M`/`A` or `D`
/// (case-insensitive) and NAME is a single character or a word made of ASCII
/// letters and digits. Anything else (`a < b`, `<<`, `<foo bar>`, `<br/>`)
/// stays literal text.
///
/// A well-formed token with an unknown NAME (`<Foo>`) is an
/// [`KeyError::UnknownKey`] error rather than being typed literally, as is a
/// token whose modifiers are followed by something that is not a key name
/// (`<C-12>`, `<C-S->`, `<C->`). `<C->>` is ctrl + `>`.
/// Unmodified `<lt>`, `<gt>`, `<Bslash>` and `<Bar>` become literal text.
/// Empty input is [`KeyError::Empty`].
pub fn parse_notation(s: &str) -> Result<Vec<Input>, KeyError> {
    if s.is_empty() {
        return Err(KeyError::Empty);
    }
    let mut out = Vec::new();
    let mut text = String::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            if let Some((len, input)) = try_token(rest)? {
                rest = &rest[len..];
                match input {
                    Input::Text(t) => text.push_str(&t),
                    key => {
                        if !text.is_empty() {
                            out.push(Input::Text(std::mem::take(&mut text)));
                        }
                        out.push(key);
                    }
                }
                continue;
            }
        }
        text.push(c);
        rest = &rest[c.len_utf8()..];
    }
    if !text.is_empty() {
        out.push(Input::Text(text));
    }
    Ok(out)
}

/// Try to parse a `<…>` token at the start of `rest` (which starts with `<`).
/// Returns the byte length consumed and the resulting input, or `None` when
/// the `<` is literal text.
fn try_token(rest: &str) -> Result<Option<(usize, Input)>, KeyError> {
    let Some((close, _)) = rest
        .char_indices()
        .take(MAX_TOKEN_CHARS)
        .skip(1)
        .find(|(_, c)| *c == '>')
    else {
        return Ok(None);
    };
    let content = &rest[1..close];
    if content.is_empty() || content.chars().any(|c| c.is_whitespace() || c == '<') {
        return Ok(None);
    }
    let token = &rest[..=close];
    // `<C->>`: ctrl + '>' (the first '>' belongs to the name).
    if content.ends_with('-') && rest[close + 1..].starts_with('>') {
        let extended = &rest[1..close + 1];
        let (mods, name) = split_mods(extended);
        if !mods.is_empty() && name == ">" && rest[..close + 2].chars().count() <= MAX_TOKEN_CHARS {
            let key = with_mods(super::Key::char('>'), mods);
            return Ok(Some((close + 2, Input::Key(key))));
        }
    }
    let (mods, name) = split_mods(content);
    let Some(key) = resolve(name, false, token)? else {
        // Modifiers followed by something that is not a key name (`<C-12>`,
        // `<C-S->`, `<C->`) are a malformed key, not literal text.
        if !mods.is_empty() || is_bare_mod(name) {
            return Err(KeyError::UnknownKey {
                token: token.to_string(),
                suggestion: None,
            });
        }
        return Ok(None);
    };
    if mods.is_empty() && is_word(name) {
        let lower = name.to_ascii_lowercase();
        if matches!(lower.as_str(), "lt" | "gt" | "bslash" | "bar") {
            if let super::KeyCode::Char(c) = key.code {
                return Ok(Some((close + 1, Input::Text(c.to_string()))));
            }
        }
    }
    Ok(Some((close + 1, Input::Key(with_mods(key, mods)))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Key, KeyCode, Mods};

    fn text(s: &str) -> Input {
        Input::Text(s.to_string())
    }

    fn key(code: KeyCode) -> Input {
        Input::Key(Key::plain(code))
    }

    fn keym(code: KeyCode, ctrl: bool, alt: bool, shift: bool, super_: bool) -> Input {
        Input::Key(Key::new(
            code,
            Mods {
                ctrl,
                alt,
                shift,
                super_,
            },
        ))
    }

    fn one_key(s: &str) -> Key {
        match parse_notation(s).unwrap().as_slice() {
            [Input::Key(k)] => *k,
            other => panic!("{s:?} -> {other:?}"),
        }
    }

    #[test]
    fn plain_text_coalesces() {
        assert_eq!(
            parse_notation("hello world").unwrap(),
            vec![text("hello world")]
        );
    }

    #[test]
    fn mixed_text_and_keys() {
        assert_eq!(
            parse_notation("ihello<Esc>:wq<CR>").unwrap(),
            vec![
                text("ihello"),
                key(KeyCode::Escape),
                text(":wq"),
                key(KeyCode::Enter)
            ]
        );
    }

    #[test]
    fn literal_angle_brackets() {
        for s in [
            "a < b",
            "<",
            "<<",
            "<foo bar>",
            "<>",
            "x<y",
            "<br/>",
            "<12>",
            "<a-b c>",
        ] {
            assert_eq!(parse_notation(s).unwrap(), vec![text(s)], "{s:?}");
        }
        assert_eq!(
            parse_notation("if a<b && c>d").unwrap(),
            vec![text("if a<b && c>d")]
        );
    }

    #[test]
    fn lt_and_friends_are_text() {
        assert_eq!(parse_notation("<lt>").unwrap(), vec![text("<")]);
        assert_eq!(parse_notation("a<lt>b").unwrap(), vec![text("a<b")]);
        assert_eq!(
            parse_notation("<LT><gt><Bslash><Bar>").unwrap(),
            vec![text("<>\\|")]
        );
        assert_eq!(
            parse_notation("<lt>Esc>").unwrap(),
            vec![text("<Esc>")],
            "<lt> lets callers spell a token literally"
        );
    }

    #[test]
    fn too_long_token_is_literal() {
        let long = format!("<{}>", "a".repeat(31)); // 33 chars
        assert_eq!(parse_notation(&long).unwrap(), vec![text(&long)]);
        let ok = format!("<{}>", "a".repeat(30)); // 32 chars, unknown word
        assert!(matches!(
            parse_notation(&ok),
            Err(KeyError::UnknownKey { .. })
        ));
    }

    #[test]
    fn named_keys() {
        let cases = [
            ("<CR>", KeyCode::Enter),
            ("<Enter>", KeyCode::Enter),
            ("<return>", KeyCode::Enter),
            ("<NL>", KeyCode::Enter),
            ("<Esc>", KeyCode::Escape),
            ("<ESCAPE>", KeyCode::Escape),
            ("<Tab>", KeyCode::Tab),
            ("<BS>", KeyCode::Backspace),
            ("<Backspace>", KeyCode::Backspace),
            ("<Del>", KeyCode::Delete),
            ("<Delete>", KeyCode::Delete),
            ("<Insert>", KeyCode::Insert),
            ("<Ins>", KeyCode::Insert),
            ("<Home>", KeyCode::Home),
            ("<End>", KeyCode::End),
            ("<PageUp>", KeyCode::PageUp),
            ("<PageDown>", KeyCode::PageDown),
            ("<PgUp>", KeyCode::PageUp),
            ("<PgDn>", KeyCode::PageDown),
            ("<Up>", KeyCode::Up),
            ("<Down>", KeyCode::Down),
            ("<Left>", KeyCode::Left),
            ("<Right>", KeyCode::Right),
            ("<F1>", KeyCode::F(1)),
            ("<f12>", KeyCode::F(12)),
            ("<Space>", KeyCode::Char(' ')),
            ("<x>", KeyCode::Char('x')),
        ];
        for (s, code) in cases {
            assert_eq!(parse_notation(s).unwrap(), vec![key(code)], "{s}");
        }
    }

    #[test]
    fn nul_is_ctrl_at() {
        assert_eq!(
            parse_notation("<Nul>").unwrap(),
            vec![keym(KeyCode::Char('@'), true, false, false, false)]
        );
    }

    #[test]
    fn modifiers() {
        assert_eq!(
            parse_notation("<C-a>").unwrap(),
            vec![keym(KeyCode::Char('a'), true, false, false, false)]
        );
        assert_eq!(
            parse_notation("<M-.>").unwrap(),
            vec![keym(KeyCode::Char('.'), false, true, false, false)]
        );
        assert_eq!(one_key("<A-x>"), one_key("<M-x>"));
        assert_eq!(one_key("<s-c-a>"), one_key("<C-S-a>"));
        assert_eq!(one_key("<C-C-a>"), one_key("<C-a>"));
        assert_eq!(
            one_key("<D-x>"),
            Key::new(
                KeyCode::Char('x'),
                Mods {
                    super_: true,
                    ..Mods::NONE
                }
            )
        );
        assert_eq!(
            one_key("<C-S-Up>"),
            Key::new(
                KeyCode::Up,
                Mods {
                    ctrl: true,
                    shift: true,
                    ..Mods::NONE
                }
            )
        );
        assert_eq!(
            one_key("<C-->"),
            Key::new(
                KeyCode::Char('-'),
                Mods {
                    ctrl: true,
                    ..Mods::NONE
                }
            )
        );
        assert_eq!(
            one_key("<C-lt>"),
            Key::new(
                KeyCode::Char('<'),
                Mods {
                    ctrl: true,
                    ..Mods::NONE
                }
            )
        );
    }

    #[test]
    fn case_semantics() {
        assert_eq!(one_key("<C-a>"), one_key("<C-A>"));
        assert_ne!(one_key("<M-a>"), one_key("<M-A>"));
        assert_eq!(
            one_key("<M-A>"),
            Key::new(
                KeyCode::Char('A'),
                Mods {
                    alt: true,
                    ..Mods::NONE
                }
            )
        );
        assert_eq!(one_key("<M-S-a>"), one_key("<M-A>"));
        assert_eq!(one_key("<S-a>"), Key::char('A'));
        assert_eq!(one_key("<A>"), Key::char('A'));
        assert_eq!(one_key("<a>"), Key::char('a'));
    }

    #[test]
    fn unknown_names_are_errors() {
        assert_eq!(
            parse_notation("x<Foo>y"),
            Err(KeyError::UnknownKey {
                token: "<Foo>".into(),
                suggestion: None
            })
        );
        assert_eq!(
            parse_notation("<C-Foo>"),
            Err(KeyError::UnknownKey {
                token: "<C-Foo>".into(),
                suggestion: None
            })
        );
        assert_eq!(
            parse_notation("<Esx>"),
            Err(KeyError::UnknownKey {
                token: "<Esx>".into(),
                suggestion: Some("Esc".into())
            })
        );
        assert!(matches!(
            parse_notation("<F13>"),
            Err(KeyError::UnknownKey { .. })
        ));
        // press-only names are not notation names
        assert!(matches!(
            parse_notation("<ArrowUp>"),
            Err(KeyError::UnknownKey { .. })
        ));
    }

    #[test]
    fn malformed_modifier_tokens_are_errors() {
        for s in ["<C-12>", "<C-S->", "<C->", "<M-foo-bar>", "x<C-12>y"] {
            let token = s.trim_start_matches('x').trim_end_matches('y');
            assert_eq!(
                parse_notation(s),
                Err(KeyError::UnknownKey {
                    token: token.into(),
                    suggestion: None
                }),
                "{s:?}"
            );
        }
    }

    #[test]
    fn ctrl_gt() {
        assert_eq!(
            parse_notation("a<C->>b").unwrap(),
            vec![
                text("a"),
                keym(KeyCode::Char('>'), true, false, false, false),
                text("b")
            ]
        );
        assert_eq!(one_key("<C-S->>"), one_key("<C-S-gt>"));
        assert_eq!(one_key("<M->>"), one_key("<M-gt>"));
    }

    #[test]
    fn newlines_stay_in_text() {
        assert_eq!(parse_notation("a\nb").unwrap(), vec![text("a\nb")]);
    }

    #[test]
    fn empty_is_error() {
        assert_eq!(parse_notation(""), Err(KeyError::Empty));
    }

    #[test]
    fn unicode_text() {
        assert_eq!(
            parse_notation("héllo<C-é>✓").unwrap(),
            vec![
                text("héllo"),
                keym(KeyCode::Char('é'), true, false, false, false),
                text("✓")
            ]
        );
    }
}
