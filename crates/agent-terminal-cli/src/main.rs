//! agent-terminal CLI and daemon entry point.

mod args;
mod batch;
mod commands;
mod daemon;
mod output;
mod skill;

use std::io;

use agent_terminal_core::error::ApiError;
use clap::error::ErrorKind;
use clap::Parser;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use crate::args::{Cli, Commands};
use crate::daemon::paths::{self, RuntimePaths};
use crate::daemon::server::{acquire_lock, AlreadyRunning, DaemonServer};
use crate::output::OutputMode;

/// Daemon log files larger than this are truncated at daemon start.
const MAX_LOG_SIZE: u64 = 1024 * 1024;

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let argv: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let argv = batch::separate_steps(&argv);
    let cli = match Cli::try_parse_from(&argv) {
        Ok(cli) => cli,
        Err(e) => return usage_error(e, &argv),
    };
    let mode = OutputMode {
        json: cli.json,
        pretty: cli.pretty,
    };

    let paths = match paths::resolve_instance(cli.instance.as_deref()) {
        Ok(instance) => RuntimePaths::for_instance(&instance),
        Err(e) => return output::emit(&output::render_error(mode, &e)),
    };

    // Daemon command runs the server, all other commands are clients
    if let Commands::Daemon(args) = &cli.command {
        return run_daemon(&paths, args.foreground);
    }

    init_logging(LogTarget::Stderr, "warn");
    if let Commands::Batch(args) = &cli.command {
        return batch::run(&cli, args, &paths, mode);
    }
    let outcome = commands::execute(&cli, &paths, mode);
    output::emit(&output::render(mode, &outcome))
}

/// A command line clap rejected. Help/version print as usual; a `spawn`
/// missing `--` gets a corrected command as hint; with `--json` (or
/// `AGENT_TERMINAL_JSON`) other errors become an `INVALID_INPUT` envelope.
/// Usage errors exit 2.
fn usage_error(error: clap::Error, argv: &[String]) -> i32 {
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp
            | ErrorKind::DisplayVersion
            | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    ) {
        let _ = error.print();
        return error.exit_code();
    }
    let mode = OutputMode {
        json: json_requested(argv),
        pretty: argv.iter().any(|a| a == "--pretty"),
    };
    let missing_separator = (error.kind() == ErrorKind::UnknownArgument)
        .then(|| commands::spawn_missing_separator(argv))
        .flatten();
    let api_error: Option<ApiError> =
        missing_separator.or_else(|| mode.json.then(|| commands::usage_error(&error)));
    match api_error {
        Some(api_error) => {
            output::emit(&output::render_error(mode, &api_error));
            2
        }
        None => {
            let _ = error.print();
            error.exit_code()
        }
    }
}

/// `--json` before any `--`, or `AGENT_TERMINAL_JSON` truthy by the same
/// [`FalseyValueParser`](clap::builder::FalseyValueParser) rules clap applies
/// to it, for a command line clap rejected.
fn json_requested(argv: &[String]) -> bool {
    argv.iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json")
        || std::env::var_os("AGENT_TERMINAL_JSON").is_some_and(|v| env_flag_is_set(&v))
}

/// Whether an env value turns a [`FalseyValueParser`](clap::builder::FalseyValueParser)
/// flag on.
fn env_flag_is_set(value: &std::ffi::OsStr) -> bool {
    use clap::builder::{FalseyValueParser, TypedValueParser};
    use clap::CommandFactory;
    FalseyValueParser::new()
        .parse_ref(&Cli::command(), None, value)
        .unwrap_or(false)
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

/// Run the daemon server. Returns the process exit code.
fn run_daemon(paths: &RuntimePaths, foreground: bool) -> i32 {
    if let Err(e) = paths.ensure_dir() {
        return output::emit(&output::render_error(OutputMode::default(), &e));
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
            Ok(file) => {
                // Panics and anything else written to stderr land in the log
                // too (the auto-started daemon's stderr is /dev/null).
                if let Ok(dup) = file.try_clone() {
                    use std::os::fd::AsRawFd;
                    // SAFETY: dup2 onto our own stderr; `dup` stays valid for the call.
                    unsafe { libc::dup2(dup.as_raw_fd(), libc::STDERR_FILENO) };
                }
                init_logging(LogTarget::File(file), "info")
            }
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
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        std::iter::once("agent-terminal")
            .chain(args.iter().copied())
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn json_requested_scans_argv_before_the_separator() {
        assert!(json_requested(&argv(&["--json", "no-such-command"])));
        assert!(json_requested(&argv(&["snapshot", "--bogus", "--json"])));
        if std::env::var_os("AGENT_TERMINAL_JSON").is_none() {
            assert!(!json_requested(&argv(&["snapshot", "--bogus"])));
            assert!(!json_requested(&argv(&["spawn", "--", "x", "--json"])));
        }
    }

    #[test]
    fn env_flag_uses_clap_falsey_rules() {
        for off in ["", "0", "false", "no", "off", "n", "f", "FALSE"] {
            assert!(!env_flag_is_set(off.as_ref()), "{off:?}");
        }
        for on in ["1", "true", "yes", "anything"] {
            assert!(env_flag_is_set(on.as_ref()), "{on:?}");
        }
    }
}
