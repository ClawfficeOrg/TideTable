//! Read-only TKRun discovery. A log header is display data, never evidence
//! that the process currently holding that PID is the runner.
use crate::sys;
use regex::Regex;
use serde_json::{json, Value};
use std::{fs, path::Path, sync::LazyLock};

static HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^## (\d{4}-\d{2}-\d{2}) run \(pid (\d+)\)").unwrap());
static WORKTREE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"on ([\w./-]+); deadline ([\d:]+)").unwrap());

#[derive(Default)]
struct Log {
    date: Option<String>,
    pid: Option<i64>,
    branch: Option<String>,
    deadline: Option<String>,
    last: String,
    ended: bool,
}

fn latest_log(ctl: &Path) -> Log {
    let bytes = fs::read(ctl.join("log.md")).unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes);
    // Only inspect the latest run. Earlier END lines must not close it.
    let mut log = Log::default();
    let mut last = None;
    for line in text.lines().rev() {
        if log.branch.is_none() {
            if let Some(m) = WORKTREE.captures(line) {
                log.branch = Some(m[1].into());
                log.deadline = Some(m[2].into());
            }
        }
        last = last.or_else(|| line.strip_prefix("- "));
        log.ended |= line.contains(" END (");
        if let Some(header) = HEADER.captures(line) {
            log.date = Some(header[1].into());
            log.pid = header[2].parse().ok();
            log.last = last.unwrap_or_default().trim().into();
            return log;
        }
    }
    Log::default()
}

fn process(ctl: &Path) -> (Option<i64>, Option<bool>) {
    let text = fs::read_to_string(ctl.join("pid")).unwrap_or_default();
    let raw = text.trim();
    let Ok(pid) = raw.parse::<i64>() else {
        return (None, Some(false));
    };
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return (None, Some(false));
    }
    let alive = sys::pid_alive(pid);
    if pid > 0 && alive != Some(false) {
        let stamp = fs::read_to_string(ctl.join("pid.start")).unwrap_or_default();
        if let Some((recorded, token)) = stamp.trim().split_once(' ') {
            if recorded == raw
                && !token.is_empty()
                && sys::pid_start(pid).is_some_and(|actual| actual != token)
            {
                return (Some(pid), Some(false));
            }
        }
    }
    (Some(pid), alive)
}

/// Search the nearest 64 directories, preferring the current name within each.
pub fn find_state(start: &Path) -> Option<Value> {
    let start = start
        .canonicalize()
        .or_else(|_| std::path::absolute(start))
        .ok()?;
    for root in start.ancestors().take(64) {
        for name in [".tkrun", ".overnight"] {
            let ctl = root.join(name);
            if !ctl.exists() {
                continue;
            }
            let stop = ctl.join("STOP").exists();
            let kill = ctl.join("KILL").exists();
            let (pid, alive) = process(&ctl);
            let log = latest_log(&ctl);
            let pid = pid.or(log.pid);
            // Unknown liveness must never hide a possibly active runner.
            let status = if alive != Some(false) {
                "running"
            } else if kill {
                "killed"
            } else if stop {
                "stopped"
            } else if log.ended {
                "finished"
            } else if pid.is_some() {
                "stale"
            } else {
                "unknown"
            };
            return Some(json!({
                "status":status, "pid":pid, "alive":alive, "date":log.date,
                "branch":log.branch, "deadline":log.deadline, "stop_requested":stop,
                "kill_requested":kill, "last":log.last, "dir":name
            }));
        }
    }
    None
}
