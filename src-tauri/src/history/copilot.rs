//! GitHub Copilot CLI logs each session to `session-state/<id>/events.jsonl`. Current versions record
//! every call; older ones only total each model when the session ends.

use std::collections::BTreeMap;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::{contains, files, parse_ts, scan_jsonl};
use crate::{
    paths,
    store::{Event, Store},
};

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// Calls were recorded one by one, so the closing totals would count them twice.
    has_records: bool,
}

#[derive(Deserialize)]
struct Line {
    r#type: String,
    id: Option<String>,
    timestamp: String,
    data: Data,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Data {
    usage: Option<Record>,
    #[serde(default)]
    model_metrics: BTreeMap<String, Metrics>,
}

#[derive(Deserialize)]
struct Record {
    model: Option<String>,
    accounting: Option<Accounting>,
    #[serde(flatten)]
    tokens: Tokens,
}

/// Identifies a call even when a resumed session's file repeats it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accounting {
    source_session_id: String,
    sequence: u64,
}

#[derive(Deserialize)]
struct Metrics {
    usage: Option<Tokens>,
}

/// `input_tokens` includes both cache figures, and `output_tokens` includes reasoning.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    cache_write_tokens: u64,
}

pub fn collect(store: &mut Store) -> Result<()> {
    let home = std::env::var_os("COPILOT_HOME")
        .map_or_else(|| paths::home().join(".copilot"), Into::into);
    for path in files(&home.join("session-state"), &["jsonl"]) {
        if path.file_name().is_some_and(|name| name == "events.jsonl") {
            let session = path
                .parent()
                .and_then(|p| p.file_name())
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            scan_jsonl(store, &path, |state: &mut State, line, out| {
                parse(state, &session, line, out)
            })?;
        }
    }
    Ok(())
}

fn parse(state: &mut State, session: &str, line: &[u8], out: &mut Vec<Event>) {
    if !contains(line, "\"session.usage_record\"") && !contains(line, "\"session.shutdown\"") {
        return;
    }
    let Ok(Line { r#type, id, timestamp, data }) = serde_json::from_slice(line) else {
        return;
    };
    let Some(ts_ms) = parse_ts(&timestamp) else {
        return;
    };
    let id = id.unwrap_or(timestamp);
    match r#type.as_str() {
        "session.usage_record" => {
            let Some(record) = data.usage else { return };
            state.has_records = true;
            let key = match record.accounting {
                Some(a) => format!("copilot:{}:{}", a.source_session_id, a.sequence),
                None => format!("copilot:{session}:{id}"),
            };
            let model = record.model.unwrap_or_else(|| "unknown".to_owned());
            out.push(event(key, model, ts_ms, true, &record.tokens));
        }
        "session.shutdown" if !state.has_records => {
            for (model, metrics) in data.model_metrics {
                if let Some(tokens) = metrics.usage {
                    // A whole session's total, logged when it ended, so not the time of any call.
                    out.push(event(format!("copilot:{session}:{id}:{model}"), model, ts_ms, false, &tokens));
                }
            }
        }
        _ => {}
    }
}

fn event(key: String, model: String, ts_ms: i64, timed: bool, tokens: &Tokens) -> Event {
    Event {
        key,
        provider: "copilot",
        surface: "CLI".to_owned(),
        model,
        ts_ms,
        timed,
        input: tokens
            .input_tokens
            .saturating_sub(tokens.cache_read_tokens + tokens.cache_write_tokens),
        cache_read: tokens.cache_read_tokens,
        cache_write: tokens.cache_write_tokens,
        output: tokens.output_tokens,
        cost_usd: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHUTDOWN: &str = r#"{"type":"session.shutdown","id":"e9","timestamp":"2026-12-05T09:00:00.000Z","data":{"modelMetrics":{"gpt-5":{"usage":{"inputTokens":100,"outputTokens":50,"cacheReadTokens":10,"cacheWriteTokens":20,"reasoningTokens":5}}}}}"#;
    const RECORD: &str = r#"{"type":"session.usage_record","id":"e1","timestamp":"2026-12-05T08:00:00.000Z","data":{"usage":{"model":"gpt-5","inputTokens":100,"outputTokens":50,"cacheReadTokens":10,"accounting":{"sourceSessionId":"s","sequence":1}}}}"#;

    #[test]
    fn uses_closing_totals_only_without_call_records() {
        let mut out = Vec::new();
        parse(&mut State::default(), "s", SHUTDOWN.as_bytes(), &mut out);
        assert_eq!((out[0].input, out[0].cache_read, out[0].output), (70, 10, 50));
        assert!(!out[0].timed, "a session total is not the time of a call");

        let (mut state, mut out) = (State::default(), Vec::new());
        parse(&mut state, "s", RECORD.as_bytes(), &mut out);
        parse(&mut state, "s", SHUTDOWN.as_bytes(), &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "copilot:s:1");
        assert!(out[0].timed);
    }
}
