//! DEC Special Graphics (line drawing) translation.
//!
//! vt100 ignores charset designation, so curses programs that draw boxes with
//! `ESC ( 0` + `lqqk` would show those letters. [`CharsetTranslator`] sits in
//! front of the emulator: it tracks the G0/G1 designations (`ESC ( 0`,
//! `ESC ( B`, `ESC ) 0`, `ESC ) B`) and the SO/SI shifts, and while the active
//! set is DEC Special Graphics rewrites printable bytes 0x5f-0x7e to their
//! Unicode equivalents. Escape, CSI and string (OSC/DCS/...) sequences pass
//! through untouched; state carries across chunk boundaries.

/// A designated character set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Set {
    #[default]
    Ascii,
    DecGraphics,
}

/// Where we are in the escape-sequence grammar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    /// After ESC.
    Escape,
    /// After `ESC (` (G0) or `ESC )` (G1): the next byte names the set.
    Designate { g1: bool },
    /// Inside another escape sequence with intermediates, until its final.
    EscapeIntermediate,
    /// Inside a CSI sequence, until its final byte.
    Csi,
    /// Inside OSC/DCS/SOS/PM/APC, until BEL or ST.
    String,
    /// ESC seen inside a string (possibly the start of ST).
    StringEscape,
}

/// Streaming DEC Special Graphics translator (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct CharsetTranslator {
    state: State,
    g0: Set,
    g1: Set,
    /// SO (shift out) selected G1; SI selects G0 again.
    shifted: bool,
    /// Designations and shift saved by DECSC (`ESC 7`).
    saved: Option<(Set, Set, bool)>,
}

impl CharsetTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    fn active(&self) -> Set {
        if self.shifted {
            self.g1
        } else {
            self.g0
        }
    }

    /// Translate a chunk of program output.
    pub fn translate(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(bytes.len());
        for &b in bytes {
            if let Some(ch) = self.advance(b) {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            } else {
                out.push(b);
            }
        }
        out
    }

    /// Advance over `b`; returns its replacement, if any.
    fn advance(&mut self, b: u8) -> Option<char> {
        const ESC: u8 = 0x1b;
        const CAN: u8 = 0x18;
        const SUB: u8 = 0x1a;
        match self.state {
            State::Ground => match b {
                ESC => self.state = State::Escape,
                0x0e => self.shifted = true,
                0x0f => self.shifted = false,
                0x5f..=0x7e if self.active() == Set::DecGraphics => return Some(dec_graphic(b)),
                _ => {}
            },
            State::Escape => {
                self.state = State::Ground;
                match b {
                    b'(' => self.state = State::Designate { g1: false },
                    b')' => self.state = State::Designate { g1: true },
                    b'[' => self.state = State::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => self.state = State::String,
                    0x20..=0x2f => self.state = State::EscapeIntermediate,
                    ESC => self.state = State::Escape,
                    b'7' => self.saved = Some((self.g0, self.g1, self.shifted)),
                    b'8' => {
                        if let Some((g0, g1, shifted)) = self.saved {
                            (self.g0, self.g1, self.shifted) = (g0, g1, shifted);
                        }
                    }
                    b'c' => *self = Self::default(),
                    _ => {}
                }
            }
            State::Designate { g1 } => match b {
                0x20..=0x2f => self.state = State::EscapeIntermediate,
                ESC => self.state = State::Escape,
                CAN | SUB => self.state = State::Ground,
                0x30..=0x7e => {
                    let set = if b == b'0' {
                        Set::DecGraphics
                    } else {
                        Set::Ascii
                    };
                    if g1 {
                        self.g1 = set;
                    } else {
                        self.g0 = set;
                    }
                    self.state = State::Ground;
                }
                _ => {}
            },
            State::EscapeIntermediate => match b {
                ESC => self.state = State::Escape,
                0x30..=0x7e | CAN | SUB => self.state = State::Ground,
                _ => {}
            },
            State::Csi => match b {
                ESC => self.state = State::Escape,
                0x40..=0x7e | CAN | SUB => self.state = State::Ground,
                _ => {}
            },
            State::String => match b {
                0x07 | CAN | SUB => self.state = State::Ground,
                ESC => self.state = State::StringEscape,
                _ => {}
            },
            State::StringEscape => {
                self.state = match b {
                    b'\\' => State::Ground,
                    ESC => State::StringEscape,
                    _ => State::String,
                }
            }
        }
        None
    }
}

/// The Unicode character DEC Special Graphics shows for `b` (0x5f-0x7e).
fn dec_graphic(b: u8) -> char {
    match b {
        b'_' => ' ',
        b'`' => '◆',
        b'a' => '▒',
        b'b' => '␉',
        b'c' => '␌',
        b'd' => '␍',
        b'e' => '␊',
        b'f' => '°',
        b'g' => '±',
        b'h' => '␤',
        b'i' => '␋',
        b'j' => '┘',
        b'k' => '┐',
        b'l' => '┌',
        b'm' => '└',
        b'n' => '┼',
        b'o' => '⎺',
        b'p' => '⎻',
        b'q' => '─',
        b'r' => '⎼',
        b's' => '⎽',
        b't' => '├',
        b'u' => '┤',
        b'v' => '┴',
        b'w' => '┬',
        b'x' => '│',
        b'y' => '≤',
        b'z' => '≥',
        b'{' => 'π',
        b'|' => '≠',
        b'}' => '£',
        b'~' => '·',
        other => other as char,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(chunks: &[&[u8]]) -> String {
        let mut t = CharsetTranslator::new();
        let out: Vec<u8> = chunks.iter().flat_map(|c| t.translate(c)).collect();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn g0_designation_translates_until_ascii_again() {
        assert_eq!(
            run(&[b"a\x1b(0lqk\nx x\nmqj\x1b(Bq"]),
            "a\x1b(0┌─┐\n│ │\n└─┘\x1b(Bq"
        );
    }

    #[test]
    fn sequences_split_across_reads() {
        assert_eq!(
            run(&[b"\x1b", b"(", b"0q", b"\x1b(", b"Bq"]),
            "\x1b(0─\x1b(Bq"
        );
    }

    #[test]
    fn shift_out_and_in_select_g1() {
        assert_eq!(run(&[b"\x1b)0q\x0eq", b"x\x0fq"]), "\x1b)0q\x0e─│\x0fq");
    }

    #[test]
    fn escape_csi_and_osc_contents_are_untouched() {
        // `q` as CSI final, OSC payload and ST must not be translated.
        assert_eq!(
            run(&[b"\x1b(0\x1b[2 q\x1b]0;lqk\x07q\x1b]2;x\x1b\\x"]),
            "\x1b(0\x1b[2 q\x1b]0;lqk\x07─\x1b]2;x\x1b\\│"
        );
        // A CSI split across reads.
        assert_eq!(run(&[b"\x1b(0\x1b[", b"1;2", b"Hq"]), "\x1b(0\x1b[1;2H─");
    }

    #[test]
    fn utf8_and_uppercase_pass_through() {
        assert_eq!(run(&["\x1b(0Aé~".as_bytes()]), "\x1b(0Aé·");
    }

    #[test]
    fn decsc_decrc_and_reset() {
        assert_eq!(
            run(&[b"\x1b(0\x1b7\x1b(Bq\x1b8q\x1bcq"]),
            "\x1b(0\x1b7\x1b(Bq\x1b8─\x1bcq"
        );
    }
}
