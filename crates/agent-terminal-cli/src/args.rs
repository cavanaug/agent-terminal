//! CLI argument parsing with clap derive macros.

use agent_terminal_core::format::{RenderFeature, RenderFeatures, RowRange};
use agent_terminal_core::protocol::{ScrollDirection, SnapshotFormat};
use clap::{Parser, Subcommand, ValueEnum};

/// Largest accepted terminal dimension (`--size`, `resize`).
pub const MAX_TERM_DIM: u16 = 500;

/// Drive terminal (TUI) programs in managed PTY sessions — built for AI agents.
///
/// Sessions live in a background daemon that starts automatically. Commands
/// that need a session use -s NAME, else the session named `default`, else
/// the only session.
#[derive(Debug, Parser)]
#[command(
    name = "agent-terminal",
    version,
    after_help = "\
Exit codes:
  0 ok   1 spawn/write/internal failure   2 invalid input or usage
  3 session/ref/target not found   4 timeout   5 session exited
  6 daemon unavailable   7 mouse/feature not supported

Example:
  agent-terminal spawn --name sh -- bash
  agent-terminal wait -s sh '$ '
  agent-terminal snapshot -s sh
  agent-terminal close sh"
)]
pub struct Cli {
    /// Target session (name or id)
    #[arg(
        short = 's',
        long,
        global = true,
        env = "AGENT_TERMINAL_SESSION",
        value_name = "NAME|ID"
    )]
    pub session: Option<String>,

    /// Daemon instance to talk to (selects the socket) [default: default]
    #[arg(
        long,
        global = true,
        env = "AGENT_TERMINAL_INSTANCE",
        value_name = "NAME"
    )]
    pub instance: Option<String>,

    /// Print one JSON envelope: {"ok":true,"data":…} or {"ok":false,"error":…}
    #[arg(
        long,
        global = true,
        env = "AGENT_TERMINAL_JSON",
        action = clap::ArgAction::SetTrue,
        value_parser = clap::builder::FalseyValueParser::new()
    )]
    pub json: bool,

    /// Pretty-print JSON output
    #[arg(long, global = true)]
    pub pretty: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Start a program in a new PTY session (prints the session name)
    #[command(after_help = "\
Examples:
  agent-terminal spawn -- htop
  agent-terminal spawn --name editor -- vim file.txt
  agent-terminal spawn --size 120x40 --cwd /tmp -- bash -c 'ls; exec bash'")]
    Spawn(SpawnArgs),

    /// List sessions (running and exited)
    #[command(alias = "list-sessions")]
    Ls,

    /// Close a session: kill it if running, then remove it
    #[command(alias = "kill")]
    Close(CloseArgs),

    /// Stop the daemon and every session
    Stop,

    /// Run the daemon (normally started automatically)
    #[command(hide = true)]
    Daemon(DaemonArgs),

    /// Type literal text at the cursor
    #[command(name = "type")]
    Type(TypeArgs),

    /// Press keys
    #[command(alias = "key")]
    Press(PressArgs),

    /// Click at a row and column (0-indexed)
    Click(ClickArgs),

    /// Scroll up or down
    Scroll(ScrollArgs),

    /// Resize the terminal
    Resize(ResizeArgs),

    /// Wait for text or a regex to appear on screen
    #[command(alias = "wait-for")]
    Wait(WaitArgs),

    /// Print the screen
    #[command(after_help = "\
Formats (--format; default: ansi on a terminal, text when piped, json with --json):
  text  header line + plain rows
  ansi  header line + rows with minimal ANSI styling
  json  structured snapshot (schema 1): rows with style spans, cursor, hash

Header: # session=NAME size=80x24 cursor=ROW,COL visible hash=HEX status=running

Examples:
  agent-terminal snapshot -s editor
  agent-terminal snapshot --rows -5: -n            # last five rows, numbered
  agent-terminal snapshot --format json --render text
  agent-terminal snapshot --elements               # list clickable elements (@e1 …)
  agent-terminal snapshot --save                   # also save JSON under $XDG_STATE_HOME")]
    Snapshot(SnapshotArgs),

    /// Show what changed on screen
    #[command(after_help = "\
Modes:
  diff                          current screen vs the last snapshot returned for the session
  diff --against FILE           current screen vs a saved JSON snapshot
  diff --before A --after B     two saved JSON snapshots (no daemon needed)

Rows are 0-based. Text output is unified-diff-like; '# cursor' and
'# style changed rows' lines report cursor moves and style-only changes.")]
    Diff(DiffArgs),

    /// Print shell completions
    #[command(after_help = "\
Examples:
  agent-terminal completions bash > ~/.local/share/bash-completion/completions/agent-terminal
  agent-terminal completions zsh > ~/.zfunc/_agent-terminal
  agent-terminal completions fish > ~/.config/fish/completions/agent-terminal.fish")]
    Completions(CompletionsArgs),
}

#[derive(Debug, clap::Args)]
pub struct DaemonArgs {
    /// Stay attached and log to stderr instead of the instance log file
    #[arg(long)]
    pub foreground: bool,
}

#[derive(Debug, clap::Args)]
pub struct SpawnArgs {
    /// Session name [default: `default` if free, else s1, s2, …]
    #[arg(long, value_name = "NAME")]
    pub name: Option<String>,

    /// Working directory [default: current directory]
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<String>,

    /// Set an environment variable (repeatable)
    #[arg(long = "env", value_name = "K=V", value_parser = parse_env_pair)]
    pub env: Vec<(String, String)>,

    /// Start from a minimal environment (PATH, HOME, USER, LANG, LC_*, SHELL)
    #[arg(long)]
    pub clean_env: bool,

    /// Terminal size
    #[arg(long, value_name = "COLSxROWS", value_parser = parse_size, default_value = "80x24")]
    pub size: (u16, u16),

    /// Terminal type advertised to the program (sets TERM and COLORTERM)
    #[arg(long, value_enum, default_value_t = TermVariant::C256color)]
    pub term: TermVariant,

    /// Command and arguments, after `--`
    #[arg(last = true, required = true, num_args = 1.., value_name = "CMD")]
    pub command: Vec<String>,
}

/// Parse a `K=V` environment assignment.
fn parse_env_pair(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((key, value)) if !key.is_empty() && !key.contains('\0') && !value.contains('\0') => {
            Ok((key.to_string(), value.to_string()))
        }
        _ => Err(format!("expected K=V, got '{s}'")),
    }
}

/// Parse `COLSxROWS` (e.g. `120x40`); each dimension 1..=500.
pub fn parse_size(s: &str) -> Result<(u16, u16), String> {
    let (cols, rows) = s
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("expected COLSxROWS (e.g. 120x40), got '{s}'"))?;
    Ok((parse_dim(cols, "columns")?, parse_dim(rows, "rows")?))
}

fn parse_dim(s: &str, what: &str) -> Result<u16, String> {
    let n: u16 = s
        .trim()
        .parse()
        .map_err(|_| format!("invalid {what}: '{s}'"))?;
    if n == 0 || n > MAX_TERM_DIM {
        return Err(format!(
            "{what} must be between 1 and {MAX_TERM_DIM}, got {n}"
        ));
    }
    Ok(n)
}

/// Terminal type variants controlling the TERM and COLORTERM env vars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TermVariant {
    /// No color (TERM=xterm-mono)
    Mono,
    /// 8 colors (TERM=xterm)
    Basic,
    /// 16 colors (TERM=xterm-16color)
    #[value(name = "16color")]
    C16color,
    /// 256 indexed colors (TERM=xterm-256color)
    #[value(name = "256color")]
    C256color,
    /// 24-bit truecolor (TERM=xterm-direct, COLORTERM=truecolor)
    Direct,
}

impl TermVariant {
    /// TERM environment variable value for this variant.
    pub fn term_value(self) -> &'static str {
        match self {
            Self::Mono => "xterm-mono",
            Self::Basic => "xterm",
            Self::C16color => "xterm-16color",
            Self::C256color => "xterm-256color",
            Self::Direct => "xterm-direct",
        }
    }

    /// COLORTERM environment variable value, if applicable.
    pub fn colorterm_value(self) -> Option<&'static str> {
        match self {
            Self::Direct => Some("truecolor"),
            _ => None,
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct CloseArgs {
    /// Session to close (name or id) [default: -s, else the implicit session]
    #[arg(value_name = "NAME")]
    pub name: Option<String>,
}

#[derive(Debug, clap::Args)]
pub struct SnapshotArgs {
    /// Output format [default: ansi on a terminal, text when piped, json with --json]
    #[arg(long, value_enum)]
    pub format: Option<SnapshotFormat>,

    /// Style data to include (text is always included)
    #[arg(
        long,
        value_enum,
        value_delimiter = ',',
        default_value = "text,style,color",
        value_name = "FEATURES"
    )]
    pub render: Vec<RenderFeature>,

    /// Detect interactive elements (refs @e1, @e2, … for `click`)
    #[arg(long)]
    pub elements: bool,

    /// Only rows A:B (half-open, negatives count from the end, e.g. -5:)
    #[arg(long, value_name = "A:B", value_parser = RowRange::parse, allow_hyphen_values = true)]
    pub rows: Option<RowRange>,

    /// Prefix each row with its number
    #[arg(short = 'n', long)]
    pub line_numbers: bool,

    /// Omit the header line
    #[arg(long)]
    pub no_header: bool,

    /// Also save the JSON snapshot (to PATH, or under $XDG_STATE_HOME/agent-terminal/snapshots)
    #[arg(
        long,
        value_name = "PATH",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub save: Option<String>,
}

impl SnapshotArgs {
    pub fn render_features(&self) -> RenderFeatures {
        self.render.iter().copied().collect()
    }
}

/// `diff` output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum DiffFormat {
    /// Unified-diff-like text
    #[default]
    Text,
    /// JSON
    Json,
}

#[derive(Debug, clap::Args)]
pub struct DiffArgs {
    /// Compare the current screen with a saved JSON snapshot
    #[arg(long, value_name = "FILE", conflicts_with_all = ["before", "after"])]
    pub against: Option<String>,

    /// Saved JSON snapshot to compare from (with --after; no daemon needed)
    #[arg(long, value_name = "FILE", requires = "after")]
    pub before: Option<String>,

    /// Saved JSON snapshot to compare to (with --before)
    #[arg(long, value_name = "FILE", requires = "before")]
    pub after: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = DiffFormat::Text)]
    pub format: DiffFormat,
}

#[derive(Debug, clap::Args)]
pub struct TypeArgs {
    /// Text to type (several arguments are joined with one space)
    #[arg(required = true, num_args = 1..)]
    pub text: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub struct PressArgs {
    /// Keys to press, in order (e.g. Enter, Control+C, "Control+X m")
    #[arg(required = true, num_args = 1..)]
    pub keys: Vec<String>,

    /// Delay between keys in milliseconds (max 10000)
    #[arg(long, default_value_t = 0, value_name = "MS")]
    pub delay: u32,
}

#[derive(Debug, clap::Args)]
pub struct ClickArgs {
    /// Row (0-indexed)
    pub row: u16,

    /// Column (0-indexed)
    pub col: u16,
}

#[derive(Debug, clap::Args)]
pub struct ScrollArgs {
    /// Direction to scroll
    #[arg(value_enum)]
    pub direction: ScrollDirection,

    /// Number of lines to scroll
    #[arg(default_value_t = 1)]
    pub amount: u32,
}

#[derive(Debug, clap::Args)]
pub struct ResizeArgs {
    /// New size as COLSxROWS, or COLS ROWS
    #[arg(required = true, num_args = 1..=2, value_name = "SIZE")]
    pub size: Vec<String>,
}

impl ResizeArgs {
    /// `COLSxROWS` or `COLS ROWS`, each 1..=500.
    pub fn dimensions(&self) -> Result<(u16, u16), String> {
        match self.size.as_slice() {
            [one] => parse_size(one),
            [cols, rows] => Ok((parse_dim(cols, "columns")?, parse_dim(rows, "rows")?)),
            _ => Err("expected COLSxROWS or COLS ROWS".to_string()),
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct WaitArgs {
    /// Text (or regex with -r) to wait for
    pub pattern: String,

    /// Timeout in milliseconds
    #[arg(short, long, default_value_t = 30000, value_name = "MS")]
    pub timeout: u64,

    /// Treat the pattern as a regex
    #[arg(short, long)]
    pub regex: bool,
}

#[derive(Debug, clap::Args)]
pub struct CompletionsArgs {
    /// Shell to generate completions for
    #[arg(value_enum)]
    pub shell: clap_complete::Shell,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cli {
        let mut argv = vec!["agent-terminal"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn parse_err(args: &[&str]) -> clap::Error {
        let mut argv = vec!["agent-terminal"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv).expect_err("should fail")
    }

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn global_flags_work_before_and_after_the_subcommand() {
        let cli = parse(&["-s", "a", "--json", "ls"]);
        assert_eq!(cli.session.as_deref(), Some("a"));
        assert!(cli.json);
        let cli = parse(&["snapshot", "--session", "b", "--pretty", "--instance", "w"]);
        assert_eq!(cli.session.as_deref(), Some("b"));
        assert!(cli.pretty);
        assert_eq!(cli.instance.as_deref(), Some("w"));
        let cli = parse(&["--instance", "w2", "daemon", "--foreground"]);
        assert_eq!(cli.instance.as_deref(), Some("w2"));
        assert!(matches!(
            cli.command,
            Commands::Daemon(DaemonArgs { foreground: true })
        ));
    }

    #[test]
    fn spawn_requires_double_dash() {
        let cli = parse(&["spawn", "--name", "x", "--", "bash", "-c", "echo hi"]);
        match cli.command {
            Commands::Spawn(args) => {
                assert_eq!(args.command, ["bash", "-c", "echo hi"]);
                assert_eq!(args.name.as_deref(), Some("x"));
                assert_eq!(args.size, (80, 24));
                assert_eq!(args.term, TermVariant::C256color);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_err(&["spawn", "bash"]).kind(),
            ErrorKind::UnknownArgument
        );
        assert_eq!(
            parse_err(&["spawn", "--"]).kind(),
            ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn spawn_size_term_env() {
        let cli = parse(&[
            "spawn",
            "--size",
            "120x40",
            "--term",
            "direct",
            "--env",
            "FOO=a=b",
            "--env",
            "EMPTY=",
            "--clean-env",
            "--",
            "sh",
        ]);
        match cli.command {
            Commands::Spawn(args) => {
                assert_eq!(args.size, (120, 40));
                assert_eq!(args.term, TermVariant::Direct);
                assert_eq!(
                    args.env,
                    vec![
                        ("FOO".to_string(), "a=b".to_string()),
                        ("EMPTY".to_string(), String::new())
                    ]
                );
                assert!(args.clean_env);
            }
            other => panic!("{other:?}"),
        }
        parse_err(&["spawn", "--size", "0x10", "--", "sh"]);
        parse_err(&["spawn", "--size", "501x10", "--", "sh"]);
        parse_err(&["spawn", "--env", "NOEQ", "--", "sh"]);
        parse_err(&["spawn", "--workspace", "/tmp", "--", "sh"]);
        parse_err(&["spawn", "--geometry", "80x24", "--", "sh"]);
    }

    #[test]
    fn size_parsing() {
        assert_eq!(parse_size("80x24"), Ok((80, 24)));
        assert_eq!(parse_size("500X500"), Ok((500, 500)));
        assert!(parse_size("80").is_err());
        assert!(parse_size("ax24").is_err());
        assert!(parse_size("80x0").is_err());
    }

    #[test]
    fn hidden_aliases_parse() {
        assert!(matches!(parse(&["list-sessions"]).command, Commands::Ls));
        assert!(matches!(parse(&["kill"]).command, Commands::Close(_)));
        assert!(matches!(
            parse(&["key", "Enter"]).command,
            Commands::Press(_)
        ));
        assert!(matches!(
            parse(&["wait-for", "x"]).command,
            Commands::Wait(_)
        ));
        let mut help = Vec::new();
        Cli::command().write_help(&mut help).unwrap();
        let help = String::from_utf8(help).unwrap();
        assert!(!help.contains("aliases"), "{help}");
        for hidden in [
            "list-sessions",
            "kill",
            "wait-for",
            "daemon",
            "examples",
            "key",
        ] {
            assert!(
                !help
                    .lines()
                    .any(|l| l.trim_start().starts_with(&format!("{hidden} "))),
                "{hidden} must not be in help:\n{help}"
            );
        }
    }

    #[test]
    fn close_takes_a_positional_name() {
        match parse(&["close", "web"]).command {
            Commands::Close(args) => assert_eq!(args.name.as_deref(), Some("web")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn resize_accepts_both_forms() {
        let dims = |args: &[&str]| match parse(args).command {
            Commands::Resize(r) => r.dimensions(),
            other => panic!("{other:?}"),
        };
        assert_eq!(dims(&["resize", "100x30"]), Ok((100, 30)));
        assert_eq!(dims(&["resize", "100", "30"]), Ok((100, 30)));
        assert!(dims(&["resize", "0", "30"]).is_err());
        assert!(dims(&["resize", "100"]).is_err());
    }

    #[test]
    fn snapshot_flags() {
        match parse(&["snapshot"]).command {
            Commands::Snapshot(args) => {
                assert_eq!(args.format, None);
                assert_eq!(args.render_features(), RenderFeatures::full());
                assert_eq!(args.save, None);
                assert!(!args.elements && !args.line_numbers && !args.no_header);
            }
            other => panic!("{other:?}"),
        }
        match parse(&[
            "snapshot",
            "--format",
            "json",
            "--render",
            "text,color",
            "--rows",
            "-5:",
            "-n",
            "--no-header",
            "--elements",
            "--save",
        ])
        .command
        {
            Commands::Snapshot(args) => {
                assert_eq!(args.format, Some(SnapshotFormat::Json));
                assert_eq!(args.render_features(), RenderFeatures::text_and_color());
                assert_eq!(args.rows, Some(RowRange::parse("-5:").unwrap()));
                assert!(args.line_numbers && args.no_header && args.elements);
                assert_eq!(args.save.as_deref(), Some(""));
            }
            other => panic!("{other:?}"),
        }
        match parse(&["snapshot", "--save=/tmp/x.json", "--render", "text"]).command {
            Commands::Snapshot(args) => {
                assert_eq!(args.save.as_deref(), Some("/tmp/x.json"));
                assert_eq!(args.render_features(), RenderFeatures::text_only());
            }
            other => panic!("{other:?}"),
        }
        parse_err(&["snapshot", "--render", "bogus"]);
        parse_err(&["snapshot", "--rows", "a:b"]);
        for removed in ["--await-change=1", "--settle=1", "--workspace=/tmp"] {
            parse_err(&["snapshot", removed]);
        }
    }

    #[test]
    fn diff_modes() {
        match parse(&["diff"]).command {
            Commands::Diff(args) => {
                assert!(args.against.is_none() && args.before.is_none());
                assert_eq!(args.format, DiffFormat::Text);
            }
            other => panic!("{other:?}"),
        }
        parse(&["diff", "--against", "a.json", "--format", "json"]);
        parse(&["diff", "--before", "a.json", "--after", "b.json"]);
        parse_err(&["diff", "--before", "a.json"]);
        parse_err(&["diff", "--against", "a", "--before", "b", "--after", "c"]);
    }

    #[test]
    fn type_and_press_take_several_words() {
        match parse(&["type", "hello", "world"]).command {
            Commands::Type(args) => assert_eq!(args.text, ["hello", "world"]),
            other => panic!("{other:?}"),
        }
        match parse(&["press", "Tab", "Enter", "--delay", "5"]).command {
            Commands::Press(args) => {
                assert_eq!(args.keys, ["Tab", "Enter"]);
                assert_eq!(args.delay, 5);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn examples_command_is_gone() {
        assert_eq!(
            parse_err(&["examples"]).kind(),
            ErrorKind::InvalidSubcommand
        );
    }
}
