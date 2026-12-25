//! Gemini CLI saves chats under `~/.gemini/tmp/<project>/chats`: JSONL now, one JSON document before.

use anyhow::Result;
use serde::Deserialize;

use super::{contains, files, parse_ts, scan_jsonl, scan_whole};
use crate::{
    paths,
    store::{Event, Store},
};

#[derive(Deserialize)]
struct Chat {
    #[serde(default)]
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: String,
    timestamp: String,
    r#type: String,
    model: Option<String>,
    tokens: Option<Tokens>,
}

/// Gemini API counts: `input` includes `cached`; `thoughts` and `tool` are separate.
#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    cached: u64,
    #[serde(default)]
    thoughts: u64,
    #[serde(default)]
    tool: u64,
}

pub fn collect(store: &mut Store) -> Result<()> {
    for project in paths::dirs_with_prefix(&paths::home().join(".gemini/tmp"), "") {
        for path in files(&project.join("chats"), &["jsonl", "json"]) {
            if path.extension().is_some_and(|e| e == "jsonl") {
                scan_jsonl(store, &path, |_: &mut (), line, out| {
                    if contains(line, "\"tokens\"") {
                        out.extend(serde_json::from_slice(line).ok().and_then(event));
                    }
                })?;
            } else {
                scan_whole(store, &path, |_, _| {
                    let chat: Chat = serde_json::from_slice(&std::fs::read(&path)?)?;
                    Ok((chat.messages.into_iter().filter_map(event).collect(), String::new()))
                })?;
            }
        }
    }
    Ok(())
}

fn event(message: Message) -> Option<Event> {
    let tokens = message.tokens?;
    if message.r#type != "gemini" {
        return None;
    }
    Some(Event {
        key: format!("gemini:{}", message.id),
        provider: "gemini",
        surface: "CLI".to_owned(),
        model: message.model.unwrap_or_else(|| "unknown".to_owned()),
        ts_ms: parse_ts(&message.timestamp)?,
        timed: true,
        input: tokens.input.saturating_sub(tokens.cached) + tokens.tool,
        cache_read: tokens.cached,
        cache_write: 0,
        output: tokens.output + tokens.thoughts,
        cost_usd: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_cached_input_and_adds_thoughts() {
        let message = r#"{"id":"m1","timestamp":"2026-12-01T10:00:00.000Z","type":"gemini","content":"hi","model":"gemini-3-pro","tokens":{"input":100,"output":10,"cached":80,"thoughts":5,"tool":2,"total":117}}"#;
        let e = event(serde_json::from_str(message).unwrap()).unwrap();
        assert_eq!((e.input, e.cache_read, e.output), (22, 80, 15));
        assert_eq!(e.input + e.cache_read + e.output, 117);
    }
}
