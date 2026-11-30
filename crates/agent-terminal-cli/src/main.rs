//! agent-terminal CLI and daemon entry point.

mod args;
mod daemon;

use std::io::{self, Write};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::format::RenderFeatures;
use agent_terminal_core::protocol::{
    Command, Request, ResponseData, ScrollDirection, SnapshotFormat,
};
use clap::{CommandFactory, Parser};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

use crate::args::{Cli, Commands, DiffCommands};
use crate::daemon::caller;
use crate::daemon::client::DaemonClient;
use crate::daemon::paths::{self, RuntimePaths};
use crate::daemon::server::{acquire_lock, AlreadyRunning, DaemonServer};

/// Daemon log files larger than this are truncated at daemon start.
const MAX_LOG_SIZE: u64 = 1024 * 1024;

fn main() {
    let cli = Cli::parse();

    let instance = match paths::resolve_instance(cli.instance.as_deref()) {
        Ok(instance) => instance,
        Err(e) => {
            eprintln!("Error: {}", e);
            std::process::exit(2);
        }
    };
    let paths = RuntimePaths::for_instance(&instance);

    // Daemon command runs the server, all other commands are clients
    if let Commands::Daemon(args) = &cli.command {
        std::process::exit(run_daemon(&paths, args.foreground));
    }

    init_logging(LogTarget::Stderr, "warn");
    if let Err(e) = run_client_command(cli, &paths) {
        eprintln!("Error: {}", e);
        std::process::exit(1);
    }
}

enum LogTarget {
    Stderr,
    File(std::fs::File),
}

/// Install the tracing subscriber. The filter comes from
/// `AGENT_TERMINAL_LOG`, then `RUST_LOG`, then `default`.
/// stdout is never used: it carries only command results.
fn init_logging(target: LogTarget, default: &str) {
    let filter = ["AGENT_TERMINAL_LOG", "RUST_LOG"]
        .iter()
        .find_map(|var| {
            std::env::var(var)
                .ok()
                .filter(|v| !v.is_empty())
                .and_then(|v| EnvFilter::try_new(v).ok())
        })
        .unwrap_or_else(|| EnvFilter::new(default));
    let builder = tracing_subscriber::fmt().with_env_filter(filter);
    let _ = match target {
        LogTarget::Stderr => builder.with_writer(io::stderr).try_init(),
        LogTarget::File(file) => builder
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .try_init(),
    };
}

/// Open `{instance}.log` for appending, truncating it first if it is large.
fn open_daemon_log(paths: &RuntimePaths) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let too_big = std::fs::metadata(&paths.log)
        .map(|m| m.len() > MAX_LOG_SIZE)
        .unwrap_or(false);
    let mut options = std::fs::OpenOptions::new();
    options
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    if too_big {
        options.write(true).truncate(true);
    } else {
        options.append(true);
    }
    options.open(&paths.log)
}

/// Convert CLI args to a protocol Command.
///
/// Returns None for commands that don't require daemon communication.
///
/// Path-valued options are made absolute against the caller's cwd, and
/// `spawn` carries the caller's environment.
fn cli_to_command(cli: &Cli) -> anyhow::Result<Option<Command>> {
    let abs = |p: &Option<String>| -> anyhow::Result<Option<String>> {
        p.as_deref()
            .map(caller::absolutize)
            .transpose()
            .map_err(Into::into)
    };
    let cmd = match &cli.command {
        Commands::Spawn(args) => Some(Command::Spawn {
            command: args.command.clone(),
            session_name: args.name.clone(),
            cwd: Some(match &args.cwd {
                Some(dir) => caller::absolutize(dir)?,
                None => caller::current_dir()?,
            }),
            env: caller::caller_env(args.clean_env, &args.env),
            workspace: abs(&args.workspace)?,
            term: args.xterm.term_value().to_string(),
            colorterm: args.xterm.colorterm_value().map(String::from),
            cols: args.geometry.map(|(c, _)| c),
            rows: args.geometry.map(|(_, r)| r),
        }),
        Commands::Kill(args) => Some(Command::Kill {
            session: args.session.clone(),
        }),
        Commands::Snapshot(args) => {
            let render_features =
                RenderFeatures::parse(&args.render).map_err(|e| anyhow::anyhow!("{e}"))?;
            Some(Command::Snapshot {
                session: args.session.clone(),
                workspace: abs(&args.workspace)?,
                format: Some(match args.format {
                    crate::args::SnapshotFormat::Ansi => SnapshotFormat::Ansi,
                    crate::args::SnapshotFormat::Json => SnapshotFormat::Json,
                }),
                await_change: args.await_change,
                settle_ms: args.settle,
                timeout_ms: args.timeout,
                render_features,
            })
        }
        Commands::Diff(args) => match &args.command {
            DiffCommands::Snapshot(diff) => Some(Command::DiffSnapshot {
                session: diff.session.clone(),
                workspace: abs(&diff.workspace)?,
                baseline: abs(&diff.baseline)?,
                before: abs(&diff.before)?,
                after: abs(&diff.after)?,
            }),
        },
        Commands::Type(args) => Some(Command::Type {
            text: args.text.clone(),
            session: args.session.clone(),
        }),
        Commands::Key(args) => Some(Command::Key {
            key: args.key.clone(),
            delay_ms: args.delay,
            session: args.session.clone(),
        }),
        Commands::Click(args) => Some(Command::Click {
            row: args.row,
            col: args.col,
            session: args.session.clone(),
        }),
        Commands::Scroll(args) => Some(Command::Scroll {
            direction: match args.direction {
                crate::args::ScrollDirection::Up => ScrollDirection::Up,
                crate::args::ScrollDirection::Down => ScrollDirection::Down,
            },
            amount: args.amount,
            session: args.session.clone(),
        }),
        Commands::ListSessions => Some(Command::ListSessions),
        Commands::Resize(args) => Some(Command::Resize {
            cols: args.cols,
            rows: args.rows,
            session: args.session.clone(),
        }),
        Commands::WaitFor(args) => Some(Command::WaitFor {
            pattern: args.pattern.clone(),
            timeout_ms: Some(args.timeout),
            regex: Some(args.regex),
            session: args.session.clone(),
        }),
        Commands::Daemon(_) => unreachable!("Daemon command handled separately"),
        Commands::Examples => None,
        Commands::Completions(_) => None,
        Commands::Stop => Some(Command::Shutdown),
    };
    Ok(cmd)
}

/// Run a client command by connecting to the daemon.
fn run_client_command(cli: Cli, paths: &RuntimePaths) -> anyhow::Result<()> {
    // Handle commands that don't need daemon communication
    let Some(command) = cli_to_command(&cli)? else {
        if let Commands::Examples = cli.command {
            println!("{}", crate::args::EXAMPLES_TEXT);
        }
        if let Commands::Completions(args) = cli.command {
            clap_complete::generate(
                args.shell,
                &mut Cli::command(),
                "agent-terminal",
                &mut std::io::stdout(),
            );
        }
        return Ok(());
    };

    let runtime = tokio::runtime::Runtime::new()?;

    runtime.block_on(async {
        let is_stop = matches!(command, Command::Shutdown);
        let mut client = if is_stop {
            // `stop` never starts a daemon and works across protocol versions.
            match DaemonClient::connect_existing(paths).await {
                Some(client) => client,
                None => return Ok(()),
            }
        } else {
            DaemonClient::connect(paths).await?
        };

        let request = Request::new(Uuid::new_v4().to_string(), command);
        let response = client.request(request).await?;

        if response.success {
            if is_stop {
                wait_for_socket_removal(paths).await;
            }
            if let Some(data) = response.data {
                match data {
                    ResponseData::Snapshot {
                        format: SnapshotFormat::Ansi,
                        content,
                    } => {
                        // ANSI output: print directly so escape codes render in terminal
                        print!("{}", content);
                        io::stdout().flush()?;
                    }
                    _ => println!("{}", serde_json::to_string_pretty(&data)?),
                }
            }
        } else if let Some(err) = response.error {
            return Err(anyhow::Error::new(err));
        } else {
            return Err(ApiError::internal("Daemon returned an empty error").into());
        }

        Ok(())
    })
}

/// After `stop`, wait (briefly) until the daemon has removed its socket so a
/// following command does not race the dying daemon.
async fn wait_for_socket_removal(paths: &RuntimePaths) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while paths.socket.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

/// Run the daemon server. Returns the process exit code.
fn run_daemon(paths: &RuntimePaths, foreground: bool) -> i32 {
    if let Err(e) = paths.ensure_dir() {
        eprintln!("Error: {}", e);
        return 1;
    }
    // Take the instance lock before touching anything else (notably the log,
    // which may be truncated): a daemon that lost the start-up race must
    // leave the winner's files alone.
    let lock = match acquire_lock(&paths.lock) {
        Ok(lock) => lock,
        Err(e) if e.downcast_ref::<AlreadyRunning>().is_some() => return 0,
        Err(e) => {
            eprintln!("Error: {:#}", e);
            return 1;
        }
    };
    if foreground {
        init_logging(LogTarget::Stderr, "info");
    } else {
        match open_daemon_log(paths) {
            Ok(file) => init_logging(LogTarget::File(file), "info"),
            Err(e) => eprintln!("Warning: cannot open log {}: {}", paths.log.display(), e),
        }
    }

    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            error!("Failed to create tokio runtime: {}", e);
            return 1;
        }
    };

    runtime.block_on(async {
        let server = match DaemonServer::bind(paths, lock).await {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to start daemon: {:#}", e);
                return 1;
            }
        };

        // Don't pin whatever directory we were started from.
        if let Err(e) = std::env::set_current_dir("/") {
            tracing::warn!("Failed to chdir to /: {}", e);
        }

        let stop = server.shutdown_signal();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => info!("Received SIGINT, shutting down"),
                _ = sigterm() => info!("Received SIGTERM, shutting down"),
            }
            stop.trigger();
        });

        match server.run().await {
            Ok(()) => 0,
            Err(e) => {
                error!("Daemon error: {:#}", e);
                1
            }
        }
    })
}

async fn sigterm() {
    use tokio::signal::unix::{signal, SignalKind};
    match signal(SignalKind::terminate()) {
        Ok(mut sigterm) => {
            sigterm.recv().await;
        }
        Err(e) => {
            tracing::warn!(
                "Failed to register SIGTERM handler: {}, daemon will only respond to SIGINT",
                e
            );
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::cli_to_command;
    use crate::args::Cli;
    use agent_terminal_core::protocol::Command;
    use clap::Parser;

    #[test]
    fn cli_to_command_passes_spawn_workspace_to_daemon_request() {
        let cli = Cli::parse_from([
            "agent-terminal",
            "spawn",
            "--workspace",
            "/tmp/workspace",
            "bash",
        ]);

        let command = cli_to_command(&cli)
            .expect("spawn workspace should map")
            .expect("spawn command should exist");

        match command {
            Command::Spawn { workspace, .. } => {
                assert_eq!(workspace.as_deref(), Some("/tmp/workspace"));
            }
            other => panic!("expected spawn command, got {other:?}"),
        }
    }

    #[test]
    fn cli_to_command_passes_snapshot_workspace_to_daemon_request() {
        let cli = Cli::parse_from([
            "agent-terminal",
            "snapshot",
            "--workspace",
            "/tmp/workspace",
        ]);

        let command = cli_to_command(&cli)
            .expect("snapshot workspace should map")
            .expect("snapshot command should exist");

        match command {
            Command::Snapshot { workspace, .. } => {
                assert_eq!(workspace.as_deref(), Some("/tmp/workspace"));
            }
            other => panic!("expected snapshot command, got {other:?}"),
        }
    }

    #[test]
    fn cli_to_command_makes_spawn_cwd_absolute_and_sends_env() {
        let cwd = std::env::current_dir().unwrap();
        let cli = Cli::parse_from([
            "agent-terminal",
            "spawn",
            "--cwd",
            "sub/dir",
            "--env",
            "AT_MAIN_TEST=1",
            "sh",
        ]);
        match cli_to_command(&cli).unwrap().unwrap() {
            Command::Spawn { cwd: got, env, .. } => {
                assert_eq!(
                    got.as_deref(),
                    Some(cwd.join("sub/dir").to_string_lossy().as_ref())
                );
                assert!(env.contains(&("AT_MAIN_TEST".to_string(), "1".to_string())));
                assert!(env.iter().all(|(k, _)| !k.starts_with("AGENT_TERMINAL_")));
            }
            other => panic!("expected spawn, got {other:?}"),
        }
    }

    #[test]
    fn cli_to_command_makes_diff_paths_absolute() {
        let cwd = std::env::current_dir().unwrap();
        let cli = Cli::parse_from([
            "agent-terminal",
            "diff",
            "snapshot",
            "--before",
            "a.json",
            "--after",
            "/abs/b.json",
        ]);
        match cli_to_command(&cli).unwrap().unwrap() {
            Command::DiffSnapshot { before, after, .. } => {
                assert_eq!(
                    before.as_deref(),
                    Some(cwd.join("a.json").to_string_lossy().as_ref())
                );
                assert_eq!(after.as_deref(), Some("/abs/b.json"));
            }
            other => panic!("expected diff, got {other:?}"),
        }
    }

    #[test]
    fn cli_to_command_passes_diff_snapshot_to_daemon_request() {
        let cli = Cli::parse_from(["agent-terminal", "diff", "snapshot"]);

        let command = cli_to_command(&cli)
            .expect("diff snapshot should map")
            .expect("diff snapshot command should exist");

        match command {
            Command::DiffSnapshot {
                session,
                workspace,
                baseline,
                before,
                after,
            } => {
                assert_eq!(session, None);
                assert_eq!(workspace, None);
                assert_eq!(baseline, None);
                assert_eq!(before, None);
                assert_eq!(after, None);
            }
            other => panic!("expected diff snapshot command, got {other:?}"),
        }
    }
}
