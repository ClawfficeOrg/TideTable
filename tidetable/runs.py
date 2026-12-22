"""Live run state for the TKRun unattended runner.

Reads what the runner leaves on disk — `<repo>/.tkrun/` (or a legacy
`.overnight/`): the `pid`, the `STOP`/`KILL` sentinels and the append-only
`log.md`. It answers one question for a sidebar or an operator: *is a run
live, and on what?* It never writes and never schedules; the runner owns
both. The control-directory names live here so `tkrun` and `sidebar` agree
on where to look.
"""

from __future__ import annotations

import re
from pathlib import Path

from tidetable.jsonio import _pid_alive, _pid_start

#: The runner's control directory, and the pre-0.11 name read as a fallback.
RUN_DIR_NAME = ".tkrun"
LEGACY_RUN_DIR_NAME = ".overnight"
#: Beside `pid`: "<pid> <start token>", which tells the runner from a later process that got
#: its pid. A separate file, so `pid` stays a bare number for everything that reads it.
PID_START_NAME = "pid.start"

_LOG_HEADER = re.compile(r"^## (\d{4}-\d{2}-\d{2}) run \(pid (\d+)\)")
_LOG_WORKTREE = re.compile(r"on ([\w./-]+); deadline ([\d:]+)")


def control_dir(root: str | Path) -> Path:
    """Where `stop`/`kill`/the pid file live: `.tkrun/`, else a legacy `.overnight/`.

    A new run uses `.tkrun/`; an existing `.overnight/` (a run started before the
    rename, or a checkout that has not migrated) is used when `.tkrun/` is absent.
    """
    root = Path(root)
    current = root / RUN_DIR_NAME
    legacy = root / LEGACY_RUN_DIR_NAME
    return legacy if (not current.exists() and legacy.exists()) else current


def runner_process(ctl: Path) -> tuple[int | None, bool | None, bool]:
    """(pid, alive, verified) for the runner recorded in `ctl`.

    `alive` is False when the process is gone *or* the pid now belongs to another
    process, and None when we cannot tell; treat None as alive. `verified` is True
    only when the recorded start time matches: the one case where it is safe to
    signal the pid.
    """
    try:
        raw = (ctl / "pid").read_text(encoding="ascii", errors="replace").strip()
    except OSError:
        return None, False, False
    if not (raw.isascii() and raw.isdigit()):
        return None, False, False
    pid = int(raw)
    alive = _pid_alive(pid)
    if alive is False:
        return pid, False, False
    try:
        rec_pid, _, recorded = (ctl / PID_START_NAME).read_text(encoding="utf-8").strip().partition(" ")
    except (OSError, UnicodeDecodeError):
        return pid, alive, False          # a run started before start times were recorded
    current = _pid_start(pid)
    if rec_pid != raw or not recorded or current is None:
        return pid, alive, False
    return (pid, alive, True) if current == recorded else (pid, False, False)


def _read_log(log_file: Path) -> dict:
    """The newest run's header, worktree line and last event from the append-only log."""
    info: dict = {}
    try:
        lines = log_file.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return info
    header_at = -1
    for i, line in enumerate(lines):
        if _LOG_HEADER.match(line):
            header_at = i
    if header_at < 0:
        return info
    m = _LOG_HEADER.match(lines[header_at])
    info["date"], info["pid"] = m.group(1), int(m.group(2))
    for line in lines[header_at:]:
        w = _LOG_WORKTREE.search(line)
        if w:
            info["branch"], info["deadline"] = w.group(1), w.group(2)
        if line.startswith("- "):
            info["last"] = line[2:].strip()
        if " END (" in line:
            info["ended"] = True
    return info


def run_state(root: str | Path) -> dict | None:
    """Describe the run recorded under `root`, or None when there is nothing.

    `status` is one of: `running` (the runner is alive), `finished` (an END line),
    `stopped`/`killed` (a sentinel is present and nothing is alive), or
    `stale` (the runner is gone and there is no END). Unknown liveness
    (a platform that cannot tell) is reported as `running` rather than dead, so a
    live run is never hidden; `alive` is then None.
    """
    root = Path(root)
    ctl = control_dir(root)
    if not ctl.exists():
        return None
    stop = (ctl / "STOP").exists()
    kill = (ctl / "KILL").exists()
    pid, alive, _ = runner_process(ctl)
    log = _read_log(ctl / "log.md")
    if pid is None:
        # For display only: the header records it even between runs. A live runner always has
        # a pid file, so this number is never probed; by now it may be someone else's.
        pid = log.get("pid")
    ended = bool(log.get("ended"))
    if alive is not False:
        status = "running"
    elif kill:
        status = "killed"
    elif stop:
        status = "stopped"
    elif ended:
        status = "finished"
    elif pid is not None:
        status = "stale"
    else:
        status = "unknown"
    return {
        "status": status,
        "pid": pid,
        "alive": alive,
        "date": log.get("date"),
        "branch": log.get("branch"),
        "deadline": log.get("deadline"),
        "stop_requested": stop,
        "kill_requested": kill,
        "last": log.get("last", ""),
        "dir": ctl.name,
    }


def find_state(start: str | Path) -> dict | None:
    """Walk up from `start` looking for a `.tkrun/` or `.overnight/` control dir."""
    d = Path(start).resolve()
    for _ in range(64):
        state = run_state(d)
        if state is not None:
            return state
        if d.parent == d:
            return None
        d = d.parent
    return None
