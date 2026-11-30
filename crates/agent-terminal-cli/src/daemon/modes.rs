//! Terminal input modes a program has requested, as seen by the daemon.
//!
//! Combines what vt100 tracks (DECCKM, DECKPAM, bracketed paste, mouse,
//! alternate screen) with the keyboard-protocol state tracked by
//! [`crate::daemon::query::TerminalScanner`] (kitty flags, modifyOtherKeys).

use serde::Serialize;

use crate::daemon::query::KeyboardState;
use crate::daemon::terminal::TerminalEmulator;

/// Mouse reporting mode requested by the program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseMode {
    #[default]
    None,
    Press,
    PressRelease,
    ButtonMotion,
    AnyMotion,
}

/// Mouse report encoding requested by the program.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseEncoding {
    #[default]
    Default,
    Utf8,
    Sgr,
}

/// Snapshot of the program's current terminal input modes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct TerminalModes {
    pub application_cursor: bool,
    pub application_keypad: bool,
    pub bracketed_paste: bool,
    pub mouse_mode: MouseMode,
    pub mouse_encoding: MouseEncoding,
    pub alternate_screen: bool,
    pub kitty_flags: u8,
    pub modify_other_keys: u8,
}

impl TerminalModes {
    pub fn from_parts(emulator: &TerminalEmulator, keyboard: &KeyboardState) -> Self {
        let screen = emulator.screen();
        Self {
            application_cursor: emulator.application_cursor(),
            application_keypad: screen.application_keypad(),
            bracketed_paste: screen.bracketed_paste(),
            mouse_mode: match screen.mouse_protocol_mode() {
                vt100::MouseProtocolMode::None => MouseMode::None,
                vt100::MouseProtocolMode::Press => MouseMode::Press,
                vt100::MouseProtocolMode::PressRelease => MouseMode::PressRelease,
                vt100::MouseProtocolMode::ButtonMotion => MouseMode::ButtonMotion,
                vt100::MouseProtocolMode::AnyMotion => MouseMode::AnyMotion,
            },
            mouse_encoding: match screen.mouse_protocol_encoding() {
                vt100::MouseProtocolEncoding::Default => MouseEncoding::Default,
                vt100::MouseProtocolEncoding::Utf8 => MouseEncoding::Utf8,
                vt100::MouseProtocolEncoding::Sgr => MouseEncoding::Sgr,
            },
            alternate_screen: screen.alternate_screen(),
            kitty_flags: keyboard.kitty_flags(),
            modify_other_keys: keyboard.modify_other_keys(),
        }
    }

    /// True when the program asked for any mouse reporting.
    #[allow(dead_code)] // used by the click/scroll redesign (spec §3.6-3.7)
    pub fn mouse_enabled(&self) -> bool {
        self.mouse_mode != MouseMode::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::pty::TermSize;
    use crate::daemon::query::TerminalScanner;

    fn modes_after(bytes: &[u8]) -> TerminalModes {
        let mut emulator = TerminalEmulator::new(TermSize::default());
        let mut scanner = TerminalScanner::new();
        emulator.feed(bytes);
        scanner.scan(bytes);
        TerminalModes::from_parts(&emulator, scanner.keyboard())
    }

    #[test]
    fn defaults_are_all_off() {
        assert_eq!(modes_after(b""), TerminalModes::default());
    }

    #[test]
    fn reads_vt100_and_scanner_state() {
        let modes = modes_after(
            b"\x1b[?1h\x1b=\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[?1049h\x1b[>5u\x1b[>4;2m",
        );
        assert!(modes.application_cursor);
        assert!(modes.application_keypad);
        assert!(modes.bracketed_paste);
        assert_eq!(modes.mouse_mode, MouseMode::ButtonMotion);
        assert_eq!(modes.mouse_encoding, MouseEncoding::Sgr);
        assert!(modes.alternate_screen);
        assert!(modes.mouse_enabled());
        assert_eq!(modes.kitty_flags, 5);
        assert_eq!(modes.modify_other_keys, 2);
    }
}
