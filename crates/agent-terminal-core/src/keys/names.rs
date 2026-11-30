//! Shared key-name tables and helpers for the notation and token parsers.

use super::{Key, KeyCode, KeyError, Mods};

/// Canonical spellings of every named key, used for suggestions.
const NAMES: &[&str] = &[
    "Enter",
    "CR",
    "Return",
    "NL",
    "Esc",
    "Escape",
    "Tab",
    "BS",
    "Backspace",
    "Del",
    "Delete",
    "Insert",
    "Ins",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "PgUp",
    "PgDn",
    "Up",
    "Down",
    "Left",
    "Right",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "Space",
    "lt",
    "gt",
    "Bslash",
    "Bar",
    "Nul",
];

/// Look up a multi-character key name (case-insensitive).
pub(super) fn lookup(name: &str) -> Option<Key> {
    let lower = name.to_ascii_lowercase();
    let code = match lower.as_str() {
        "cr" | "enter" | "return" | "nl" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Escape,
        "tab" => KeyCode::Tab,
        "bs" | "backspace" => KeyCode::Backspace,
        "del" | "delete" => KeyCode::Delete,
        "insert" | "ins" => KeyCode::Insert,
        "home" => KeyCode::Home,
        "end" => KeyCode::End,
        "pageup" | "pgup" => KeyCode::PageUp,
        "pagedown" | "pgdn" => KeyCode::PageDown,
        "up" => KeyCode::Up,
        "down" => KeyCode::Down,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        "space" => KeyCode::Char(' '),
        "lt" => KeyCode::Char('<'),
        "gt" => KeyCode::Char('>'),
        "bslash" => KeyCode::Char('\\'),
        "bar" => KeyCode::Char('|'),
        "nul" => {
            return Some(Key::new(
                KeyCode::Char('@'),
                Mods {
                    ctrl: true,
                    ..Mods::NONE
                },
            ))
        }
        _ => {
            let digits = lower.strip_prefix('f')?;
            if digits.is_empty()
                || digits.starts_with('0')
                || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            match digits.parse::<u8>() {
                Ok(n) if (1..=12).contains(&n) => KeyCode::F(n),
                _ => return None,
            }
        }
    };
    Some(Key::plain(code))
}

/// True for a name that is syntactically a key-name word: an ASCII letter
/// followed by ASCII letters/digits.
pub(super) fn is_word(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric())
}

/// Split leading single-letter modifiers (`C-`, `S-`, `M-`, `A-`, `D-`,
/// case-insensitive) from `s`. A modifier is only consumed when something
/// non-empty follows it, so `C--` is ctrl + `-`.
pub(super) fn split_mods(s: &str) -> (Mods, &str) {
    let mut mods = Mods::NONE;
    let mut rest = s;
    loop {
        let b = rest.as_bytes();
        if b.len() < 3 || b[1] != b'-' {
            break;
        }
        match b[0].to_ascii_lowercase() {
            b'c' => mods.ctrl = true,
            b's' => mods.shift = true,
            b'm' | b'a' => mods.alt = true,
            b'd' => mods.super_ = true,
            _ => break,
        }
        rest = &rest[2..];
    }
    (mods, rest)
}

/// True for a lone single-letter modifier with its dash (`C-`, `s-`): a
/// modifier with the key missing.
pub(super) fn is_bare_mod(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 2
        && b[1] == b'-'
        && matches!(b[0].to_ascii_lowercase(), b'c' | b's' | b'm' | b'a' | b'd')
}

/// Combine modifiers into a key, returning the normalized key.
pub(super) fn with_mods(key: Key, mods: Mods) -> Key {
    Key::new(
        key.code,
        Mods {
            ctrl: key.mods.ctrl || mods.ctrl,
            alt: key.mods.alt || mods.alt,
            shift: key.mods.shift || mods.shift,
            super_: key.mods.super_ || mods.super_,
        },
    )
    .normalized()
}

/// Resolve a key name: a single character or a known name.
///
/// Returns `Ok(None)` if `name` is not syntactically a key name (so the
/// caller may treat it as literal text), and `UnknownKey` (with `token` as the
/// reported token) for a well-formed but unknown word.
pub(super) fn resolve(name: &str, token: &str) -> Result<Option<Key>, KeyError> {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (None, _) => Ok(None),
        (Some(c), None) => Ok(Some(Key::char(c))),
        _ if is_word(name) => match lookup(name) {
            Some(key) => Ok(Some(key)),
            None => Err(KeyError::UnknownKey {
                token: token.to_string(),
                suggestion: suggest(name),
            }),
        },
        _ => Ok(None),
    }
}

/// Closest known name to `name` (case-insensitive edit distance ≤ 2 and at
/// most half the length of `name`, so short garbage is not "corrected").
/// Browser-style names map to their notation names (`ArrowUp` → `Up`,
/// `Plus` → `+`).
pub(super) fn suggest(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if let Some(dir) = lower.strip_prefix("arrow") {
        if let Some(key) = ["Up", "Down", "Left", "Right"]
            .iter()
            .find(|d| d.eq_ignore_ascii_case(dir))
        {
            return Some(key.to_string());
        }
    }
    if lower == "plus" {
        return Some("+".to_string());
    }
    let len = lower.chars().count();
    NAMES
        .iter()
        .map(|cand| (levenshtein(&lower, &cand.to_ascii_lowercase()), *cand))
        .filter(|(d, _)| *d <= 2 && 2 * d <= len)
        .min_by_key(|(d, _)| *d)
        .map(|(_, cand)| cand.to_string())
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_names() {
        assert_eq!(lookup("CR"), Some(Key::plain(KeyCode::Enter)));
        assert_eq!(lookup("nl"), Some(Key::plain(KeyCode::Enter)));
        assert_eq!(lookup("PGDN"), Some(Key::plain(KeyCode::PageDown)));
        assert_eq!(lookup("f12"), Some(Key::plain(KeyCode::F(12))));
        assert_eq!(lookup("F13"), None);
        assert_eq!(lookup("F0"), None);
        assert_eq!(lookup("F01"), None);
        assert_eq!(lookup("ArrowUp"), None);
        assert_eq!(lookup("Plus"), None);
        let nul = lookup("Nul").unwrap();
        assert_eq!(nul.code, KeyCode::Char('@'));
        assert!(nul.mods.ctrl);
    }

    #[test]
    fn split_modifiers() {
        let (m, r) = split_mods("C-S-a");
        assert!(m.ctrl && m.shift && !m.alt);
        assert_eq!(r, "a");
        let (m, r) = split_mods("a-D-x");
        assert!(m.alt && m.super_);
        assert_eq!(r, "x");
        let (m, r) = split_mods("C--");
        assert!(m.ctrl);
        assert_eq!(r, "-");
        let (m, r) = split_mods("C-");
        assert!(m.is_empty());
        assert_eq!(r, "C-");
        let (m, r) = split_mods("foo-bar");
        assert!(m.is_empty());
        assert_eq!(r, "foo-bar");
    }

    #[test]
    fn suggestions() {
        assert_eq!(suggest("Esx").as_deref(), Some("Esc"));
        assert_eq!(suggest("Entr").as_deref(), Some("Enter"));
        assert_eq!(suggest("Backspce").as_deref(), Some("Backspace"));
        assert_eq!(suggest("Foo"), None);
        assert_eq!(suggest("ArrowUp").as_deref(), Some("Up"));
        assert_eq!(suggest("Plus").as_deref(), Some("+"));
    }
}
