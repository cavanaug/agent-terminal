//! Output-stream scanner for terminal queries and keyboard-mode changes.
//!
//! vt100 renders the screen but neither answers queries (DSR, DA, OSC colour)
//! nor tracks the kitty keyboard protocol / xterm modifyOtherKeys. This
//! scanner runs alongside vt100 over the same PTY output bytes. It is a small
//! byte-level state machine, so sequences split across read boundaries are
//! handled naturally.
//!
//! [`TerminalScanner::scan`] returns the queries found in a chunk together with
//! the byte offset just past each one, so the caller can feed vt100 up to that
//! point before computing the reply (a cursor-position report must describe
//! the cursor *at the query*, not at the end of the chunk).

/// Maximum bytes buffered for a single CSI parameter string.
const MAX_CSI_LEN: usize = 64;
/// Maximum bytes buffered for a single OSC payload.
const MAX_OSC_LEN: usize = 128;
/// Maximum depth of the kitty keyboard-flags stack.
const MAX_KITTY_STACK: usize = 32;

/// How an OSC string was terminated (replies use the same terminator).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OscTerminator {
    /// `BEL` (0x07)
    Bel,
    /// `ESC \`
    St,
}

/// A terminal query the program wrote, which the daemon must answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    /// `CSI 6 n`
    CursorPosition,
    /// `CSI 5 n`
    Status,
    /// `CSI c` / `CSI 0 c`
    PrimaryDeviceAttributes,
    /// `CSI > c` / `CSI > 0 c`
    SecondaryDeviceAttributes,
    /// `OSC 10 ; ?` (foreground colour)
    ForegroundColor(OscTerminator),
    /// `OSC 11 ; ?` (background colour)
    BackgroundColor(OscTerminator),
    /// `CSI ? u` — kitty keyboard flags query; carries the flags current at
    /// the time of the query.
    KittyFlags(u8),
}

impl Query {
    /// Encode the reply for this query. `cursor` is the 0-indexed
    /// `(row, col)` of the cursor at the point of the query.
    pub fn reply(self, cursor: (u16, u16)) -> Vec<u8> {
        match self {
            Query::CursorPosition => format!(
                "\x1b[{};{}R",
                cursor.0.saturating_add(1),
                cursor.1.saturating_add(1)
            )
            .into_bytes(),
            Query::Status => b"\x1b[0n".to_vec(),
            Query::PrimaryDeviceAttributes => b"\x1b[?62;22c".to_vec(),
            Query::SecondaryDeviceAttributes => b"\x1b[>1;10;0c".to_vec(),
            Query::ForegroundColor(t) => osc_reply("10;rgb:c0c0/c0c0/c0c0", t),
            Query::BackgroundColor(t) => osc_reply("11;rgb:0000/0000/0000", t),
            Query::KittyFlags(flags) => format!("\x1b[?{}u", flags).into_bytes(),
        }
    }
}

fn osc_reply(body: &str, terminator: OscTerminator) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(b"\x1b]");
    out.extend_from_slice(body.as_bytes());
    match terminator {
        OscTerminator::Bel => out.push(0x07),
        OscTerminator::St => out.extend_from_slice(b"\x1b\\"),
    }
    out
}

/// A query found by [`TerminalScanner::scan`]; `end` is the offset in the
/// scanned chunk just past the query's final byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FoundQuery {
    pub end: usize,
    pub query: Query,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Esc,
    Csi,
    Osc,
    OscEsc,
}

/// Keyboard-protocol state tracked from the program's output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyboardState {
    /// Flags used when the kitty stack is empty.
    kitty_base: u8,
    /// kitty keyboard-flags stack (top = current). Main and alternate screens
    /// share one stack (deliberate simplification).
    kitty_stack: Vec<u8>,
    /// xterm modifyOtherKeys level (0..=2).
    modify_other_keys: u8,
}

impl KeyboardState {
    /// Current kitty keyboard-protocol flags.
    pub fn kitty_flags(&self) -> u8 {
        self.kitty_stack.last().copied().unwrap_or(self.kitty_base)
    }

    /// Current xterm modifyOtherKeys level.
    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    fn push(&mut self, flags: u8) {
        if self.kitty_stack.len() >= MAX_KITTY_STACK {
            self.kitty_stack.remove(0);
        }
        self.kitty_stack.push(flags);
    }

    fn pop(&mut self, n: usize) {
        if n >= self.kitty_stack.len() {
            if n > self.kitty_stack.len() {
                self.kitty_base = 0;
            }
            self.kitty_stack.clear();
        } else {
            let keep = self.kitty_stack.len() - n;
            self.kitty_stack.truncate(keep);
        }
    }

    fn set(&mut self, flags: u8, mode: u32) {
        let current = match self.kitty_stack.last_mut() {
            Some(top) => top,
            None => &mut self.kitty_base,
        };
        match mode {
            2 => *current |= flags,
            3 => *current &= !flags,
            _ => *current = flags,
        }
    }
}

/// Scans PTY output for queries and keyboard-mode changes.
#[derive(Debug, Clone)]
pub struct TerminalScanner {
    state: State,
    buf: Vec<u8>,
    overflow: bool,
    keyboard: KeyboardState,
}

impl Default for TerminalScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalScanner {
    pub fn new() -> Self {
        Self {
            state: State::Ground,
            buf: Vec::new(),
            overflow: false,
            keyboard: KeyboardState::default(),
        }
    }

    /// Keyboard-protocol state as of the last scanned byte.
    pub fn keyboard(&self) -> &KeyboardState {
        &self.keyboard
    }

    /// Scan a chunk of program output. Keyboard-mode changes are applied
    /// immediately; queries are returned in stream order.
    pub fn scan(&mut self, bytes: &[u8]) -> Vec<FoundQuery> {
        let mut found = Vec::new();
        for (idx, &b) in bytes.iter().enumerate() {
            if let Some(query) = self.advance(b) {
                found.push(FoundQuery {
                    end: idx + 1,
                    query,
                });
            }
        }
        found
    }

    fn start(&mut self, state: State) {
        self.state = state;
        self.buf.clear();
        self.overflow = false;
    }

    fn push_buf(&mut self, b: u8, limit: usize) {
        if self.buf.len() < limit {
            self.buf.push(b);
        } else {
            self.overflow = true;
        }
    }

    fn advance(&mut self, b: u8) -> Option<Query> {
        match self.state {
            State::Ground => {
                if b == 0x1b {
                    self.start(State::Esc);
                }
                None
            }
            State::Esc => {
                match b {
                    b'[' => self.start(State::Csi),
                    b']' => self.start(State::Osc),
                    0x1b => self.start(State::Esc),
                    _ => self.state = State::Ground,
                }
                None
            }
            State::Csi => match b {
                0x1b => {
                    self.start(State::Esc);
                    None
                }
                0x20..=0x3f => {
                    self.push_buf(b, MAX_CSI_LEN);
                    None
                }
                0x40..=0x7e => {
                    self.state = State::Ground;
                    if self.overflow {
                        return None;
                    }
                    let params = std::mem::take(&mut self.buf);
                    self.dispatch_csi(&params, b)
                }
                // C0 controls inside CSI are executed by the terminal without
                // aborting the sequence; other bytes (e.g. DEL) are ignored.
                _ => None,
            },
            State::Osc => match b {
                0x07 => {
                    self.state = State::Ground;
                    self.dispatch_osc(OscTerminator::Bel)
                }
                0x1b => {
                    self.state = State::OscEsc;
                    None
                }
                _ => {
                    self.push_buf(b, MAX_OSC_LEN);
                    None
                }
            },
            State::OscEsc => {
                if b == b'\\' {
                    self.state = State::Ground;
                    self.dispatch_osc(OscTerminator::St)
                } else if b == 0x1b {
                    // Unterminated OSC aborted by a new escape.
                    self.start(State::Esc);
                    None
                } else if b == b'[' {
                    self.start(State::Csi);
                    None
                } else if b == b']' {
                    self.start(State::Osc);
                    None
                } else {
                    self.state = State::Ground;
                    None
                }
            }
        }
    }

    fn dispatch_osc(&mut self, terminator: OscTerminator) -> Option<Query> {
        if self.overflow {
            return None;
        }
        match self.buf.as_slice() {
            b"10;?" => Some(Query::ForegroundColor(terminator)),
            b"11;?" => Some(Query::BackgroundColor(terminator)),
            _ => None,
        }
    }

    fn dispatch_csi(&mut self, params: &[u8], final_byte: u8) -> Option<Query> {
        let (prefix, rest) = match params.first() {
            Some(&p @ (b'?' | b'>' | b'<' | b'=')) => (Some(p), &params[1..]),
            _ => (None, params),
        };
        // Intermediate bytes (0x20..=0x2f) make this a different sequence.
        if rest.iter().any(|b| (0x20..=0x2f).contains(b)) {
            return None;
        }
        let fields = parse_fields(rest)?;

        match (prefix, final_byte) {
            (None, b'n') => match fields.as_slice() {
                [Some(6)] => Some(Query::CursorPosition),
                [Some(5)] => Some(Query::Status),
                _ => None,
            },
            (None, b'c') => match fields.as_slice() {
                [] | [None] | [Some(0)] => Some(Query::PrimaryDeviceAttributes),
                _ => None,
            },
            (Some(b'>'), b'c') => match fields.as_slice() {
                [] | [None] | [Some(0)] => Some(Query::SecondaryDeviceAttributes),
                _ => None,
            },
            (Some(b'?'), b'u') => {
                if fields.is_empty() || fields == [None] {
                    Some(Query::KittyFlags(self.keyboard.kitty_flags()))
                } else {
                    None
                }
            }
            (Some(b'>'), b'u') => {
                let flags = field(&fields, 0).unwrap_or(0);
                self.keyboard.push(clamp_u8(flags));
                None
            }
            (Some(b'<'), b'u') => {
                let n = field(&fields, 0).unwrap_or(1).max(1);
                self.keyboard.pop(n as usize);
                None
            }
            (Some(b'='), b'u') => {
                let flags = field(&fields, 0).unwrap_or(0);
                let mode = field(&fields, 1).unwrap_or(1);
                self.keyboard.set(clamp_u8(flags), mode);
                None
            }
            (Some(b'>'), b'm') => {
                if field(&fields, 0) == Some(4) {
                    let level = field(&fields, 1).unwrap_or(0);
                    self.keyboard.modify_other_keys = level.min(2) as u8;
                }
                None
            }
            _ => None,
        }
    }
}

fn field(fields: &[Option<u32>], idx: usize) -> Option<u32> {
    fields.get(idx).copied().flatten()
}

fn clamp_u8(v: u32) -> u8 {
    v.min(u32::from(u8::MAX)) as u8
}

/// Split `;`-separated numeric parameters. Empty fields are `None`.
/// Returns `None` if any field is not a plain decimal number (e.g. contains
/// `:` sub-parameters or a second private marker).
fn parse_fields(rest: &[u8]) -> Option<Vec<Option<u32>>> {
    if rest.is_empty() {
        return Some(Vec::new());
    }
    rest.split(|&b| b == b';')
        .map(|part| {
            if part.is_empty() {
                Some(None)
            } else if part.iter().all(u8::is_ascii_digit) {
                std::str::from_utf8(part)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .map(Some)
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queries(scanner: &mut TerminalScanner, bytes: &[u8]) -> Vec<Query> {
        scanner.scan(bytes).into_iter().map(|f| f.query).collect()
    }

    #[test]
    fn detects_dsr_cursor_and_status() {
        let mut s = TerminalScanner::new();
        assert_eq!(
            queries(&mut s, b"ab\x1b[6nxy\x1b[5n"),
            vec![Query::CursorPosition, Query::Status]
        );
    }

    #[test]
    fn reports_offset_just_past_each_query() {
        let mut s = TerminalScanner::new();
        let found = s.scan(b"abc\x1b[6nxyz");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].end, 7);
    }

    #[test]
    fn handles_sequences_split_across_reads() {
        let mut s = TerminalScanner::new();
        assert!(s.scan(b"\x1b").is_empty());
        assert!(s.scan(b"[").is_empty());
        assert!(s.scan(b"6").is_empty());
        let found = s.scan(b"nrest");
        assert_eq!(
            found,
            vec![FoundQuery {
                end: 1,
                query: Query::CursorPosition
            }]
        );

        assert!(s.scan(b"\x1b]1").is_empty());
        assert!(s.scan(b"1;?\x1b").is_empty());
        assert_eq!(
            queries(&mut s, b"\\"),
            vec![Query::BackgroundColor(OscTerminator::St)]
        );

        assert!(s.scan(b"\x1b[>").is_empty());
        assert!(s.scan(b"5").is_empty());
        s.scan(b"u");
        assert_eq!(s.keyboard().kitty_flags(), 5);
    }

    #[test]
    fn detects_primary_and_secondary_device_attributes() {
        let mut s = TerminalScanner::new();
        assert_eq!(
            queries(&mut s, b"\x1b[c\x1b[0c\x1b[>c\x1b[>0c"),
            vec![
                Query::PrimaryDeviceAttributes,
                Query::PrimaryDeviceAttributes,
                Query::SecondaryDeviceAttributes,
                Query::SecondaryDeviceAttributes,
            ]
        );
    }

    #[test]
    fn ignores_non_query_sequences() {
        let mut s = TerminalScanner::new();
        // cursor movement, SGR, DECSET, DA with unexpected param, DECXCPR, SCORC
        assert!(s
            .scan(b"\x1b[6;1H\x1b[31m\x1b[?25l\x1b[1c\x1b[?6n\x1b[u\x1b[1;6n")
            .is_empty());
    }

    #[test]
    fn detects_osc_colour_queries_with_either_terminator() {
        let mut s = TerminalScanner::new();
        assert_eq!(
            queries(&mut s, b"\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]0;title\x07"),
            vec![
                Query::ForegroundColor(OscTerminator::Bel),
                Query::BackgroundColor(OscTerminator::St),
            ]
        );
    }

    #[test]
    fn osc_replies_reuse_the_query_terminator() {
        assert_eq!(
            Query::ForegroundColor(OscTerminator::Bel).reply((0, 0)),
            b"\x1b]10;rgb:c0c0/c0c0/c0c0\x07"
        );
        assert_eq!(
            Query::BackgroundColor(OscTerminator::St).reply((0, 0)),
            b"\x1b]11;rgb:0000/0000/0000\x1b\\"
        );
    }

    #[test]
    fn replies_match_spec() {
        assert_eq!(Query::CursorPosition.reply((2, 9)), b"\x1b[3;10R");
        assert_eq!(Query::Status.reply((0, 0)), b"\x1b[0n");
        assert_eq!(
            Query::PrimaryDeviceAttributes.reply((0, 0)),
            b"\x1b[?62;22c"
        );
        assert_eq!(
            Query::SecondaryDeviceAttributes.reply((0, 0)),
            b"\x1b[>1;10;0c"
        );
        assert_eq!(Query::KittyFlags(13).reply((0, 0)), b"\x1b[?13u");
    }

    #[test]
    fn kitty_push_pop_and_query() {
        let mut s = TerminalScanner::new();
        assert_eq!(queries(&mut s, b"\x1b[?u"), vec![Query::KittyFlags(0)]);
        s.scan(b"\x1b[>1u");
        assert_eq!(s.keyboard().kitty_flags(), 1);
        s.scan(b"\x1b[>31u");
        assert_eq!(queries(&mut s, b"\x1b[?u"), vec![Query::KittyFlags(31)]);
        s.scan(b"\x1b[<u");
        assert_eq!(s.keyboard().kitty_flags(), 1);
        s.scan(b"\x1b[>3u\x1b[>7u\x1b[<2u");
        assert_eq!(s.keyboard().kitty_flags(), 1);
        s.scan(b"\x1b[<5u");
        assert_eq!(s.keyboard().kitty_flags(), 0);
    }

    #[test]
    fn kitty_query_reports_flags_at_query_position() {
        let mut s = TerminalScanner::new();
        assert_eq!(
            queries(&mut s, b"\x1b[>1u\x1b[?u\x1b[>3u\x1b[?u"),
            vec![Query::KittyFlags(1), Query::KittyFlags(3)]
        );
    }

    #[test]
    fn kitty_set_or_and_not_modes() {
        let mut s = TerminalScanner::new();
        s.scan(b"\x1b[=5u");
        assert_eq!(s.keyboard().kitty_flags(), 5);
        s.scan(b"\x1b[=2;2u");
        assert_eq!(s.keyboard().kitty_flags(), 7);
        s.scan(b"\x1b[=1;3u");
        assert_eq!(s.keyboard().kitty_flags(), 6);
        s.scan(b"\x1b[=8;1u");
        assert_eq!(s.keyboard().kitty_flags(), 8);
        // set modifies the top of the stack
        s.scan(b"\x1b[>1u\x1b[=4;2u");
        assert_eq!(s.keyboard().kitty_flags(), 5);
        s.scan(b"\x1b[<u");
        assert_eq!(s.keyboard().kitty_flags(), 8);
    }

    #[test]
    fn modify_other_keys_set_and_reset() {
        let mut s = TerminalScanner::new();
        s.scan(b"\x1b[>4;2m");
        assert_eq!(s.keyboard().modify_other_keys(), 2);
        s.scan(b"\x1b[>4;1m");
        assert_eq!(s.keyboard().modify_other_keys(), 1);
        s.scan(b"\x1b[>4m");
        assert_eq!(s.keyboard().modify_other_keys(), 0);
        s.scan(b"\x1b[>4;9m");
        assert_eq!(s.keyboard().modify_other_keys(), 2);
        // other xterm resources and plain SGR don't touch it
        s.scan(b"\x1b[>1;1m\x1b[4;2m");
        assert_eq!(s.keyboard().modify_other_keys(), 2);
    }

    #[test]
    fn modify_other_keys_split_across_reads() {
        let mut s = TerminalScanner::new();
        s.scan(b"\x1b[>4");
        s.scan(b";");
        s.scan(b"2");
        assert_eq!(s.keyboard().modify_other_keys(), 0);
        s.scan(b"m");
        assert_eq!(s.keyboard().modify_other_keys(), 2);
    }

    #[test]
    fn escape_restarts_an_incomplete_sequence() {
        let mut s = TerminalScanner::new();
        assert_eq!(
            queries(&mut s, b"\x1b[12\x1b[6n"),
            vec![Query::CursorPosition]
        );
        assert_eq!(queries(&mut s, b"\x1b]10;\x1b[5n"), vec![Query::Status]);
    }

    #[test]
    fn oversized_sequences_are_ignored() {
        let mut s = TerminalScanner::new();
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', 200));
        long.push(b'n');
        assert!(s.scan(&long).is_empty());
        assert_eq!(queries(&mut s, b"\x1b[6n"), vec![Query::CursorPosition]);
    }
}
