//! Claude Code writes the same transcripts from the CLI, the desktop app's Code tab, and IDEs, and
//! names the surface in `entrypoint`. Cowork tasks keep theirs inside the desktop app's data.

use anyhow::Result;
use serde::Deserialize;

use super::{contains, files, parse_ts, scan_jsonl};
use crate::{
    paths,
    store::{Event, Store},
};

#[derive(Deserialize)]
struct Line {
    r#type: String,
    timestamp: Option<String>,
    entrypoint: Option<String>,
    message: Message,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Usage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
}

pub fn collect(store: &mut Store) -> Result<()> {
    for dir in paths::claude_config_dirs() {
        for path in files(&dir.join("projects"), &["jsonl"]) {
            scan_jsonl(store, &path, |_: &mut (), line, out| {
                out.extend(parse(line, None))
            })?;
        }
    }
    for dir in paths::claude_desktop_dirs() {
        for path in files(&dir.join("local-agent-mode-sessions"), &["jsonl"]) {
            scan_jsonl(store, &path, |_: &mut (), line, out| {
                out.extend(parse(line, Some("Cowork")))
            })?;
        }
    }
    Ok(())
}

fn parse(line: &[u8], surface: Option<&str>) -> Option<Event> {
    if !contains(line, "\"usage\"") || !contains(line, "\"assistant\"") {
        return None;
    }
    let line: Line = serde_json::from_slice(line).ok()?;
    let model = line.message.model?;
    if line.r#type != "assistant" || model == "<synthetic>" {
        return None;
    }
    let usage = line.message.usage?;
    Some(Event {
        key: format!("claude:{}", line.message.id?),
        provider: "claude",
        surface: surface.map_or_else(|| surface_name(line.entrypoint.as_deref()), str::to_owned),
        model,
        ts_ms: parse_ts(&line.timestamp?)?,
        timed: true,
        input: usage.input_tokens,
        cache_read: usage.cache_read_input_tokens.unwrap_or(0),
        cache_write: usage.cache_creation_input_tokens.unwrap_or(0),
        output: usage.output_tokens,
        cost_usd: 0.0,
    })
}

fn surface_name(entrypoint: Option<&str>) -> String {
    match entrypoint {
        None | Some("cli") => "CLI",
        Some("claude-desktop") => "Desktop",
        Some("claude-vscode") => "VS Code",
        Some("t3-code") => "T3 Code",
        Some("local-agent") => "Cowork",
        Some(sdk) if sdk.starts_with("sdk") => "SDK",
        Some(other) => other,
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_usage_and_surface() {
        let line = br#"{"type":"assistant","timestamp":"2026-12-22T00:47:35.860Z","entrypoint":"claude-desktop","message":{"id":"msg_1","model":"claude-opus-5-6","usage":{"input_tokens":2,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"output_tokens":5}}}"#;
        let event = parse(line, None).unwrap();
        assert_eq!(
            (event.input, event.cache_write, event.cache_read, event.output),
            (2, 10, 20, 5)
        );
        assert_eq!(event.surface, "Desktop");
        assert_eq!(event.ts_ms, 1_797_900_455_860);
    }

    #[test]
    fn skips_synthetic_replies_and_text_that_only_mentions_usage() {
        assert!(parse(br#"{"type":"assistant","timestamp":"2026-12-22T00:47:35Z","message":{"id":"x","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}"#, None).is_none());
        assert!(parse(br#"{"type":"user","message":{"content":"\"usage\" \"assistant\""}}"#, None).is_none());
    }
}
