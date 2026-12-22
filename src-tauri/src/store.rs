//! The app's own database. Agents prune their logs, so usage is copied here and kept.

use std::path::Path;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

/// One model call. The token fields never overlap, so their sum is the call's total:
/// `input` excludes cached tokens and `output` includes reasoning.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Unique per model call, and the same however often a log repeats that call.
    pub key: String,
    pub provider: &'static str,
    /// Where the agent ran, such as "Desktop" or "CLI".
    pub surface: String,
    pub model: String,
    pub ts_ms: i64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// Only when the agent itself recorded a cost.
    pub cost_usd: f64,
}

/// How far a source file has been read, plus the parser state needed to carry on from there.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileState {
    pub size: u64,
    pub mtime_ms: i64,
    pub offset: u64,
    pub state: String,
}

/// Usage for one local day, split by everything the dashboard filters on.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UsageRow {
    pub day: String,
    pub provider: String,
    pub surface: String,
    pub model: String,
    pub requests: u64,
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub cost_usd: f64,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS events (
                 key TEXT PRIMARY KEY, provider TEXT NOT NULL, surface TEXT NOT NULL,
                 model TEXT NOT NULL, ts_ms INTEGER NOT NULL, input INTEGER NOT NULL,
                 cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
                 output INTEGER NOT NULL, cost_usd REAL NOT NULL
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS events_ts ON events (ts_ms);
             CREATE TABLE IF NOT EXISTS files (
                 path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
                 offset INTEGER NOT NULL, state TEXT NOT NULL
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS kv (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;",
        )?;
        Ok(Self { conn })
    }

    pub fn file_state(&self, path: &str) -> Result<Option<FileState>> {
        Ok(self
            .conn
            .prepare_cached("SELECT size, mtime_ms, offset, state FROM files WHERE path = ?1")?
            .query_row([path], |r| {
                Ok(FileState {
                    size: r.get::<_, i64>(0)? as u64,
                    mtime_ms: r.get(1)?,
                    offset: r.get::<_, i64>(2)? as u64,
                    state: r.get(3)?,
                })
            })
            .optional()?)
    }

    /// Saves a file's events and its read position together, so a crash can neither lose nor skip any.
    pub fn commit_file(&mut self, path: &str, file: &FileState, events: &[Event]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            // A streamed call is logged several times with growing output; the largest is the final one.
            // The first surface stays, because resuming a session elsewhere copies its old calls.
            let mut insert = tx.prepare_cached(
                "INSERT INTO events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (key) DO UPDATE SET
                     input = excluded.input, cache_read = excluded.cache_read,
                     cache_write = excluded.cache_write, output = excluded.output,
                     cost_usd = excluded.cost_usd
                 WHERE excluded.input + excluded.cache_read + excluded.cache_write + excluded.output
                     > input + cache_read + cache_write + output",
            )?;
            for e in events {
                insert.execute(params![
                    e.key,
                    e.provider,
                    e.surface,
                    e.model,
                    e.ts_ms,
                    e.input as i64,
                    e.cache_read as i64,
                    e.cache_write as i64,
                    e.output as i64,
                    e.cost_usd
                ])?;
            }
            tx.prepare_cached("INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![
                    path,
                    file.size as i64,
                    file.mtime_ms,
                    file.offset as i64,
                    file.state
                ])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// All usage ever collected, per local day.
    pub fn usage(&self) -> Result<Vec<UsageRow>> {
        let mut query = self.conn.prepare_cached(
            "SELECT date(ts_ms / 1000, 'unixepoch', 'localtime') AS day, provider, surface, model,
                    COUNT(*), SUM(input), SUM(cache_read), SUM(cache_write), SUM(output), SUM(cost_usd)
             FROM events
             GROUP BY day, provider, surface, model
             ORDER BY day",
        )?;
        let rows = query.query_map([], |r| {
            Ok(UsageRow {
                day: r.get(0)?,
                provider: r.get(1)?,
                surface: r.get(2)?,
                model: r.get(3)?,
                requests: r.get::<_, i64>(4)? as u64,
                input: r.get::<_, i64>(5)? as u64,
                cache_read: r.get::<_, i64>(6)? as u64,
                cache_write: r.get::<_, i64>(7)? as u64,
                output: r.get::<_, i64>(8)? as u64,
                cost_usd: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let text: String = self
            .conn
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn set<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO kv VALUES (?1, ?2)",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }
}
