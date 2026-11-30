//! Mouse event encoding (xterm mouse reporting).
//!
//! Pure encoders for clicks and wheel events in the program's current mouse
//! reporting mode and encoding. Rows and columns are 0-based.

use std::fmt;

use crate::keys::Mods;

/// Mouse reporting mode enabled by the program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MouseMode {
    /// Mouse reporting disabled.
    #[default]
    None,
    /// X10 compatibility (`?9h`): button presses only.
    Press,
    /// Normal tracking (`?1000h`): presses and releases.
    PressRelease,
    /// Button-event tracking (`?1002h`).
    ButtonMotion,
    /// Any-event tracking (`?1003h`).
    AnyMotion,
}

/// Mouse coordinate encoding enabled by the program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum MouseEncoding {
    /// Single bytes, coordinates up to 223.
    #[default]
    Default,
    /// UTF-8 extended coordinates (`?1005h`), up to 2015.
    Utf8,
    /// SGR (`?1006h`): `\e[<b;x;yM` / `m`, unbounded.
    Sgr,
}

/// Mouse buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
}

/// Errors from mouse encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MouseError {
    /// The program has not enabled mouse reporting.
    NotEnabled,
    /// The position cannot be represented in the current encoding.
    OutOfRange {
        row: u16,
        col: u16,
        /// Largest representable 1-based coordinate.
        max: u16,
    },
    /// A modifier the current mouse mode cannot report.
    UnsupportedModifier { reason: String },
}

impl MouseError {
    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            MouseError::NotEnabled => "MOUSE_NOT_ENABLED",
            MouseError::OutOfRange { .. } => "INVALID_INPUT",
            MouseError::UnsupportedModifier { .. } => "UNSUPPORTED_KEY",
        }
    }

    /// Actionable advice for the caller.
    pub fn hint(&self) -> Option<String> {
        match self {
            MouseError::NotEnabled => Some(
                "The program has not enabled mouse reporting; use keys instead \
                 (e.g. `press Tab Enter`)."
                    .to_string(),
            ),
            MouseError::OutOfRange { max, .. } => Some(format!(
                "The program's mouse encoding only supports coordinates up to {max}."
            )),
            MouseError::UnsupportedModifier { .. } => {
                Some("Click without the modifier, or send the equivalent keys.".to_string())
            }
        }
    }
}

impl fmt::Display for MouseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MouseError::NotEnabled => f.write_str("mouse reporting is not enabled"),
            MouseError::OutOfRange { row, col, max } => write!(
                f,
                "mouse position row {row}, col {col} is out of range (max {max})"
            ),
            MouseError::UnsupportedModifier { reason } => {
                write!(f, "unsupported mouse modifier: {reason}")
            }
        }
    }
}

impl std::error::Error for MouseError {}

/// Encode a click at 0-based `row`/`col`.
///
/// Button codes: Left 0, Middle 1, Right 2, wheel up 64, wheel down 65, plus
/// shift 4, alt 8, ctrl 16. Modifiers are never dropped: super (which xterm
/// mouse reporting cannot express) and any modifier in [`MouseMode::Press`]
/// (X10, which reports no modifiers) are [`MouseError::UnsupportedModifier`].
/// [`MouseMode::Press`] sends the press only; other modes send press +
/// release (release is button 3 in
/// Default/Utf8, the same button with final `m` in SGR). Wheel buttons never
/// send a release. `double` sends the click twice.
pub fn encode_click(
    button: Button,
    row: u16,
    col: u16,
    mods: Mods,
    mode: MouseMode,
    encoding: MouseEncoding,
    double: bool,
) -> Result<Vec<u8>, MouseError> {
    if mode == MouseMode::None {
        return Err(MouseError::NotEnabled);
    }
    let x10 = mode == MouseMode::Press;
    if mods.super_ {
        return Err(MouseError::UnsupportedModifier {
            reason: "xterm mouse reporting has no super modifier".into(),
        });
    }
    if x10 && !mods.is_empty() {
        return Err(MouseError::UnsupportedModifier {
            reason: "the program uses X10 mouse mode, which reports no modifiers".into(),
        });
    }
    let mod_bits = 4 * u32::from(mods.shift) + 8 * u32::from(mods.alt) + 16 * u32::from(mods.ctrl);
    let (code, wheel) = match button {
        Button::Left => (0, false),
        Button::Middle => (1, false),
        Button::Right => (2, false),
        Button::WheelUp => (64, true),
        Button::WheelDown => (65, true),
    };
    let mut one = encode_event(code + mod_bits, row, col, encoding, true)?;
    if !x10 && !wheel {
        let release_code = match encoding {
            MouseEncoding::Sgr => code + mod_bits,
            MouseEncoding::Default | MouseEncoding::Utf8 => 3 + mod_bits,
        };
        one.extend(encode_event(release_code, row, col, encoding, false)?);
    }
    if double {
        one.extend_from_slice(&one.clone());
    }
    Ok(one)
}

/// Encode one wheel notch at 0-based `row`/`col` (button 64 up, 65 down).
pub fn encode_wheel(
    up: bool,
    row: u16,
    col: u16,
    mode: MouseMode,
    encoding: MouseEncoding,
) -> Result<Vec<u8>, MouseError> {
    let button = if up {
        Button::WheelUp
    } else {
        Button::WheelDown
    };
    encode_click(button, row, col, Mods::NONE, mode, encoding, false)
}

fn encode_event(
    code: u32,
    row: u16,
    col: u16,
    encoding: MouseEncoding,
    press: bool,
) -> Result<Vec<u8>, MouseError> {
    let (x, y) = (u32::from(col) + 1, u32::from(row) + 1);
    let max = match encoding {
        MouseEncoding::Sgr => {
            let final_byte = if press { 'M' } else { 'm' };
            return Ok(format!("\x1b[<{code};{x};{y}{final_byte}").into_bytes());
        }
        MouseEncoding::Default => 223,
        MouseEncoding::Utf8 => 2015,
    };
    if x > max || y > max {
        return Err(MouseError::OutOfRange {
            row,
            col,
            max: max as u16,
        });
    }
    let mut out = b"\x1b[M".to_vec();
    for value in [32 + code, 32 + x, 32 + y] {
        match encoding {
            MouseEncoding::Utf8 => {
                let c = char::from_u32(value).ok_or(MouseError::OutOfRange {
                    row,
                    col,
                    max: max as u16,
                })?;
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            _ => out.push(value as u8),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods::NONE;

    fn click(button: Button, row: u16, col: u16, mode: MouseMode, enc: MouseEncoding) -> Vec<u8> {
        encode_click(button, row, col, NONE, mode, enc, false).unwrap()
    }

    #[test]
    fn not_enabled() {
        let err = encode_click(
            Button::Left,
            0,
            0,
            NONE,
            MouseMode::None,
            MouseEncoding::Sgr,
            false,
        )
        .unwrap_err();
        assert_eq!(err, MouseError::NotEnabled);
        assert_eq!(err.code(), "MOUSE_NOT_ENABLED");
        assert!(err.hint().is_some());
        assert_eq!(
            encode_wheel(true, 0, 0, MouseMode::None, MouseEncoding::Default),
            Err(MouseError::NotEnabled)
        );
    }

    #[test]
    fn default_press_release() {
        let got = click(
            Button::Left,
            0,
            0,
            MouseMode::PressRelease,
            MouseEncoding::Default,
        );
        assert_eq!(got, b"\x1b[M\x20\x21\x21\x1b[M\x23\x21\x21");
        let got = click(
            Button::Middle,
            4,
            9,
            MouseMode::ButtonMotion,
            MouseEncoding::Default,
        );
        assert_eq!(
            got,
            [b"\x1b[M", &[33, 42, 37][..], b"\x1b[M", &[35, 42, 37]].concat()
        );
        let got = click(
            Button::Right,
            0,
            0,
            MouseMode::AnyMotion,
            MouseEncoding::Default,
        );
        assert_eq!(
            got,
            [b"\x1b[M", &[34, 33, 33][..], b"\x1b[M", &[35, 33, 33]].concat()
        );
    }

    #[test]
    fn modifiers_add_to_button_code() {
        let mods = Mods {
            ctrl: true,
            shift: true,
            ..Mods::NONE
        };
        let got = encode_click(
            Button::Right,
            0,
            0,
            mods,
            MouseMode::PressRelease,
            MouseEncoding::Default,
            false,
        )
        .unwrap();
        // 2 + 4 + 16 = 22; release 3 + 20 = 23
        assert_eq!(
            got,
            [b"\x1b[M", &[54, 33, 33][..], b"\x1b[M", &[55, 33, 33]].concat()
        );
        let alt = Mods {
            alt: true,
            ..Mods::NONE
        };
        let got = encode_click(
            Button::Left,
            0,
            0,
            alt,
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
            false,
        )
        .unwrap();
        assert_eq!(got, b"\x1b[<8;1;1M\x1b[<8;1;1m");
    }

    #[test]
    fn x10_press_only() {
        let got = click(Button::Left, 0, 0, MouseMode::Press, MouseEncoding::Default);
        assert_eq!(got, b"\x1b[M\x20\x21\x21");
        let got = click(Button::Right, 1, 2, MouseMode::Press, MouseEncoding::Sgr);
        assert_eq!(got, b"\x1b[<2;3;2M");
    }

    #[test]
    fn x10_rejects_any_modifier() {
        for mods in [
            Mods { ctrl: true, ..NONE },
            Mods { alt: true, ..NONE },
            Mods {
                shift: true,
                ..NONE
            },
        ] {
            let err = encode_click(
                Button::Left,
                0,
                0,
                mods,
                MouseMode::Press,
                MouseEncoding::Sgr,
                false,
            )
            .unwrap_err();
            assert!(
                matches!(err, MouseError::UnsupportedModifier { .. }),
                "{mods:?}"
            );
            assert_eq!(err.code(), "UNSUPPORTED_KEY");
            assert!(err.hint().is_some());
        }
    }

    #[test]
    fn super_rejected_in_every_mode() {
        let sup = Mods {
            super_: true,
            ..NONE
        };
        for mode in [
            MouseMode::Press,
            MouseMode::PressRelease,
            MouseMode::ButtonMotion,
            MouseMode::AnyMotion,
        ] {
            for enc in [
                MouseEncoding::Default,
                MouseEncoding::Utf8,
                MouseEncoding::Sgr,
            ] {
                let err = encode_click(Button::Left, 0, 0, sup, mode, enc, false).unwrap_err();
                assert!(
                    matches!(err, MouseError::UnsupportedModifier { .. }),
                    "{mode:?} {enc:?}"
                );
            }
        }
        // mouse not enabled still wins
        assert_eq!(
            encode_click(
                Button::Left,
                0,
                0,
                sup,
                MouseMode::None,
                MouseEncoding::Sgr,
                false
            ),
            Err(MouseError::NotEnabled)
        );
    }

    #[test]
    fn default_limit_223() {
        let got = click(
            Button::Left,
            222,
            222,
            MouseMode::Press,
            MouseEncoding::Default,
        );
        assert_eq!(got, [b"\x1b[M", &[32, 255, 255][..]].concat());
        let err = encode_click(
            Button::Left,
            0,
            223,
            NONE,
            MouseMode::Press,
            MouseEncoding::Default,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, MouseError::OutOfRange { max: 223, .. }));
        assert_eq!(err.code(), "INVALID_INPUT");
        assert!(encode_click(
            Button::Left,
            223,
            0,
            NONE,
            MouseMode::Press,
            MouseEncoding::Default,
            false
        )
        .is_err());
    }

    #[test]
    fn utf8_encoding() {
        let got = click(Button::Left, 0, 300, MouseMode::Press, MouseEncoding::Utf8);
        // col value 32 + 301 = 333 = U+014D
        assert_eq!(
            got,
            [b"\x1b[M", &[32][..], "\u{14d}".as_bytes(), &[33]].concat()
        );
        let got = click(Button::Left, 0, 0, MouseMode::Press, MouseEncoding::Utf8);
        assert_eq!(got, b"\x1b[M\x20\x21\x21");
        assert!(encode_click(
            Button::Left,
            2014,
            2014,
            NONE,
            MouseMode::Press,
            MouseEncoding::Utf8,
            false
        )
        .is_ok());
        assert!(matches!(
            encode_click(
                Button::Left,
                2015,
                0,
                NONE,
                MouseMode::Press,
                MouseEncoding::Utf8,
                false
            ),
            Err(MouseError::OutOfRange { max: 2015, .. })
        ));
    }

    #[test]
    fn sgr_encoding() {
        let got = click(
            Button::Left,
            5,
            10,
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
        );
        assert_eq!(got, b"\x1b[<0;11;6M\x1b[<0;11;6m");
        let got = click(
            Button::Right,
            999,
            1999,
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
        );
        assert_eq!(got, b"\x1b[<2;2000;1000M\x1b[<2;2000;1000m");
    }

    #[test]
    fn double_click_is_two_clicks() {
        let got = encode_click(
            Button::Left,
            0,
            0,
            NONE,
            MouseMode::PressRelease,
            MouseEncoding::Sgr,
            true,
        )
        .unwrap();
        assert_eq!(got, b"\x1b[<0;1;1M\x1b[<0;1;1m\x1b[<0;1;1M\x1b[<0;1;1m");
        let got = encode_click(
            Button::Left,
            0,
            0,
            NONE,
            MouseMode::Press,
            MouseEncoding::Sgr,
            true,
        )
        .unwrap();
        assert_eq!(got, b"\x1b[<0;1;1M\x1b[<0;1;1M");
    }

    #[test]
    fn wheel() {
        assert_eq!(
            encode_wheel(true, 0, 0, MouseMode::PressRelease, MouseEncoding::Default).unwrap(),
            [b"\x1b[M", &[96, 33, 33][..]].concat()
        );
        assert_eq!(
            encode_wheel(false, 2, 3, MouseMode::AnyMotion, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<65;4;3M"
        );
        assert_eq!(
            encode_wheel(true, 0, 0, MouseMode::Press, MouseEncoding::Sgr).unwrap(),
            b"\x1b[<64;1;1M"
        );
        assert_eq!(
            click(
                Button::WheelDown,
                0,
                0,
                MouseMode::PressRelease,
                MouseEncoding::Sgr
            ),
            b"\x1b[<65;1;1M"
        );
    }
}
