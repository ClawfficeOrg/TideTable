"""Exercise the dashboard trust boundary over real hub HTTP."""
from __future__ import annotations

try:  # before anything reads the environment; see tests/hermetic.py
    from . import hermetic
except ImportError:
    import hermetic

import base64
import hmac
import http.client
import json
import os
import threading
import time
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

from tidetable import serve
from tidetable.auth import verify_dashboard

KEY = "test-only-" * 4
ISSUER = "https://id.example/application/o/tidetable/"
SAM = "a" * 64


def proof(path: str, **overrides: object) -> str:
    claims = {"iss": ISSUER, "aud": "tidetable-hub", "sub": SAM,
              "exp": int(time.time()) + 20, **overrides}
    payload = base64.urlsafe_b64encode(json.dumps(claims).encode()).decode().rstrip("=")
    signature = hmac.digest(KEY.encode(), f"GET\n{path}\n{payload}".encode(), "sha256")
    return f"{payload}.{signature.hex()}"


class DashboardTests(unittest.TestCase):
    def setUp(self) -> None:
        config = mock.patch.dict(os.environ, TK_DASHBOARD_KEY=KEY,
                                 AUTHENTIK_ISSUER=ISSUER,
                                 TK_DASHBOARD_READERS=json.dumps({SAM: ["alpha"]}))
        config.start()
        self.addCleanup(config.stop)

    def test_request_binding_and_lifetime(self) -> None:
        path = "/api/projects"
        valid = proof(path)
        self.assertEqual(verify_dashboard(valid, path).principal, SAM)
        self.assertIsNone(verify_dashboard(valid, path + "?extra=1"))
        for bad in ("forged", valid + "0", proof(path, iss="other"), proof(path, aud="other"),
                    proof(path, exp=int(time.time())), proof(path, exp=int(time.time()) + 90)):
            self.assertIsNone(verify_dashboard(bad, path))
        with mock.patch.dict(os.environ, TK_DASHBOARD_KEY=""):
            self.assertIsNone(verify_dashboard(valid, path))

    def test_pool_assertion_requires_the_configured_pool(self) -> None:
        path = "/api/admin/access"
        valid = proof(path, iss="tidepool:https://pool.example")
        with mock.patch.dict(os.environ, TK_TIDEPOOL_URL=""):
            self.assertIsNone(verify_dashboard(valid, path))
        with mock.patch.dict(os.environ, TK_TIDEPOOL_URL="https://pool.example",
                             AUTHENTIK_ISSUER=""):
            self.assertEqual(verify_dashboard(valid, path).principal, SAM)
            self.assertIsNone(verify_dashboard(proof(path), path))
            self.assertIsNone(verify_dashboard(proof(path, iss="tidepool:https://other.example"), path))

    def test_project_filter_stream_and_write_refusal(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        projects = []
        for slug in ("alpha", "beta"):
            todo = root / f"{slug}.json"
            todo.write_text('{"phases":[]}', encoding="utf-8")
            Path(str(todo) + ".events.jsonl").write_text(
                '{"at":"2026-01-01T00:00:00Z","event":"start"}\n', encoding="utf-8")
            projects.append({"slug": slug, "todo_path": str(todo)})
        registry = root / "registry.json"
        registry.write_text(json.dumps({"projects": projects}), encoding="utf-8")
        server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        server.registry = str(registry)
        server.tokens_db = str(root / "tokens.db")
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        def request(path: str, method: str = "GET", token: str | None = None) -> http.client.HTTPResponse:
            conn = http.client.HTTPConnection(*server.server_address, timeout=4)
            self.addCleanup(conn.close)
            conn.request(method, path, headers={"X-TideTable-Proof": token or proof(path),
                                                "X-Forwarded-User": "admin"})
            response = conn.getresponse()
            self.addCleanup(response.close)
            return response

        path = "/api/projects"
        self.assertEqual(request(path, token="fake").status, 401)
        self.assertEqual(json.load(request(path))["projects"], projects[:1])
        self.assertEqual(json.load(request(path, token=proof(path, sub="b" * 64)))["projects"], [])
        self.assertEqual(request("/api/beta/list").status, 403)
        self.assertEqual(request("/api/alpha/list").status, 200)
        self.assertEqual(request("/api/alpha/start", "POST").status, 401)
        self.assertEqual(request("/api/stream?slugs=beta").status, 403)
        with mock.patch.object(serve, "SSE_POLL_INTERVAL", 0.03):
            stream = request("/api/stream")
            self.assertEqual(stream.status, 200)
            self.assertIn(b"alpha", stream.readline() + stream.readline())
            # End the subscription before cleanup removes the live grants database.
            with mock.patch.object(serve.access, "roles", return_value={}):
                self.assertEqual(stream.read().strip(), b"")
