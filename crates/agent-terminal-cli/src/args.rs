//! CLI argument parsing with clap derive macros.

use agent_terminal_core::format::{RenderFeature, RenderFeatures, RowRange};
use agent_terminal_core::keys::PasteMode;
use agent_terminal_core::protocol::{
    ClickTarget, MouseButton, Observe, ScrollDirection, SnapshotFormat, WaitCondition,
    DEFAULT_TIMEOUT_MS,
};
use agent_terminal_core::snapshot::validate_term_dim;
use clap::{Parser, Subcommand, ValueEnum};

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

    /// Send keys in vim notation: `send 'ihello<Esc>:wq<CR>'`
    #[command(after_help = "\
Notation: plain characters are typed; <…> names a key: <CR> <Esc> <Tab> <BS>
<Up> <PageDown> <F5> <Space>, with modifiers <C-x> <M-x> <S-Tab> <C-S-Up>.
<lt> is a literal '<'. A '<' that does not start a key (a < b) is literal.
Unknown keys (<Foo>) are an error, never typed.

Examples:
  agent-terminal send 'ls -la<CR>' --until '$ '
  agent-terminal send ':wq<CR>'
  agent-terminal send 'hello' '<C-a>' --delay 50")]
    Send(SendArgs),

    /// Type literal text (no key names, no escapes)
    #[command(
        name = "type",
        after_help = "\
The text is sent exactly as given (C:\\new stays C:\\new); newlines are sent as
Enter. Multi-line text is wrapped in bracketed paste when the program enabled
it (--paste auto).

Examples:
  agent-terminal type 'hello world'
  agent-terminal type \"$(cat snippet.py)\" --paste always"
    )]
    Type(TypeArgs),

    /// Press keys: `press Tab Tab Enter`, `press C-c`, `press Control+Shift+Up`
    #[command(
        alias = "key",
        after_help = "\
Keys: names (Enter Tab Esc BS Up Down PageUp Home F1…F12 Space), single
characters (a : /), with modifiers as C-x / M-x / S-Tab (tmux), <C-x> (vim)
or Control+Alt+Shift+Super+KEY (Playwright). Each argument may hold several
keys separated by spaces. Combinations the program cannot distinguish in its
current keyboard mode (e.g. C-S-c without the kitty protocol) are an error.

Examples:
  agent-terminal press Enter
  agent-terminal press Down --repeat 3 --until-change
  agent-terminal press 'C-x m' --delay 100"
    )]
    Press(PressArgs),

    /// Click a cell, an element (@eN) or on-screen text
    #[command(after_help = "\
Targets:
  click ROW COL              0-based cell
  click @e3                  element from the last 'snapshot --elements'
  click --text OK [--nth 2]  centre of the Nth occurrence of the text

The program must have enabled mouse reporting (exit 7 otherwise; use keys).")]
    Click(ClickArgs),

    /// Scroll with the mouse wheel (or arrow keys on the alternate screen)
    Scroll(ScrollArgs),

    /// Resize the terminal
    Resize(ResizeArgs),

    /// Wait for text, a regex, a screen change, a quiet screen, or exit
    #[command(
        alias = "wait-for",
        after_help = "\
Conditions (exactly one of TEXT, -r, --change, --exit; or --stable alone):
  wait 'Ready'                 text appears          wait --gone Loading
  wait -r 'v[0-9]+'            regex matches
  wait --change [HASH]         screen differs from HASH (default: before the last input)
  wait --stable 500            screen unchanged for 500 ms (also combines with the above)
  wait --exit                  process exits (JSON data has exit_code)

Prints nothing on success; JSON data: {matched, elapsed_ms, hash, exit_code}.
On an exited session an unmet TEXT/regex fails at once with SESSION_EXITED."
    )]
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

    /// Run several commands over one daemon connection
    #[command(after_help = "\
Each STEP is a command line (shell quoting rules) or a JSON array of argv
strings. With no STEP, steps are read from stdin, one per line; blank lines
and lines starting with # are skipped. Global flags given to batch (-s,
--json, --pretty) apply to every step unless the step sets its own.
batch, daemon, completions and skill cannot be steps.

Stops at the first failing step (--keep-going runs the rest); the exit code
is that step's. Text mode prints each step's output in order, failures on
stderr as 'step N: error[CODE]: …'. JSON mode prints one line:
{\"ok\":BOOL,\"data\":{\"steps\":[ENVELOPE,…]}}.

Examples:
  agent-terminal -s sh batch \"send 'ls<CR>' --settle 200\" \"snapshot --format text\"
  printf '%s\\n' '[\"press\",\"Down\"]' 'snapshot' | agent-terminal -s sh batch")]
    Batch(BatchArgs),

    /// Print the bundled agent guide (or another bundled doc)
    #[command(after_help = "\
Examples:
  agent-terminal skill                                       # the main guide
  agent-terminal skill --list                                # every bundled doc
  agent-terminal skill agent-terminal/references/key-notation")]
    Skill(SkillArgs),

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
    validate_term_dim(n, what)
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

/// Act-and-observe flags shared by the input commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, clap::Args)]
#[command(next_help_heading = "Observe")]
pub struct ObserveArgs {
    /// After sending, wait until TEXT appears
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["until_regex", "until_change"])]
    pub until: Option<String>,

    /// After sending, wait until the regex matches
    #[arg(long, value_name = "RE", conflicts_with = "until_change")]
    pub until_regex: Option<String>,

    /// After sending, wait until the screen differs from just before the input
    #[arg(long)]
    pub until_change: bool,

    /// Then wait until the screen has been unchanged for MS
    #[arg(long, value_name = "MS")]
    pub settle: Option<u64>,

    /// Budget for waiting, in milliseconds
    #[arg(short = 't', long, value_name = "MS", default_value_t = DEFAULT_TIMEOUT_MS)]
    pub timeout: u64,

    /// Print a snapshot afterwards (with --json: data.snapshot)
    #[arg(long)]
    pub snapshot: bool,
}

impl ObserveArgs {
    /// The protocol form; `json` selects the snapshot format.
    pub fn to_observe(&self, json: bool) -> Observe {
        Observe {
            until: self.until.clone(),
            until_regex: self.until_regex.clone(),
            until_change: self.until_change,
            settle_ms: self.settle,
            timeout_ms: Some(self.timeout),
            snapshot: self.snapshot.then_some(if json {
                SnapshotFormat::Json
            } else {
                SnapshotFormat::Text
            }),
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// Input in vim notation (several arguments are concatenated with no separator)
    #[arg(required = true, num_args = 1.., value_name = "STR")]
    pub input: Vec<String>,

    /// Delay between inputs in ms (text is then sent one character at a time; max 10000)
    #[arg(long, default_value_t = 0, value_name = "MS")]
    pub delay: u32,

    #[command(flatten)]
    pub observe: ObserveArgs,
}

#[derive(Debug, clap::Args)]
pub struct TypeArgs {
    /// Text to type (several arguments are joined with one space)
    #[arg(required = true, num_args = 1.., value_name = "TEXT")]
    pub text: Vec<String>,

    /// Bracketed paste if the program enabled it: auto (multi-line or control text only), always, never
    #[arg(
        long,
        value_enum,
        value_name = "auto|always|never",
        hide_possible_values = true,
        default_value_t = PasteMode::Auto
    )]
    pub paste: PasteMode,

    #[command(flatten)]
    pub observe: ObserveArgs,
}

#[derive(Debug, clap::Args)]
pub struct PressArgs {
    /// Keys to press, in order (e.g. Enter, C-c, "Tab Tab", Control+Shift+Up)
    #[arg(required = true, num_args = 1.., value_name = "KEY")]
    pub keys: Vec<String>,

    /// Press the whole key list N times (max 256 keys in total)
    #[arg(long, default_value_t = 1, value_name = "N",
          value_parser = clap::value_parser!(u32).range(1..))]
    pub repeat: u32,

    /// Delay between keys in milliseconds (max 10000)
    #[arg(long, default_value_t = 0, value_name = "MS")]
    pub delay: u32,

    #[command(flatten)]
    pub observe: ObserveArgs,
}

#[derive(Debug, clap::Args)]
pub struct ClickArgs {
    /// ROW COL (0-based) or an element ref @eN
    #[arg(num_args = 0..=2, value_name = "TARGET", required_unless_present = "text")]
    pub target: Vec<String>,

    /// Click the centre of this text on screen
    #[arg(long, value_name = "STR", conflicts_with = "target")]
    pub text: Option<String>,

    /// Which occurrence of --text (1-based) [default: 1]
    #[arg(
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub nth: Option<u32>,

    /// Mouse button
    #[arg(long, value_enum, default_value_t = MouseButton::Left)]
    pub button: MouseButton,

    /// Double-click
    #[arg(long)]
    pub double: bool,

    #[command(flatten)]
    pub observe: ObserveArgs,
}

impl ClickArgs {
    /// The click target: `ROW COL`, `@eN` or `--text STR [--nth N]`.
    pub fn target(&self) -> Result<ClickTarget, String> {
        if let Some(text) = &self.text {
            return Ok(ClickTarget::Text {
                text: text.clone(),
                nth: self.nth.unwrap_or(1),
            });
        }
        if self.nth.is_some() {
            return Err("--nth needs --text".to_string());
        }
        match self.target.as_slice() {
            [one] if one.starts_with('@') => Ok(ClickTarget::Ref {
                reference: one.clone(),
            }),
            [row, col] => {
                let parse = |s: &str, what: &str| {
                    s.parse::<u16>()
                        .map_err(|_| format!("invalid {what} '{s}' (expected a 0-based number)"))
                };
                Ok(ClickTarget::Cell {
                    row: parse(row, "row")?,
                    col: parse(col, "column")?,
                })
            }
            _ => Err(format!(
                "expected ROW COL, @eN or --text STR, got '{}'",
                self.target.join(" ")
            )),
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct ScrollArgs {
    /// Direction to scroll
    #[arg(value_enum)]
    pub direction: ScrollDirection,

    /// Number of steps (1..=1000)
    #[arg(default_value_t = 1)]
    pub amount: u32,

    #[command(flatten)]
    pub observe: ObserveArgs,
}

#[derive(Debug, clap::Args)]
pub struct ResizeArgs {
    /// New size as COLSxROWS, or COLS ROWS
    #[arg(required = true, num_args = 1..=2, value_name = "SIZE")]
    pub size: Vec<String>,

    #[command(flatten)]
    pub observe: ObserveArgs,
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
    /// Text to wait for
    #[arg(value_name = "TEXT")]
    pub text: Option<String>,

    /// Wait until this regex matches
    #[arg(short = 'r', long, value_name = "RE")]
    pub regex: Option<String>,

    /// Wait until TEXT / the regex is gone instead
    #[arg(long)]
    pub gone: bool,

    /// Wait until the screen hash differs from HASH (default: the hash before the last input)
    #[arg(long, value_name = "HASH", num_args = 0..=1, default_missing_value = "")]
    pub change: Option<String>,

    /// Wait until the screen has been unchanged for MS (after any other condition)
    #[arg(long, value_name = "MS")]
    pub stable: Option<u64>,

    /// Wait for the process to exit
    #[arg(long)]
    pub exit: bool,

    /// Timeout in milliseconds
    #[arg(short = 't', long, default_value_t = DEFAULT_TIMEOUT_MS, value_name = "MS")]
    pub timeout: u64,

    /// Print a snapshot afterwards (with --json: data.snapshot)
    #[arg(long)]
    pub snapshot: bool,
}

impl WaitArgs {
    pub fn condition(&self) -> WaitCondition {
        WaitCondition {
            text: self.text.clone(),
            regex: self.regex.clone(),
            gone: self.gone,
            change: self.change.is_some(),
            change_from: self.change.clone().filter(|h| !h.is_empty()),
            stable_ms: self.stable,
            exit: self.exit,
        }
    }
}

#[derive(Debug, clap::Args)]
pub struct BatchArgs {
    /// Keep running the remaining steps after a failure
    #[arg(long)]
    pub keep_going: bool,

    /// Steps: command lines or JSON argv arrays [default: read from stdin].
    /// Everything from the first step on is a step, even when it starts
    /// with '-'.
    #[arg(
        value_name = "STEP",
        trailing_var_arg = true,
        allow_hyphen_values = true
    )]
    pub steps: Vec<String>,
}

#[derive(Debug, clap::Args)]
pub struct SkillArgs {
    /// Doc to print (see --list)
    #[arg(
        value_name = "NAME",
        default_value = "agent-terminal",
        conflicts_with = "list"
    )]
    pub name: String,

    /// List the bundled docs
    #[arg(long)]
    pub list: bool,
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
    fn send_and_observe_flags() {
        match parse(&[
            "send",
            "a",
            "<CR>",
            "--until",
            "x",
            "--settle",
            "50",
            "-t",
            "900",
            "--snapshot",
        ])
        .command
        {
            Commands::Send(args) => {
                assert_eq!(args.input.concat(), "a<CR>");
                let observe = args.observe.to_observe(true);
                assert_eq!(observe.until.as_deref(), Some("x"));
                assert_eq!(observe.settle_ms, Some(50));
                assert_eq!(observe.timeout_ms, Some(900));
                assert_eq!(observe.snapshot, Some(SnapshotFormat::Json));
            }
            other => panic!("{other:?}"),
        }
        parse_err(&["send", "a", "--until", "x", "--until-change"]);
        parse_err(&["send", "a", "--until-regex", "x", "--until-change"]);
        parse_err(&["press", "a", "--repeat", "0"]);
        match parse(&["type", "a", "b", "--paste", "never"]).command {
            Commands::Type(args) => assert_eq!(args.paste, PasteMode::Never),
            other => panic!("{other:?}"),
        }
        let mut cmd = Cli::command();
        let help = cmd
            .find_subcommand_mut("type")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(!help.contains("Possible values"), "{help}");
        assert!(help.contains("--paste <auto|always|never>"), "{help}");
    }

    #[test]
    fn click_targets() {
        let target = |args: &[&str]| match parse(args).command {
            Commands::Click(c) => c.target(),
            other => panic!("{other:?}"),
        };
        assert_eq!(
            target(&["click", "3", "4"]),
            Ok(ClickTarget::Cell { row: 3, col: 4 })
        );
        assert_eq!(
            target(&["click", "@e2"]),
            Ok(ClickTarget::Ref {
                reference: "@e2".into()
            })
        );
        assert_eq!(
            target(&["click", "--text", "OK", "--nth", "2"]),
            Ok(ClickTarget::Text {
                text: "OK".into(),
                nth: 2
            })
        );
        assert!(target(&["click", "3"]).is_err());
        assert!(target(&["click", "a", "b"]).is_err());
        parse_err(&["click"]);
        parse_err(&["click", "1", "2", "--text", "x"]);
        assert!(target(&["click", "1", "2", "--nth", "2"]).is_err());
    }

    #[test]
    fn wait_conditions() {
        let condition = |args: &[&str]| match parse(args).command {
            Commands::Wait(w) => w.condition(),
            other => panic!("{other:?}"),
        };
        let c = condition(&["wait", "--change"]);
        assert!(c.change && c.change_from.is_none());
        let c = condition(&["wait", "--change", "0123456789abcdef", "-t", "5"]);
        assert_eq!(c.change_from.as_deref(), Some("0123456789abcdef"));
        let c = condition(&["wait", "-r", "a+", "--gone", "--stable", "10"]);
        assert_eq!(c.regex.as_deref(), Some("a+"));
        assert!(c.gone);
        assert_eq!(c.stable_ms, Some(10));
        assert!(condition(&["wait", "--exit"]).exit);
        assert_eq!(condition(&["wait", "P> "]).text.as_deref(), Some("P> "));
    }

    #[test]
    fn examples_command_is_gone() {
        assert_eq!(
            parse_err(&["examples"]).kind(),
            ErrorKind::InvalidSubcommand
        );
    }
}
