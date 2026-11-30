//! Input commands (`send` / `type` / `press` / `click` / `scroll` /
//! `resize`) and `wait`.
//!
//! Each input command resolves the session, encodes its input for the
//! program's *current* terminal modes, writes it atomically (capturing the
//! pre-input screen hash under the session's input lock), then observes the
//! result in the same request ([`crate::daemon::wait`]). The encoders are pure
//! functions of the modes and are unit-tested here; the end-to-end behaviour
//! is covered by `tests/input_contract.rs`.

use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::keys::{
    encode_inputs, encode_key, encode_literal_text, parse_notation, Input, Key, KeyCode,
};
use agent_terminal_core::mouse::{encode_click, encode_wheel, Button};
use agent_terminal_core::protocol::{
    ClickTarget, MouseButton, Observe, ObserveReply, ScrollDirection, SendPayload, SnapshotFormat,
    WaitCondition, MAX_INPUT_BYTES, MAX_SCROLL_AMOUNT,
};

use crate::daemon::modes::TerminalModes;
use crate::daemon::pty::TermSize;
use crate::daemon::session::{Session, SessionManager};
use crate::daemon::snapshot::{self as snapshots, SnapshotRequest};
use crate::daemon::wait::{wait_for, ObservePlan, Outcome, Plan};

/// Encode a `send` / `type` / `press` payload: one chunk per input (with a
/// delay, `send` text is split into one chunk per character).
pub fn encode_send(
    payload: &SendPayload,
    delay_ms: u32,
    modes: &TerminalModes,
) -> Result<Vec<Vec<u8>>, ApiError> {
    payload.check(delay_ms)?;
    let keyboard = modes.keyboard();
    let chunks = match payload {
        SendPayload::Notation { text } => {
            let mut inputs = parse_notation(text)?;
            if delay_ms > 0 {
                inputs = inputs
                    .into_iter()
                    .flat_map(|input| match input {
                        Input::Text(text) => text
                            .chars()
                            .map(|c| Input::Text(c.to_string()))
                            .collect::<Vec<_>>(),
                        key => vec![key],
                    })
                    .collect();
            }
            encode_inputs(&inputs, &keyboard)?
        }
        SendPayload::Text { text, paste } => {
            vec![encode_literal_text(text, modes.bracketed_paste, *paste)]
        }
        SendPayload::Keys { .. } => payload
            .keys()?
            .iter()
            .map(|key| encode_key(key, &keyboard))
            .collect::<Result<_, _>>()?,
    };
    let total: usize = chunks.iter().map(Vec::len).sum();
    if total > MAX_INPUT_BYTES {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("Input is {total} bytes encoded; the maximum is {MAX_INPUT_BYTES}"),
            "Split the input over several commands",
        ));
    }
    Ok(chunks)
}

/// Encode a click at a (bounds-checked) cell.
pub fn encode_click_at(
    (row, col): (u16, u16),
    size: TermSize,
    button: MouseButton,
    double: bool,
    modes: &TerminalModes,
) -> Result<Vec<u8>, ApiError> {
    if row >= size.rows || col >= size.cols {
        return Err(ApiError::invalid_input_with_suggestion(
            format!(
                "Click position row {row}, col {col} is outside the {}x{} screen",
                size.cols, size.rows
            ),
            format!(
                "Rows are 0..={} and columns 0..={} (0-based)",
                size.rows - 1,
                size.cols - 1
            ),
        ));
    }
    let button = match button {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    };
    Ok(encode_click(
        button,
        row,
        col,
        Default::default(),
        modes.mouse_mode,
        modes.mouse_encoding,
        double,
    )?)
}

/// Encode `amount` scroll steps: wheel events at the screen centre when the
/// program enabled mouse reporting, else arrow keys on the alternate screen,
/// else `NOT_SUPPORTED`.
pub fn encode_scroll(
    direction: ScrollDirection,
    amount: u32,
    size: TermSize,
    modes: &TerminalModes,
) -> Result<Vec<u8>, ApiError> {
    if amount == 0 || amount > MAX_SCROLL_AMOUNT {
        return Err(ApiError::invalid_input_with_suggestion(
            format!("Scroll amount {amount} is out of range"),
            format!("Use 1..={MAX_SCROLL_AMOUNT}"),
        ));
    }
    let up = direction == ScrollDirection::Up;
    let step = if modes.mouse_enabled() {
        encode_wheel(
            up,
            size.rows / 2,
            size.cols / 2,
            modes.mouse_mode,
            modes.mouse_encoding,
        )?
    } else if modes.alternate_screen {
        let code = if up { KeyCode::Up } else { KeyCode::Down };
        encode_key(&Key::plain(code), &modes.keyboard())?
    } else {
        return Err(ApiError::not_supported(
            "The program has neither enabled mouse reporting nor switched to the alternate screen, so there is nothing to scroll",
            "Use the program's own keys instead, e.g. 'press PageUp' or 'press Up --repeat 5'",
        ));
    };
    Ok(step.repeat(amount as usize))
}

/// Run `send` / `type` / `press`.
pub async fn send(
    sessions: &SessionManager,
    session: Option<&str>,
    payload: &SendPayload,
    delay_ms: u32,
    observe: &Observe,
) -> Result<ObserveReply, ApiError> {
    payload.check(delay_ms)?;
    let plan = ObservePlan::new(observe)?;
    let s = sessions.resolve(session)?;
    s.ensure_running()?;
    let delay = Duration::from_millis(u64::from(delay_ms));
    let pre = s
        .write_input(|cx| encode_send(payload, delay_ms, &cx.modes), delay)
        .await?;
    observe_after(sessions, &s, observe, plan, pre).await
}

/// Run `click`.
pub async fn click(
    sessions: &SessionManager,
    session: Option<&str>,
    target: &ClickTarget,
    button: MouseButton,
    double: bool,
    observe: &Observe,
) -> Result<ObserveReply, ApiError> {
    let plan = ObservePlan::new(observe)?;
    let s = sessions.resolve(session)?;
    s.ensure_running()?;
    let point = match target {
        ClickTarget::Cell { row, col } => (*row, *col),
        ClickTarget::Ref { reference } => {
            let element = s.resolve_element_ref(reference)?;
            (element.row, element.col + element.width / 2)
        }
        ClickTarget::Text { text, nth } => {
            if text.is_empty() || *nth == 0 {
                return Err(ApiError::invalid_input_with_suggestion(
                    "click --text needs non-empty text and --nth >= 1",
                    "e.g. click --text OK --nth 2",
                ));
            }
            s.find_text(text, *nth as usize)
                .map(|m| m.center())
                .ok_or_else(|| {
                    ApiError::not_found(
                        format!("'{text}' (occurrence {nth}) is not on the screen"),
                        "Check the screen with 'agent-terminal snapshot'",
                    )
                })?
        }
    };
    let pre = s
        .write_input(
            |cx| {
                Ok(vec![encode_click_at(
                    point, cx.size, button, double, &cx.modes,
                )?])
            },
            Duration::ZERO,
        )
        .await?;
    observe_after(sessions, &s, observe, plan, pre).await
}

/// Run `scroll`.
pub async fn scroll(
    sessions: &SessionManager,
    session: Option<&str>,
    direction: ScrollDirection,
    amount: u32,
    observe: &Observe,
) -> Result<ObserveReply, ApiError> {
    let plan = ObservePlan::new(observe)?;
    let s = sessions.resolve(session)?;
    s.ensure_running()?;
    let pre = s
        .write_input(
            |cx| Ok(vec![encode_scroll(direction, amount, cx.size, &cx.modes)?]),
            Duration::ZERO,
        )
        .await?;
    observe_after(sessions, &s, observe, plan, pre).await
}

/// Run `resize`.
pub async fn resize(
    sessions: &SessionManager,
    session: Option<&str>,
    size: TermSize,
    observe: &Observe,
) -> Result<ObserveReply, ApiError> {
    crate::daemon::server::validate_term_size(size)?;
    let plan = ObservePlan::new(observe)?;
    let s = sessions.resolve(session)?;
    let pre = s.current_hash();
    s.resize(size)?;
    observe_after(sessions, &s, observe, plan, pre).await
}

/// Run `wait`.
pub async fn wait(
    sessions: &SessionManager,
    session: Option<&str>,
    condition: &WaitCondition,
    timeout_ms: u64,
    snapshot: Option<SnapshotFormat>,
) -> Result<ObserveReply, ApiError> {
    condition.validate()?;
    let s = sessions.resolve(session)?;
    let plan = Plan::for_wait(condition, || s.last_input_hash(), || s.current_hash())?;
    let start = Instant::now();
    let outcome = wait_for(&*s, &plan, start + Duration::from_millis(timeout_ms))
        .await
        .map_err(|unmet| unmet.into_error(&plan, s.display_name(), start.elapsed(), false))?;
    let mut reply = reply(sessions, &s, outcome, start, snapshot);
    if condition.exit {
        if let crate::daemon::session::SessionStatus::Exited { code, signal, .. } = s.status() {
            reply.exit_code = code;
            reply.signal = signal;
        }
    }
    Ok(reply)
}

async fn observe_after(
    sessions: &SessionManager,
    s: &Session,
    observe: &Observe,
    plan: ObservePlan,
    pre_hash: String,
) -> Result<ObserveReply, ApiError> {
    let start = Instant::now();
    let plan = plan.after_input(pre_hash, start);
    let outcome = if observe.waits() {
        let deadline = start + Duration::from_millis(observe.timeout_ms());
        wait_for(s, &plan, deadline)
            .await
            .map_err(|unmet| unmet.into_error(&plan, s.display_name(), start.elapsed(), true))?
    } else {
        Outcome {
            matched: None,
            hash: s.current_hash(),
            status: s.status(),
        }
    };
    Ok(reply(sessions, s, outcome, start, observe.snapshot))
}

fn reply(
    sessions: &SessionManager,
    s: &Session,
    outcome: Outcome,
    start: Instant,
    snapshot: Option<SnapshotFormat>,
) -> ObserveReply {
    ObserveReply {
        matched: outcome.matched,
        elapsed_ms: start.elapsed().as_millis() as u64,
        hash: outcome.hash,
        exit_code: None,
        signal: None,
        snapshot: snapshot.map(|format| {
            snapshots::capture(
                s,
                SnapshotRequest {
                    format,
                    ..SnapshotRequest::default()
                },
                sessions.next_snapshot_id(),
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use agent_terminal_core::error::ErrorCode;
    use agent_terminal_core::keys::PasteMode;
    use agent_terminal_core::mouse::{MouseEncoding, MouseMode};
    use agent_terminal_core::protocol::MAX_DELAY_MS;

    use super::*;

    fn notation(text: &str) -> SendPayload {
        SendPayload::Notation { text: text.into() }
    }

    fn keys(keys: &[&str], repeat: u32) -> SendPayload {
        SendPayload::Keys {
            keys: keys.iter().map(|k| k.to_string()).collect(),
            repeat,
        }
    }

    fn joined(chunks: Vec<Vec<u8>>) -> Vec<u8> {
        chunks.concat()
    }

    const SIZE: TermSize = TermSize { cols: 80, rows: 24 };

    #[test]
    fn send_encodes_notation_for_the_current_modes() {
        let legacy = TerminalModes::default();
        let out = encode_send(&notation("echo hi<CR>"), 0, &legacy).unwrap();
        assert_eq!(joined(out), b"echo hi\r");
        let app = TerminalModes {
            application_cursor: true,
            ..TerminalModes::default()
        };
        assert_eq!(
            joined(encode_send(&notation("<Up>"), 0, &app).unwrap()),
            b"\x1bOA"
        );
        let kitty = TerminalModes {
            kitty_flags: 1,
            ..TerminalModes::default()
        };
        assert_eq!(
            joined(encode_send(&notation("<C-S-c>"), 0, &kitty).unwrap()),
            b"\x1b[99;6u"
        );
        let err = encode_send(&notation("<C-S-c>"), 0, &legacy).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedKey);
        let err = encode_send(&notation("<Foo>"), 0, &legacy).unwrap_err();
        assert_eq!(err.code, ErrorCode::UnknownKey);
    }

    #[test]
    fn send_with_delay_splits_text_per_character() {
        let out = encode_send(&notation("ab<Tab>"), 5, &TerminalModes::default()).unwrap();
        assert_eq!(out, vec![b"a".to_vec(), b"b".to_vec(), b"\t".to_vec()]);
        let err = encode_send(&notation("a"), MAX_DELAY_MS + 1, &TerminalModes::default());
        assert_eq!(err.unwrap_err().code, ErrorCode::InvalidInput);
    }

    #[test]
    fn type_is_literal_and_uses_bracketed_paste() {
        let text = |t: &str, paste| SendPayload::Text {
            text: t.into(),
            paste,
        };
        let plain = TerminalModes::default();
        assert_eq!(
            joined(encode_send(&text(r"C:\new\x41", PasteMode::Auto), 0, &plain).unwrap()),
            br"C:\new\x41"
        );
        let paste = TerminalModes {
            bracketed_paste: true,
            ..TerminalModes::default()
        };
        assert_eq!(
            joined(encode_send(&text("a\nb", PasteMode::Auto), 0, &paste).unwrap()),
            b"\x1b[200~a\rb\x1b[201~"
        );
        assert_eq!(
            joined(encode_send(&text("ab", PasteMode::Auto), 0, &paste).unwrap()),
            b"ab"
        );
        assert_eq!(
            joined(encode_send(&text("a\nb", PasteMode::Never), 0, &paste).unwrap()),
            b"a\rb"
        );
        let big = "x".repeat(MAX_INPUT_BYTES + 1);
        assert!(encode_send(&text(&big, PasteMode::Auto), 0, &plain).is_err());
    }

    #[test]
    fn press_keys_repeat_and_one_chunk_per_key() {
        let plain = TerminalModes::default();
        assert_eq!(
            encode_send(&keys(&["Tab", "<Tab>", "Enter"], 1), 0, &plain).unwrap(),
            encode_send(&keys(&["Tab", "Tab", "Enter"], 1), 0, &plain).unwrap()
        );
        assert!(encode_send(&keys(&["Tab Tab"], 1), 0, &plain).is_err());
        assert_eq!(
            joined(encode_send(&keys(&["Down"], 3), 0, &plain).unwrap()),
            b"\x1b[B\x1b[B\x1b[B"
        );
        assert_eq!(
            joined(encode_send(&keys(&["S-Tab"], 1), 0, &plain).unwrap()),
            b"\x1b[Z"
        );
        let err = encode_send(&keys(&["Ctrl+x"], 1), 0, &plain).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }

    fn mouse(encoding: MouseEncoding) -> TerminalModes {
        TerminalModes {
            mouse_mode: MouseMode::PressRelease,
            mouse_encoding: encoding,
            ..TerminalModes::default()
        }
    }

    #[test]
    fn click_checks_bounds_and_mouse_mode() {
        let sgr = mouse(MouseEncoding::Sgr);
        assert_eq!(
            encode_click_at((2, 5), SIZE, MouseButton::Left, false, &sgr).unwrap(),
            b"\x1b[<0;6;3M\x1b[<0;6;3m"
        );
        assert_eq!(
            encode_click_at((0, 0), SIZE, MouseButton::Right, false, &sgr).unwrap(),
            b"\x1b[<2;1;1M\x1b[<2;1;1m"
        );
        let x10 = mouse(MouseEncoding::Default);
        assert_eq!(
            encode_click_at((0, 0), SIZE, MouseButton::Left, false, &x10).unwrap(),
            b"\x1b[M !!\x1b[M#!!"
        );
        let err = encode_click_at((24, 0), SIZE, MouseButton::Left, false, &sgr).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        let err = encode_click_at((0, 80), SIZE, MouseButton::Left, false, &sgr).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
        let err = encode_click_at(
            (1, 1),
            SIZE,
            MouseButton::Left,
            false,
            &TerminalModes::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::MouseNotEnabled);
    }

    #[test]
    fn scroll_prefers_wheel_then_arrows_then_refuses() {
        let wheel = encode_scroll(ScrollDirection::Up, 2, SIZE, &mouse(MouseEncoding::Sgr));
        assert_eq!(wheel.unwrap(), b"\x1b[<64;41;13M\x1b[<64;41;13M");
        let alt = TerminalModes {
            alternate_screen: true,
            ..TerminalModes::default()
        };
        assert_eq!(
            encode_scroll(ScrollDirection::Down, 3, SIZE, &alt).unwrap(),
            b"\x1b[B\x1b[B\x1b[B"
        );
        let alt_app = TerminalModes {
            application_cursor: true,
            ..alt
        };
        assert_eq!(
            encode_scroll(ScrollDirection::Up, 1, SIZE, &alt_app).unwrap(),
            b"\x1bOA"
        );
        let err = encode_scroll(ScrollDirection::Up, 1, SIZE, &TerminalModes::default());
        assert_eq!(err.unwrap_err().code, ErrorCode::NotSupported);
        let err = encode_scroll(ScrollDirection::Up, 0, SIZE, &alt);
        assert_eq!(err.unwrap_err().code, ErrorCode::InvalidInput);
        let err = encode_scroll(ScrollDirection::Up, MAX_SCROLL_AMOUNT + 1, SIZE, &alt);
        assert_eq!(err.unwrap_err().code, ErrorCode::InvalidInput);
    }
}
