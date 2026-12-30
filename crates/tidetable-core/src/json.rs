//! JSON reads and atomic writes, in the exact bytes Python's `json` module produces.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use serde_json::Value;

use crate::sys;
use crate::{Error, Result};

/// Read and parse a JSON file.
pub fn read_json(path: impl AsRef<Path>) -> Result<Value> {
    let path = path.as_ref();
    let mut attempt = 0;
    let bytes = loop {
        match fs::read(path) {
            // Windows refuses to open a file in the moment another process replaces it.
            Err(e) if sys::is_sharing_refusal(&e) && attempt < 19 => {
                attempt += 1;
                sleep(Duration::from_millis(10));
            }
            other => break other.map_err(Error::io(path))?,
        }
    };
    serde_json::from_slice(&bytes).map_err(|source| Error::Json {
        path: path.to_path_buf(),
        source,
    })
}

/// Write JSON atomically: a temp file in the same directory, then a rename over the target.
///
/// The caller holds the [`FileLock`](crate::FileLock). A file that exists keeps its line
/// endings; Python writes CRLF on Windows, and git checkouts have LF.
pub fn write_json<T: Serialize + ?Sized>(data: &T, path: impl AsRef<Path>) -> Result<()> {
    let target = path.as_ref();
    let mut text = serde_json::to_vec_pretty(data).map_err(|source| Error::Json {
        path: target.to_path_buf(),
        source,
    })?;
    text.push(b'\n');
    write_text(target, text)
}

/// Preserve line endings and replace generated Markdown as atomically as JSON.
pub(crate) fn write_text(target: &Path, mut text: Vec<u8>) -> Result<()> {
    if uses_crlf(target).unwrap_or(cfg!(windows)) {
        // Both serializers supply newline-terminated lines.
        text = text
            .split_inclusive(|b| *b == b'\n')
            .flat_map(|line| [&line[..line.len() - 1], b"\r\n"].concat())
            .collect();
    }

    create_parent(target).map_err(Error::io(target))?;
    let (mut file, tmp) = temp_file(target).map_err(Error::io(target))?;
    let written = file.write_all(&text);
    drop(file); // Windows does not rename an open file
    written
        .and_then(|()| replace_with_retry(&tmp, target))
        .map_err(|e| {
            let _ = fs::remove_file(&tmp);
            Error::io(target)(e)
        })
}

/// Whether the file's first line ends in CRLF; None when there is no line to look at.
fn uses_crlf(path: &Path) -> Option<bool> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?)
        .read_until(b'\n', &mut line)
        .ok()?;
    line.ends_with(b"\n").then(|| line.ends_with(b"\r\n"))
}

pub(crate) fn create_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => fs::create_dir_all(dir),
        _ => Ok(()),
    }
}

/// `path` with `suffix` added to its file name: `todo.json` -> `todo.json.lock`.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn temp_file(target: &Path) -> io::Result<(File, PathBuf)> {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600); // as Python's mkstemp
    }
    loop {
        // The clock keeps clear of a leftover from a crashed process that had our pid.
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = with_suffix(target, &format!("{}-{n}-{nanos}.tmp", std::process::id()));
        match options.open(&tmp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            other => return other.map(|file| (file, tmp)),
        }
    }
}

/// Rename, retried on Windows sharing violations.
///
/// Windows refuses to replace a file another process has open (a reader, an editor,
/// antivirus). Those clear in milliseconds. A real permission problem still surfaces
/// after the last attempt, about three seconds later.
fn replace_with_retry(tmp: &Path, target: &Path) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match fs::rename(tmp, target) {
            Err(e) if sys::is_sharing_refusal(&e) && attempt < 7 => {
                sleep(Duration::from_millis(50 << attempt.min(4)));
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// One line of JSON with Python's default separators: `{"a": 1, "b": [2, 3]}`.
pub(crate) fn to_line(value: &impl Serialize) -> serde_json::Result<Vec<u8>> {
    let mut out = Vec::new();
    value.serialize(&mut Serializer::with_formatter(&mut out, PythonCompact))?;
    Ok(out)
}

struct PythonCompact;

fn separator<W: ?Sized + Write>(w: &mut W, first: bool) -> io::Result<()> {
    if first {
        Ok(())
    } else {
        w.write_all(b", ")
    }
}

impl Formatter for PythonCompact {
    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        separator(w, first)
    }
    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        separator(w, first)
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}
