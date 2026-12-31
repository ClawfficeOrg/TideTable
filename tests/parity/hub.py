"""Compare actual HTTP servers, including their persistent side effects."""
from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(ROOT / "tests"), str(ROOT)]
import hermetic

import base64
import hashlib
import hmac
import time
import http.client
import json
import os
import re
import sqlite3
import subprocess
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from tidetable import access, serve, tokens, remote

RUST = str(Path(sys.argv[1]).resolve())
CHECK = TestCase()
CHECK.maxDiff = 1800
KEY = "fixture-only"


@contextmanager
def server(root: Path, rust: bool):
    registry = str(root / "registry.json")
    if rust:
        with subprocess.Popen([RUST, "serve", "--port", "0", "--registry", registry],
                              stdout=subprocess.PIPE, text=True, encoding="utf8", cwd=root) as proc:
            try:
                line = proc.stdout.readline()
                yield int(line.strip().rsplit(":", 1)[-1])
            finally:
                if proc.poll() is None:
                    proc.terminate()
    else:
        class FixtureServer(serve.ThreadingHTTPServer):
            def handle_error(self, request, client_address) -> None:
                # Windows may reset the socket after the client closes a replay early.
                if not isinstance(sys.exc_info()[1], ConnectionResetError):
                    super().handle_error(request, client_address)

        with FixtureServer(("127.0.0.1", 0), serve._Handler) as httpd:
            httpd.registry = registry
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            try:
                yield httpd.server_port
            finally:
                httpd.shutdown()
                thread.join()


def request(port: int, path: str, body: dict | None = None, key: str = KEY, **extra):
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=6)
    headers = {"Connection": "close", **extra}
    if key:
        headers["Authorization"] = f"Bearer {key}"
    conn.request("GET" if body is None else "POST", "/api/" + path,
                 None if body is None else json.dumps(body), headers)
    return conn, conn.getresponse()


def exercise(root: Path, rust: bool) -> dict:
    root.mkdir()
    todo = root / "todo.json"
    fixture = json.loads((ROOT / "examples/simple-project.json").read_text(encoding="utf8"))
    fixture["phases"] = fixture["phases"][:1]
    fixture["phases"][0]["tasks"] = fixture["phases"][0]["tasks"][:2]
    todo.write_text(json.dumps(fixture), encoding="utf8")
    (root / "registry.json").write_text(json.dumps({"projects": [
        {"slug": name, "todo_path": str(todo)} for name in ("demo", "private")
    ]}), encoding="utf8")
    store = root / "tokens.db"
    prefix, reader, _ = tokens.mint_token(store, ["demo"], ["read"])
    with sqlite3.connect(store) as db:
        _, writer, _ = tokens.issue(db, ["demo"], ["read", "write"], 1, "agent:bot")
        # Identity is public in claims and events. Keep the row ID fixed across both fixtures.
        db.execute("UPDATE machine_tokens SET id='0123456789abcdef' WHERE principal='agent:bot'")
        _, sibling, _ = tokens.issue(db, ["demo"], ["read", "write"], 1, "agent:bot")
    db.close()
    with access._connect(root / "access.sqlite") as db:
        db.execute("INSERT INTO grants(target,project,role) VALUES ('agent:bot','demo','Agent')")
    db.close()
    results = {}
    seen = set()
    with server(root, rust) as port:
        def call(path: str, body: dict | None = None, key: str = KEY, status: int = 200):
            conn, response = request(port, path, body, key)
            data = json.loads(response.read())
            conn.close()
            assert response.status == status, (rust, path, response.status, data)
            results[f"{len(results)} {path}"] = data
            seen.add(("GET" if body is None else "POST",
                      "/api/" + path.split("?")[0].replace("demo/", "{slug}/")))
            return data

        call("unknown", key="", status=401)
        call("unknown", status=404)
        call("projects", key=reader)
        call("private/list", key=reader, status=403)
        call("demo/start", {}, reader, 403)
        call("demo/add", {}, writer, 403)
        call("demo/move", {}, writer, 403)
        call("stream?slugs=private", key=reader, status=403)
        call("stream?slug=unknown", status=404)
        call("missing/list", status=404)
        call("demo/heartbeat", {"agent_id": "a", "host": "fixture", "repo": "repo"})
        for route in ("ready", "ready?disjoint=1", "next", "list", "parallel", "deps?task=1.0.2",
                      "validate", "sessions", "sidebar", "base", "look-queue", "history", "conflicts"):
            call("demo/" + route)
        call("demo/deps", status=400)
        call("demo/deps?task=x", status=404)
        task = {"task": "1.0.2", "owner": "a", "host": "fixture"}
        call("demo/reset", task, status=428)
        call("demo/status", dict(task, status="pending"), status=400)
        call("demo/start", dict(task, base=-1), status=400)
        claim = call("demo/start", dict(task, base=0), writer)
        assert claim["owner"] == "worker:agent:bot/demo/0123456789abcdef"
        call("demo/next?owner=different", key=writer)
        call("demo/done", dict(task, owner=claim["owner"]), sibling, 409)
        call("demo/reset", dict(task, base=1), sibling, 409)
        call("demo/start", task, status=409)
        call("demo/done", task, status=409)
        call("demo/reset", dict(task, base=0), status=409)
        call("demo/conflicts")
        call("demo/reset", dict(task, base=1), writer)
        call("demo/edit", dict(task, title="Changed", tests=None, touches=["src"], due="2031-02-03"))
        call("demo/edit", dict(task, due="bad"), status=400)
        call("demo/look-defer", dict(task, note="check"))
        call("demo/look-queue")
        call("demo/look-clear", dict(task, reject=True))
        call("demo/done", dict(task, changelog="Finished"))
        call("demo/done", dict(task, base=0))
        call("demo/next", status=404)
        call("demo/add-phase", {"phase": "2.0", "title": "More", "owner": "a"})
        added = call("demo/add", {"phase": "2.0", "title": "Write", "owner": "a",
                                  "touches": "docs", "estimate_minutes": 3})
        inserted = call("demo/add", {"before": added["id"], "title": "Earlier", "owner": "a"})
        call("demo/move", {"task": inserted["id"], "after": added["id"], "owner": "a"})
        call("demo/move", {"task": inserted["id"], "next": True, "owner": "a"})
        call("demo/move", {"task": inserted["id"], "position": "last", "owner": "a", "base": 0}, status=409)
        call("demo/status", {"task": inserted["id"], "status": "cancelled", "owner": "a"})
        call("demo/status", {"task": added["id"], "status": "cancelled", "owner": "a"})
        for route in ("history", "base", "list", "sessions", "validate", "ready"):
            call("demo/" + route)
        assert set(serve.ROUTES) <= seen, set(serve.ROUTES) - seen
        assert all((m, "/api/{slug}/" + v) in seen for m, v in remote.ROUTES.values())
        conn, stream = request(port, "stream?slug=demo", key=reader)
        assert stream.status == 200
        cursor = stream.readline().decode().strip().removeprefix("id: ")
        assert cursor.startswith("demo:")
        results["replay"] = json.loads(stream.readline().removeprefix(b"data: "))
        conn.close()
        stream.close()
        conn, stream = request(port, "stream?slugs=demo", key=reader, **{"Last-Event-ID": cursor})
        assert stream.readline().startswith(b"id: demo:")
        results["resume"] = json.loads(stream.readline().removeprefix(b"data: "))
        conn.close()
        stream.close()
        # A revocation must end an already-open connection too.
        conn, stream = request(port, "stream?slug=demo&since=demo:" +
                               str((root / "todo.json.events.jsonl").stat().st_size), key=reader)
        assert stream.status == 200
        tokens.revoke_token(store, prefix)
        call("demo/edit", dict(task, goal="after revocation"))
        assert stream.readline() == b""
        stream.close()
        conn.close()
        call("projects", key=reader, status=401)
        if rust:
            for verb in remote.LOCAL_ONLY:
                result = subprocess.run([RUST, "--server", f"http://127.0.0.1:{port}", verb, "demo"],
                                        capture_output=True, encoding="utf8", timeout=6)
                assert result.returncode == 1
                assert result.stdout.strip() == (f"Error: `{verb}` has no remote mode; run it against "
                                                 "a local checkout (or pass --local).")
        admin(port, results)
        # Two HTTP clients acting on one base must never both acquire the claim.
        base = call("demo/base")["base"]
        def compete(owner: str) -> int:
            conn, response = request(port, "demo/start", dict(task, task=added["id"], owner=owner, base=base))
            response.read()
            conn.close()
            return response.status
        call("demo/reset", dict(task, task=added["id"], base=base))
        base += 1
        with ThreadPoolExecutor(2) as pool:
            assert sorted(pool.map(compete, ["one", "two"])) == [200, 409]
        assert call("demo/base")["base"] == base + 1
        log = root / "todo.json.events.jsonl"
        log.rename(root / "events.saved")
        log.mkdir()
        before = todo.read_bytes()
        call("demo/edit", dict(task, title="Cannot log"), status=503)
        call("demo/move", {"task": added["id"], "position": "first"}, status=503)
        assert todo.read_bytes() == before
        saved = json.loads(todo.read_text(encoding="utf8"))
        contender = next(t for t in saved["phases"][1]["tasks"] if t["id"] == added["id"])
        assert contender.pop("claimed_by") in {"one", "two"}
        results["saved"] = saved
    with patch.dict(os.environ, {"TK_MULTI_USER": "1"}), server(root, rust) as port:
        for path, body, key, code in [("projects", None, KEY, 401),
                                      ("admin/tokens", {}, KEY, 403),
                                      ("projects", None, writer, 200)]:
            conn, response = request(port, path, body, key)
            assert response.status == code
            results["strict " + path + str(code)] = json.loads(response.read())
            conn.close()
    # Independent clocks, ports and fixture directories are the only variable values.
    def normalize(v):
        if isinstance(v, list):
            return [normalize(i) for i in v]
        if isinstance(v, dict):
            return {k: normalize(i) for k, i in v.items()}
        if isinstance(v, str):
            return re.sub(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ", "<time>", v.replace(str(root), "<tmp>"))
        return v
    return normalize(results)


def admin(port: int, results: dict) -> None:
    seen = set()

    def send(path: str, body: dict | None = None, status: int = 200, key: str = "") -> dict:
        headers = {}
        if not key:
            claims = {"iss": "fixture", "sub": "a"*64, "aud": "tidetable-hub", "exp": int(time.time()) + 25}
            encoded = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
            message = f"GET\n/api/{path}\n{encoded}"
            if body is not None:
                digest = hashlib.sha256(json.dumps(body).encode()).hexdigest()
                message = f"POST\n/api/{path}\n{encoded}\n{digest}"
            sig = hmac.new(os.environ["TK_DASHBOARD_KEY"].encode(), message.encode(), "sha256").hexdigest()
            headers["X-TideTable-Proof"] = f"{encoded}.{sig}"
        conn, response = request(port, path, body, key, **headers)
        data = json.loads(response.read())
        conn.close()
        assert response.status == status, (path, response.status, data.get("error"))
        seen.add(("GET" if body is None else "POST", "/api/" + path))
        if "token" not in data and "credentials" not in data:
            results[f"{len(results)} {path}"] = data
        return data

    send("admin/access", status=401, key=KEY)
    send("admin/access")
    send("admin/access", {"action": "bootstrap", "name": "A"})
    send("admin/access", {"action": "disable", "target": "a"*64}, 409)
    send("admin/access", {"action": "grant", "target": "a"*64, "project": "demo", "role": "Developer"})
    send("admin/access")
    send("projects")
    send("admin/projects", {"name": "New", "slug": "new", "repo_url": "https://example.invalid"}, 201, KEY)
    legacy = send("admin/tokens", {"slugs": ["demo"], "scopes": ["read"]}, 201, KEY)
    send("admin/tokens", {}, 401, legacy["token"])
    send("projects", key=legacy["token"])
    issued = send("credentials", {"action": "issue", "slugs": ["demo"], "scopes": ["read", "write"]})
    send("projects", key=issued["token"])
    inventory = send("credentials", {"action": "list"})
    assert issued["token"] not in json.dumps(inventory)
    assert any(row["prefix"] == issued["prefix"] for row in inventory["credentials"])
    rotated = send("credentials", {"action": "rotate", "prefix": issued["prefix"]})
    send("projects", status=401, key=issued["token"])
    send("credentials", {"action": "revoke", "prefix": rotated["prefix"]})
    send("projects", status=401, key=rotated["token"])
    assert set(serve.ADMIN_ROUTES) <= seen


def check_clients() -> None:
    import unittest
    from test_cli import TestRemoteClient, todo, task, phase
    from test_ownership import OwnershipTests
    from test_authorization import AuthorizationTests
    from multi_user.test_rollout import Rollout

    class RustRollout(Rollout):
        def server(self):
            return server(self.root, True)

    class RustAuthorization(AuthorizationTests):
        def start_hub(self):
            context = server(Path(self.registry).parent, True)
            port = context.__enter__()
            self.addCleanup(context.__exit__, None, None, None)
            return "127.0.0.1", port

    class RustOwnership(OwnershipTests):
        def start_hub(self) -> tuple[str, int]:
            # Exercise bound workers alongside legacy clients during migration.
            context = server(self.root, True)
            with patch.dict(os.environ, TK_MULTI_USER="0"):
                port = context.__enter__()
            self.addCleanup(context.__exit__, None, None, None)
            return "127.0.0.1", port

    class PythonClient(TestRemoteClient):
        TOKEN = KEY

        def setUp(self) -> None:
            self.tmp = TemporaryDirectory()
            self.addCleanup(self.tmp.cleanup)
            root = Path(self.tmp.name)
            self.todo_path = str(root / "todo.json")
            self.tokens_db = str(root / "tokens.db")
            fixture = todo(phase("1.0", task("1.0.1"), task("1.0.2", prerequisites=["1.0.1"])))
            Path(self.todo_path).write_text(json.dumps(fixture), encoding="utf8")
            (root / "registry.json").write_text(json.dumps({"projects": [
                {"slug": "demo", "name": "Demo", "todo_path": self.todo_path}
            ]}), encoding="utf8")
            context = server(root, True)
            port = context.__enter__()
            self.addCleanup(context.__exit__, None, None, None)
            self.url = f"http://127.0.0.1:{port}"

    class RustClient(PythonClient):
        def run_cli(self, *argv: str, token: str | None = None, server: str | None = None):
            cmd = [RUST, "--server", server or self.url, *argv]
            result = subprocess.run(cmd, capture_output=True, encoding="utf8", timeout=12,
                                    env=dict(os.environ, TIDETABLE_TOKEN=KEY if token is None else token))
            return result.returncode, result.stdout, result.stderr

    suite = unittest.TestSuite(unittest.defaultTestLoader.loadTestsFromTestCase(cls)
                               for cls in (PythonClient, RustClient, RustOwnership, RustRollout))
    # Run wire-level cases only. The other tests patch Python dispatch internals.
    for case in ("revoke_during_backlogged_replay", "replay_uses_registry_slug_even_if_log_has_a_slug",
                 "discovery_and_reads_are_filtered_before_loading", "effective_action_contract",
                 "agent_reads_only_its_project_and_cannot_clear_review",
                 "idle_dashboard_and_token_streams_close_on_grant_loss"):
        suite.addTest(RustAuthorization("test_" + case))
    if not unittest.TextTestRunner().run(suite).wasSuccessful():
        raise SystemExit(1)


if __name__ == "__main__":
    os.environ.update(TK_API_TOKEN=KEY, TIDETABLE_EVENTS="0", TK_BOOTSTRAP_ADMIN="a"*64,
                      TK_DASHBOARD_KEY="fixture-" * 5, AUTHENTIK_ISSUER="fixture")
    with TemporaryDirectory() as folder:
        expected = exercise(Path(folder) / "py", False)
        actual = exercise(Path(folder) / "rs", True)
        for step, data in expected.items():
            CHECK.assertEqual(data, actual[step], step)
        print(f"{len(serve.ROUTES) + len(serve.ADMIN_ROUTES)} routes, {len(expected)} comparisons")

    check_clients()
