//! The append-only event log beside a todo file: `<todo>.events.jsonl`.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::json::{create_parent, to_line, with_suffix};
use crate::{utc_now, Error, Result};

/// The event log beside a todo file.
pub fn events_path(todo: impl AsRef<Path>) -> PathBuf {
    with_suffix(todo.as_ref(), ".events.jsonl")
}

/// `TIDETABLE_<suffix>`, falling back to the pre-rename `TASKERKEEPER_<suffix>`.
pub fn env_get(suffix: &str) -> Option<String> {
    ["TIDETABLE_", "TASKERKEEPER_"]
        .iter()
        .find_map(|prefix| std::env::var_os(format!("{prefix}{suffix}")))
        .map(|v| v.to_string_lossy().into_owned())
}

/// `TIDETABLE_EVENTS=0` turns the log off.
pub fn events_enabled() -> bool {
    let value = env_get("EVENTS").unwrap_or_default();
    !matches!(value.trim().to_lowercase().as_str(), "0" | "false" | "no")
}

/// One event: time, name, and the fields that are not null.
pub fn event<'a>(
    name: &str,
    fields: impl IntoIterator<Item = (&'a str, Value)>,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("at".into(), utc_now().into());
    out.insert("event".into(), name.into());
    for (key, value) in fields {
        if !value.is_null() {
            out.insert(key.into(), value);
        }
    }
    out
}

/// Append one event, best effort: losing an audit line must not fail the write it describes.
pub fn append_event(todo: impl AsRef<Path>, event: &Map<String, Value>) {
    if events_enabled() {
        let _ = append_line(&events_path(todo), event);
    }
}

/// Every event, oldest first. Lines that do not parse are skipped, not fatal.
pub fn read_events(todo: impl AsRef<Path>) -> Result<Vec<Map<String, Value>>> {
    read_lines(&events_path(todo))
}

pub(crate) fn read_lines(path: &Path) -> Result<Vec<Map<String, Value>>> {
    let bytes = match fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other.map_err(Error::io(path))?,
    };
    Ok(bytes
        .split(|b| *b == b'\n')
        // Lossy: a line torn inside a character must cost that line, not every read of the log.
        .filter_map(|line| serde_json::from_str(String::from_utf8_lossy(line).trim()).ok())
        .collect())
}

/// Append one line, all of it or none.
pub(crate) fn append_line(path: &Path, entry: &Map<String, Value>) -> io::Result<u64> {
    let mut line = to_line(entry)?;
    line.push(b'\n');
    create_parent(path)?;
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(path)?;
    let size = file.seek(SeekFrom::End(0))?;
    if size > 0 {
        let mut last = [0];
        file.seek(SeekFrom::Start(size - 1))?;
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            // A torn append. Close its line, or this entry is lost along with it.
            line.insert(0, b'\n');
        }
    }
    file.write_all(&line).map(|_| size).inspect_err(|_| {
        // A second handle: on Windows an append handle may not truncate.
        if let Ok(f) = OpenOptions::new().write(true).open(path) {
            let _ = f.set_len(size);
        }
    })
}
