//! Golden tests: real vt100 emulation → grid → rows / text / ANSI / elements / hash.

use agent_terminal_core::elements::classify::{detect, ClassifyContext};
use agent_terminal_core::elements::grid::{ScreenCell, ScreenGrid};
use agent_terminal_core::elements::segment::segment_grid;
use agent_terminal_core::elements::style::{CellStyle, Color};
use agent_terminal_core::elements::ElementKind;
use agent_terminal_core::format::{
    build_rows, render_ansi, render_text, RenderFeatures, RenderOptions, SnapshotHeader,
};
use agent_terminal_core::snapshot::{screen_hash, CursorState, TerminalSize};

/// Minimal vt100-backed grid mirroring the daemon's `TerminalEmulator` adapter.
struct Vt(vt100::Parser);

impl Vt {
    fn new(rows: u16, cols: u16) -> Self {
        Self(vt100::Parser::new(rows, cols, 0))
    }

    fn feed(bytes: &[u8], rows: u16, cols: u16) -> Self {
        let mut vt = Self::new(rows, cols);
        vt.0.process(bytes);
        vt
    }

    fn cursor(&self) -> CursorState {
        let screen = self.0.screen();
        let (row, col) = screen.cursor_position();
        CursorState {
            row,
            col,
            visible: !screen.hide_cursor(),
        }
    }
}

fn color(c: vt100::Color) -> Color {
    match c {
        vt100::Color::Default => Color::Default,
        vt100::Color::Idx(index) => Color::Indexed { index },
        vt100::Color::Rgb(r, g, b) => Color::Rgb { r, g, b },
    }
}

impl ScreenGrid for Vt {
    fn rows(&self) -> u16 {
        self.0.screen().size().0
    }

    fn cols(&self) -> u16 {
        self.0.screen().size().1
    }

    fn cell(&self, row: u16, col: u16) -> Option<ScreenCell> {
        let cell = self.0.screen().cell(row, col)?;
        let style = CellStyle {
            bold: cell.bold(),
            italic: cell.italic(),
            dim: cell.dim(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            fg_color: color(cell.fgcolor()),
            bg_color: color(cell.bgcolor()),
        };
        if cell.is_wide_continuation() {
            return Some(ScreenCell::continuation(style));
        }
        let text = if cell.has_contents() {
            cell.contents().to_string()
        } else {
            " ".to_string()
        };
        Some(ScreenCell::new(text, style))
    }
}

fn text_of(vt: &Vt) -> String {
    let rows = build_rows(vt, RenderFeatures::text_only());
    render_text(&rows, vt.rows(), None, RenderOptions::default())
}

fn ansi_of(vt: &Vt) -> String {
    render_ansi(
        &segment_grid(vt),
        vt.rows(),
        None,
        RenderOptions::default(),
        RenderFeatures::full(),
    )
}

#[test]
fn cjk_bold_with_button() {
    let vt = Vt::feed("\x1b[1m日本\x1b[0m [OK]".as_bytes(), 4, 20);

    assert_eq!(text_of(&vt), "日本 [OK]\n");

    let rows = build_rows(&vt, RenderFeatures::full());
    assert_eq!(rows[0].t, "日本 [OK]");
    assert_eq!(rows[0].spans.len(), 1);
    assert_eq!((rows[0].spans[0].c, rows[0].spans[0].l), (0, 4));
    assert_eq!(rows[0].spans[0].s.b, Some(true));

    let elements = detect(&vt, &ClassifyContext::new());
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0].kind, ElementKind::Button);
    assert_eq!(elements[0].text, "[OK]");
    assert_eq!((elements[0].col, elements[0].width), (5, 4));
    assert_eq!(elements[0].ref_id, "e1");

    assert_eq!(ansi_of(&vt), "\x1b[1m日本\x1b[0m [OK]\n");
}

#[test]
fn emoji_is_not_split() {
    let vt = Vt::feed("🚀 go [Run]".as_bytes(), 2, 20);
    assert_eq!(text_of(&vt), "🚀 go [Run]\n");
    let elements = detect(&vt, &ClassifyContext::new());
    assert_eq!(elements.len(), 1);
    assert_eq!(elements[0].text, "[Run]");
    assert_eq!(elements[0].col, 6);
}

#[test]
fn combining_mark_is_kept() {
    let vt = Vt::feed("e\u{301}z".as_bytes(), 2, 10);
    assert_eq!(text_of(&vt), "e\u{301}z\n");
    let rows = build_rows(&vt, RenderFeatures::full());
    assert_eq!(rows[0].t, "e\u{301}z");
}

#[test]
fn padded_button_cluster_is_trimmed() {
    let vt = Vt::feed(b"Save?   [OK]      [Cancel]", 3, 40);
    let elements = detect(&vt, &ClassifyContext::new());
    let summary: Vec<(&str, u16, u16)> = elements
        .iter()
        .map(|e| (e.text.as_str(), e.col, e.width))
        .collect();
    assert_eq!(summary, vec![("[OK]", 8, 4), ("[Cancel]", 18, 8)]);
    assert_eq!(elements[1].ref_id, "e2");
}

#[test]
fn hidden_cursor_header_and_no_marker() {
    let vt = Vt::feed(b"hello\x1b[?25l", 3, 10);
    let cursor = vt.cursor();
    assert!(!cursor.visible);
    let header = SnapshotHeader {
        session: "t".into(),
        size: TerminalSize { cols: 10, rows: 3 },
        cursor,
        hash: screen_hash(&vt, cursor),
        status: "running".into(),
    };
    let rows = build_rows(&vt, RenderFeatures::text_only());
    let out = render_text(&rows, 3, Some(&header), RenderOptions::default());
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("# session=t size=10x3 cursor=0,5 hidden hash="),
        "{}",
        lines[0]
    );
    assert!(lines[0].ends_with(" status=running"));
    assert_eq!(lines[1], "hello");
    assert_eq!(lines.len(), 2);
}

#[test]
fn ansi_round_trip_preserves_cells() {
    let input = concat!(
        "plain \x1b[1mbold\x1b[22m \x1b[2mdim\x1b[0m \x1b[3;4mitul\x1b[0m\r\n",
        "\x1b[7m inverse \x1b[0m \x1b[31;42mred/green\x1b[0m \x1b[91;104mbright\x1b[0m\r\n",
        "\x1b[38;5;200m256\x1b[48;2;1;2;3m rgb \x1b[0m \x1b[1m日本\x1b[0m e\u{301}\r\n",
        "\x1b[44m    \x1b[0m\r\n",
        "\x1b[1;31mx\x1b[22my\x1b[39mz\x1b[0m"
    );
    let original = Vt::feed(input.as_bytes(), 6, 30);
    let rendered = ansi_of(&original);
    let replay = Vt::feed(
        rendered
            .trim_end_matches('\n')
            .replace('\n', "\r\n")
            .as_bytes(),
        6,
        30,
    );

    for row in 0..6 {
        for col in 0..30 {
            assert_eq!(
                original.cell(row, col),
                replay.cell(row, col),
                "cell ({row},{col}) differs; rendered: {rendered:?}"
            );
        }
    }
}

#[test]
fn ansi_is_minimized() {
    let vt = Vt::feed(b"\x1b[1mA\x1b[0m\x1b[1mB\x1b[0m C", 1, 10);
    let out = ansi_of(&vt);
    assert!(!out.starts_with("\x1b[0m"), "{out:?}");
    assert_eq!(out, "\x1b[1mAB\x1b[0m C\n");
}

#[test]
fn hash_identity_style_and_cursor() {
    let a = Vt::feed(b"hello", 2, 10);
    let b = Vt::feed(b"hello", 2, 10);
    assert_eq!(screen_hash(&a, a.cursor()), screen_hash(&b, b.cursor()));

    let styled = Vt::feed(b"\x1b[1mhello", 2, 10);
    assert_ne!(
        screen_hash(&a, a.cursor()),
        screen_hash(&styled, styled.cursor())
    );

    let moved = Vt::feed(b"hello\x1b[1;1H", 2, 10);
    assert_eq!(text_of(&a), text_of(&moved));
    assert_ne!(
        screen_hash(&a, a.cursor()),
        screen_hash(&moved, moved.cursor())
    );
}

#[test]
fn check_mark_toggle_detected() {
    let vt = Vt::feed("[✓] tests  [ ] lint".as_bytes(), 2, 30);
    let elements = detect(&vt, &ClassifyContext::new());
    let summary: Vec<(ElementKind, &str, u16, Option<bool>)> = elements
        .iter()
        .map(|e| (e.kind, e.text.as_str(), e.col, e.checked))
        .collect();
    assert_eq!(
        summary,
        vec![
            (ElementKind::Toggle, "[✓]", 0, Some(true)),
            (ElementKind::Toggle, "[ ]", 11, Some(false)),
        ]
    );
}

#[test]
fn info_tag_is_not_button() {
    let vt = Vt::feed(b"[INFO] starting\r\n[1] first\r\n[WARN] careful", 4, 30);
    assert!(detect(&vt, &ClassifyContext::new()).is_empty());
}

#[test]
fn status_bar_is_not_button() {
    let rest = format!("{:<32}", " main.rs  utf-8  1:1");
    let bar = format!("\x1b[24;1H\x1b[7;1m NORMAL \x1b[22m{rest}\x1b[0m\x1b[1;1H");
    let vt = Vt::feed(bar.as_bytes(), 24, 40);
    let elements = detect(&vt, &ClassifyContext::new());
    assert!(elements.is_empty(), "{elements:?}");
}

/// Tiny deterministic xorshift64* PRNG (no extra dependencies).
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn random_color(rng: &mut XorShift, base16: u8, base_bright: u8, ext: &str) -> Option<String> {
    match rng.below(5) {
        0 => Some(format!("{}", base16 + rng.below(8) as u8)),
        1 => Some(format!("{}", base_bright + rng.below(8) as u8)),
        2 => Some(format!("{ext};5;{}", rng.below(256))),
        3 => Some(format!(
            "{ext};2;{};{};{}",
            rng.below(256),
            rng.below(256),
            rng.below(256)
        )),
        _ => None,
    }
}

fn random_sgr(rng: &mut XorShift) -> String {
    let mut codes = vec!["0".to_string()];
    for (percent, code) in [(30, "1"), (15, "2"), (20, "3"), (20, "4"), (15, "7")] {
        if rng.chance(percent) {
            codes.push(code.to_string());
        }
    }
    codes.extend(random_color(rng, 30, 90, "38"));
    codes.extend(random_color(rng, 40, 100, "48"));
    format!("\x1b[{}m", codes.join(";"))
}

/// Returns (text, display width) of a random grapheme.
fn random_grapheme(rng: &mut XorShift) -> (&'static str, u16) {
    const NARROW: &[&str] = &[
        "a", "b", "Z", "0", "9", " ", " ", "-", "[", "]", "_", "#", "é", "ß", "─", "│",
    ];
    const WIDE: &[&str] = &["日", "本", "語", "确", "认", "한", "글", "🚀"];
    const COMBINING: &[&str] = &["e\u{301}", "a\u{308}", "o\u{302}\u{323}", "n\u{303}"];
    match rng.below(10) {
        0..=5 => (NARROW[rng.below(NARROW.len() as u64) as usize], 1),
        6..=7 => (WIDE[rng.below(WIDE.len() as u64) as usize], 2),
        _ => (COMBINING[rng.below(COMBINING.len() as u64) as usize], 1),
    }
}

fn random_screen(rng: &mut XorShift, rows: u16, cols: u16) -> String {
    let mut out = String::new();
    for row in 0..rows {
        if rng.chance(15) {
            continue;
        }
        let start = rng.below(4) as u16;
        out.push_str(&format!("\x1b[{};{}H", row + 1, start + 1));
        let mut col = start;
        let limit = cols - rng.below(6) as u16;
        loop {
            if rng.chance(25) {
                out.push_str(&random_sgr(rng));
            }
            let (g, w) = random_grapheme(rng);
            if col + w > limit {
                break;
            }
            out.push_str(g);
            col += w;
        }
        out.push_str("\x1b[0m");
    }
    if rng.chance(50) {
        out.push_str("\x1b[?25l");
    }
    out
}

#[test]
fn ansi_round_trip_randomized() {
    const ROWS: u16 = 8;
    const COLS: u16 = 40;
    let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);

    for screen in 0..500 {
        let input = random_screen(&mut rng, ROWS, COLS);
        let original = Vt::feed(input.as_bytes(), ROWS, COLS);
        let rendered = ansi_of(&original);
        let replay = Vt::feed(
            rendered
                .trim_end_matches('\n')
                .replace('\n', "\r\n")
                .as_bytes(),
            ROWS,
            COLS,
        );
        for row in 0..ROWS {
            for col in 0..COLS {
                assert_eq!(
                    original.cell(row, col),
                    replay.cell(row, col),
                    "screen {screen}: cell ({row},{col}) differs\ninput: {input:?}\nrendered: {rendered:?}"
                );
            }
        }
    }
}
