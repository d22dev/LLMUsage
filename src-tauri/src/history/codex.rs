//! Codex writes one rollout file per thread from the CLI, the desktop app, and IDEs, and names the
//! surface in `originator`.

use std::path::Path;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{contains, files, parse_ts, read_jsonl};
use crate::{
    paths,
    store::{Event, Store},
};

/// Where the newest rate limits logged in a Codex home are kept, as `(timestamp_ms, rate_limits)`.
/// Used when a live read fails. Each home can be signed in to a different account, so each has its own.
pub fn logged_limits_key(home: &Path) -> String {
    format!("codex_logged_rate_limits:{}", home.display())
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    session: String,
    surface: String,
    model: String,
    /// The thread's cumulative tokens at the last counted call.
    counted_total: u64,
}

#[derive(Deserialize)]
struct Line {
    timestamp: String,
    r#type: String,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    r#type: Option<String>,
    // session_meta
    id: Option<String>,
    originator: Option<String>,
    // turn_context and token_usage_record
    model: Option<String>,
    // token_usage_record
    response_id: Option<String>,
    usage: Option<Tokens>,
    thread_token_usage: Option<Tokens>,
    // token_count
    info: Option<Info>,
    rate_limits: Option<Value>,
}

#[derive(Deserialize)]
struct Info {
    total_token_usage: Tokens,
    last_token_usage: Tokens,
}

/// `input_tokens` includes both cache figures, and `output_tokens` includes reasoning.
#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    cached_input_tokens: u64,
    #[serde(default)]
    cache_write_input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    total_tokens: u64,
}

pub fn collect(store: &mut Store) -> Result<()> {
    for home in paths::codex_homes() {
        let key = logged_limits_key(&home);
        let mut newest: Option<(i64, Value)> = store.get(&key);
        for folder in ["sessions", "archived_sessions"] {
            for path in files(&home.join(folder), &["jsonl"]) {
                let saved = newest.as_ref().map(|(ts, _)| *ts);
                let Some(read) = read_jsonl(store, &path, |state: &mut State, line, out| {
                    parse(state, line, out, &mut newest)
                })?
                else {
                    continue;
                };
                // Newer limits are saved with the read position past them, so neither goes without the other.
                match &newest {
                    Some(limits) if Some(limits.0) != saved => {
                        store.commit_file_and_set(&read.path, &read.file, &read.events, &key, limits)?
                    }
                    _ => store.commit_file(&read.path, &read.file, &read.events)?,
                }
            }
        }
    }
    Ok(())
}

fn parse(state: &mut State, line: &[u8], out: &mut Vec<Event>, newest: &mut Option<(i64, Value)>) {
    // Most of a rollout is message text, so look at each line's head before parsing it.
    let head = &line[..line.len().min(200)];
    let wanted = ["\"session_meta\"", "\"turn_context\"", "\"token_usage_record\"", "\"token_count\""];
    if !wanted.iter().any(|kind| contains(head, kind)) {
        return;
    }
    let Ok(Line { timestamp, r#type, payload }) = serde_json::from_slice(line) else {
        return;
    };
    let Some(ts_ms) = parse_ts(&timestamp) else {
        return;
    };
    match (r#type.as_str(), payload.r#type.as_deref()) {
        // A forked thread repeats its parent's metadata after its own.
        ("session_meta", _) if state.session.is_empty() => {
            state.session = payload.id.unwrap_or_default();
            state.surface = surface_name(payload.originator.as_deref());
        }
        ("turn_context", _) => {
            if let Some(model) = payload.model {
                state.model = model;
            }
        }
        // Newer versions log each call with its response ID, then a token_count with the same total.
        ("token_usage_record", _) => {
            let (Some(id), Some(usage)) = (payload.response_id, payload.usage) else {
                return;
            };
            if let Some(thread) = payload.thread_token_usage {
                state.counted_total = thread.total_tokens;
            }
            let model = payload.model.unwrap_or_else(|| state.model.clone());
            out.push(event(state, format!("codex:{id}"), model, ts_ms, &usage));
        }
        ("event_msg", Some("token_count")) => {
            if let Some(limits) = payload.rate_limits
                && limits["limit_id"] == "codex"
                && newest.as_ref().is_none_or(|(ts, _)| *ts < ts_ms)
            {
                *newest = Some((ts_ms, limits));
            }
            // The same count is logged again when only the rate limits changed.
            if let Some(info) = payload.info
                && info.total_token_usage.total_tokens != state.counted_total
            {
                state.counted_total = info.total_token_usage.total_tokens;
                let key = format!("codex:{}:{}", state.session, state.counted_total);
                let model = state.model.clone();
                out.push(event(state, key, model, ts_ms, &info.last_token_usage));
            }
        }
        _ => {}
    }
}

fn event(state: &State, key: String, model: String, ts_ms: i64, usage: &Tokens) -> Event {
    let cached = usage.cached_input_tokens + usage.cache_write_input_tokens;
    Event {
        key,
        provider: "codex",
        surface: state.surface.clone(),
        model,
        ts_ms,
        timed: true,
        input: usage.input_tokens.saturating_sub(cached),
        cache_read: usage.cached_input_tokens,
        cache_write: usage.cache_write_input_tokens,
        output: usage.output_tokens,
        cost_usd: 0.0,
    }
}

fn surface_name(originator: Option<&str>) -> String {
    match originator {
        None => "CLI",
        Some("Codex Desktop") => "Desktop",
        Some("codex_vscode") => "VS Code",
        Some(cli) if cli.starts_with("codex") => "CLI",
        Some(other) => other,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(lines: &[&str]) -> (Vec<Event>, Option<(i64, Value)>) {
        let (mut state, mut out, mut newest) = (State::default(), Vec::new(), None);
        for line in lines {
            parse(&mut state, line.as_bytes(), &mut out, &mut newest);
        }
        (out, newest)
    }

    const META: &str = r#"{"timestamp":"2026-12-21T22:00:00Z","type":"session_meta","payload":{"id":"s1","originator":"Codex Desktop"}}"#;
    const TURN: &str = r#"{"timestamp":"2026-12-21T22:00:01Z","type":"turn_context","payload":{"model":"gpt-6.3-astra"}}"#;
    const RECORD: &str = r#"{"timestamp":"2026-12-21T22:00:02Z","type":"token_usage_record","payload":{"response_id":"r1","model":"gpt-6.3-astra","usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":9,"total_tokens":109},"thread_token_usage":{"total_tokens":109}}}"#;
    const COUNT: &str = r#"{"timestamp":"2026-12-21T22:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":109},"last_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":9,"total_tokens":109}},"rate_limits":{"limit_id":"codex","primary":{"used_percent":1.0}}}}"#;

    #[test]
    fn counts_a_call_once_when_both_records_are_logged() {
        let (events, limits) = run(&[META, TURN, RECORD, COUNT, COUNT]);
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!((e.key.as_str(), e.surface.as_str()), ("codex:r1", "Desktop"));
        assert_eq!((e.input, e.cache_read, e.output), (40, 60, 9));
        assert_eq!(limits.unwrap().1["primary"]["used_percent"], 1.0);
    }

    #[test]
    fn falls_back_to_token_counts_from_older_versions() {
        let (events, _) = run(&[META, TURN, COUNT, COUNT]);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].model, "gpt-6.3-astra");
    }
}
