//! Token usage read from the logs each agent keeps on disk.

mod antigravity;
mod claude;
mod codex;
mod copilot;
mod gemini;
mod opencode;

use std::{
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use anyhow::Result;
use rusqlite::{Connection, OpenFlags};
use serde::{Serialize, de::DeserializeOwned};
use walkdir::WalkDir;

use crate::store::{Event, FileState, Store};

/// Reads everything new since the last call. One agent's failure never stops the others.
pub fn collect(store: &mut Store) -> Vec<String> {
    type Collector = fn(&mut Store) -> Result<()>;
    let collectors: [(&str, Collector); 6] = [
        ("Claude", claude::collect),
        ("Codex", codex::collect),
        ("Antigravity", antigravity::collect),
        ("Gemini CLI", gemini::collect),
        ("OpenCode", opencode::collect),
        ("Copilot", copilot::collect),
    ];
    collectors
        .into_iter()
        .filter_map(|(name, run)| run(store).err().map(|e| format!("{name} logs: {e:#}")))
        .collect()
}

pub use codex::logged_limits_key as codex_logged_limits_key;

/// Every file under `root` with one of these extensions.
fn files(root: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    WalkDir::new(root)
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| extensions.contains(&e))
        })
        .collect()
}

fn stat(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some((meta.len(), mtime.as_millis() as i64))
}

/// Feeds the lines appended to a JSONL file since the last scan to `on_line`, with parser state `S`
/// that survives between scans. A file that shrank was rewritten, so it is read again from the top.
fn scan_jsonl<S: Default + Serialize + DeserializeOwned>(
    store: &mut Store,
    path: &Path,
    on_line: impl FnMut(&mut S, &[u8], &mut Vec<Event>),
) -> Result<()> {
    match read_jsonl(store, path, on_line)? {
        Some(read) => store.commit_file(&read.path, &read.file, &read.events),
        None => Ok(()),
    }
}

/// What `read_jsonl` found, for the caller to save.
struct Read {
    path: String,
    file: FileState,
    events: Vec<Event>,
}

/// Like `scan_jsonl`, but returns what it read instead of saving it. `None` means nothing changed.
fn read_jsonl<S: Default + Serialize + DeserializeOwned>(
    store: &Store,
    path: &Path,
    mut on_line: impl FnMut(&mut S, &[u8], &mut Vec<Event>),
) -> Result<Option<Read>> {
    let Some((size, mtime_ms)) = stat(path) else {
        return Ok(None); // The agent pruned it between listing and reading.
    };
    let key = path.to_string_lossy();
    let previous = store.file_state(&key)?.unwrap_or_default();
    if (previous.size, previous.mtime_ms) == (size, mtime_ms) {
        return Ok(None);
    }
    let (mut offset, mut state) = if size < previous.offset {
        (0, S::default())
    } else {
        (
            previous.offset,
            serde_json::from_str(&previous.state).unwrap_or_default(),
        )
    };
    let Ok(mut file) = File::open(path) else {
        return Ok(None); // Locked by the agent; the unchanged state makes the next scan retry.
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let mut events = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 || line.last() != Some(&b'\n') {
            break; // A half-written last line is read once it is complete.
        }
        offset += read as u64;
        on_line(&mut state, &line, &mut events);
    }
    let file = FileState {
        size,
        mtime_ms,
        offset,
        state: serde_json::to_string(&state)?,
    };
    Ok(Some(Read { path: key.into_owned(), file, events }))
}

/// Runs `read` on a file that has to be parsed whole, only when it (or a SQLite file's write-ahead
/// log) changed. `read` gets the previous scan's state and returns the next one.
fn scan_whole(
    store: &mut Store,
    path: &Path,
    read: impl FnOnce(&str, i64) -> Result<(Vec<Event>, String)>,
) -> Result<()> {
    let Some((mut size, mut mtime_ms)) = stat(path) else {
        return Ok(());
    };
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    if let Some((wal_size, wal_mtime)) = stat(Path::new(&wal)) {
        size += wal_size;
        mtime_ms = mtime_ms.max(wal_mtime);
    }
    let key = path.to_string_lossy();
    let previous = store.file_state(&key)?.unwrap_or_default();
    if (previous.size, previous.mtime_ms) == (size, mtime_ms) {
        return Ok(());
    }
    let (events, state) = read(&previous.state, mtime_ms)?;
    let file_state = FileState {
        size,
        mtime_ms,
        offset: 0,
        state,
    };
    store.commit_file(&key, &file_state, &events)
}

/// Opens an agent's database without ever writing to it.
pub fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(conn)
}

fn parse_ts(text: &str) -> Option<i64> {
    Some(
        chrono::DateTime::parse_from_rfc3339(text)
            .ok()?
            .timestamp_millis(),
    )
}

fn contains(line: &[u8], needle: &str) -> bool {
    memchr::memmem::find(line, needle.as_bytes()).is_some()
}
