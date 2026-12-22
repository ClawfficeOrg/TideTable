"""JSON reads, atomic writes, the file lock, and the append-only event log.

Parallel agents are the point of this tool, so every write goes through here:
a temp file in the same directory followed by an atomic rename, under a lock.
"""

from __future__ import annotations

import json
import os
import socket
import tempfile
import time
from contextlib import contextmanager
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterator

#: A lock this old whose holder cannot be confirmed alive is presumed abandoned.
#: Every legitimate hold is one command long — sub-second — so this is generous.
DEFAULT_STALE_AFTER = 300.0

#: How long a release waits for the guard, and for a reader to let go of the lock file.
RELEASE_WAIT = 2.0


class LockTimeout(RuntimeError):
    """Another process holds the lock and did not release it in time."""


class WriteFailed(RuntimeError):
    """The todo file or its event log could not be written; neither was changed."""


def _pid_alive(pid: int) -> bool | None:
    """True/False if we can tell whether `pid` is running, None if we cannot.

    Never use `os.kill(pid, 0)` for this on Windows: CPython implements
    `os.kill` there as `TerminateProcess(handle, sig)`, so the POSIX
    "signal 0 just probes" idiom would kill the process instead.
    """
    if pid <= 0:
        return None

    if os.name == "nt":
        try:
            import ctypes
            from ctypes import wintypes

            PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
            STILL_ACTIVE = 259

            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel32.OpenProcess.restype = wintypes.HANDLE
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
            if not handle:
                # ERROR_INVALID_PARAMETER means no such pid; anything else
                # (typically ERROR_ACCESS_DENIED) means it exists but is not ours.
                return False if ctypes.get_last_error() == 87 else None
            try:
                code = wintypes.DWORD()
                if not kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                    return None
                return code.value == STILL_ACTIVE
            finally:
                kernel32.CloseHandle(handle)
        except Exception:
            return None

    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True  # exists, owned by someone else
    except OSError:
        return None


def _pid_start(pid: int) -> str | None:
    """An opaque token for when `pid` started, or None if we cannot tell.

    A pid is reused after a crash or reboot; pid plus start time is not. Compare
    tokens for equality only: the format differs per platform.
    """
    if pid <= 0:
        return None
    if os.name == "nt":
        try:
            import ctypes
            from ctypes import wintypes

            kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
            kernel32.OpenProcess.restype = wintypes.HANDLE
            handle = kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
            if not handle:
                return None
            handle = wintypes.HANDLE(handle)
            try:
                created, exited, kernel, user = (wintypes.FILETIME() for _ in range(4))
                if not kernel32.GetProcessTimes(handle, ctypes.byref(created), ctypes.byref(exited),
                                                ctypes.byref(kernel), ctypes.byref(user)):
                    return None
                return f"nt:{(created.dwHighDateTime << 32) | created.dwLowDateTime}"
            finally:
                kernel32.CloseHandle(handle)
        except Exception:
            return None
    try:
        # The name in field 2 may hold spaces and parentheses, so split after the last one.
        # starttime (field 22) counts from boot, so the boot id has to be part of the token.
        fields = Path(f"/proc/{pid}/stat").read_text(errors="replace").rpartition(")")[2].split()
        boot = Path("/proc/sys/kernel/random/boot_id").read_text().strip()
        return f"linux:{boot}:{fields[19]}"
    except (OSError, IndexError):
        pass
    try:
        import subprocess

        r = subprocess.run(["ps", "-o", "lstart=", "-p", str(pid)], capture_output=True, text=True,
                           timeout=10, env={**os.environ, "LC_ALL": "C", "TZ": "UTC"})
        return f"ps:{' '.join(r.stdout.split())}" if r.returncode == 0 and r.stdout.strip() else None
    except (OSError, subprocess.SubprocessError):
        return None


class FileLock:
    """Cooperative lock on <target>.lock via exclusive create.

    A crashed holder used to leave the lock behind forever, so the lock file
    records who took it and this breaks it back open when that holder is gone:
    positively dead by pid, or older than `stale_after` when the pid cannot be
    checked (a different machine on a shared filesystem, a recycled pid).

    "Check whose lock this is, then delete it" is two steps, and the file at the
    path can change hands in between. Everything that deletes the lock, breaking
    or releasing, does both steps under `_guard`.
    """

    def __init__(
        self,
        target: str | Path,
        timeout: float = 10.0,
        poll: float = 0.05,
        stale_after: float = DEFAULT_STALE_AFTER,
    ):
        self.path = Path(str(target) + ".lock")
        self.timeout = timeout
        self.poll = poll
        self.stale_after = stale_after
        self._fd: int | None = None
        #: Set when this acquisition had to break an abandoned lock, so callers
        #: can report it rather than silently papering over a crashed agent.
        self.broke_stale_lock: str | None = None

    def holder(self) -> dict:
        """Whatever the lock file says about its holder. Empty when unreadable.

        Pre-0.5 locks hold a bare pid, so that shape is still understood.
        """
        try:
            raw = self.path.read_text(encoding="utf-8").strip()
        except (OSError, UnicodeDecodeError):
            return {}
        if not raw:
            return {}
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            return {}
        if isinstance(parsed, dict):
            return parsed
        # A bare pid is valid JSON, and is what pre-0.5 locks contain.
        return {"pid": parsed} if isinstance(parsed, int) else {}

    def _stale_reason(self) -> str | None:
        """Why the existing lock is abandoned, or None if it looks live."""
        try:
            age = max(0.0, time.time() - self.path.stat().st_mtime)
        except (FileNotFoundError, PermissionError):
            return None                   # gone, or (Windows) being deleted right now

        info = self.holder()
        pid = info.get("pid")
        host = info.get("host")

        # A pid on another machine says nothing about a process on this one.
        same_host = host is None or host == socket.gethostname()
        if same_host and isinstance(pid, int):
            alive = _pid_alive(pid)
            if alive is False:
                return f"holder pid {pid} is gone"
            if alive is True:
                return None

        if age >= self.stale_after:
            return f"held for {age:.0f}s with no reachable holder"
        return None

    @contextmanager
    def _guard(self, wait: float) -> Iterator[bool]:
        """Exclusive right to delete the lock file; yields False if not obtained in `wait`s.

        `<lock>.guard` is owned by the OS, not by its existence, so a crash frees it
        and it never needs a staleness rule of its own.
        """
        path = str(self.path) + ".guard"
        deadline = time.monotonic() + wait
        fd: int | None = None
        while fd is None:
            try:
                if os.name == "nt":
                    # O_TEMPORARY: Windows deletes the file when the handle closes, however it closes.
                    fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_RDWR | os.O_TEMPORARY)
                else:
                    fd = self._flock(path)
            except OSError:
                pass                      # held, or on its way out
            if fd is None:
                if time.monotonic() >= deadline:
                    break
                time.sleep(min(self.poll, 0.01))
        try:
            yield fd is not None
        finally:
            if fd is not None:
                if os.name != "nt":
                    try:
                        os.unlink(path)   # before the close: we still hold the flock
                    except OSError:
                        pass
                os.close(fd)

    @staticmethod
    def _flock(path: str) -> int | None:
        """An fd holding the flock on the file at `path`, or None when another process has it."""
        import fcntl

        fd = os.open(path, os.O_CREAT | os.O_RDWR)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # The last owner unlinked the file while we opened it: our lock guards nothing.
            if os.path.samestat(os.fstat(fd), os.stat(path)):
                return fd
        except OSError:
            pass
        os.close(fd)
        return None

    def _break(self) -> bool:
        """Delete the lock if it is still abandoned. True when it is out of the way."""
        with self._guard(self.poll) as guarded:
            if not guarded:
                return False
            # The verdict that brought us here may be about a lock someone else has already
            # broken and replaced; deleting that one would put two processes inside.
            reason = self._stale_reason()
            if reason is None:
                return False
            try:
                self.path.unlink()
            except FileNotFoundError:
                return True
            except PermissionError:
                return False              # Windows: someone has it open, so not abandoned yet
            self.broke_stale_lock = reason
            return True

    def _create(self) -> bool:
        """Take the lock if it is free. False when it exists."""
        try:
            self._fd = os.open(self.path, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except FileExistsError:
            return False
        except PermissionError:
            # Windows says this, not "exists", while a deleted lock is still open somewhere.
            if os.name != "nt" or not os.access(self.path.parent, os.W_OK):
                raise
            return False
        payload = {
            "pid": os.getpid(),
            "host": socket.gethostname(),
            "at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        }
        try:
            os.write(self._fd, json.dumps(payload).encode("utf-8"))
        except BaseException:
            self._release()               # a full disk must not leave a nameless lock behind
            raise
        return True

    def _release(self) -> None:
        fd, self._fd = self._fd, None
        if fd is None:
            return
        with self._guard(RELEASE_WAIT):
            # Proceed even unguarded: keeping the lock would block everyone until we exit.
            try:
                ours = os.path.samestat(os.fstat(fd), os.stat(self.path))
            except OSError:
                ours = False
            os.close(fd)
            if not ours:
                return                    # broken while we held it; the path is a successor's lock
            deadline = time.monotonic() + RELEASE_WAIT
            while True:
                try:
                    self.path.unlink()
                    return
                except FileNotFoundError:
                    return
                except PermissionError:
                    # Windows: a waiter is reading who holds it. That takes microseconds.
                    if time.monotonic() >= deadline:
                        raise
                    time.sleep(0.005)

    def __enter__(self) -> "FileLock":
        deadline = time.monotonic() + self.timeout
        self.path.parent.mkdir(parents=True, exist_ok=True)
        while not self._create():
            if self._stale_reason() and self._break():
                continue
            if time.monotonic() >= deadline:
                info = self.holder()
                held_by = ""
                if info:
                    held_by = (f" (held by pid {info.get('pid', '?')} on "
                               f"{info.get('host', '?')} since {info.get('at', '?')})")
                raise LockTimeout(
                    f"could not acquire {self.path} within {self.timeout:g}s{held_by}; "
                    f"delete it if no other agent is running"
                )
            time.sleep(self.poll)
        return self

    def __exit__(self, *exc_info) -> None:
        self._release()


def read_json(path: str | Path) -> dict:
    for attempt in range(20):
        try:
            with open(path, encoding="utf-8") as f:
                return json.load(f)
        except PermissionError:
            # Windows refuses to open a file in the moment another process replaces it.
            if os.name != "nt" or attempt == 19:
                raise
            time.sleep(0.01)
    raise AssertionError("unreachable")


def _replace_with_retry(tmp: str, target: Path, attempts: int = 8, delay: float = 0.05) -> None:
    """os.replace, retried on Windows sharing violations.

    Windows refuses to replace a file another process has open (a reader, an editor,
    antivirus) with WinError 5 / 32. Those clear in milliseconds. A real permission
    problem still surfaces after the last attempt, about a second later.
    """
    for i in range(attempts):
        try:
            os.replace(tmp, target)
            return
        except PermissionError:
            if i == attempts - 1:
                raise
            time.sleep(delay * (2 ** min(i, 4)))


def write_json(data: dict, path: str | Path) -> None:
    """Write JSON atomically: temp file in the same dir, then rename."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=str(target.parent), prefix=target.name, suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(data, f, indent=2, ensure_ascii=False)
            f.write("\n")
        _replace_with_retry(tmp, target)
    except BaseException:
        try:
            os.unlink(tmp)
        except FileNotFoundError:
            pass
        raise


def _pending_path(path: str | Path) -> Path:
    return Path(str(path) + ".pending")


def write_in_place(data: dict, path: str | Path) -> None:
    """Rewrite an existing JSON file without replacing it. Caller holds the FileLock.

    For a file `write_json` cannot rename over: a single-file bind mount in Docker.
    That cannot be atomic, so the whole new content sits in `<path>.pending` until
    the file is complete, and `read_in_place` uses it when it finds the file torn.
    """
    target, pending = Path(path), _pending_path(path)
    content = (json.dumps(data, indent=2) + "\n").encode("utf-8")
    try:
        before = target.read_bytes()
        with open(pending, "wb") as f:
            f.write(content)
            f.flush()
            os.fsync(f.fileno())
        try:
            with open(target, "r+b") as f:
                f.write(content)
                f.truncate()
                f.flush()
                os.fsync(f.fileno())
        except OSError:
            if target.read_bytes() != before:
                raise                     # torn: the pending copy is what readers now need
            _drop_pending(pending)
            raise
    except OSError as e:
        raise WriteFailed(f"cannot write {target}: {e}") from e
    _drop_pending(pending)


def _drop_pending(pending: Path) -> None:
    """Best effort: Windows refuses while a reader has it open, and a leftover copy is only
    read if the file itself is torn."""
    for _ in range(20):
        try:
            pending.unlink(missing_ok=True)
            return
        except OSError:
            time.sleep(0.01)


def read_in_place(path: str | Path) -> dict:
    """Read a file written by `write_in_place`, also during a write or after a crash in one."""
    for attempt in range(5):
        if attempt:
            time.sleep(0.02)              # the write may have finished between the two reads
        try:
            return read_json(path)
        except ValueError as e:           # not JSON, or cut inside a character
            error = e
        try:
            return read_json(_pending_path(path))
        except (OSError, ValueError):
            pass
    raise error


# ---------------------------------------------------------------------------
# Append-only event log
# ---------------------------------------------------------------------------


LEGACY_ENV_PREFIX = "TASKERKEEPER_"
ENV_PREFIX = "TIDETABLE_"


def env_get(suffix: str, default: str = "") -> str:
    """`TIDETABLE_<suffix>`, falling back to the pre-rename `TASKERKEEPER_<suffix>`.

    The new name wins when both are set. The fallback keeps existing
    supervisors and shell profiles working through the rename.
    """
    for prefix in (ENV_PREFIX, LEGACY_ENV_PREFIX):
        value = os.environ.get(prefix + suffix)
        if value is not None:
            return value
    return default


def events_path(todo_path: str | Path) -> Path:
    """The event log beside a todo file."""
    return Path(str(todo_path) + ".events.jsonl")


def events_enabled() -> bool:
    """`TIDETABLE_EVENTS=0` turns the log off."""
    return env_get("EVENTS", "1").strip().lower() not in ("0", "false", "no")


def append_event(todo_path: str | Path, event: dict) -> None:
    """Append one event. Never raises — losing an audit line must not fail a write.

    JSONL rather than an array inside the todo file: appending is one syscall,
    the todo file stays small and diffable, and a crash mid-append truncates one
    line instead of corrupting the roadmap.
    """
    if not events_enabled():
        return
    try:
        _append_jsonl(events_path(todo_path), event)
    except OSError:
        pass


def _append_jsonl(path: Path, entry: dict) -> int:
    """Append one line, all of it or none. Returns the size to truncate to, to undo it."""
    line = (json.dumps(entry, ensure_ascii=False) + "\n").encode("utf-8")
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "ab+") as f:
        size = f.seek(0, os.SEEK_END)
        if size:
            f.seek(size - 1)
            if f.read(1) != b"\n":
                # A torn append. Close its line, or this entry is lost along with it.
                line = b"\n" + line
    try:
        with open(path, "ab") as f:
            f.write(line)
    except OSError:
        _truncate(path, size)
        raise
    return size


def _truncate(path: Path, size: int) -> None:
    try:
        os.truncate(path, size)
    except OSError:
        pass


def commit(data: dict, todo_path: str | Path, event: dict) -> None:
    """Save the todo file together with its event, or raise WriteFailed and change neither.

    For the hub, whose stale-write check counts events: a write saved without its
    event would be invisible to the next writer. So unlike `append_event` this
    ignores `TIDETABLE_EVENTS=0` and does not swallow errors. The event goes first
    because it is the one that can be undone (truncated) even on a full disk. The
    caller holds the FileLock, so nothing else appends in between.
    """
    path = events_path(todo_path)
    try:
        size = _append_jsonl(path, event)
    except OSError as e:
        raise WriteFailed(f"cannot append to {path}: {e}") from e
    try:
        write_json(data, todo_path)
    except BaseException as e:
        _truncate(path, size)
        if isinstance(e, OSError):
            raise WriteFailed(f"cannot write {todo_path}: {e}") from e
        raise


def conflicts_path(todo_path: str | Path) -> Path:
    """The hub's conflict list beside a todo file: writes it refused as stale."""
    return Path(str(todo_path) + ".conflicts.jsonl")


def append_conflict(todo_path: str | Path, entry: dict) -> None:
    """Append one refused write. Append-only: a person resolves conflicts, nothing replays them.

    Unlike `append_event` this ignores `TIDETABLE_EVENTS=0` and does not swallow
    errors: the conflict list is the only record of a write the hub threw away.
    """
    _append_jsonl(conflicts_path(todo_path), entry)


def read_conflicts(todo_path: str | Path) -> list[dict]:
    """Every recorded conflict, oldest first."""
    return _read_jsonl(conflicts_path(todo_path))


def read_events(todo_path: str | Path) -> list[dict]:
    """Every event, oldest first. Unparseable lines are skipped, not fatal."""
    return _read_jsonl(events_path(todo_path))


def read_events_from(todo_path: str | Path, offset: int,
                     size: int) -> tuple[list[tuple[dict, int]], int]:
    """Events between two byte positions: [(event, position after it)], and where to go on.

    An offset that is not the start of a line in this log (it was rotated or
    replaced) starts over. A last line without its newline is left for next time.
    """
    out: list[tuple[dict, int]] = []
    with open(events_path(todo_path), "rb") as f:
        if offset > size:
            offset = 0
        elif offset:
            f.seek(offset - 1)
            if f.read(1) != b"\n":
                offset = 0
        f.seek(offset)
        for line in f.read(size - offset).split(b"\n")[:-1]:
            offset += len(line) + 1
            try:
                event = json.loads(line.decode("utf-8", "replace"))
            except json.JSONDecodeError:
                continue
            if isinstance(event, dict):
                out.append((event, offset))
    return out, offset


def _read_jsonl(path: Path) -> list[dict]:
    if not path.is_file():
        return []
    out: list[dict] = []
    # A line torn inside a character must cost that line, not every read of the log.
    with open(path, encoding="utf-8", errors="replace") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            try:
                parsed = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(parsed, dict):
                out.append(parsed)
    return out
