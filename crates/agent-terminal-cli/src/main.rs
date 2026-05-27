//! agent-terminal CLI and daemon entry point.

mod args;
mod daemon;

use std::io::{self, Write};

use agent_terminal_core::format::RenderFeatures;
use agent_terminal_core::protocol::{
    Command, Request, ResponseData, ScrollDirection, SnapshotFormat,
};
use clap::{CommandFactory, Parser};
use tracing::{error, info};
use uuid::Uuid;

use crate::args::{Cli, Commands, DiffCommands};
use crate::daemon::client::DaemonClient;
use crate::daemon::server::DaemonServer;

fn main() {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive(tracing::Level::INFO.into()),
        )
        .init();

    let cli = Cli::parse();

    // Daemon command runs the server, all other commands are clients
    if let Commands::Daemon = cli.command {
        run_daemon();
        return;
    }

    // All other commands talk to the daemon
    if let Err(e) = run_client_command(cli) {
        error!("{}", e);
        std::process::exit(1);
    }
}

/// Convert CLI args to a protocol Command.
///
/// Returns None for commands that don't require daemon communication.
fn cli_to_command(cli: &Cli) -> anyhow::Result<Option<Command>> {
    let cmd = match &cli.command {
        Commands::Spawn(args) => Some(Command::Spawn {
                command: args.command.clone(),
                session_name: args.name.clone(),
                cwd: args.cwd.clone().or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .map(|p| p.to_string_lossy().into_owned())
                }),
                workspace: args.workspace.clone(),
                term: args.xterm.term_value().to_string(),
                colorterm: args.xterm.colorterm_value().map(String::from),
                cols: args.geometry.map(|(c, _)| c),
                rows: args.geometry.map(|(_, r)| r),
            }),
        Commands::Kill(args) => Some(Command::Kill {
            session: args.session.clone(),
        }),
        Commands::Snapshot(args) => {
            let render_features = RenderFeatures::parse(&args.render)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            Some(Command::Snapshot {
                session: args.session.clone(),
                workspace: args.workspace.clone(),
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
                workspace: diff.workspace.clone(),
                baseline: diff.baseline.clone(),
                before: diff.before.clone(),
                after: diff.after.clone(),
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
        Commands::Daemon => unreachable!("Daemon command handled separately"),
        Commands::Examples => None,
        Commands::Completions(_) => None,
        Commands::Stop => Some(Command::Shutdown),
    };
    Ok(cmd)
}

/// Run a client command by connecting to the daemon.
fn run_client_command(cli: Cli) -> anyhow::Result<()> {
    // Handle commands that don't need daemon communication
    let Some(command) = cli_to_command(&cli)? else {
        // Commands that don't need daemon communication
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
        // Connect to daemon (auto-starts if not running)
        let mut client = DaemonClient::connect().await?;

        // Build request
        let request = Request {
            id: Uuid::new_v4().to_string(),
            command,
        };

        // Send request and get response
        let response = client.request(request).await?;

        // Print response
        if response.success {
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
            eprintln!("Error: {}", err);
            std::process::exit(1);
        }

        Ok(())
    })
}

/// Run the daemon server with graceful signal handling.
fn run_daemon() {
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            error!("Failed to create tokio runtime: {}", e);
            std::process::exit(1);
        }
    };

    runtime.block_on(async {
        let server = match DaemonServer::bind().await {
            Ok(s) => s,
            Err(e) => {
                error!("Failed to start daemon: {}", e);
                std::process::exit(1);
            }
        };

        tokio::select! {
            result = server.run() => {
                if let Err(e) = result {
                    error!("Daemon error: {}", e);
                    std::process::exit(1);
                }
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Received SIGINT, shutting down gracefully");
            }
            _ = sigterm() => {
                info!("Received SIGTERM, shutting down gracefully");
            }
        }
    });
}

#[cfg(unix)]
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

#[cfg(not(unix))]
async fn sigterm() {
    std::future::pending::<()>().await;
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
