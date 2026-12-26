"""Membership and administration checks, including the dashboard HTTP boundary."""
from __future__ import annotations

try:
    from . import hermetic
except ImportError:
    import hermetic

import base64
import hashlib
import hmac
import http.client
import json
import os
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock
from uuid import uuid4

from tidetable import access, serve

ADMIN, SAM, LEE = ("a" * 64, "b" * 64, "c" * 64)
KEY = "test-only-" * 4
ISSUER = "https://id.example/application/o/tidetable/"


class AccessTests(unittest.TestCase):
    def setUp(self) -> None:
        root = TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.registry = Path(root.name) / "registry.json"
        self.registry.write_text('{"projects":[{"slug":"alpha"},{"slug":"beta"}]}', encoding="utf-8")
        self.path = access.database(str(self.registry))
        config = mock.patch.dict(os.environ, TK_BOOTSTRAP_ADMIN=ADMIN, AUTHENTIK_ISSUER=ISSUER,
                                 TK_DASHBOARD_KEY=KEY)
        config.start()
        self.addCleanup(config.stop)

    def apply(self, action: str, target: str = "", actor: str = ADMIN, **fields: str) -> None:
        access.change(self.path, actor, dict(action=action, target=target, **fields),
                      ["alpha", "beta"], uuid4().hex)

    def setup_users(self) -> None:
        self.apply("bootstrap", name="Alex")
        self.apply("invite", SAM, name="Sam")
        self.apply("accept", actor=SAM)

    def test_grants_and_audit_survive_reopening(self) -> None:
        self.setup_users()
        self.apply("create-team", "Builders")
        self.apply("join", SAM, team="Builders")
        self.apply("grant", "Builders", project="alpha", role="Developer")
        self.apply("grant", SAM, project="alpha", role="Viewer")
        self.apply("grant", "Builders", project="beta", role="Maintainer")
        self.assertEqual(access.roles(self.path, SAM),
                         {"alpha": ["Developer", "Viewer"], "beta": ["Maintainer"]})
        self.apply("leave", SAM, team="Builders")
        self.assertEqual(access.roles(self.path, SAM), {"alpha": ["Viewer"]})
        self.apply("join", SAM, team="Builders")
        self.apply("delete-team", "Builders")
        self.apply("revoke", SAM, project="alpha")
        self.assertEqual(access.roles(self.path, SAM), {})
        log = access.overview(self.path, ADMIN, [])["audit"]
        self.assertEqual((log[0]["actor"], log[0]["target"], log[0]["project"], log[0]["action"]),
                         (ADMIN, SAM, "alpha", "revoke"))
        self.assertEqual(log[1]["action"], "delete-team")

    def test_invitation_and_disable(self) -> None:
        self.assertEqual(access.overview(self.path, ADMIN, [])["mode"], "bootstrap")
        with self.assertRaises(access.AccessError):
            self.apply("bootstrap", actor=SAM, name="Sam")
        self.apply("bootstrap", name="Alex")
        self.apply("invite", SAM, name="Sam")
        self.apply("grant", SAM, project="beta", role="Maintainer")
        self.assertEqual(access.roles(self.path, SAM), {})
        self.assertEqual(access.overview(self.path, SAM, []), {"mode": "accept"})
        self.apply("accept", actor=SAM)
        self.assertEqual(access.roles(self.path, SAM), {"beta": ["Maintainer"]})
        for action in ("promote", "disable", "grant", "bootstrap", "invite"):
            with self.assertRaisesRegex(access.AccessError, "Administrator"):
                self.apply(action, SAM, actor=SAM)
        self.apply("promote", SAM)
        self.apply("disable", SAM)
        with self.assertRaisesRegex(access.AccessError, "disabled"):
            access.roles(self.path, SAM)
        with self.assertRaisesRegex(access.AccessError, "disabled"):
            self.apply("enable", SAM, actor=SAM)
        self.apply("enable", SAM)
        self.apply("accept", actor=SAM)
        with self.assertRaises(access.AccessError):
            access.overview(self.path, SAM, [])

    def test_last_admin_guard_and_concurrency(self) -> None:
        self.setup_users()
        for action in ("disable", "demote"):
            with self.assertRaisesRegex(access.AccessError, "active administrator"):
                self.apply(action, ADMIN)
        self.apply("promote", SAM)

        def demote(uid: str) -> bool:
            try:
                self.apply("demote", uid, actor=uid)
                return True
            except access.AccessError:
                return False

        with ThreadPoolExecutor(2) as workers:
            self.assertEqual(sum(workers.map(demote, [ADMIN, SAM])), 1)

    def test_reject_invalid_grants_and_pending_admin(self) -> None:
        self.setup_users()
        self.apply("invite", LEE, name="Lee")
        with self.assertRaises(access.AccessError):
            self.apply("promote", LEE)
        for project, role in (("alpha", "Admin"), ("alpha", "Agent"), ("missing", "Viewer")):
            with self.assertRaises(access.AccessError):
                self.apply("grant", SAM, project=project, role=role)
        self.assertEqual(access.roles(self.path, SAM), {})
        self.assertEqual(access.overview(self.path, ADMIN, [])["audit"][0]["action"], "invite")

    def test_legacy_readers_import_once(self) -> None:
        with mock.patch.dict(os.environ, TK_DASHBOARD_READERS=json.dumps({SAM: ["alpha"]})):
            self.assertEqual(access.roles(self.path, SAM), {"alpha": ["Viewer"]})
            self.apply("bootstrap", name="Alex")
            self.apply("revoke", SAM, project="alpha")
            self.assertEqual(access.roles(self.path, SAM), {})

    def test_http_proofs_bind_body_actor_and_replay(self) -> None:
        self.setup_users()
        server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        server.registry = str(self.registry)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        path = "/api/admin/access"
        body = b'{"action":"invite","name":"Lee","target":"' + LEE.encode() + b'"}'
        expiry = int(time.time()) + 20

        def request(actor: str, data: bytes | None = None) -> int:
            payload = base64.urlsafe_b64encode(json.dumps(dict(
                iss=ISSUER, sub=actor, aud="tidetable-hub", exp=expiry)).encode()).decode().rstrip("=")
            method = "GET" if data is None else "POST"
            text = f"{method}\n{path}\n{payload}"
            if data is not None:
                text += "\n" + hashlib.sha256(body).hexdigest()
            proof = payload + "." + hmac.digest(KEY.encode(), text.encode(), "sha256").hex()
            conn = http.client.HTTPConnection(*server.server_address, timeout=4)
            self.addCleanup(conn.close)
            conn.request(method, path, data, {"X-TideTable-Proof": proof})
            response = conn.getresponse()
            response.read()
            return response.status

        self.assertEqual(request(ADMIN), 200)
        self.assertEqual(request(SAM), 403)
        self.assertEqual(request(SAM, body), 403)
        self.assertEqual(request(ADMIN, body + b" "), 401)
        self.assertEqual(request(ADMIN, body), 200)
        self.assertEqual(request(ADMIN, body), 409)
