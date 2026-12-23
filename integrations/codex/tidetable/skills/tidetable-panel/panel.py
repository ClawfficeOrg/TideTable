"""Loopback bridge for the Codex browser panel. One roadmap per process."""

from __future__ import annotations

import argparse
import json
import secrets
import socket
import subprocess
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from tidetable import cli, runs
from tidetable.jsonio import env_get


def snapshot(path: Path, readonly: bool) -> dict:
    data = cli.load_todo(str(path))
    running = cli.in_progress_tasks(data)
    concurrent, deferred = cli.disjoint_tasks(cli.ready_tasks(data), running)
    blocked = {b["id"]: b["blocked_by"] for b in cli.blocked_report(data)}
    fields = ("id", "title", "status", "goal", "touches", "success", "human_look",
              "claimed_by", "lease_expires_at")
    phases = [{"id": p["id"], "title": p.get("title"), "complete": cli.phase_is_complete(p),
               "tasks": [{k: t[k] for k in fields if k in t} for t in p["tasks"]]}
              for p in data["phases"]]
    return {"file": path.name, "readonly": readonly, "phases": phases, "blocked": blocked,
            "current": [t["id"] for t in running], "ready": [t["id"] for t in concurrent],
            "deferred": {d["task"]["id"]: d["conflicts_with"] for d in deferred}, "run": runs.find_state(path.parent)}


def act(path: Path, body: dict, owner: str) -> str:
    verb, task, note = body.get("action"), body.get("id"), body.get("note", "")
    if (verb not in ("start", "done", "look-defer", "look-clear", "reject")
            or not isinstance(task, str) or not task or task.startswith("-")
            or not isinstance(note, str)):
        raise ValueError("Invalid task action")
    args = ["look-clear" if verb == "reject" else verb, str(path), task, "--owner", owner]
    if verb == "reject":
        args.append("--reject")
    if note.strip() and verb in ("done", "look-defer"):
        args.append(("--changelog=" if verb == "done" else "--note=") + note.strip())
    result = subprocess.run([sys.executable, "-m", "tidetable", "--local", *args],
                            capture_output=True, encoding="utf-8", errors="replace", timeout=30)
    message = (result.stdout or result.stderr).strip()
    if result.returncode:
        raise ValueError(message)
    return message


def serve(path: Path, readonly: bool, owner: str) -> ThreadingHTTPServer:
    token = secrets.token_urlsafe(32)
    page = Path(__file__).with_name("panel.html").read_bytes()

    class Handler(BaseHTTPRequestHandler):
        def setup(self) -> None:
            super().setup()
            self.connection.settimeout(5)

        def reply(self, status: int, value: object) -> None:
            html = isinstance(value, bytes)
            data = value if html else json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", ("text/html" if html else "application/json") + "; charset=utf-8")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Security-Policy", "default-src 'none'; connect-src 'self'; "
                             "script-src 'unsafe-inline'; style-src 'unsafe-inline'; frame-ancestors 'none'")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self) -> None:
            host = f"127.0.0.1:{server.server_port}"
            if self.headers.get("Host") != host or self.headers.get("Origin", "http://" + host) != "http://" + host:
                return self.reply(403, "Forbidden")
            if self.path == "/" and self.command == "GET":
                return self.reply(200, page)
            if self.path != "/api" or not secrets.compare_digest(self.headers.get("X-Panel", ""), token):
                return self.reply(403, "Forbidden")
            server.last_seen = time.monotonic()
            try:
                if self.command == "GET":
                    return self.reply(200, snapshot(path, readonly))
                if readonly:
                    return self.reply(403, "Read-only panel")
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= 16384:
                    return self.reply(400, "Invalid request size")
                body = json.loads(self.rfile.read(size))
                if not isinstance(body, dict):
                    return self.reply(400, "Expected an action")
                self.reply(200, act(path, body, owner))
            except (OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as exc:
                self.reply(400, str(exc))

        do_POST = do_GET

        def log_message(self, format: str, *args: object) -> None:
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.url = f"http://127.0.0.1:{server.server_port}/#{token}"
    server.last_seen = time.monotonic()
    return server


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("todo_file", nargs="?")
    parser.add_argument("--read-only", action="store_true")
    parser.add_argument("--owner", default=env_get("OWNER") or f"codex@{socket.gethostname()}")
    args = parser.parse_args()
    args.local = True
    error = cli.resolve_default_todo(args)
    if error:
        parser.error(error)
    path = Path(args.todo_file).resolve()
    snapshot(path, args.read_only)
    with serve(path, args.read_only, args.owner) as panel:
        print(panel.url, flush=True)
        panel.timeout = 5
        while time.monotonic() - panel.last_seen < 600:
            panel.handle_request()
