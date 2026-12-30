//! The cooperative lock on `<target>.lock`, shared with Python's `jsonio.FileLock`.
//!
//! The lock file records who took it, so a crashed holder's lock can be broken: positively
//! dead by pid, or older than `stale_after` when the pid cannot be checked (another machine
//! on a shared filesystem).
//!
//! "Check whose lock this is, then delete it" is two steps, and the file at the path can
//! change hands in between. Everything that deletes the lock, breaking or releasing, does
//! both steps under the guard, `<target>.lock.guard`, which the OS frees after a crash.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::json::{create_parent, to_line, with_suffix};
use crate::sys::{self, Guard};
use crate::{utc_now, Error, Result};

/// How long a release waits for the guard, and for a reader to let go of the lock file.
const RELEASE_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug)]
pub struct LockOptions {
    /// How long to wait for another holder.
    pub timeout: Duration,
    pub poll: Duration,
    /// A lock this old whose holder cannot be confirmed alive is presumed abandoned. Every
    /// legitimate hold is one command long, so the default is generous.
    pub stale_after: Duration,
}

impl Default for LockOptions {
    fn default() -> Self {
        LockOptions {
            timeout: Duration::from_secs(10),
            poll: Duration::from_millis(50),
            stale_after: Duration::from_secs(300),
        }
    }
}

/// A held lock. Dropping it releases it.
#[derive(Debug)]
#[must_use = "the lock is released when this is dropped"]
pub struct FileLock {
    path: PathBuf,
    /// None only while dropping.
    file: Option<File>,
    broke_stale_lock: Option<String>,
}

impl FileLock {
    /// Lock `target` with the default options.
    pub fn acquire(target: impl AsRef<Path>) -> Result<FileLock> {
        LockOptions::default().acquire(target)
    }

    /// The lock file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Why an abandoned lock had to be broken to get this one, for the caller to report
    /// rather than silently paper over a crashed agent.
    pub fn broke_stale_lock(&self) -> Option<&str> {
        self.broke_stale_lock.as_deref()
    }
}

impl LockOptions {
    pub fn acquire(&self, target: impl AsRef<Path>) -> Result<FileLock> {
        let path = with_suffix(&tidy(target.as_ref()), ".lock");
        create_parent(&path).map_err(Error::io(&path))?;
        let deadline = Instant::now() + self.timeout;
        let mut broke_stale_lock = None;
        loop {
            if let Some(file) = create(&path).map_err(Error::io(&path))? {
                return Ok(FileLock {
                    path,
                    file: Some(file),
                    broke_stale_lock,
                });
            }
            if self.stale_reason(&path).is_some() {
                if let Some(reason) = self.break_stale(&path) {
                    broke_stale_lock = Some(reason);
                    continue;
                }
            }
            if Instant::now() >= deadline {
                return Err(Error::LockTimeout {
                    held_by: held_by(&holder(&path)),
                    timeout: self.timeout.as_secs_f64(),
                    path,
                });
            }
            sleep(self.poll);
        }
    }

    /// Why the existing lock is abandoned, or None if it looks live.
    fn stale_reason(&self, path: &Path) -> Option<String> {
        // An error means it is gone, or (Windows) being deleted right now.
        let modified = fs::metadata(path).and_then(|m| m.modified()).ok()?;
        let age = modified.elapsed().unwrap_or_default();

        let info = holder(path);
        // A pid on another machine says nothing about a process on this one.
        let same_host = match info.get("host") {
            None | Some(Value::Null) => true,
            Some(host) => host.as_str() == Some(sys::hostname().as_str()),
        };
        if let (true, Some(pid)) = (same_host, info.get("pid").and_then(Value::as_i64)) {
            match sys::pid_alive(pid) {
                Some(false) => return Some(format!("holder pid {pid} is gone")),
                Some(true) => return None,
                None => {} // could not tell is not dead: only age decides
            }
        }
        (age >= self.stale_after).then(|| {
            format!(
                "held for {:.0}s with no reachable holder",
                age.as_secs_f64()
            )
        })
    }

    /// Delete the lock if it is still abandoned. The reason when we deleted it.
    fn break_stale(&self, path: &Path) -> Option<String> {
        let _guard = guard(path, self.poll)?;
        // The verdict that brought us here may be about a lock someone else has already
        // broken and replaced; deleting that one would put two processes inside.
        let reason = self.stale_reason(path)?;
        // Refused (Windows): someone has it open, so not abandoned yet. Gone: try to take it.
        fs::remove_file(path).ok().map(|()| reason)
    }
}

/// Take the lock if it is free; None when it exists.
fn create(path: &Path) -> io::Result<Option<File>> {
    let mut file = match sys::create_lock_file(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
        // Windows says this, not "exists", while a deleted lock is still open somewhere.
        Err(e) if sys::is_sharing_refusal(&e) => return Ok(None),
        Err(e) => return Err(e),
    };
    let payload = json!({"pid": std::process::id(), "host": sys::hostname(), "at": utc_now()});
    let written = to_line(&payload)
        .map_err(io::Error::from)
        .and_then(|line| file.write_all(&line));
    if let Err(e) = written {
        release(path, file); // a full disk must not leave a nameless lock behind
        return Err(e);
    }
    Ok(Some(file))
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            release(&self.path, file);
        }
    }
}

fn release(path: &Path, file: File) {
    // Proceed even unguarded: keeping the lock would block everyone until we exit.
    let _guard = guard(path, RELEASE_WAIT);
    let ours = sys::same_file(&file, path);
    drop(file);
    if !ours {
        return; // broken while we held it; the path is a successor's lock
    }
    let deadline = Instant::now() + RELEASE_WAIT;
    loop {
        match fs::remove_file(path) {
            // Windows: a waiter is reading who holds it. That takes microseconds.
            Err(e) if sys::is_sharing_refusal(&e) && Instant::now() < deadline => {
                sleep(Duration::from_millis(5));
            }
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                // It names a live pid, ours, so nobody would ever break it. Without the name
                // it ages out.
                let _ = OpenOptions::new().write(true).truncate(true).open(path);
                return;
            }
            _ => return,
        }
    }
}

/// Exclusive right to delete the lock file, or None if not obtained in `wait`.
fn guard(lock: &Path, wait: Duration) -> Option<Guard> {
    let path = with_suffix(lock, ".guard");
    let deadline = Instant::now() + wait;
    loop {
        // An error means held, or on its way out.
        if let Ok(guard) = Guard::try_take(&path) {
            return Some(guard);
        }
        if Instant::now() >= deadline {
            return None;
        }
        sleep(Duration::from_millis(10));
    }
}

/// Whatever the lock file says about its holder. Empty when unreadable.
fn holder(path: &Path) -> Map<String, Value> {
    let parsed = fs::read(path)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok());
    match parsed {
        Some(Value::Object(info)) => info,
        // A bare pid is what pre-0.5 locks contain.
        Some(pid) if pid.is_i64() => Map::from_iter([("pid".to_string(), pid)]),
        _ => Map::new(),
    }
}

fn held_by(info: &Map<String, Value>) -> String {
    if info.is_empty() {
        return String::new();
    }
    let field = |key: &str| match info.get(key) {
        None => "?".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    format!(
        " (held by pid {} on {} since {})",
        field("pid"),
        field("host"),
        field("at")
    )
}

/// The path as Python's `pathlib` prints it, for output that quotes it.
pub(crate) fn tidy(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| *c != Component::CurDir)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A dead holder's lock in a directory of its own. The race tests in `tests/lock.rs` hit
    /// these interleavings only now and then, so each is staged here.
    fn abandoned(name: &str) -> (PathBuf, PathBuf, LockOptions) {
        let dir = std::env::temp_dir().join(format!("tidetable-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("todo.json");
        fs::write(with_suffix(&target, ".lock"), "2147483647").unwrap();
        let options = LockOptions {
            timeout: Duration::from_millis(100),
            ..LockOptions::default()
        };
        (dir, target, options)
    }

    #[test]
    fn a_late_breaker_does_not_remove_the_new_holders_lock() {
        let (dir, target, options) = abandoned("late");
        let path = with_suffix(&target, ".lock");
        assert!(options.stale_reason(&path).is_some()); // judged stale, then descheduled
        let mut first = options.acquire(&target).unwrap();
        assert!(first.broke_stale_lock().is_some());
        // Windows would refuse the deletion anyway while `first` has the file open.
        let file = first.file.take();
        drop(file);
        assert_eq!(options.break_stale(&path), None);
        assert!(path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nobody_breaks_a_lock_without_the_guard() {
        let (dir, target, options) = abandoned("guard");
        let path = with_suffix(&target, ".lock");
        let held = guard(&path, Duration::ZERO).unwrap();
        assert!(guard(&path, Duration::from_millis(50)).is_none());
        assert_eq!(options.break_stale(&path), None);
        assert!(path.exists());
        drop(held);
        assert!(options.break_stale(&path).is_some());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "guard left behind");
        fs::remove_dir_all(dir).unwrap();
    }
}
