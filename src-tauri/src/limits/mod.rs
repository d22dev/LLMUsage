//! Live plan limits, read with the sign-in each agent already keeps on this computer.
//!
//! Those sign-ins are only ever read. Renewing one would replace the agent's own refresh token and
//! could sign the user out of it, so an expired sign-in waits for the agent to renew it.

mod antigravity;
mod claude;
mod codex;
mod copilot;
mod cursor;

use std::{
    collections::HashMap,
    io::Read,
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::store::Store;

const HOUR_MS: i64 = 3_600_000;
const SESSION_MS: i64 = 5 * HOUR_MS;
const WEEK_MS: i64 = 7 * 24 * HOUR_MS;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reading {
    pub plan: Option<String>,
    pub limits: Vec<Limit>,
    /// Values without a limit, such as a credit balance.
    pub extras: Vec<Extra>,
    pub read_at: i64,
    /// Why this is not a live reading from the last check.
    pub problem: Option<String>,
    /// Which sign-in this was read with, as in `Check`.
    #[serde(default)]
    pub account: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    pub name: String,
    pub used_percent: f64,
    pub resets_at: Option<i64>,
    /// The window's length, which with `resets_at` gives the pace.
    pub window_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extra {
    pub name: String,
    pub value: String,
}

#[derive(Debug)]
pub struct Failure {
    message: String,
    retry_after_ms: Option<i64>,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), retry_after_ms: None }
    }
}

struct Check {
    live: Result<Reading, Failure>,
    /// The agent's own last record of its limits, for when the live read fails.
    logged: Option<Reading>,
    /// Which sign-in was read, for agents that can have several. A saved reading from another one
    /// belongs to a different account, so it is never shown in place of this one.
    account: Option<String>,
}

/// Checks run at most this often per provider, unless one asks to wait longer.
#[derive(Default)]
pub struct Backoff(HashMap<&'static str, i64>);

pub fn key(provider: &str) -> String {
    format!("limits:{provider}")
}

/// Reads every signed-in provider at once and saves the results.
pub fn refresh(store: &Store, backoff: &mut Backoff) -> Result<()> {
    type Read = Box<dyn FnOnce() -> Option<Check> + Send>;
    let codex_logged: Vec<_> = crate::paths::codex_homes()
        .into_iter()
        .map(|home| {
            let logged = store.get(&crate::history::codex_logged_limits_key(&home));
            (home, logged)
        })
        .collect();
    let reads: [(&'static str, Read); 5] = [
        ("claude", Box::new(claude::check)),
        ("codex", Box::new(move || codex::check(codex_logged))),
        ("antigravity", Box::new(antigravity::check)),
        ("cursor", Box::new(cursor::check)),
        ("copilot", Box::new(copilot::check)),
    ];
    let now = Utc::now().timestamp_millis();
    let running: Vec<_> = reads
        .into_iter()
        .filter(|(provider, _)| backoff.0.get(provider).is_none_or(|until| *until <= now))
        .map(|(provider, read)| (provider, std::thread::spawn(read)))
        .collect();
    for (provider, thread) in running {
        let Ok(result) = thread.join() else { continue };
        let Some(check) = result else {
            store.set(&key(provider), &None::<Reading>)?; // Signed out or uninstalled.
            continue;
        };
        if let Err(Failure { retry_after_ms: Some(wait), .. }) = &check.live {
            backoff.0.insert(provider, now + wait);
        }
        let previous = store
            .get::<Option<Reading>>(&key(provider))
            .flatten()
            .filter(|previous| previous.account == check.account);
        store.set(&key(provider), &Some(settle(check, previous, now)))?;
    }
    Ok(())
}

/// A failed live read keeps the newest values known, and says why they are not live.
fn settle(check: Check, previous: Option<Reading>, now: i64) -> Reading {
    let failure = match check.live {
        Ok(reading) => return Reading { account: check.account, ..reading },
        Err(failure) => failure,
    };
    let mut newest = match (previous, check.logged) {
        (Some(previous), Some(mut logged)) if logged.read_at > previous.read_at => {
            // A log can leave out what the last live read knew.
            logged.plan = logged.plan.or(previous.plan);
            for limit in logged.limits.iter_mut().filter(|l| l.resets_at.is_none()) {
                limit.resets_at = previous
                    .limits
                    .iter()
                    .find(|p| p.name == limit.name)
                    .and_then(|p| p.resets_at)
                    .filter(|at| *at > now);
            }
            logged
        }
        (Some(previous), _) => previous,
        (None, logged) => logged.unwrap_or_default(),
    };
    newest.problem = Some(failure.message);
    newest.account = check.account;
    newest
}

#[derive(Debug, PartialEq)]
enum RunError {
    NotStarted,
    TooSlow,
}

/// Runs a command with no window and no input, and returns how it exited and what it printed. Its
/// output is read while it runs, so a long answer cannot fill the pipe and stall it. If it takes
/// longer than `timeout` it is stopped, so a stuck command cannot hold up the other checks.
fn run(mut command: Command, timeout: Duration) -> Result<(ExitStatus, Vec<u8>), RunError> {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|_| RunError::NotStarted)?;
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let (sender, output) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let deadline = Instant::now() + timeout;
    let stop = |child: &mut std::process::Child| {
        let _ = child.kill();
        let _ = child.wait();
        RunError::TooSlow
    };
    // The output ends when the command closes it, which is normally when it exits.
    let Ok(bytes) = output.recv_timeout(timeout) else {
        return Err(stop(&mut child));
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok((status, bytes)),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => return Err(stop(&mut child)),
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .max_redirects(0) // A sign-in must never follow a redirect to another host.
        .user_agent(concat!("LLMUsage/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Turns a response into JSON, or a message a person can act on. `app` is what renews the sign-in.
fn json(
    app: &str,
    response: Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<Value, Failure> {
    let mut response =
        response.map_err(|_| Failure::new(format!("Couldn't reach {app}'s usage service.")))?;
    match response.status().as_u16() {
        200..=299 => response
            .body_mut()
            .read_json()
            .map_err(|_| Failure::new(format!("{app} sent usage data this version can't read."))),
        401 | 403 => Err(expired(app)),
        429 => {
            let seconds = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<i64>().ok())
                .unwrap_or(0)
                .clamp(15 * 60, 6 * 3600);
            Err(Failure {
                message: format!("{app} is limiting usage checks. The next one is in {} min.", seconds / 60),
                retry_after_ms: Some(seconds * 1000),
            })
        }
        status => Err(Failure::new(format!("{app}'s usage service returned an error (HTTP {status})."))),
    }
}

fn expired(app: &str) -> Failure {
    Failure::new(format!("Sign-in expired. Use {app} once to renew it."))
}

fn unreadable(app: &str) -> Failure {
    Failure::new(format!("{app} sent usage data this version can't read."))
}

fn window_name(window_ms: i64) -> String {
    match window_ms {
        SESSION_MS => "Session".to_owned(),
        WEEK_MS => "Weekly".to_owned(),
        ms if ms % (24 * HOUR_MS) == 0 => format!("{}-day", ms / (24 * HOUR_MS)),
        ms => format!("{}-hour", ms / HOUR_MS),
    }
}

fn parse_time(value: &Value) -> Option<i64> {
    Some(
        chrono::DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}

/// A number, or a number sent as text.
fn number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// "max_20x" becomes "Max 20x".
fn title_case(raw: &str) -> String {
    raw.split(['_', ' ', '-'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The claims of a JWT, unverified: only used to read when our own copy expires.
fn jwt_expired(token: &str, now_ms: i64) -> bool {
    use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
    let expiry = token
        .split('.')
        .nth(1)
        .and_then(|part| BASE64_URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|claims| claims["exp"].as_i64());
    expiry.is_some_and(|seconds| seconds * 1000 <= now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(read_at: i64, resets_at: Option<i64>) -> Reading {
        Reading {
            read_at,
            limits: vec![Limit { name: "Weekly".into(), used_percent: 1.0, resets_at, window_ms: None }],
            ..Default::default()
        }
    }

    #[test]
    fn a_failed_read_keeps_the_newest_values() {
        let fail = || Err(Failure::new("offline"));
        let check = Check { live: fail(), logged: Some(reading(5, None)), account: None };
        assert_eq!(settle(check, Some(reading(9, None)), 10).read_at, 9);

        let check = Check { live: fail(), logged: Some(reading(12, None)), account: None };
        let kept = settle(check, Some(reading(9, Some(99))), 10);
        assert_eq!((kept.read_at, kept.limits[0].resets_at), (12, Some(99)));
        assert_eq!(kept.problem.as_deref(), Some("offline"));
    }

    fn shell(script: &str) -> Command {
        let mut command;
        if cfg!(windows) {
            command = Command::new("powershell");
            command.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        } else {
            command = Command::new("sh");
            command.args(["-c", script]);
        }
        command
    }

    #[test]
    fn a_command_that_never_answers_is_stopped() {
        let started = Instant::now();
        let never = if cfg!(windows) { "Start-Sleep -Seconds 60" } else { "sleep 60" };
        assert_eq!(run(shell(never), Duration::from_secs(3)).unwrap_err(), RunError::TooSlow);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn a_long_answer_is_read_in_full() {
        // Much more than a pipe holds, so the command would stall if nobody read it until it exited.
        let long = if cfg!(windows) { "[Console]::Out.Write('x' * 2000000)" } else { "head -c 2000000 /dev/zero | tr '\\0' x" };
        let (status, stdout) = run(shell(long), Duration::from_secs(30)).unwrap();
        assert!(status.success());
        assert_eq!(stdout.len(), 2_000_000);
    }

    #[test]
    fn a_missing_command_is_reported() {
        let missing = Command::new("llmusage-no-such-command");
        assert_eq!(run(missing, Duration::from_secs(3)).unwrap_err(), RunError::NotStarted);
    }
}
