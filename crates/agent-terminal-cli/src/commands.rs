//! Client side of every command: build the daemon request, and turn the
//! response (or a local computation) into an [`output::Success`].

use std::ffi::OsString;
use std::io::IsTerminal;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agent_terminal_core::diff::{diff_screens, ScreenDiff};
use agent_terminal_core::error::{ApiError, ErrorCode};
use agent_terminal_core::protocol::{
    Command, Observe, ObserveReply, Request, ResponseData, SendPayload, SessionInfo,
    SessionStatusKind, SnapshotFormat, SnapshotReply,
};
use agent_terminal_core::snapshot::ScreenSnapshot;
use chrono::{DateTime, Utc};
use clap::CommandFactory;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::args::{Cli, Commands, DiffArgs, DiffFormat, ObserveArgs, SnapshotArgs};
use crate::daemon::caller;
use crate::daemon::client::DaemonClient;
use crate::daemon::paths::RuntimePaths;
use crate::output::{to_json, OutputMode, Success};
use crate::skill;

/// Snapshots kept per session in the default `--save` directory.
pub const SAVED_SNAPSHOTS_KEPT: usize = 50;

/// Run a client command (everything except `daemon` and `batch`).
pub fn execute(cli: &Cli, paths: &RuntimePaths, mode: OutputMode) -> Result<Success, ApiError> {
    match &cli.command {
        Commands::Completions(args) => {
            let mut script = Vec::new();
            clap_complete::generate(
                args.shell,
                &mut completion_command(),
                "agent-terminal",
                &mut script,
            );
            let script = String::from_utf8_lossy(&script).into_owned();
            Ok(Success::with_stdout(json!({ "script": script }), script))
        }
        Commands::Skill(args) => skill::run(args),
        Commands::Daemon(_) | Commands::Batch(_) => {
            Err(ApiError::internal("not a single client command"))
        }
        _ => block_on(run_step(cli, &mut Connection::new(paths), mode))?,
    }
}

/// The CLI without hidden subcommands (some completion generators ignore
/// `hide`).
pub fn completion_command() -> clap::Command {
    let full = Cli::command();
    clap::Command::new("agent-terminal")
        .version(env!("CARGO_PKG_VERSION"))
        .about(full.get_about().cloned().unwrap_or_default())
        .args(full.get_arguments().cloned())
        .subcommands(full.get_subcommands().filter(|s| !s.is_hide_set()).cloned())
}

/// The daemon connection commands run against: opened on first use and
/// shared by every step of a `batch`.
pub struct Connection<'a> {
    paths: &'a RuntimePaths,
    client: Option<DaemonClient>,
}

impl<'a> Connection<'a> {
    pub fn new(paths: &'a RuntimePaths) -> Self {
        Self {
            paths,
            client: None,
        }
    }

    async fn client(&mut self) -> Result<&mut DaemonClient, ApiError> {
        if self.client.is_none() {
            self.client = Some(DaemonClient::connect(self.paths).await?);
        }
        Ok(self.client.as_mut().expect("connected above"))
    }

    /// Send `command`; a lost or desynchronised connection (see
    /// [`DaemonClient::is_poisoned`]) is dropped so the next command
    /// reconnects.
    async fn request(&mut self, command: Command) -> Result<ResponseData, ApiError> {
        let client = self.client().await?;
        let result = request(client, command).await;
        if client.is_poisoned() {
            self.client = None;
        }
        result
    }
}

fn io_error(e: std::io::Error) -> ApiError {
    ApiError::invalid_input(format!("Cannot resolve the current directory: {e}"))
}

/// Make a path-valued option absolute against the caller's cwd.
fn absolute(path: &str) -> Result<String, ApiError> {
    caller::absolutize(path).map_err(io_error)
}

/// Run `future` on a fresh single-threaded runtime.
pub fn block_on<F: std::future::Future<Output = T>, T>(future: F) -> Result<T, ApiError> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ApiError::internal(format!("Failed to start async runtime: {e}")))?
        .block_on(future))
}

async fn request(client: &mut DaemonClient, command: Command) -> Result<ResponseData, ApiError> {
    let response = client
        .request(Request::new(Uuid::new_v4().to_string(), command))
        .await?;
    if let Some(error) = response.error {
        return Err(error);
    }
    response
        .data
        .ok_or_else(|| ApiError::internal("Daemon returned an empty response"))
}

/// Run one daemon-side (or offline `diff`) command against `conn`.
pub async fn run_step(
    cli: &Cli,
    conn: &mut Connection<'_>,
    mode: OutputMode,
) -> Result<Success, ApiError> {
    let session = cli.session.clone();

    if let Commands::Diff(DiffArgs {
        before: Some(before),
        after: Some(after),
        format,
        ..
    }) = &cli.command
    {
        let before_path = absolute(before)?;
        let after_path = absolute(after)?;
        let diff = diff_screens(
            &load_snapshot_file(Path::new(&before_path))?,
            &load_snapshot_file(Path::new(&after_path))?,
            before_path,
        );
        return Ok(diff_success(&diff, *format, mode));
    }

    if let Commands::Stop = cli.command {
        // `stop` never starts a daemon and works across protocol versions.
        let client = match conn.client.take() {
            Some(client) => Some(client),
            None => DaemonClient::connect_existing(conn.paths).await,
        };
        let Some(mut client) = client else {
            return Ok(Success::quiet(json!({"stopped": false})));
        };
        request(&mut client, Command::Shutdown).await?;
        drop(client);
        wait_for_socket_removal(conn.paths).await;
        return Ok(Success::quiet(json!({"stopped": true})));
    }

    let command = match &cli.command {
        Commands::Spawn(args) => Command::Spawn {
            command: args.command.clone(),
            session_name: args.name.clone(),
            cwd: Some(match &args.cwd {
                Some(dir) => absolute(dir)?,
                None => caller::current_dir().map_err(io_error)?,
            }),
            env: caller::caller_env(args.clean_env, &args.env),
            term: args.term.term_value().to_string(),
            colorterm: args.term.colorterm_value().map(String::from),
            cols: Some(args.size.0),
            rows: Some(args.size.1),
        },
        Commands::Ls => Command::ListSessions,
        Commands::Close(args) => Command::Close {
            session: args.name.clone().or(session),
        },
        Commands::Send(args) => send_command(
            session,
            SendPayload::Notation {
                text: args.input.concat(),
            },
            args.delay,
            &args.observe,
            mode,
        )?,
        Commands::Type(args) => send_command(
            session,
            SendPayload::Text {
                text: args.text.join(" "),
                paste: args.paste,
            },
            0,
            &args.observe,
            mode,
        )?,
        Commands::Press(args) => send_command(
            session,
            SendPayload::Keys {
                keys: args.keys.clone(),
                repeat: args.repeat,
            },
            args.delay,
            &args.observe,
            mode,
        )?,
        Commands::Click(args) => Command::Click {
            session,
            target: args.target().map_err(|e| {
                ApiError::invalid_input_with_suggestion(
                    e,
                    "e.g. 'click 5 10', 'click @e3' or 'click --text OK'",
                )
            })?,
            button: args.button,
            double: args.double,
            observe: observe(&args.observe, mode)?,
        },
        Commands::Scroll(args) => Command::Scroll {
            session,
            direction: args.direction,
            amount: args.amount,
            observe: observe(&args.observe, mode)?,
        },
        Commands::Resize(args) => {
            let (cols, rows) = args
                .dimensions()
                .map_err(|e| ApiError::invalid_input_with_suggestion(e, "e.g. 'resize 120x40'"))?;
            Command::Resize {
                cols,
                rows,
                session,
                observe: observe(&args.observe, mode)?,
            }
        }
        Commands::Wait(args) => {
            let condition = args.condition();
            condition.validate()?;
            Command::Wait {
                session,
                condition,
                timeout_ms: Some(args.timeout),
                snapshot: args.snapshot.then_some(observe_snapshot_format(mode)),
            }
        }
        Commands::Snapshot(args) => snapshot_command(args, session, mode),
        Commands::Diff(args) => Command::Diff {
            session,
            // Only a plain `diff` moves the live baseline.
            update_baseline: args.against.is_none(),
        },
        Commands::Stop
        | Commands::Daemon(_)
        | Commands::Completions(_)
        | Commands::Batch(_)
        | Commands::Skill(_) => {
            return Err(ApiError::invalid_input(format!(
                "'{}' is not a daemon command",
                command_name(&cli.command)
            )))
        }
    };

    // Load the comparison file before touching the daemon (and the baseline).
    let against = match &cli.command {
        Commands::Diff(DiffArgs {
            against: Some(file),
            ..
        }) => {
            let path = absolute(file)?;
            Some((load_snapshot_file(Path::new(&path))?, path))
        }
        _ => None,
    };

    let data = conn.request(command).await?;

    match (&cli.command, data) {
        (Commands::Spawn(_), ResponseData::SessionCreated { session_id, name }) => {
            Ok(Success::with_stdout(
                json!({"session": name, "id": session_id}),
                format!("{name}\n"),
            ))
        }
        (Commands::Ls, ResponseData::Sessions { mut sessions }) => {
            sessions.sort_by(|a, b| a.created_at.cmp(&b.created_at));
            let table = sessions_table(&sessions, Utc::now());
            Ok(Success::with_stdout(json!({"sessions": sessions}), table))
        }
        (Commands::Snapshot(args), ResponseData::Snapshot(reply)) => {
            snapshot_success(args, reply, mode)
        }
        (Commands::Diff(args), ResponseData::DiffBase { before, after }) => {
            let diff = match (against, before) {
                (Some((file, path)), _) => diff_screens(&file, &after, path),
                (None, Some(before)) => diff_screens(&before, &after, "last"),
                (None, None) => ScreenDiff::no_baseline(&after),
            };
            Ok(diff_success(&diff, args.format, mode))
        }
        (_, ResponseData::Observed(reply)) => observed_success(reply),
        (_, ResponseData::Ok { message }) => Ok(Success::quiet(json!({"message": message}))),
        (_, other) => Err(ApiError::internal(format!(
            "Unexpected daemon response: {}",
            to_json(&other, false)
        ))),
    }
}

/// The subcommand's name as typed (`batch`, `skill`, …).
pub fn command_name(command: &Commands) -> &'static str {
    match command {
        Commands::Spawn(_) => "spawn",
        Commands::Ls => "ls",
        Commands::Close(_) => "close",
        Commands::Stop => "stop",
        Commands::Daemon(_) => "daemon",
        Commands::Send(_) => "send",
        Commands::Type(_) => "type",
        Commands::Press(_) => "press",
        Commands::Click(_) => "click",
        Commands::Scroll(_) => "scroll",
        Commands::Resize(_) => "resize",
        Commands::Wait(_) => "wait",
        Commands::Snapshot(_) => "snapshot",
        Commands::Diff(_) => "diff",
        Commands::Batch(_) => "batch",
        Commands::Skill(_) => "skill",
        Commands::Completions(_) => "completions",
    }
}

/// `--snapshot` on input commands and `wait`: text, or JSON with `--json`.
fn observe_snapshot_format(mode: OutputMode) -> SnapshotFormat {
    if mode.json {
        SnapshotFormat::Json
    } else {
        SnapshotFormat::Text
    }
}

fn observe(args: &ObserveArgs, mode: OutputMode) -> Result<Observe, ApiError> {
    let observe = args.to_observe(mode.json);
    observe.validate()?;
    Ok(observe)
}

/// `send` / `type` / `press`: unknown keys and bad limits fail here, before
/// a daemon is contacted.
fn send_command(
    session: Option<String>,
    payload: SendPayload,
    delay_ms: u32,
    args: &ObserveArgs,
    mode: OutputMode,
) -> Result<Command, ApiError> {
    payload.check(delay_ms)?;
    Ok(Command::Send {
        session,
        payload,
        delay_ms,
        observe: observe(args, mode)?,
    })
}

/// Input commands and `wait`: quiet unless `--snapshot`; JSON data
/// `{matched?, elapsed_ms, hash, exit_code?, signal?, snapshot?}`.
pub fn observed_success(reply: ObserveReply) -> Result<Success, ApiError> {
    let mut data = serde_json::Map::new();
    if let Some(matched) = reply.matched {
        data.insert("matched".into(), Value::String(matched));
    }
    data.insert("elapsed_ms".into(), json!(reply.elapsed_ms));
    data.insert("hash".into(), Value::String(reply.hash));
    if reply.exit_code.is_some() || reply.signal.is_some() {
        data.insert("exit_code".into(), json!(reply.exit_code));
    }
    if let Some(signal) = reply.signal {
        data.insert("signal".into(), Value::String(signal));
    }
    let mut stdout = String::new();
    if let Some(snapshot) = reply.snapshot {
        if let Some(content) = snapshot.content {
            stdout = content;
        }
        if let Some(json_snapshot) = snapshot.snapshot {
            let value = serde_json::to_value(&json_snapshot)
                .map_err(|e| ApiError::internal(format!("Cannot encode snapshot: {e}")))?;
            data.insert("snapshot".into(), value);
        }
    }
    Ok(Success::with_stdout(Value::Object(data), stdout))
}

/// `snapshot` default format: json with `--json`, ansi on a TTY, else text.
fn snapshot_format(args: &SnapshotArgs, mode: OutputMode) -> SnapshotFormat {
    args.format.unwrap_or(if mode.json {
        SnapshotFormat::Json
    } else if std::io::stdout().is_terminal() {
        SnapshotFormat::Ansi
    } else {
        SnapshotFormat::Text
    })
}

fn snapshot_command(args: &SnapshotArgs, session: Option<String>, mode: OutputMode) -> Command {
    Command::Snapshot {
        session,
        format: snapshot_format(args, mode),
        render_features: args.render_features(),
        elements: args.elements,
        rows: args.rows,
        line_numbers: args.line_numbers,
        header: !args.no_header,
        full: args.save.is_some(),
    }
}

fn snapshot_success(
    args: &SnapshotArgs,
    reply: SnapshotReply,
    mode: OutputMode,
) -> Result<Success, ApiError> {
    let saved = match (&args.save, &reply.full) {
        (Some(target), Some(full)) => Some(save_snapshot(target, full, Utc::now())?),
        _ => None,
    };

    let (mut data, stdout) = match (reply.content, reply.snapshot) {
        (_, Some(snapshot)) => {
            let value = serde_json::to_value(&snapshot)
                .map_err(|e| ApiError::internal(format!("Cannot encode snapshot: {e}")))?;
            let text = format!("{}\n", to_json(&snapshot, mode.pretty));
            (value, text)
        }
        (Some(content), None) => (json!({"format": reply.format, "content": content}), content),
        (None, None) => return Err(ApiError::internal("Daemon returned an empty snapshot")),
    };

    let mut stderr = String::new();
    if let Some(path) = saved {
        let path = path.display().to_string();
        stderr = format!("{path}\n");
        if let Value::Object(map) = &mut data {
            map.insert("saved".to_string(), Value::String(path));
        }
    }
    Ok(Success {
        data,
        stdout,
        stderr,
    })
}

fn diff_success(diff: &ScreenDiff, format: DiffFormat, mode: OutputMode) -> Success {
    let data = serde_json::to_value(diff).unwrap_or(Value::Null);
    let stdout = match format {
        DiffFormat::Text => diff.render_text(),
        DiffFormat::Json => format!("{}\n", to_json(diff, mode.pretty)),
    };
    Success::with_stdout(data, stdout)
}

/// Read a saved JSON snapshot (a bare snapshot, or a `--json` envelope
/// around one).
pub fn load_snapshot_file(path: &Path) -> Result<ScreenSnapshot, ApiError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            ApiError::not_found(
                format!("Snapshot file '{}' not found", path.display()),
                "Save one with 'agent-terminal snapshot --save=PATH'",
            )
        } else {
            ApiError::invalid_input(format!("Cannot read '{}': {e}", path.display()))
        }
    })?;
    let mut value: Value = serde_json::from_str(&text).map_err(|e| {
        ApiError::invalid_input_with_suggestion(
            format!("'{}' is not JSON: {e}", path.display()),
            "Pass a file written by 'snapshot --save' or 'snapshot --format json'",
        )
    })?;
    if value.get("ok").is_some() {
        value = value["data"].take();
    }
    serde_json::from_value(value).map_err(|e| {
        ApiError::invalid_input_with_suggestion(
            format!("'{}' is not a schema-1 snapshot: {e}", path.display()),
            "Pass a file written by 'snapshot --save' or 'snapshot --format json'",
        )
    })
}

/// Default `--save` directory for a session:
/// `$XDG_STATE_HOME/agent-terminal/snapshots/{session}` (fallback
/// `~/.local/state/…`).
pub fn default_save_dir(
    state_home: Option<OsString>,
    home: Option<OsString>,
    session: &str,
) -> Result<PathBuf, ApiError> {
    let base = state_home
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            home.map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|h| h.join(".local").join("state"))
        })
        .ok_or_else(|| {
            ApiError::invalid_input_with_suggestion(
                "Cannot find a directory for saved snapshots (XDG_STATE_HOME and HOME unset)",
                "Pass a path: --save=PATH",
            )
        })?;
    Ok(base.join("agent-terminal").join("snapshots").join(session))
}

/// Write `snapshot` for `--save` (`target` empty = default location) and
/// return the path. Files are 0600; the default directory keeps the newest
/// [`SAVED_SNAPSHOTS_KEPT`].
pub fn save_snapshot(
    target: &str,
    snapshot: &ScreenSnapshot,
    now: DateTime<Utc>,
) -> Result<PathBuf, ApiError> {
    let fail = |path: &Path, e: std::io::Error| {
        ApiError::invalid_input_with_suggestion(
            format!("Cannot save snapshot to '{}': {e}", path.display()),
            "Pass a writable path: --save=PATH",
        )
    };
    let (path, prune_dir) = if target.is_empty() {
        let dir = default_save_dir(
            std::env::var_os("XDG_STATE_HOME"),
            std::env::var_os("HOME"),
            &snapshot.session,
        )?;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| fail(&dir, e))?;
        let name = format!("{}.json", now.format("%Y%m%dT%H%M%S%.9fZ"));
        (dir.join(name), Some(dir))
    } else {
        (PathBuf::from(absolute(target)?), None)
    };

    let body = format!("{}\n", to_json(snapshot, true));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| fail(&path, e))?;
    // An existing file keeps its mode on open; saved screens are private.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(|e| fail(&path, e))?;
    std::io::Write::write_all(&mut file, body.as_bytes()).map_err(|e| fail(&path, e))?;

    if let Some(dir) = prune_dir {
        prune_saved(&dir, SAVED_SNAPSHOTS_KEPT);
    }
    Ok(path)
}

/// Keep the `keep` newest `*.json` files in `dir` (names sort by time).
pub fn prune_saved(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
        .collect();
    files.sort();
    let excess = files.len().saturating_sub(keep);
    for old in &files[..excess] {
        let _ = std::fs::remove_file(old);
    }
}

/// `ls` text: `NAME STATUS PID SIZE AGE COMMAND` table.
pub fn sessions_table(sessions: &[SessionInfo], now: DateTime<Utc>) -> String {
    let mut rows = vec![[
        "NAME".to_string(),
        "STATUS".to_string(),
        "PID".to_string(),
        "SIZE".to_string(),
        "AGE".to_string(),
        "COMMAND".to_string(),
    ]];
    for s in sessions {
        let status = match s.status {
            SessionStatusKind::Running => "running".to_string(),
            SessionStatusKind::Exited => match (&s.signal, s.exit_code) {
                (Some(signal), _) => format!("exited({signal})"),
                (None, Some(code)) => format!("exited({code})"),
                (None, None) => "exited".to_string(),
            },
        };
        let age = DateTime::parse_from_rfc3339(&s.created_at)
            .map(|t| format_age(now.signed_duration_since(t.with_timezone(&Utc))))
            .unwrap_or_else(|_| "-".to_string());
        rows.push([
            s.name.clone().unwrap_or_else(|| s.id.clone()),
            status,
            s.pid.map_or_else(|| "-".to_string(), |p| p.to_string()),
            format!("{}x{}", s.cols, s.rows),
            age,
            shell_join(&s.command),
        ]);
    }
    let widths: Vec<usize> = (0..5)
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    let mut out = String::new();
    for row in &rows {
        for (c, cell) in row.iter().enumerate() {
            if c < 5 {
                out.push_str(&format!("{cell:<width$}  ", width = widths[c]));
            } else {
                out.push_str(cell);
            }
        }
        out.push('\n');
    }
    out
}

/// Compact age: `42s`, `5m`, `3h`, `2d`.
pub fn format_age(age: chrono::Duration) -> String {
    let secs = age.num_seconds().max(0);
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86_400),
    }
}

/// After `stop`, wait (briefly) until the daemon has removed its socket so a
/// following command does not race the dying daemon.
async fn wait_for_socket_removal(paths: &RuntimePaths) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while paths.socket.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// How a global option, or an option of `subcommand`, is used per clap's
/// own definition: `Some(true)` takes a value, `Some(false)` is a flag,
/// `None` is unknown. `name` is `--long` or `-s` (without any `=value`).
pub fn option_takes_value(name: &str, subcommand: Option<&str>) -> Option<bool> {
    let cli = Cli::command();
    let scoped: Vec<clap::Arg> = subcommand
        .and_then(|sub| cli.find_subcommand(sub))
        .map(|sub| sub.get_arguments().cloned().collect())
        .unwrap_or_default();
    let found = cli
        .get_arguments()
        .chain(scoped.iter())
        .find(|arg| match name.strip_prefix("--") {
            Some(long) => arg.get_long() == Some(long),
            None => {
                let mut chars = name.strip_prefix('-').unwrap_or("").chars();
                matches!((chars.next(), chars.next()), (Some(c), None) if arg.get_short() == Some(c))
            }
        })
        .map(|arg| arg.get_action().takes_values());
    found
}

/// If `argv` is a `spawn` whose command was not preceded by `--`, the
/// `INVALID_INPUT` error to show instead of clap's, with the corrected
/// command line as the hint.
///
/// Only when every option before the first positional is a known option: a
/// mistyped option (`spawn --nmae x bash`) is left to clap's own error.
pub fn spawn_missing_separator(argv: &[String]) -> Option<ApiError> {
    let mut i = 1;
    let mut in_spawn = false;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            return None;
        }
        if arg.starts_with('-') {
            let (name, inline_value) = match arg.split_once('=') {
                Some((name, _)) => (name, true),
                None => (arg, false),
            };
            i += match option_takes_value(name, in_spawn.then_some("spawn")) {
                Some(true) if inline_value => 1,
                Some(true) => 2,
                Some(false) if !inline_value => 1,
                _ => return None,
            };
            continue;
        }
        if !in_spawn {
            if arg != "spawn" {
                return None;
            }
            in_spawn = true;
            i += 1;
            continue;
        }
        // First positional after `spawn`: the command.
        let mut fixed: Vec<String> = argv[1..i].to_vec();
        fixed.push("--".to_string());
        fixed.extend_from_slice(&argv[i..]);
        return Some(ApiError::invalid_input_with_suggestion(
            "spawn needs '--' before the command",
            format!("agent-terminal {}", shell_join(&fixed)),
        ));
    }
    None
}

/// Join arguments into a shell command line, quoting only when needed.
pub fn shell_join<S: AsRef<str>>(args: &[S]) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_-./=:@%+,".contains(c);
    args.iter()
        .map(|a| {
            let a = a.as_ref();
            if !a.is_empty() && a.chars().all(safe) {
                a.to_string()
            } else {
                shell_words::quote(a).into_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Error for any other usage error, in JSON mode.
pub fn usage_error(error: &clap::Error) -> ApiError {
    let rendered = error.render().to_string();
    let message = rendered
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("invalid usage")
        .trim_start_matches("error: ")
        .to_string();
    ApiError::new(
        ErrorCode::InvalidInput,
        message,
        Some("Run 'agent-terminal --help' for usage".to_string()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::snapshot::{CursorState, RowEntry, TerminalSize, SNAPSHOT_SCHEMA};

    fn argv(args: &[&str]) -> Vec<String> {
        std::iter::once("agent-terminal")
            .chain(args.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn completions_omit_hidden_commands() {
        for shell in [
            clap_complete::Shell::Bash,
            clap_complete::Shell::Zsh,
            clap_complete::Shell::Fish,
        ] {
            let mut script = Vec::new();
            clap_complete::generate(
                shell,
                &mut completion_command(),
                "agent-terminal",
                &mut script,
            );
            let script = String::from_utf8(script).unwrap();
            for visible in ["spawn", "send", "batch", "skill", "instance"] {
                assert!(script.contains(visible), "{shell}: {visible}");
            }
            for hidden in ["foreground", "list-sessions", "wait-for", "examples"] {
                let words = script.split(|c: char| !(c.is_alphanumeric() || c == '-'));
                assert!(
                    !words.into_iter().any(|w| w == hidden),
                    "{shell} completions mention {hidden}"
                );
            }
            // "daemon" appears in help text; the subcommand must not.
            for pattern in [
                "(daemon)",
                ",daemon)",
                "-a \"daemon\"",
                "subcommand daemon",
                " daemon send",
            ] {
                assert!(!script.contains(pattern), "{shell}: {pattern}");
            }
        }
    }

    #[test]
    fn spawn_without_separator_suggests_the_fixed_command() {
        let err =
            spawn_missing_separator(&argv(&["spawn", "--name", "x", "bash", "-c", "echo hi"]))
                .expect("detected");
        assert_eq!(err.code, ErrorCode::InvalidInput);
        assert_eq!(
            err.suggestion.as_deref(),
            Some("agent-terminal spawn --name x -- bash -c 'echo hi'")
        );
        let err = spawn_missing_separator(&argv(&["-s", "a", "--json", "spawn", "vim"])).unwrap();
        assert_eq!(
            err.suggestion.as_deref(),
            Some("agent-terminal -s a --json spawn -- vim")
        );
        let err = spawn_missing_separator(&argv(&["spawn", "--size=10x10", "--clean-env", "htop"]))
            .unwrap();
        assert_eq!(
            err.suggestion.as_deref(),
            Some("agent-terminal spawn --size=10x10 --clean-env -- htop")
        );
    }

    #[test]
    fn spawn_with_separator_or_other_commands_are_left_to_clap() {
        assert!(spawn_missing_separator(&argv(&["spawn", "--", "bash"])).is_none());
        assert!(spawn_missing_separator(&argv(&["spawn", "--name", "x"])).is_none());
        assert!(spawn_missing_separator(&argv(&["type", "spawn"])).is_none());
        assert!(spawn_missing_separator(&argv(&["-s", "spawn", "ls"])).is_none());
        // A mistyped option is not a missing `--`.
        assert!(spawn_missing_separator(&argv(&["spawn", "--nmae", "x", "bash"])).is_none());
        assert!(spawn_missing_separator(&argv(&["--jsn", "spawn", "bash"])).is_none());
        assert!(spawn_missing_separator(&argv(&["spawn", "--clean-env=1", "bash"])).is_none());
    }

    fn info(name: &str, status: SessionStatusKind, code: Option<i32>) -> SessionInfo {
        SessionInfo {
            id: format!("id-{name}"),
            name: Some(name.into()),
            command: vec!["bash".into(), "-c".into(), "echo hi".into()],
            created_at: "2026-01-01T00:00:00+00:00".into(),
            status,
            exit_code: code,
            signal: None,
            exited_at: None,
            pid: Some(42),
            cols: 80,
            rows: 24,
        }
    }

    #[test]
    fn ls_table_layout() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:05:00+00:00")
            .unwrap()
            .with_timezone(&Utc);
        let table = sessions_table(
            &[
                info("default", SessionStatusKind::Running, None),
                info("s1", SessionStatusKind::Exited, Some(0)),
            ],
            now,
        );
        assert_eq!(
            table,
            "NAME     STATUS     PID  SIZE   AGE  COMMAND\n\
             default  running    42   80x24  5m   bash -c 'echo hi'\n\
             s1       exited(0)  42   80x24  5m   bash -c 'echo hi'\n"
        );
    }

    #[test]
    fn ages() {
        let d = chrono::Duration::seconds;
        assert_eq!(format_age(d(5)), "5s");
        assert_eq!(format_age(d(125)), "2m");
        assert_eq!(format_age(d(7200)), "2h");
        assert_eq!(format_age(d(3 * 86_400)), "3d");
        assert_eq!(format_age(d(-3)), "0s");
    }

    #[test]
    fn default_save_dir_prefers_xdg_state_home() {
        let dir = default_save_dir(Some("/x/state".into()), Some("/home/u".into()), "sh").unwrap();
        assert_eq!(dir, PathBuf::from("/x/state/agent-terminal/snapshots/sh"));
        let dir = default_save_dir(None, Some("/home/u".into()), "sh").unwrap();
        assert_eq!(
            dir,
            PathBuf::from("/home/u/.local/state/agent-terminal/snapshots/sh")
        );
        let dir = default_save_dir(Some("rel".into()), Some("/home/u".into()), "sh").unwrap();
        assert!(dir.starts_with("/home/u"));
        assert!(default_save_dir(None, None, "sh").is_err());
    }

    fn sample() -> ScreenSnapshot {
        ScreenSnapshot {
            schema: SNAPSHOT_SCHEMA,
            session: "sh".into(),
            snapshot_id: 1,
            size: TerminalSize { cols: 10, rows: 2 },
            term: "xterm".into(),
            status: "running".into(),
            exit_code: None,
            signal: None,
            cursor: CursorState {
                row: 0,
                col: 0,
                visible: true,
            },
            hash: "0000000000000001".into(),
            rows: vec![RowEntry {
                r: 0,
                t: "hi".into(),
                spans: vec![],
            }],
            elements: None,
        }
    }

    #[test]
    fn save_to_explicit_path_is_0600_and_loadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        std::fs::write(&path, "old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let saved = save_snapshot(path.to_str().unwrap(), &sample(), Utc::now()).unwrap();
        assert_eq!(saved, path);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(load_snapshot_file(&path).unwrap(), sample());
    }

    #[test]
    fn load_accepts_envelopes_and_reports_bad_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("env.json");
        let envelope = json!({"ok": true, "data": sample()});
        std::fs::write(&path, envelope.to_string()).unwrap();
        assert_eq!(load_snapshot_file(&path).unwrap(), sample());

        let missing = load_snapshot_file(&dir.path().join("nope.json")).unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(
            load_snapshot_file(&path).unwrap_err().code,
            ErrorCode::InvalidInput
        );
    }

    #[test]
    fn prune_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("2026010{i}.json")), "{}").unwrap();
        }
        std::fs::write(dir.path().join("keep.txt"), "").unwrap();
        prune_saved(dir.path(), 2);
        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["20260103.json", "20260104.json", "keep.txt"]);
    }
}
