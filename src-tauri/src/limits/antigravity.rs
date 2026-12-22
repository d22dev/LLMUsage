//! Gemini limits, from Google's own `agy` CLI. They are shared with the Antigravity desktop app.

use std::{
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use chrono::Utc;
use serde_json::Value;

use super::{Check, Failure, Limit, Reading, SESSION_MS, WEEK_MS, number, parse_time, unreadable};
use crate::paths;

const APP: &str = "Antigravity";

pub fn check() -> Option<Check> {
    let program = find_cli()?;
    Some(Check { live: fetch(program), logged: None })
}

fn find_cli() -> Option<PathBuf> {
    let name = format!("agy{}", std::env::consts::EXE_SUFFIX);
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    dirs.extend(dirs::data_local_dir().map(|dir| dir.join("agy/bin")));
    dirs.push(paths::home().join(".local/bin"));
    dirs.into_iter().map(|dir| dir.join(&name)).find(|path| path.is_file())
}

fn fetch(program: PathBuf) -> Result<Reading, Failure> {
    let mut command = Command::new(program);
    command
        .args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .spawn()
        .map_err(|_| Failure::new("Couldn't start the Antigravity CLI."))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    while matches!(child.try_wait(), Ok(None)) {
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failure::new("The Antigravity CLI took too long to answer."));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let output = child.wait_with_output().map_err(|_| unreadable(APP))?;
    let body: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        Failure::new("The Antigravity CLI gave no usage. Run agy to sign in or update it.")
    })?;
    map(&body, Utc::now().timestamp_millis()).ok_or_else(|| unreadable(APP))
}

fn map(body: &Value, now: i64) -> Option<Reading> {
    let mut limits = Vec::new();
    for group in body["command"]["data"]["groups"].as_array()? {
        // "Gemini Models" and "Claude and GPT models".
        let name = group["name"].as_str()?;
        let family = name.strip_suffix(" Models").or(name.strip_suffix(" models")).unwrap_or(name);
        for bucket in group["buckets"].as_array()?.iter().filter(|b| b["disabled"] != true) {
            let (window, window_ms) = match bucket["window"].as_str()? {
                "5h" => ("session", SESSION_MS),
                "weekly" => ("weekly", WEEK_MS),
                _ => continue,
            };
            limits.push(Limit {
                name: format!("{family} {window}"),
                used_percent: 100.0 - number(&bucket["remaining_fraction"])? * 100.0,
                // An unused window can report the Unix epoch.
                resets_at: parse_time(&bucket["reset_time"]).filter(|at| *at > 0),
                window_ms: Some(window_ms),
            });
        }
    }
    limits.sort_by_key(|l| (!l.name.starts_with("Gemini"), l.window_ms));
    (!limits.is_empty()).then_some(Reading { limits, read_at: now, ..Default::default() })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn maps_remaining_to_used() {
        let body = json!({"status": "SUCCESS", "command": {"name": "usage", "data": {"groups": [
            {"name": "Claude and GPT models", "buckets": [
                {"id": "3p-5h", "window": "5h", "remaining_fraction": 1}]},
            {"name": "Gemini Models", "buckets": [
                {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.42, "reset_time": "2026-12-26T22:38:04Z"},
                {"id": "gemini-5h", "window": "5h", "remaining_fraction": 1, "reset_time": "1970-01-01T00:00:00Z"}]}
        ]}}});
        let reading = map(&body, 1).unwrap();
        let names: Vec<_> = reading.limits.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["Gemini session", "Gemini weekly", "Claude and GPT session"]);
        assert_eq!(reading.limits[1].used_percent.round(), 58.0);
        assert_eq!(reading.limits[0].resets_at, None);
    }
}
