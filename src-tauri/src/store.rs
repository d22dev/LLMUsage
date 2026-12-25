//! The app's own database. Agents prune their logs, so usage is copied here and kept.

use std::{collections::BTreeMap, path::Path};

use anyhow::Result;
use chrono::{Local, NaiveDate, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};

/// One model call, or for agents that only total a session, one session's use of a model. The token
/// fields never overlap, so their sum is the total: `input` excludes cached tokens and `output`
/// includes reasoning.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Unique per model call, and the same however often a log repeats that call.
    pub key: String,
    pub provider: &'static str,
    /// Where the agent ran, such as "Desktop" or "CLI".
    pub surface: String,
    pub model: String,
    pub ts_ms: i64,
    /// Whether `ts_ms` is when the call was made. A session total, or a time borrowed from another
    /// call or from the file, counts toward usage but not toward active time.
    pub timed: bool,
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

/// Time spent working with agents on one local day.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveDay {
    pub day: String,
    pub active_ms: i64,
}

/// A longer pause between two model calls means nobody was working, so none of it counts.
const IDLE_GAP_MS: i64 = 10 * 60_000;
/// What a stretch of work counts for before its second call, so one quick question is not zero.
const STRETCH_START_MS: i64 = 60_000;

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
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version < 1 {
            // Version 1 records which timestamps are real call times, and keeps Codex's logged limits
            // per home. Every log is read again to fill both in. Calls already saved keep their usage,
            // and those whose logs are gone keep counting toward active time, as they did before.
            conn.execute_batch(
                "BEGIN;
                 ALTER TABLE events ADD COLUMN timed INTEGER NOT NULL DEFAULT 1;
                 DELETE FROM files;
                 DELETE FROM kv WHERE key = 'codex_logged_rate_limits';
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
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
        self.commit(path, file, events, None)
    }

    /// Like `commit_file`, and also sets `key` to something read from the file, in the same transaction.
    pub fn commit_file_and_set<T: Serialize>(
        &mut self,
        path: &str,
        file: &FileState,
        events: &[Event],
        key: &str,
        value: &T,
    ) -> Result<()> {
        self.commit(path, file, events, Some((key, serde_json::to_string(value)?)))
    }

    fn commit(&mut self, path: &str, file: &FileState, events: &[Event], setting: Option<(&str, String)>) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            // A streamed call is logged several times with growing output; the largest is the final one.
            // The first surface stays, because resuming a session elsewhere copies its old calls.
            let mut insert = tx.prepare_cached(
                "INSERT INTO events (key, provider, surface, model, ts_ms, input, cache_read,
                                     cache_write, output, cost_usd, timed)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT (key) DO UPDATE SET
                     input = excluded.input, cache_read = excluded.cache_read,
                     cache_write = excluded.cache_write, output = excluded.output,
                     cost_usd = excluded.cost_usd
                 WHERE excluded.input + excluded.cache_read + excluded.cache_write + excluded.output
                     > input + cache_read + cache_write + output",
            )?;
            // A call saved before timestamps were checked learns it has no real time when read again.
            // The saved time is kept, so a call that has one never loses it.
            let mut untimed = tx.prepare_cached("UPDATE events SET timed = 0 WHERE key = ?1 AND timed")?;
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
                    e.cost_usd,
                    e.timed
                ])?;
                if !e.timed {
                    untimed.execute([&e.key])?;
                }
            }
            tx.prepare_cached("INSERT OR REPLACE INTO files VALUES (?1, ?2, ?3, ?4, ?5)")?
                .execute(params![
                    path,
                    file.size as i64,
                    file.mtime_ms,
                    file.offset as i64,
                    file.state
                ])?;
            if let Some((key, value)) = setting {
                tx.prepare_cached("INSERT OR REPLACE INTO kv VALUES (?1, ?2)")?
                    .execute(params![key, value])?;
            }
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

    /// Time spent working with agents, per local day. It comes only from model calls, so a computer
    /// left on with nothing running adds nothing. All agents share one timeline, so agents running
    /// at the same time count once. Each gap between calls counts in full if it is short, and not
    /// at all if it is longer than `IDLE_GAP_MS`.
    pub fn active_time(&self) -> Result<Vec<ActiveDay>> {
        let mut query = self.conn.prepare_cached("SELECT ts_ms FROM events WHERE timed ORDER BY ts_ms")?;
        let mut days = BTreeMap::<NaiveDate, i64>::new();
        let mut previous: Option<i64> = None;
        for at in query.query_map([], |r| r.get::<_, i64>(0))? {
            let at = at?;
            match previous {
                Some(from) if at - from <= IDLE_GAP_MS => add_split_at_midnight(&mut days, from, at),
                _ => {
                    if let Some(day) = local_day(at) {
                        *days.entry(day).or_default() += STRETCH_START_MS;
                    }
                }
            }
            previous = Some(at);
        }
        Ok(days
            .into_iter()
            .map(|(day, active_ms)| ActiveDay { day: day.format("%Y-%m-%d").to_string(), active_ms })
            .collect())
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

fn local_day(ms: i64) -> Option<NaiveDate> {
    Some(Local.timestamp_millis_opt(ms).earliest()?.date_naive())
}

/// When the local day after `day` starts. A daylight-saving change can skip midnight, and then the
/// day starts at the first hour that exists.
fn start_of_day_after(day: NaiveDate) -> Option<i64> {
    let next = day.succ_opt()?;
    (0..24).find_map(|hour| Some(Local.from_local_datetime(&next.and_hms_opt(hour, 0, 0)?).earliest()?.timestamp_millis()))
}

/// Adds the time from `from` to `to` to the local days it falls on.
fn add_split_at_midnight(days: &mut BTreeMap<NaiveDate, i64>, mut from: i64, to: i64) {
    while from < to {
        let Some(day) = local_day(from) else { return };
        let end = start_of_day_after(day).filter(|&start| start > from).map_or(to, |start| start.min(to));
        *days.entry(day).or_default() += end - from;
        from = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60_000;

    fn call(key: &str, provider: &'static str, ts_ms: i64) -> Event {
        Event {
            key: key.into(),
            provider,
            surface: "CLI".into(),
            model: "m".into(),
            ts_ms,
            timed: true,
            input: 1,
            cache_read: 0,
            cache_write: 0,
            output: 1,
            cost_usd: 0.0,
        }
    }

    fn active_ms(calls: &[Event]) -> i64 {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store.commit_file("log", &FileState::default(), calls).unwrap();
        store.active_time().unwrap().iter().map(|d| d.active_ms).sum()
    }

    // Noon UTC, so the calls stay on one local day in any time zone.
    const NOON: i64 = 1_797_940_800_000;

    #[test]
    fn one_call_counts_as_a_short_stretch() {
        assert_eq!(active_ms(&[call("a", "claude", NOON)]), STRETCH_START_MS);
    }

    #[test]
    fn short_gaps_count_in_full() {
        let calls = [0, 4, 9].map(|m| call(&format!("c{m}"), "claude", NOON + m * MIN));
        assert_eq!(active_ms(&calls), STRETCH_START_MS + 9 * MIN);
    }

    #[test]
    fn idle_gaps_count_for_nothing() {
        // Work for 5 minutes, leave the computer on for 3 hours, then work for 2 more.
        let calls = [0, 5, 185, 187].map(|m| call(&format!("c{m}"), "claude", NOON + m * MIN));
        assert_eq!(active_ms(&calls), 2 * STRETCH_START_MS + 7 * MIN);
    }

    #[test]
    fn agents_running_at_the_same_time_count_once() {
        let one = [0, 5, 10].map(|m| call(&format!("a{m}"), "claude", NOON + m * MIN));
        let both: Vec<Event> = [0, 5, 10]
            .iter()
            .flat_map(|m| {
                [
                    call(&format!("a{m}"), "claude", NOON + m * MIN),
                    call(&format!("b{m}"), "codex", NOON + m * MIN + 30_000),
                ]
            })
            .collect();
        assert_eq!(active_ms(&one), STRETCH_START_MS + 10 * MIN);
        assert_eq!(active_ms(&both), STRETCH_START_MS + 10 * MIN + 30_000);
    }

    #[test]
    fn a_gap_across_midnight_counts_on_both_days() {
        let midnight = Local.with_ymd_and_hms(2026, 12, 24, 0, 0, 0).earliest().unwrap().timestamp_millis();
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let calls = [call("a", "claude", midnight - 8 * MIN), call("b", "claude", midnight + MIN)];
        store.commit_file("log", &FileState::default(), &calls).unwrap();
        let days: Vec<_> = store.active_time().unwrap().into_iter().map(|d| (d.day, d.active_ms)).collect();
        assert_eq!(days, [("2026-12-23".into(), STRETCH_START_MS + 8 * MIN), ("2026-12-24".into(), MIN)]);
    }

    #[test]
    fn untimed_records_count_as_usage_but_not_active_time() {
        // Two isolated calls, and a session total logged between them.
        let total = Event { timed: false, ..call("total", "copilot", NOON + 9 * MIN) };
        let calls = [call("a", "claude", NOON), total.clone(), call("b", "claude", NOON + 18 * MIN)];
        assert_eq!(active_ms(&calls), 2 * STRETCH_START_MS);

        let mut store = Store::open(Path::new(":memory:")).unwrap();
        store.commit_file("log", &FileState::default(), &calls).unwrap();
        assert_eq!(store.usage().unwrap().iter().map(|r| r.requests).sum::<u64>(), 3);

        // Read again after the upgrade, a total saved as timed learns it is not, and keeps its tokens.
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let saved_before = Event { timed: true, ..total.clone() };
        store.commit_file("log", &FileState::default(), &[calls[0].clone(), saved_before, calls[2].clone()]).unwrap();
        store.commit_file("log", &FileState::default(), &[total]).unwrap();
        assert_eq!(store.active_time().unwrap().iter().map(|d| d.active_ms).sum::<i64>(), 2 * STRETCH_START_MS);
        assert_eq!(store.usage().unwrap().iter().map(|r| r.output).sum::<u64>(), 3);
    }

    #[test]
    fn upgrading_keeps_usage_and_reads_every_log_again() {
        let path = std::env::temp_dir().join(format!("llmusage-upgrade-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let old = Connection::open(&path).unwrap();
            old.execute_batch(
                "CREATE TABLE events (
                     key TEXT PRIMARY KEY, provider TEXT NOT NULL, surface TEXT NOT NULL,
                     model TEXT NOT NULL, ts_ms INTEGER NOT NULL, input INTEGER NOT NULL,
                     cache_read INTEGER NOT NULL, cache_write INTEGER NOT NULL,
                     output INTEGER NOT NULL, cost_usd REAL NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE files (
                     path TEXT PRIMARY KEY, size INTEGER NOT NULL, mtime_ms INTEGER NOT NULL,
                     offset INTEGER NOT NULL, state TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
                 INSERT INTO events VALUES ('a', 'claude', 'CLI', 'm', 1797940800000, 1, 0, 0, 1, 0);
                 INSERT INTO files VALUES ('log', 10, 5, 10, '');
                 INSERT INTO kv VALUES ('codex_logged_rate_limits', '[1, {}]');",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.usage().unwrap().len(), 1);
        assert_eq!(store.active_time().unwrap().iter().map(|d| d.active_ms).sum::<i64>(), STRETCH_START_MS);
        assert_eq!(store.file_state("log").unwrap(), None);
        assert_eq!(store.get::<serde_json::Value>("codex_logged_rate_limits"), None);
        drop(store);
        // Opening again does not read every log a second time.
        let mut store = Store::open(&path).unwrap();
        store.commit_file("log", &FileState { size: 1, ..FileState::default() }, &[]).unwrap();
        drop(store);
        assert!(Store::open(&path).unwrap().file_state("log").unwrap().is_some());
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    #[test]
    fn a_value_read_from_a_file_is_saved_with_its_read_position() {
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let file = FileState { offset: 10, ..FileState::default() };
        store.commit_file_and_set("log", &file, &[call("a", "codex", NOON)], "limits", &(1, "x")).unwrap();
        assert_eq!(store.file_state("log").unwrap(), Some(file));
        assert_eq!(store.get::<(i64, String)>("limits"), Some((1, "x".into())));
    }
}
