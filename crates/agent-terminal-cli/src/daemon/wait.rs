//! Waiting for screen conditions: `wait` and the observe flags of the input
//! commands (`--until`, `--until-regex`, `--until-change`, `--settle`).
//!
//! [`wait_for`] is event-driven: it re-checks the screen on every change
//! notification of the session's watch channel (plus a safety tick) and wakes
//! exactly when a stability window would end. It runs over the narrow
//! [`WaitSource`] seam: [`Session`] in production, a scripted fake in tests.
//!
//! Exited sessions (spec §1.2): the status is read before the screen, so once
//! it says "exited" the screen is final. An unmet text/regex/change condition
//! then fails with [`Unmet::Exited`] instead of waiting for the timeout.

use std::time::{Duration, Instant};

use agent_terminal_core::error::ApiError;
use agent_terminal_core::protocol::{Observe, WaitCondition};
use tokio::sync::watch;

use crate::daemon::session::{ScreenRead, Session, SessionStatus, SAFETY_TICK};

/// Compiled-regex size limit, to bound compilation cost.
const REGEX_SIZE_LIMIT_BYTES: usize = 256 * 1024;

/// What [`wait_for`] needs from a session.
pub trait WaitSource {
    /// Change-generation receiver.
    fn subscribe(&self) -> watch::Receiver<u64>;
    /// Lifecycle status.
    fn status(&self) -> SessionStatus;
    /// Hash, text (when `with_text`) and last-change time, from one lock.
    fn read_screen(&self, with_text: bool) -> ScreenRead;
}

impl WaitSource for Session {
    fn subscribe(&self) -> watch::Receiver<u64> {
        Session::subscribe(self)
    }

    fn status(&self) -> SessionStatus {
        Session::status(self)
    }

    fn read_screen(&self, with_text: bool) -> ScreenRead {
        Session::read_screen(self, with_text)
    }
}

/// How a text pattern is matched against screen text.
#[derive(Debug, Clone)]
pub enum Matcher {
    Literal(String),
    Regex(regex::Regex),
}

impl Matcher {
    /// A literal matcher, or a compiled regex (`INVALID_INPUT` if it does
    /// not compile).
    pub fn build(pattern: &str, use_regex: bool) -> Result<Self, ApiError> {
        if !use_regex {
            return Ok(Matcher::Literal(pattern.to_string()));
        }
        regex::RegexBuilder::new(pattern)
            .size_limit(REGEX_SIZE_LIMIT_BYTES)
            .build()
            .map(Matcher::Regex)
            .map_err(|e| {
                ApiError::invalid_input_with_suggestion(
                    format!("Invalid regex pattern: {e}"),
                    "Check the regex syntax (Rust regex); use plain TEXT for a literal match",
                )
            })
    }

    /// The matched substring, if the pattern is present in `text`.
    pub fn find(&self, text: &str) -> Option<String> {
        match self {
            Matcher::Literal(needle) => text.contains(needle.as_str()).then(|| needle.clone()),
            Matcher::Regex(re) => re.find(text).map(|m| m.as_str().to_string()),
        }
    }

    fn describe(&self) -> String {
        match self {
            Matcher::Literal(needle) => format!("'{needle}'"),
            Matcher::Regex(re) => format!("regex /{}/", re.as_str()),
        }
    }
}

/// The condition to satisfy first.
#[derive(Debug, Clone)]
pub enum Primary {
    /// Text present (or, with `gone`, absent).
    Text { matcher: Matcher, gone: bool },
    /// Screen hash differs from `baseline`.
    Change { baseline: String },
    /// The process has exited.
    Exit,
}

impl Primary {
    fn describe(&self) -> String {
        match self {
            Primary::Text { matcher, gone } => format!(
                "{} to {}",
                matcher.describe(),
                if *gone { "disappear" } else { "appear" }
            ),
            Primary::Change { .. } => "the screen to change".to_string(),
            Primary::Exit => "the process to exit".to_string(),
        }
    }
}

/// A full wait: an optional primary condition, then an optional stability
/// window.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub primary: Option<Primary>,
    /// Screen unchanged for this long (after the primary condition).
    pub stable: Option<Duration>,
    /// Quiet time is never counted from before this instant (send time for
    /// `--settle`).
    pub quiet_floor: Option<Instant>,
}

impl Plan {
    /// What is being waited for, for messages.
    pub fn describe(&self, primary_met: bool) -> String {
        match (&self.primary, self.stable) {
            (Some(p), _) if !primary_met => p.describe(),
            (_, Some(d)) => format!("the screen to be stable for {} ms", d.as_millis()),
            (Some(p), None) => p.describe(),
            (None, None) => "nothing".to_string(),
        }
    }

    /// The plan for `wait`. `last_input_hash` / `current_hash` give the
    /// default `--change` baseline.
    pub fn for_wait(
        condition: &WaitCondition,
        last_input_hash: impl FnOnce() -> Option<String>,
        current_hash: impl FnOnce() -> String,
    ) -> Result<Self, ApiError> {
        condition.validate()?;
        let primary = if let Some(text) = &condition.text {
            Some(Primary::Text {
                matcher: Matcher::build(text, false)?,
                gone: condition.gone,
            })
        } else if let Some(re) = &condition.regex {
            Some(Primary::Text {
                matcher: Matcher::build(re, true)?,
                gone: condition.gone,
            })
        } else if condition.change {
            let baseline = match &condition.change_from {
                Some(hash) => hash.to_ascii_lowercase(),
                None => last_input_hash().unwrap_or_else(current_hash),
            };
            Some(Primary::Change { baseline })
        } else if condition.exit {
            Some(Primary::Exit)
        } else {
            None
        };
        Ok(Self {
            primary,
            stable: condition.stable_ms.map(Duration::from_millis),
            quiet_floor: None,
        })
    }
}

/// An observe plan whose `--until-change` baseline is only known once the
/// input has been written. Built (and validated) before sending, so a bad
/// regex never sends input.
#[derive(Debug, Clone)]
pub struct ObservePlan {
    matcher: Option<Matcher>,
    until_change: bool,
    settle: Option<Duration>,
}

impl ObservePlan {
    pub fn new(observe: &Observe) -> Result<Self, ApiError> {
        observe.validate()?;
        let matcher = match (&observe.until, &observe.until_regex) {
            (Some(text), _) => Some(Matcher::build(text, false)?),
            (None, Some(re)) => Some(Matcher::build(re, true)?),
            (None, None) => None,
        };
        Ok(Self {
            matcher,
            until_change: observe.until_change,
            settle: observe.settle_ms.map(Duration::from_millis),
        })
    }

    /// The plan, given the pre-input hash and when the input was sent.
    pub fn after_input(self, pre_hash: String, sent_at: Instant) -> Plan {
        let primary = match (self.matcher, self.until_change) {
            (Some(matcher), _) => Some(Primary::Text {
                matcher,
                gone: false,
            }),
            (None, true) => Some(Primary::Change { baseline: pre_hash }),
            (None, false) => None,
        };
        Plan {
            primary,
            stable: self.settle,
            quiet_floor: Some(sent_at),
        }
    }
}

/// A satisfied wait.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub matched: Option<String>,
    pub hash: String,
    /// Status when the wait ended.
    pub status: SessionStatus,
}

/// Why a wait failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unmet {
    /// The deadline passed.
    Timeout { primary_met: bool },
    /// The process exited and the condition can no longer be met.
    Exited(SessionStatus),
}

impl Unmet {
    /// The error to report. `input_sent` marks waits that follow an input
    /// command: the message then says the input was delivered.
    pub fn into_error(
        self,
        plan: &Plan,
        session: &str,
        elapsed: Duration,
        input_sent: bool,
    ) -> ApiError {
        let prefix = if input_sent {
            "input was sent, but "
        } else {
            ""
        };
        match self {
            Unmet::Timeout { primary_met } => {
                let message = format!(
                    "{prefix}timed out after {} ms waiting for {}",
                    elapsed.as_millis(),
                    plan.describe(primary_met)
                );
                ApiError::timeout(
                    capitalize(&message),
                    "Raise -t/--timeout, or look at the screen with 'agent-terminal snapshot'",
                )
            }
            Unmet::Exited(status) => ApiError::session_exited(
                session,
                format!(
                    "{}; {prefix}{} can no longer happen",
                    status.describe(),
                    plan.describe(false)
                ),
            ),
        }
    }
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Wait until `plan` is satisfied or `deadline` passes.
pub async fn wait_for<S: WaitSource + ?Sized>(
    source: &S,
    plan: &Plan,
    deadline: Instant,
) -> Result<Outcome, Unmet> {
    let mut changes = source.subscribe();
    let with_text = matches!(plan.primary, Some(Primary::Text { .. }));
    let mut primary_met = plan.primary.is_none();
    let mut matched = None;
    let quiet_from = |changed_at: Instant| match plan.quiet_floor {
        Some(floor) => floor.max(changed_at),
        None => changed_at,
    };
    let mut quiet_since: Option<Instant> = None;
    let mut last_hash: Option<String> = None;

    loop {
        changes.borrow_and_update();
        // Status before screen: "exited" means the screen read next is final.
        let status = source.status();
        let ScreenRead {
            hash,
            text,
            changed_at,
        } = source.read_screen(with_text && !primary_met);
        let now = Instant::now();
        // Quiet time restarts at the recorded change time, read together
        // with the screen: on the first check, and whenever the hash moved
        // (no-op output that leaves the hash alone does not restart it).
        if quiet_since.is_none() || last_hash.as_ref().is_some_and(|h| *h != hash) {
            quiet_since = Some(quiet_from(changed_at));
        }
        last_hash = Some(hash.clone());
        let quiet_since = quiet_since.unwrap_or(now);

        if !primary_met {
            primary_met = match plan.primary.as_ref() {
                Some(Primary::Text { matcher, gone }) => {
                    let found = matcher.find(text.as_deref().unwrap_or_default());
                    let met = found.is_some() != *gone;
                    if met {
                        matched = found;
                    }
                    met
                }
                Some(Primary::Change { baseline }) => hash != *baseline,
                Some(Primary::Exit) => !status.is_running(),
                None => true,
            };
        }

        let mut wake = (now + SAFETY_TICK).min(deadline);
        if primary_met {
            let stable_due = plan.stable.map(|d| quiet_since + d);
            match stable_due {
                // An exited screen never changes again: it is stable.
                Some(due) if due > now && status.is_running() => wake = wake.min(due),
                _ => {
                    return Ok(Outcome {
                        matched,
                        hash,
                        status,
                    })
                }
            }
        } else if !status.is_running() {
            return Err(Unmet::Exited(status));
        }

        if now >= deadline {
            return Err(Unmet::Timeout { primary_met });
        }
        let pause = wake.saturating_duration_since(Instant::now());
        match tokio::time::timeout(pause, changes.changed()).await {
            Ok(Ok(())) | Err(_) => {}
            // Sender gone: nothing will change any more; just tick.
            Ok(Err(_)) => tokio::time::sleep(pause).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use agent_terminal_core::error::ErrorCode;

    use super::*;

    #[test]
    fn matcher_literal_and_regex() {
        let m = Matcher::build("a.c", false).unwrap();
        assert_eq!(m.find("abc"), None);
        assert_eq!(m.find("xa.cy"), Some("a.c".to_string()));
        let re = Matcher::build("error|warning", true).unwrap();
        assert_eq!(re.find("a warning"), Some("warning".to_string()));
        assert_eq!(re.find("clean"), None);
        let err = Matcher::build("(unclosed", true).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }

    /// Scripted screen: each read pops the next frame (then repeats the last)
    /// and signals a change while frames remain.
    struct Fake {
        frames: Mutex<VecDeque<(&'static str, &'static str)>>,
        last: Mutex<(&'static str, &'static str)>,
        changes: watch::Sender<u64>,
        status: Mutex<SessionStatus>,
        exit_after_frames: bool,
        last_change: Mutex<Instant>,
    }

    impl Fake {
        /// Frames are `(hash, text)`.
        fn new(frames: &[(&'static str, &'static str)]) -> Self {
            Self {
                frames: Mutex::new(frames.iter().copied().collect()),
                last: Mutex::new(("0", "")),
                changes: watch::channel(0).0,
                status: Mutex::new(SessionStatus::Running),
                exit_after_frames: false,
                last_change: Mutex::new(Instant::now()),
            }
        }

        fn exited() -> SessionStatus {
            SessionStatus::Exited {
                code: Some(3),
                signal: None,
                at: chrono::Utc::now(),
            }
        }

        fn exit_now(self) -> Self {
            *self.status.lock().unwrap() = Self::exited();
            self
        }

        fn exit_when_done(mut self) -> Self {
            self.exit_after_frames = true;
            self
        }
    }

    impl WaitSource for Fake {
        fn subscribe(&self) -> watch::Receiver<u64> {
            self.changes.subscribe()
        }

        fn status(&self) -> SessionStatus {
            self.status.lock().unwrap().clone()
        }

        fn read_screen(&self, with_text: bool) -> ScreenRead {
            let mut q = self.frames.lock().unwrap();
            if let Some(frame) = q.pop_front() {
                *self.last.lock().unwrap() = frame;
            }
            if q.is_empty() {
                if self.exit_after_frames {
                    *self.status.lock().unwrap() = Self::exited();
                }
            } else {
                self.changes.send_modify(|g| *g += 1);
            }
            let (hash, text) = *self.last.lock().unwrap();
            ScreenRead {
                hash: hash.to_string(),
                text: with_text.then(|| text.to_string()),
                changed_at: *self.last_change.lock().unwrap(),
            }
        }
    }

    fn text(t: &str, gone: bool) -> Plan {
        Plan {
            primary: Some(Primary::Text {
                matcher: Matcher::build(t, false).unwrap(),
                gone,
            }),
            ..Plan::default()
        }
    }

    fn soon(ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(ms)
    }

    #[tokio::test]
    async fn text_matches_on_a_later_frame_event_driven() {
        let fake = Fake::new(&[("1", "a"), ("2", "b"), ("3", "c"), ("4", "Ready")]);
        let start = Instant::now();
        let out = wait_for(&fake, &text("Ready", false), soon(5000))
            .await
            .unwrap();
        assert_eq!(out.matched.as_deref(), Some("Ready"));
        assert_eq!(out.hash, "4");
        assert!(start.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn gone_waits_for_absence() {
        let fake = Fake::new(&[("1", "Loading"), ("2", "Loading"), ("3", "Done")]);
        let out = wait_for(&fake, &text("Loading", true), soon(2000))
            .await
            .unwrap();
        assert_eq!(out.hash, "3");
        assert_eq!(out.matched, None);
    }

    #[tokio::test]
    async fn timeout_reports_which_phase() {
        let fake = Fake::new(&[("1", "idle")]);
        let err = wait_for(&fake, &text("NEVER", false), soon(50))
            .await
            .unwrap_err();
        assert_eq!(err, Unmet::Timeout { primary_met: false });
    }

    #[tokio::test]
    async fn change_detects_a_different_hash() {
        let fake = Fake::new(&[("aaa", ""), ("aaa", ""), ("bbb", "")]);
        let plan = Plan {
            primary: Some(Primary::Change {
                baseline: "aaa".into(),
            }),
            ..Plan::default()
        };
        assert_eq!(
            wait_for(&fake, &plan, soon(2000)).await.unwrap().hash,
            "bbb"
        );
    }

    #[tokio::test]
    async fn stable_alone_waits_for_quiet() {
        let fake = Fake::new(&[("1", "")]);
        let plan = Plan {
            stable: Some(Duration::from_millis(80)),
            quiet_floor: Some(Instant::now()),
            ..Plan::default()
        };
        let start = Instant::now();
        wait_for(&fake, &plan, soon(2000)).await.unwrap();
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(80), "{took:?}");
        assert!(
            took < Duration::from_millis(250),
            "woken at the window end, not the tick: {took:?}"
        );
    }

    #[tokio::test]
    async fn stable_on_a_perpetually_changing_screen_times_out() {
        let frames: Vec<(&'static str, &'static str)> = ["1", "2", "3", "4", "5", "6", "7", "8"]
            .iter()
            .map(|h| (*h, ""))
            .collect();
        let fake = Fake::new(&frames);
        // Keep changing for the whole budget: re-signal on a timer.
        let ticker = fake.changes.clone();
        let task = tokio::spawn(async move {
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(10)).await;
                ticker.send_modify(|g| *g += 1);
            }
        });
        let plan = Plan {
            stable: Some(Duration::from_millis(500)),
            ..Plan::default()
        };
        // The fake's last change is "now", so 500 ms of quiet cannot happen
        // within a 100 ms budget.
        let err = wait_for(&fake, &plan, soon(100)).await.unwrap_err();
        assert_eq!(err, Unmet::Timeout { primary_met: true });
        task.abort();
    }

    #[tokio::test]
    async fn stable_counts_from_the_change_time_read_with_the_screen() {
        // Last change a second ago: already stable, no waiting.
        let fake = Fake::new(&[("1", "")]);
        *fake.last_change.lock().unwrap() = Instant::now() - Duration::from_secs(1);
        let plan = Plan {
            stable: Some(Duration::from_millis(500)),
            ..Plan::default()
        };
        let start = Instant::now();
        wait_for(&fake, &plan, soon(2000)).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(100));

        // A change recorded just now (read in the same call as the screen)
        // starts the window, even if older than the wait start would suggest.
        let fake = Fake::new(&[("1", "")]);
        *fake.last_change.lock().unwrap() = Instant::now();
        let start = Instant::now();
        wait_for(&fake, &plan, soon(2000)).await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(450));

        // The floor (send time) wins over an older change.
        let fake = Fake::new(&[("1", "")]);
        *fake.last_change.lock().unwrap() = Instant::now() - Duration::from_secs(1);
        let plan = Plan {
            quiet_floor: Some(Instant::now()),
            stable: Some(Duration::from_millis(100)),
            ..Plan::default()
        };
        let start = Instant::now();
        wait_for(&fake, &plan, soon(2000)).await.unwrap();
        assert!(start.elapsed() >= Duration::from_millis(90));
    }

    #[tokio::test]
    async fn exited_session_checks_the_final_screen_once() {
        let fake = Fake::new(&[("1", "bye")]).exit_now();
        let out = wait_for(&fake, &text("bye", false), soon(5000))
            .await
            .unwrap();
        assert_eq!(out.matched.as_deref(), Some("bye"));

        let fake = Fake::new(&[("1", "bye")]).exit_now();
        let start = Instant::now();
        let err = wait_for(&fake, &text("NEVER", false), soon(5000))
            .await
            .unwrap_err();
        assert!(matches!(err, Unmet::Exited(_)));
        assert!(start.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn exit_returns_the_status_and_stable_is_immediate_after_exit() {
        let fake = Fake::new(&[("1", ""), ("2", "")]).exit_when_done();
        let plan = Plan {
            primary: Some(Primary::Exit),
            stable: Some(Duration::from_secs(10)),
            ..Plan::default()
        };
        let out = wait_for(&fake, &plan, soon(2000)).await.unwrap();
        assert!(!out.status.is_running());
    }

    #[test]
    fn wait_plan_change_baseline_precedence() {
        let change = WaitCondition {
            change: true,
            ..WaitCondition::default()
        };
        let baseline = |plan: Plan| match plan.primary {
            Some(Primary::Change { baseline }) => baseline,
            other => panic!("{other:?}"),
        };
        let p = Plan::for_wait(&change, || Some("input".into()), || "now".into()).unwrap();
        assert_eq!(baseline(p), "input");
        let p = Plan::for_wait(&change, || None, || "now".into()).unwrap();
        assert_eq!(baseline(p), "now");
        let explicit = WaitCondition {
            change_from: Some("0123456789ABCDEF".into()),
            ..change
        };
        let p = Plan::for_wait(&explicit, || Some("input".into()), || "now".into()).unwrap();
        assert_eq!(baseline(p), "0123456789abcdef");
    }

    #[test]
    fn observe_plan_rejects_bad_regex_before_sending() {
        let observe = Observe {
            until_regex: Some("(".into()),
            ..Observe::default()
        };
        assert!(ObservePlan::new(&observe).is_err());
        let observe = Observe {
            until_change: true,
            settle_ms: Some(10),
            ..Observe::default()
        };
        let plan = ObservePlan::new(&observe)
            .unwrap()
            .after_input("pre".into(), Instant::now());
        assert!(
            matches!(plan.primary, Some(Primary::Change { ref baseline }) if baseline == "pre")
        );
        assert_eq!(plan.stable, Some(Duration::from_millis(10)));
    }

    #[test]
    fn timeout_message_says_the_input_was_sent() {
        let plan = text("hi", false);
        let err = Unmet::Timeout { primary_met: false }.into_error(
            &plan,
            "s",
            Duration::from_millis(10),
            true,
        );
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(
            err.message.starts_with("Input was sent, but timed out"),
            "{}",
            err.message
        );
        assert!(err.message.contains("'hi' to appear"));
        let err = Unmet::Exited(Fake::exited()).into_error(&plan, "s", Duration::ZERO, false);
        assert_eq!(err.code, ErrorCode::SessionExited);
    }
}
