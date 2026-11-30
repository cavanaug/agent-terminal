//! The single place command results reach the user.
//!
//! Text mode: the command's text goes to stdout (often nothing), notes to
//! stderr, and errors to stderr as `error[CODE]: message` + `hint: …`.
//! JSON mode (`--json`): stdout gets exactly one line (pretty with
//! `--pretty`), `{"ok":true,"data":…}` or
//! `{"ok":false,"error":{"code","message","hint"}}`.
//! The process exit code comes from the error code (see
//! [`agent_terminal_core::error::ErrorCode::exit_code`]).

use std::io::Write;

use agent_terminal_core::error::ApiError;
use serde::Serialize;
use serde_json::{json, Value};

/// How results are printed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputMode {
    /// Print a JSON envelope instead of text.
    pub json: bool,
    /// Pretty-print JSON.
    pub pretty: bool,
}

/// A successful command result, in both forms.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Success {
    /// The envelope's `data`.
    pub data: Value,
    /// Text-mode stdout, printed verbatim.
    pub stdout: String,
    /// Text-mode stderr notes (e.g. where a snapshot was saved).
    pub stderr: String,
}

impl Success {
    /// Prints nothing in text mode.
    pub fn quiet(data: Value) -> Self {
        Self {
            data,
            ..Self::default()
        }
    }

    pub fn with_stdout(data: Value, stdout: impl Into<String>) -> Self {
        Self {
            data,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }
}

/// What to write where, and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Serialize `value` compactly, or pretty when `pretty`.
pub fn to_json<T: Serialize + ?Sized>(value: &T, pretty: bool) -> String {
    let result = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    };
    result.unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":{{\"code\":\"INTERNAL\",\"message\":\"cannot serialize output: {e}\",\"hint\":null}}}}"))
}

/// Render a command's outcome.
pub fn render(mode: OutputMode, outcome: &Result<Success, ApiError>) -> Rendered {
    match outcome {
        Ok(success) => render_success(mode, success),
        Err(error) => render_error(mode, error),
    }
}

/// The `--json` envelope for an outcome.
pub fn envelope(outcome: &Result<Success, ApiError>) -> Value {
    match outcome {
        Ok(success) => json!({"ok": true, "data": success.data}),
        Err(error) => json!({
            "ok": false,
            "error": {
                "code": error.code.as_str(),
                "message": error.message,
                "hint": error.suggestion,
            }
        }),
    }
}

pub fn render_success(mode: OutputMode, success: &Success) -> Rendered {
    if mode.json {
        let envelope = json!({"ok": true, "data": success.data});
        Rendered {
            stdout: format!("{}\n", to_json(&envelope, mode.pretty)),
            stderr: String::new(),
            exit_code: 0,
        }
    } else {
        Rendered {
            stdout: success.stdout.clone(),
            stderr: success.stderr.clone(),
            exit_code: 0,
        }
    }
}

pub fn render_error(mode: OutputMode, error: &ApiError) -> Rendered {
    if mode.json {
        let envelope = envelope(&Err(error.clone()));
        Rendered {
            stdout: format!("{}\n", to_json(&envelope, mode.pretty)),
            stderr: String::new(),
            exit_code: error.exit_code(),
        }
    } else {
        let mut stderr = format!("error[{}]: {}\n", error.code, error.message);
        if let Some(hint) = &error.suggestion {
            stderr.push_str(&format!("hint: {hint}\n"));
        }
        Rendered {
            stdout: String::new(),
            stderr,
            exit_code: error.exit_code(),
        }
    }
}

/// Write `rendered` to the process's stdout/stderr and return its exit code.
pub fn emit(rendered: &Rendered) -> i32 {
    if !rendered.stdout.is_empty() {
        let mut out = std::io::stdout().lock();
        // A closed pipe (e.g. `| head`) is not an error worth reporting.
        let _ = out.write_all(rendered.stdout.as_bytes());
        let _ = out.flush();
    }
    if !rendered.stderr.is_empty() {
        let _ = std::io::stderr().write_all(rendered.stderr.as_bytes());
    }
    rendered.exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_terminal_core::error::ErrorCode;

    const TEXT: OutputMode = OutputMode {
        json: false,
        pretty: false,
    };
    const JSON: OutputMode = OutputMode {
        json: true,
        pretty: false,
    };

    #[test]
    fn text_success_prints_stdout_and_notes() {
        let success = Success {
            data: json!({"session": "x"}),
            stdout: "x\n".into(),
            stderr: "saved\n".into(),
        };
        assert_eq!(
            render_success(TEXT, &success),
            Rendered {
                stdout: "x\n".into(),
                stderr: "saved\n".into(),
                exit_code: 0
            }
        );
    }

    #[test]
    fn json_success_is_one_compact_line() {
        let r = render_success(JSON, &Success::quiet(json!({"a": [1, 2]})));
        assert_eq!(r.stdout, "{\"ok\":true,\"data\":{\"a\":[1,2]}}\n");
        assert_eq!(r.stderr, "");
        assert_eq!(r.exit_code, 0);
    }

    #[test]
    fn json_pretty_is_multiline_valid_json() {
        let mode = OutputMode {
            json: true,
            pretty: true,
        };
        let r = render_success(mode, &Success::quiet(json!({"a": 1})));
        assert!(r.stdout.lines().count() > 1);
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(v["data"]["a"], 1);
    }

    #[test]
    fn text_error_goes_to_stderr_with_hint() {
        let r = render_error(TEXT, &ApiError::timeout("too slow", "wait longer"));
        assert_eq!(r.stdout, "");
        assert_eq!(r.stderr, "error[TIMEOUT]: too slow\nhint: wait longer\n");
        assert_eq!(r.exit_code, 4);

        let bare = ApiError::new(ErrorCode::Internal, "boom", None);
        assert_eq!(render_error(TEXT, &bare).stderr, "error[INTERNAL]: boom\n");
    }

    #[test]
    fn json_error_envelope() {
        let r = render_error(JSON, &ApiError::no_session());
        let v: Value = serde_json::from_str(&r.stdout).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["error"]["code"], "NO_SESSION");
        assert!(v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("No sessions"));
        assert!(v["error"]["hint"].as_str().unwrap().contains("spawn"));
        assert_eq!(r.stderr, "");
        assert_eq!(r.exit_code, 3);

        let bare = ApiError::new(ErrorCode::Internal, "boom", None);
        let v: Value = serde_json::from_str(&render_error(JSON, &bare).stdout).unwrap();
        assert_eq!(v["error"]["hint"], Value::Null);
    }

    #[test]
    fn exit_codes_come_from_error_codes() {
        for code in ErrorCode::ALL {
            let err = ApiError::new(code, "m", None);
            assert_eq!(render_error(TEXT, &err).exit_code, code.exit_code());
            assert_eq!(render_error(JSON, &err).exit_code, code.exit_code());
        }
        assert_eq!(
            render(TEXT, &Err(ApiError::daemon_unavailable("x"))).exit_code,
            6
        );
        assert_eq!(render(TEXT, &Ok(Success::default())).exit_code, 0);
    }
}
