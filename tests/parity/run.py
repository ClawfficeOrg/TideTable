"""Capture Python goldens explicitly, or verify both local executables against them."""
from __future__ import annotations

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path[:0] = [str(HERE.parent), str(ROOT)]
import hermetic  # isolate the project environment before importing TideTable

import argparse
import json
import os
import re
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
from tempfile import TemporaryDirectory
from threading import Barrier

from tidetable.jsonio import FileLock

PYTHON = [sys.executable, "-m", "tidetable"]
STATES = {"empty", "all-done", "one-ready", "blocked-task", "blocked-phase", "held",
          "expired", "queued", "cancelled-prerequisite", "cycle", "duplicate-id", "missing-field"}


def prepare(root: Path, fixture: dict) -> dict[str, str]:
    (root / "todo.json").write_text(json.dumps(fixture["todo"]), encoding="utf-8")
    if fixture.get("events"):
        lines = "".join(json.dumps(e) + "\n" for e in fixture["events"])
        (root / "todo.json.events.jsonl").write_text(lines, encoding="utf-8")
    # Stop config discovery here even if TEMP lives under a checkout.
    (root / ".tidetable").mkdir()
    (root / ".tidetable/agents.json").write_text("{}", encoding="utf-8")
    env = os.environ.copy()
    hermetic.scrub(env)
    env.update(fixture["env"], TIDETABLE_CONFIG_HOME=str(root / "user"),
               PYTHONPATH=str(ROOT), PYTHONIOENCODING="utf-8")
    return env


def stamp(value: str) -> datetime:
    return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)


def capture(exe: list[str], fixture: dict, argv: list[str]) -> dict:
    with TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        env = prepare(root, fixture)
        before = datetime.now(timezone.utc).replace(microsecond=0)
        result = subprocess.run(exe + argv, cwd=root, env=env, capture_output=True, timeout=30)
        if result.returncode not in (0, 1, 2) or (result.stderr and result.returncode != 2):
            raise AssertionError(result.stderr.decode("utf-8", "replace"))
        raw = result.stdout
        if os.linesep == "\r\n":
            raw = raw.replace(b"\r\n", b"\n")
            if raw.replace(b"\n", b"\r\n") != result.stdout:
                raise AssertionError("unexpected stdout line endings")
        text = raw.decode("utf-8")
        if argv[1] == "start" and result.returncode == 0:
            saved = json.loads((root / "todo.json").read_text(encoding="utf-8"))
            task = next(t for p in saved["phases"] for t in p["tasks"] if t["id"] == argv[3])
            minutes = int(argv[argv.index("--lease") + 1] if "--lease" in argv
                          else env["TIDETABLE_LEASE_MINUTES"])
            claimed = stamp(task["claimed_at"])
            expiry = task["lease_expires_at"]
            if not before <= claimed <= datetime.now(timezone.utc) or stamp(expiry) != claimed + timedelta(minutes=minutes):
                raise AssertionError(f"incorrect lease: {task}")
            text = text.replace(expiry, "<lease_expires_at>")
        if argv[1] == "release" and text.startswith("{"):
            # The tag command contains the absolute directory of this temporary file.
            text = text.replace(json.dumps(str(root), ensure_ascii=False), '"<root>"')
        return {"exit": result.returncode, "stdout": text}


def markdown(text: str) -> list[tuple]:
    parts = []
    for line in text.splitlines():
        if line.startswith("# "):
            parts.append(("project",))
        elif line.startswith("## "):
            parts.append(("phase", *re.findall(r"\d+\.\d+", line)[:1]))
        elif line.startswith("- ["):
            parts.append(("task", *re.findall(r"\[([ x])\] \*\*([^*]+)\*\*", line)))
        elif line.startswith("  - "):
            parts.append(("detail",))
    return parts


def panel(text: str, argv: list[str]) -> list[str]:
    width = max(20, int(argv[argv.index("--width") + 1])) if "--width" in argv else 80
    headings = []
    for line in text.splitlines():
        if len(line) > width:
            raise AssertionError(f"line exceeds {width} characters: {line!r}")
        match = re.match(r"^(Run|Current|Concurrent|Upcoming|Phase|Overall)\b", line)
        if match:
            headings.append(match[1])
    return headings


def unique(pairs: list[tuple]) -> dict:
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise AssertionError("duplicate JSON key")
    return obj


def compare(case: dict, actual: dict) -> None:
    argv = case["argv"]
    if actual["exit"] != case["exit"]:
        raise AssertionError(f"exit {actual['exit']} != {case['exit']}: {actual['stdout']}")
    expected = case["stdout"]
    got = actual["stdout"]
    if "--json" in argv and expected.startswith(("{", "[")):
        # Canonical bytes keep true, 1 and 1.0 distinct even though Python
        # considers them equal. Object order and indentation are free (§10).
        def canonical(s: str) -> bytes:
            value = json.loads(s, object_pairs_hook=unique)
            return json.dumps(value, sort_keys=True, allow_nan=False).encode()
        same = canonical(expected) == canonical(got)
    elif argv[1] == "sidebar":
        same = panel(expected, argv) == panel(got, argv)
    elif argv[1] == "convert":
        same = markdown(expected) == markdown(got)
    else:
        same = expected == got
    if not same:
        raise AssertionError(f"expected {expected!r}\nreceived {got!r}")


def race(fixture: dict, left: list[str], right: list[str]) -> None:
    with TemporaryDirectory() as tmp, ThreadPoolExecutor(max_workers=2) as pool:
        root = Path(tmp)
        env = prepare(root, fixture)
        gate = Barrier(3)

        def launch(exe: list[str], owner: str) -> subprocess.CompletedProcess:
            gate.wait(timeout=10)
            return subprocess.run(exe + fixture["race"] + [owner], cwd=root, env=env,
                                  capture_output=True, timeout=30)

        # Hold the same lock while the processes start to exercise contention
        # even when the native executable starts much faster than Python.
        with FileLock(root / "todo.json"):
            jobs = {name: pool.submit(launch, exe, name)
                    for name, exe in (("left", left), ("right", right))}
            gate.wait(timeout=10)
            time.sleep(0.5)
        results = {owner: job.result() for owner, job in jobs.items()}
        if sorted(r.returncode for r in results.values()) != [0, 1]:
            raise AssertionError(results)
        winner = next(owner for owner, r in results.items() if r.returncode == 0)
        loser = next(r for r in results.values() if r.returncode == 1)
        saved = json.loads((root / "todo.json").read_text(encoding="utf-8"))
        task = saved["phases"][0]["tasks"][0]
        events = (root / "todo.json.events.jsonl").read_text(encoding="utf-8").splitlines()
        claims = [json.loads(line) for line in events if json.loads(line)["event"] == "start"]
        if (task["status"] != "in_progress" or task["claimed_by"] != winner
                or [e["owner"] for e in claims] != [winner]
                or f"is held by {winner} until".encode() not in loser.stdout):
            raise AssertionError((results, task, claims))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--record", action="store_true", help="replace expected outputs from Python")
    mode.add_argument("--rust", type=Path, help="absolute or relative path to the Rust executable")
    args = parser.parse_args()
    rust = [str(args.rust.resolve(strict=True))] if args.rust else None
    if rust and b"(rust)" not in subprocess.check_output(rust + ["--version"], timeout=10):
        raise AssertionError("expected the Rust binary")
    paths = sorted((HERE / "fixtures").glob("*.json"))
    missing = STATES - {p.stem for p in paths}
    if missing:
        raise AssertionError(f"missing states {missing}")
    total = races = 0
    for path in paths:
        fixture = json.loads(path.read_text(encoding="utf-8"))
        if not fixture["cases"]:
            raise AssertionError(f"no commands in {path}")
        for case in fixture["cases"]:
            argv = case["argv"]
            if argv[0] != "--local" or "todo.json" not in argv or "--tag" in argv:
                raise ValueError(argv)
            total += 1
            for exe in ([PYTHON, rust] if rust else [PYTHON]):
                try:
                    actual = capture(exe, fixture, argv)
                    if args.record:
                        case.update(actual)
                    else:
                        compare(case, actual)
                except Exception as e:
                    raise AssertionError(f"{path.name}: {exe} {argv}: {e}") from e
        if args.record:
            path.write_text(json.dumps(fixture, ensure_ascii=False, indent=2) + "\n",
                            encoding="utf-8", newline="\n")
        if rust and "race" in fixture:
            for left, right in [(PYTHON, PYTHON), (rust, rust), (PYTHON, rust)]:
                race(fixture, left, right)
                races += 1
    if rust and races == 0:
        raise AssertionError("missing concurrency fixture")
    print(f"{len(paths)} states, {total} commands, {races} races")


if __name__ == "__main__":
    main()
