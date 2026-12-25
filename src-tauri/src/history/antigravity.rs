//! Google Antigravity (desktop app, IDE, and the `agy` CLI) keeps each conversation in its own SQLite
//! file, with token counts inside protobuf blobs. Field numbers were read from real conversations and
//! agree with ccusage's parser.

use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{files, open_read_only, scan_whole};
use crate::{
    paths,
    store::{Event, Store},
};

pub fn collect(store: &mut Store) -> Result<()> {
    let mut failure = None;
    for (dir, surface) in sources() {
        for path in files(&dir.join("conversations"), &["db"]) {
            let read = scan_whole(store, &path, |_, mtime_ms| {
                Ok((read(&path, &surface, mtime_ms)?, String::new()))
            });
            failure = read.err().or(failure); // One damaged conversation must not hide the rest.
        }
    }
    failure.map_or(Ok(()), Err)
}

fn sources() -> Vec<(PathBuf, String)> {
    let home = paths::home();
    let mut sources = Vec::new();
    for dir in paths::dirs_with_prefix(&home.join(".gemini"), "antigravity") {
        let surface = match dir.file_name().and_then(|n| n.to_str()) {
            Some("antigravity") => "Desktop",
            Some("antigravity-cli") => "CLI",
            Some("antigravity-ide") => "IDE",
            _ => "Other",
        };
        sources.push((dir, surface.to_owned()));
    }
    for profile in paths::dirs_with_prefix(&home.join(".t3/userdata/providers/antigravity"), "") {
        sources.push((profile.join("antigravity-acp"), "T3 Code".to_owned()));
    }
    sources
}

fn read(path: &Path, surface: &str, mtime_ms: i64) -> Result<Vec<Event>> {
    let conn = open_read_only(path)?;
    let conversation = path.file_stem().unwrap_or_default().to_string_lossy();
    let mut generations = conn.prepare("SELECT idx, data FROM gen_metadata ORDER BY idx")?;
    let mut step = conn.prepare("SELECT metadata FROM steps WHERE idx = ?1")?;
    let mut rows = generations.query([])?;
    let mut events = Vec::new();
    let mut last_ts = None;
    while let Some(row) = rows.next()? {
        let idx: i64 = row.get(0)?;
        let blob: Vec<u8> = row.get(1)?;
        let Some(call) = parse_generation(&blob) else {
            continue;
        };
        let ts = call.step.and_then(|step_idx| {
            let metadata: Option<Vec<u8>> = step.query_row([step_idx as i64], |r| r.get(0)).ok()?;
            step_time(&metadata?)
        });
        last_ts = ts.or(last_ts);
        events.push(Event {
            key: format!("antigravity:{conversation}:{idx}"),
            provider: "antigravity",
            surface: surface.to_owned(),
            model: call.model,
            ts_ms: last_ts.unwrap_or(mtime_ms),
            // A generation without its own step time borrows the last one, or the file's.
            timed: ts.is_some(),
            input: call.input,
            cache_read: call.cache_read,
            cache_write: call.cache_write,
            output: call.output,
            cost_usd: 0.0,
        });
    }
    Ok(events)
}

#[derive(Debug, PartialEq)]
struct Call {
    model: String,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    /// The first conversation step this call produced, which carries the time.
    step: Option<u64>,
}

fn parse_generation(blob: &[u8]) -> Option<Call> {
    let root = Message(blob);
    let chat = Message(root.bytes(1)?);
    let usage = Message(chat.bytes(4)?);
    Some(Call {
        model: chat
            .bytes(19)
            .and_then(|b| String::from_utf8(b.to_vec()).ok())
            .unwrap_or_else(|| "unknown".to_owned()),
        input: usage.varint(2).unwrap_or(0),
        output: usage.varint(3).unwrap_or(0),
        cache_write: usage.varint(4).unwrap_or(0),
        cache_read: usage.varint(5).unwrap_or(0),
        step: root
            .bytes(2)
            .and_then(|packed| read_varint(&mut &*packed))
            .or_else(|| root.varint(2)),
    })
}

fn step_time(metadata: &[u8]) -> Option<i64> {
    let seconds = Message(Message(metadata).bytes(1)?).varint(1)?;
    i64::try_from(seconds).ok()?.checked_mul(1000)
}

/// Just enough protobuf to look a field up by number.
struct Message<'a>(&'a [u8]);

enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

impl<'a> Message<'a> {
    fn field(&self, number: u64) -> Option<Value<'a>> {
        let mut rest = self.0;
        while !rest.is_empty() {
            let tag = read_varint(&mut rest)?;
            let value = match tag & 7 {
                0 => Some(Value::Varint(read_varint(&mut rest)?)),
                1 => {
                    rest = rest.get(8..)?;
                    None
                }
                2 => {
                    let len = usize::try_from(read_varint(&mut rest)?).ok()?;
                    let (bytes, after) = rest.split_at_checked(len)?;
                    rest = after;
                    Some(Value::Bytes(bytes))
                }
                5 => {
                    rest = rest.get(4..)?;
                    None
                }
                _ => return None,
            };
            if tag >> 3 == number {
                return value;
            }
        }
        None
    }

    fn varint(&self, number: u64) -> Option<u64> {
        match self.field(number)? {
            Value::Varint(v) => Some(v),
            Value::Bytes(_) => None,
        }
    }

    fn bytes(&self, number: u64) -> Option<&'a [u8]> {
        match self.field(number)? {
            Value::Bytes(b) => Some(b),
            Value::Varint(_) => None,
        }
    }
}

fn read_varint(rest: &mut &[u8]) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let (&byte, after) = rest.split_first()?;
        *rest = after;
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_generation() {
        // {1: {4: {2: 300, 3: 7, 5: 9}, 19: "gem"}, 2: packed[4, 5]}
        let usage = [0x10, 0xac, 0x02, 0x18, 0x07, 0x28, 0x09];
        let mut chat = vec![0x22, usage.len() as u8];
        chat.extend(usage);
        chat.extend([0x9a, 0x01, 0x03, b'g', b'e', b'm']);
        let mut blob = vec![0x0a, chat.len() as u8];
        blob.extend(chat);
        blob.extend([0x12, 0x02, 0x04, 0x05]);
        assert_eq!(
            parse_generation(&blob),
            Some(Call { model: "gem".into(), input: 300, cache_read: 9, cache_write: 0, output: 7, step: Some(4) })
        );
    }

    #[test]
    fn survives_truncated_blobs() {
        assert_eq!(parse_generation(&[0x0a, 0x7f, 0x01]), None);
        assert_eq!(parse_generation(&[0xff; 12]), None);
    }
}
