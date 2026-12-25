//! OpenCode's CLI and desktop app share one SQLite database, which does not say which of them ran a
//! session. Version 2 stores replies in `session_message`; version 1 used `message`.

use std::path::Path;

use anyhow::Result;
use serde::Deserialize;

use super::{files, open_read_only, scan_whole};
use crate::{
    paths,
    store::{Event, Store},
};

#[derive(Deserialize)]
struct Reply {
    role: Option<String>,
    #[serde(rename = "modelID")]
    model_id: Option<String>,
    model: Option<Model>,
    tokens: Option<Tokens>,
    #[serde(default)]
    cost: f64,
    time: Time,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

#[derive(Deserialize)]
struct Time {
    created: i64,
}

#[derive(Deserialize)]
struct Tokens {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    reasoning: u64,
    #[serde(default)]
    cache: Cache,
}

#[derive(Default, Deserialize)]
struct Cache {
    #[serde(default)]
    read: u64,
    #[serde(default)]
    write: u64,
}

pub fn collect(store: &mut Store) -> Result<()> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map_or_else(|| paths::home().join(".local/share"), Into::into)
        .join("opencode");
    for path in files(&data, &["db"]) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if name.starts_with("opencode") && path.parent() == Some(&data) {
            scan_whole(store, &path, |cursor, _| read(&path, cursor.parse().unwrap_or(0)))?;
        }
    }
    Ok(())
}

/// Reads replies touched since `cursor`, a `time_updated` value, and returns the next cursor.
fn read(path: &Path, cursor: i64) -> Result<(Vec<Event>, String)> {
    let conn = open_read_only(path)?;
    let mut events = Vec::new();
    let mut next = cursor;
    for (table, sql) in [
        (
            "session_message",
            // A forked session starts with copies of its parent's replies.
            "SELECT m.id, m.data, m.time_updated FROM session_message m
             JOIN session_v2 s ON s.id = m.session_id
             WHERE m.type IN ('assistant', 'compaction') AND m.time_updated >= ?1
               AND (s.fork_session_id IS NULL
                    OR json_extract(m.data, '$.time.created') >= s.time_created)",
        ),
        (
            "message",
            "SELECT id, data, time_updated FROM message WHERE time_updated >= ?1",
        ),
    ] {
        if !conn.table_exists(None, table)? {
            continue;
        }
        let mut query = conn.prepare(sql)?;
        let mut rows = query.query([cursor])?;
        while let Some(row) = rows.next()? {
            let (id, data): (String, String) = (row.get(0)?, row.get(1)?);
            next = next.max(row.get(2)?);
            events.extend(serde_json::from_str(&data).ok().and_then(|r| event(id, r)));
        }
    }
    Ok((events, next.to_string()))
}

fn event(id: String, reply: Reply) -> Option<Event> {
    if reply.role.is_some_and(|role| role != "assistant") {
        return None;
    }
    let tokens = reply.tokens?;
    Some(Event {
        key: format!("opencode:{id}"),
        provider: "opencode",
        surface: "CLI or desktop".to_owned(),
        model: reply.model.map(|m| m.id).or(reply.model_id)?,
        ts_ms: reply.time.created,
        timed: true,
        input: tokens.input,
        cache_read: tokens.cache.read,
        cache_write: tokens.cache.write,
        output: tokens.output + tokens.reasoning,
        cost_usd: reply.cost,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_schemas_and_skips_copies_in_forks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE session_v2 (id TEXT, fork_session_id TEXT, time_created INTEGER);
               INSERT INTO session_v2 VALUES ('a', NULL, 10), ('b', 'a', 100);
               CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, time_updated INTEGER, data TEXT);
               INSERT INTO session_message VALUES
                 ('1', 'a', 'assistant', 20, '{"time":{"created":20},"model":{"id":"m"},"cost":0.5,"tokens":{"input":1,"output":2,"reasoning":3,"cache":{"read":4,"write":5}}}'),
                 ('2', 'b', 'assistant', 110, '{"time":{"created":20},"model":{"id":"m"},"tokens":{"input":1,"output":2}}'),
                 ('3', 'b', 'assistant', 120, '{"time":{"created":120},"model":{"id":"m"},"error":{}}');
               CREATE TABLE message (id TEXT, time_updated INTEGER, data TEXT);
               INSERT INTO message VALUES
                 ('4', 5, '{"role":"user","time":{"created":5}}'),
                 ('5', 6, '{"role":"assistant","modelID":"old","time":{"created":6},"tokens":{"input":7,"output":8,"cache":{}}}');"#,
        )
        .unwrap();
        let (events, cursor) = read(&path, 0).unwrap();
        let keys: Vec<_> = events.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, ["opencode:1", "opencode:5"]);
        assert_eq!((events[0].output, events[0].cache_write, events[0].cost_usd), (5, 5, 0.5));
        assert_eq!(cursor, "120");
    }
}
