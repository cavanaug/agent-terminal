//! `agent-terminal batch`: several commands over one daemon connection.

use std::io::{Read, Write};

use agent_terminal_core::error::ApiError;
use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{CommandFactory, FromArgMatches};
use serde_json::{json, Value};

use crate::args::{BatchArgs, Cli, Commands};
use crate::commands::{self, Connection};
use crate::daemon::paths::{self, RuntimePaths};
use crate::output::{self, to_json, OutputMode, Success};

/// `argv` with a `--` inserted before the first `batch` step, so a step that
/// starts with `-` (`"-s web snapshot"`) or looks like an option with a value
/// (`"--session=x ls"`) is never taken as one of batch's own options. Only
/// exact option tokens (`--keep-going` and globals, with their values) before
/// it stay options. Returns `argv` unchanged if it is not a `batch` command
/// line, already has a `--`, or asks for help.
pub fn separate_steps(argv: &[String]) -> Vec<String> {
    let unchanged = || argv.to_vec();
    let mut i = 1;
    let mut in_batch = false;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" || matches!(arg, "-h" | "--help" | "-V" | "--version") {
            return unchanged();
        }
        let option = arg.starts_with('-') && !arg.chars().any(char::is_whitespace);
        if option {
            let (name, inline_value) = match arg.split_once('=') {
                Some((name, _)) => (name, true),
                None => (arg, false),
            };
            let shape = commands::option_takes_value(name, in_batch.then_some("batch"));
            match shape {
                Some(true) if inline_value => {
                    i += 1;
                    continue;
                }
                Some(true) => {
                    i += 2;
                    continue;
                }
                Some(false) if !inline_value => {
                    i += 1;
                    continue;
                }
                // Not one of batch's options: the first step.
                _ if in_batch => {}
                _ => return unchanged(),
            }
        } else if !in_batch {
            if arg != "batch" {
                return unchanged();
            }
            in_batch = true;
            i += 1;
            continue;
        }
        let mut out = argv[..i].to_vec();
        out.push("--".to_string());
        out.extend_from_slice(&argv[i..]);
        return out;
    }
    unchanged()
}

/// A parsed step.
#[derive(Debug)]
pub enum Step {
    Run(Box<Cli>),
    /// `--help` / `--version`: the text clap would print.
    Help(String),
}

/// A step's argv: a JSON array of strings, or a command line split with
/// shell rules.
pub fn split_step(text: &str) -> Result<Vec<String>, ApiError> {
    let text = text.trim();
    let argv = if text.starts_with('[') {
        serde_json::from_str::<Vec<String>>(text).map_err(|e| {
            ApiError::invalid_input_with_suggestion(
                format!("Invalid JSON step {text}: {e}"),
                r#"A JSON step is an array of strings, e.g. ["press","Enter"]"#,
            )
        })?
    } else {
        shell_words::split(text).map_err(|e| {
            ApiError::invalid_input_with_suggestion(
                format!("Cannot split step {text:?}: {e}"),
                "Check the step's quoting",
            )
        })?
    };
    if argv.is_empty() {
        return Err(ApiError::invalid_input("Empty batch step"));
    }
    Ok(argv)
}

/// Steps from stdin: one per line; blank lines and `#` comments skipped.
pub fn stdin_steps(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| {
            let line = line.trim();
            !line.is_empty() && !line.starts_with('#')
        })
        .map(String::from)
        .collect()
}

/// Parse a step's argv with the normal CLI definition. Global flags the
/// step does not set itself come from `batch`; the step cannot switch to
/// another instance (all steps share one connection).
pub fn parse_step(batch: &Cli, paths: &RuntimePaths, argv: Vec<String>) -> Result<Step, ApiError> {
    let argv: Vec<String> = std::iter::once("agent-terminal".to_string())
        .chain(argv)
        .collect();
    let matches = match Cli::command().try_get_matches_from(&argv) {
        Ok(matches) => matches,
        Err(e)
            if matches!(
                e.kind(),
                ErrorKind::DisplayHelp
                    | ErrorKind::DisplayVersion
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
            ) =>
        {
            return Ok(Step::Help(e.render().to_string()));
        }
        Err(e) => {
            return Err(commands::spawn_missing_separator(&argv)
                .unwrap_or_else(|| commands::usage_error(&e)))
        }
    };
    let mut cli = Cli::from_arg_matches(&matches).map_err(|e| commands::usage_error(&e))?;
    if matches!(
        cli.command,
        Commands::Batch(_) | Commands::Daemon(_) | Commands::Completions(_) | Commands::Skill(_)
    ) {
        return Err(ApiError::invalid_input_with_suggestion(
            format!(
                "'{}' cannot be a batch step",
                commands::command_name(&cli.command)
            ),
            "Run it on its own",
        ));
    }

    let explicit = |id: &str| matches.value_source(id) == Some(ValueSource::CommandLine);
    if !explicit("session") {
        cli.session = batch.session.clone();
    }
    if !explicit("json") {
        cli.json = batch.json;
    }
    if !explicit("pretty") {
        cli.pretty = batch.pretty;
    }
    if explicit("instance") && paths::resolve_instance(cli.instance.as_deref())? != paths.instance {
        return Err(ApiError::invalid_input_with_suggestion(
            "A batch step cannot use another --instance",
            "Pass --instance to batch itself",
        ));
    }
    Ok(Step::Run(Box::new(cli)))
}

/// Run `batch`; returns the process exit code.
pub fn run(batch: &Cli, args: &BatchArgs, paths: &RuntimePaths, mode: OutputMode) -> i32 {
    let steps = if args.steps.is_empty() {
        let mut text = String::new();
        if let Err(e) = std::io::stdin().read_to_string(&mut text) {
            let error = ApiError::invalid_input(format!("Cannot read steps from stdin: {e}"));
            return output::emit(&output::render_error(mode, &error));
        }
        stdin_steps(&text)
    } else {
        args.steps.clone()
    };
    let run = run_steps(batch, &steps, args.keep_going, paths, mode);
    match commands::block_on(run) {
        Ok(code) => code,
        Err(e) => output::emit(&output::render_error(mode, &e)),
    }
}

async fn run_steps(
    batch: &Cli,
    steps: &[String],
    keep_going: bool,
    paths: &RuntimePaths,
    mode: OutputMode,
) -> i32 {
    let mut conn = Connection::new(paths);
    let mut envelopes: Vec<Value> = Vec::new();
    let mut exit_code = 0;

    for (index, text) in steps.iter().enumerate() {
        let (step_mode, outcome) = match split_step(text).and_then(|a| parse_step(batch, paths, a))
        {
            Ok(Step::Run(cli)) => {
                let step_mode = OutputMode {
                    json: cli.json,
                    pretty: cli.pretty,
                };
                let outcome = commands::run_step(&cli, &mut conn, step_mode).await;
                (step_mode, outcome)
            }
            Ok(Step::Help(text)) => (mode, Ok(Success::with_stdout(Value::Null, text))),
            Err(e) => (mode, Err(e)),
        };

        if mode.json {
            envelopes.push(output::envelope(&outcome));
        } else {
            match &outcome {
                Ok(success) => {
                    output::emit(&output::render_success(step_mode, success));
                }
                Err(error) => {
                    let rendered = output::render_error(OutputMode::default(), error);
                    let _ = write!(std::io::stderr(), "step {}: {}", index + 1, rendered.stderr);
                }
            }
        }

        if let Err(error) = &outcome {
            if exit_code == 0 {
                exit_code = error.exit_code();
            }
            if !keep_going {
                break;
            }
        }
    }

    if mode.json {
        let envelope = json!({"ok": exit_code == 0, "data": {"steps": envelopes}});
        output::emit(&output::Rendered {
            stdout: format!("{}\n", to_json(&envelope, mode.pretty)),
            stderr: String::new(),
            exit_code,
        });
    }
    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::error::ErrorCode;
    use clap::Parser;

    fn batch_cli(args: &[&str]) -> Cli {
        let mut argv = vec!["agent-terminal"];
        argv.extend_from_slice(args);
        argv.push("batch");
        Cli::try_parse_from(argv).unwrap()
    }

    fn sv(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn steps_are_separated_from_batch_options() {
        let sep = |a: &[&str]| separate_steps(&sv(a));
        assert_eq!(
            sep(&["at", "--json", "batch", "-s nope snapshot"]),
            sv(&["at", "--json", "batch", "--", "-s nope snapshot"])
        );
        assert_eq!(
            sep(&[
                "at",
                "batch",
                "--keep-going",
                "-s",
                "w",
                "--session=x ls",
                "ls"
            ]),
            sv(&[
                "at",
                "batch",
                "--keep-going",
                "-s",
                "w",
                "--",
                "--session=x ls",
                "ls"
            ])
        );
        assert_eq!(
            sep(&["at", "batch", "ls", "--keep-going"]),
            sv(&["at", "batch", "--", "ls", "--keep-going"])
        );
        for unchanged in [
            &["at", "batch"][..],
            &["at", "batch", "--keep-going"],
            &["at", "batch", "--", "ls"],
            &["at", "batch", "--help"],
            &["at", "ls", "-s nope"],
            &["at", "-s", "batch", "ls"],
        ] {
            assert_eq!(sep(unchanged), sv(unchanged));
        }
        let cli = Cli::try_parse_from(sep(&["at", "batch", "-s nope snapshot"])).unwrap();
        match cli.command {
            Commands::Batch(args) => assert_eq!(args.steps, sv(&["-s nope snapshot"])),
            other => panic!("{other:?}"),
        }
    }

    fn paths() -> RuntimePaths {
        RuntimePaths::for_instance("default")
    }

    fn step(batch: &Cli, text: &str) -> Result<Cli, ApiError> {
        match parse_step(batch, &paths(), split_step(text)?)? {
            Step::Run(cli) => Ok(*cli),
            Step::Help(h) => panic!("unexpected help: {h}"),
        }
    }

    #[test]
    fn command_lines_split_with_shell_rules() {
        assert_eq!(
            split_step("send 'ls -la<CR>' --settle 200").unwrap(),
            ["send", "ls -la<CR>", "--settle", "200"]
        );
        assert_eq!(
            split_step(r#"type "a \"b\"""#).unwrap(),
            ["type", r#"a "b""#]
        );
        let err = split_step("send 'unterminated").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        assert_eq!(split_step("   ").unwrap_err().code, ErrorCode::InvalidInput);
    }

    #[test]
    fn json_argv_steps() {
        assert_eq!(
            split_step(r#" ["press","Down","--repeat","3"] "#).unwrap(),
            ["press", "Down", "--repeat", "3"]
        );
        assert_eq!(
            split_step("[1,2]").unwrap_err().code,
            ErrorCode::InvalidInput
        );
        assert_eq!(split_step("[]").unwrap_err().code, ErrorCode::InvalidInput);
    }

    #[test]
    fn stdin_skips_blank_lines_and_comments() {
        let text = "# setup\nspawn -- bash\n\n   \n  # indented comment\n[\"snapshot\"]\nls\n";
        assert_eq!(stdin_steps(text), ["spawn -- bash", "[\"snapshot\"]", "ls"]);
    }

    #[test]
    fn forbidden_subcommands_are_invalid_input() {
        let batch = batch_cli(&[]);
        for text in [
            "batch ls",
            "daemon",
            "completions bash",
            "skill",
            "skill --list",
        ] {
            let err = step(&batch, text).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidInput, "{text}");
            assert!(
                err.message.contains("cannot be a batch step"),
                "{text}: {err:?}"
            );
        }
    }

    #[test]
    fn usage_errors_are_invalid_input() {
        let batch = batch_cli(&[]);
        assert_eq!(
            step(&batch, "frobnicate").unwrap_err().code,
            ErrorCode::InvalidInput
        );
        let err = step(&batch, "spawn bash").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        assert!(err.suggestion.unwrap().contains("spawn -- bash"));
        assert!(matches!(
            parse_step(&batch, &paths(), vec!["snapshot".into(), "--help".into()]),
            Ok(Step::Help(_))
        ));
    }

    #[test]
    fn global_flags_are_inherited_unless_overridden() {
        let batch = batch_cli(&["-s", "main", "--json"]);
        let cli = step(&batch, "snapshot").unwrap();
        assert_eq!(cli.session.as_deref(), Some("main"));
        assert!(cli.json && !cli.pretty);

        let cli = step(&batch, "snapshot -s other --pretty").unwrap();
        assert_eq!(cli.session.as_deref(), Some("other"));
        assert!(cli.json && cli.pretty);
        let cli = step(&batch, "--session=third ls").unwrap();
        assert_eq!(cli.session.as_deref(), Some("third"));

        let plain = batch_cli(&[]);
        let cli = step(&plain, "ls --json").unwrap();
        assert!(cli.json);
        assert!(!step(&plain, "ls").unwrap().json);
    }

    #[test]
    fn steps_cannot_switch_instance() {
        let batch = batch_cli(&[]);
        step(&batch, "--instance default ls").unwrap();
        let err = step(&batch, "--instance other ls").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }
}
