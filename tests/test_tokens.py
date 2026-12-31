"""Tests for per-project machine tokens (task 1.4.1).

Stdlib unittest on purpose: `python -m unittest` works in a bare checkout.
"""

from __future__ import annotations

try:  # before anything reads the environment; see tests/hermetic.py
    from . import hermetic  # python -m unittest tests.test_x
except ImportError:
    import hermetic  # python -m unittest discover -s tests

import http.client
import json
import os
import sqlite3
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock
from uuid import uuid4

from tidetable import access, mint, serve, tokens


class MintVerifyTest(unittest.TestCase):
    def test_mint_then_verify_ok(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            prefix, presented, stored = tokens.mint_token(
                db, ["demo"], ["read", "write"])
            self.assertTrue(prefix)
            self.assertIn(prefix, presented)
            result = tokens.verify_token(db, presented)
            assert result is not None
            slugs, scopes = result
            self.assertEqual(slugs, ["demo"])
            self.assertEqual(scopes, ["read", "write"])

    def test_secret_never_stored_plaintext(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, stored = tokens.mint_token(db, ["demo"], ["read"])
            conn = sqlite3.connect(db)
            try:
                (db_hash,) = conn.execute(
                    "SELECT hash FROM machine_tokens").fetchone()
            finally:
                conn.close()
            self.assertEqual(db_hash, stored)
            self.assertNotIn(presented, db_hash)
            self.assertNotIn(presented.split(".")[-1], db_hash)

    def test_unknown_prefix_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            tokens.mint_token(db, ["demo"], ["read"])
            self.assertIsNone(tokens.verify_token(db, "tk_deadbeef." + "0" * 48))

    def test_tampered_secret_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            head, _, _ = presented.rpartition(".")
            self.assertIsNone(tokens.verify_token(db, head + "." + "f" * 48))

    def test_malformed_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            for bad in ("", "not-a-token", "tk_nodot"):
                self.assertIsNone(tokens.verify_token(db, bad))

    def test_missing_db_verifies_nothing(self):
        with TemporaryDirectory() as tmp:
            self.assertIsNone(tokens.verify_token(
                str(Path(tmp) / "nope.db"), "tk_abcd1234." + "0" * 48))


class ScopeSlugGateTest(unittest.TestCase):
    def test_wrong_slug_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["read", "write"])
            self.assertIsNone(tokens.authorize(db, presented, slug="other"))
            ok = tokens.authorize(db, presented, slug="demo")
            assert ok is not None

    def test_wrong_scope_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            self.assertIsNone(tokens.authorize(db, presented, scope="write"))
            ok = tokens.authorize(db, presented, scope="read")
            assert ok is not None

    def test_wildcard_scope_passes(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["*"])
            ok = tokens.authorize(db, presented, slug="demo", scope="write")
            assert ok is not None

    def test_mint_requires_slugs_and_scopes(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            with self.assertRaises(ValueError):
                tokens.mint_token(db, [], ["read"])
            with self.assertRaises(ValueError):
                tokens.mint_token(db, ["demo"], [])


class RevokeExpiryTest(unittest.TestCase):
    def test_revoked_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            prefix, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            self.assertTrue(tokens.revoke_token(db, prefix))
            self.assertIsNone(tokens.verify_token(db, presented))

    def test_expired_refused(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(
                db, ["demo"], ["read"], expires_days=-1)
            self.assertIsNone(tokens.verify_token(db, presented))

    def test_no_expiry_verifies(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(
                db, ["demo"], ["read"], expires_days=None)
            self.assertIsNotNone(tokens.verify_token(db, presented))


class ServeWiringTest(unittest.TestCase):
    def test_check_bearer_machine_token_first(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            headers = {"Authorization": f"Bearer {presented}"}
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("TK_API_TOKEN", None)
                # No shared token configured: machine token alone passes.
                self.assertTrue(serve.check_bearer(headers, db))

    def test_check_bearer_revoked_falls_back_to_401(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            prefix, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            tokens.revoke_token(db, prefix)
            headers = {"Authorization": f"Bearer {presented}"}
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("TK_API_TOKEN", None)
                self.assertFalse(serve.check_bearer(headers, db))

    def test_check_bearer_falls_back_to_shared_token(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            headers = {"Authorization": "Bearer shared-secret"}
            with mock.patch.dict(os.environ, {"TK_API_TOKEN": "shared-secret"}):
                self.assertTrue(serve.check_bearer(headers, db))
                self.assertFalse(
                    serve.check_bearer({"Authorization": "Bearer wrong"}, db))

    def test_bearer_auth_forbids_foreign_slug(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            registry = str(Path(tmp) / "registry.json")
            Path(registry).write_text('{"projects": []}', encoding="utf-8")
            _, presented, _ = tokens.mint_token(
                db, ["demo"], ["read", "write"])
            headers = {"Authorization": f"Bearer {presented}"}
            ok, forbidden = serve.bearer_auth(
                headers, slug="other", scope="write",
                registry=registry, tokens_db=db)
            self.assertFalse(ok)
            self.assertTrue(forbidden)
            ok, _ = serve.bearer_auth(
                headers, slug="demo", scope="write",
                registry=registry, tokens_db=db)
            self.assertTrue(ok)

    def test_bearer_auth_forbids_missing_scope(self):
        with TemporaryDirectory() as tmp:
            db = str(Path(tmp) / "tokens.db")
            registry = str(Path(tmp) / "registry.json")
            Path(registry).write_text('{"projects": []}', encoding="utf-8")
            _, presented, _ = tokens.mint_token(db, ["demo"], ["read"])
            headers = {"Authorization": f"Bearer {presented}"}
            ok, forbidden = serve.bearer_auth(
                headers, slug="demo", scope="write",
                registry=registry, tokens_db=db)
            self.assertFalse(ok)
            self.assertTrue(forbidden)

    def test_tokens_db_defaults_beside_registry(self):
        self.assertTrue(
            serve.tokens_db_for_registry("deploy/registry.json").endswith(
                "tokens.db"))
        with mock.patch.dict(os.environ, {"TK_TOKENS_DB": "/srv/t.db"}):
            self.assertEqual(serve.tokens_db_for_registry("deploy/registry.json"),
                             "/srv/t.db")


class StreamScopeTest(unittest.TestCase):
    """GET /api/stream has no slug in its path, so it needs its own project gate."""

    def _token(self, tmp, slugs, scopes):
        db = str(Path(tmp) / "tokens.db")
        registry = str(Path(tmp) / "registry.json")
        if not Path(registry).exists():
            Path(registry).write_text('{"projects": []}', encoding="utf-8")
        _, presented, _ = tokens.mint_token(db, slugs, scopes)
        return {"Authorization": f"Bearer {presented}"}, registry, db

    def test_machine_token_without_slugs_gets_only_its_own(self):
        with TemporaryDirectory() as tmp:
            headers, registry, db = self._token(tmp, ["a"], ["read"])
            self.assertEqual(serve.stream_scope(headers, None, registry, db),
                             (["a"], False))

    def test_machine_token_naming_a_foreign_slug_is_forbidden(self):
        with TemporaryDirectory() as tmp:
            headers, registry, db = self._token(tmp, ["a"], ["read"])
            self.assertEqual(serve.stream_scope(headers, ["b"], registry, db),
                             (None, True))
            self.assertEqual(serve.stream_scope(headers, ["a", "b"], registry, db),
                             (None, True))
            self.assertEqual(serve.stream_scope(headers, ["a"], registry, db),
                             (["a"], False))

    def test_write_only_machine_token_cannot_stream(self):
        with TemporaryDirectory() as tmp:
            headers, registry, db = self._token(tmp, ["a"], ["write"])
            self.assertEqual(serve.stream_scope(headers, ["a"], registry, db),
                             (None, True))
            self.assertEqual(serve.stream_scope(headers, None, registry, db),
                             (None, True))

    def test_a_star_project_opens_nothing_and_cannot_be_minted(self):
        with TemporaryDirectory() as tmp:
            headers, registry, db = self._token(tmp, ["a"], ["*"])
            with self.assertRaises(ValueError):
                tokens.mint_token(db, ["*"], ["read"])
            conn = sqlite3.connect(db)  # one written by hand, or by an older version
            conn.execute("UPDATE machine_tokens SET slugs = ?", ('["*"]',))
            conn.commit()
            conn.close()
            self.assertEqual(serve.allowed_slugs(headers, registry, db), ["*"])
            self.assertEqual(serve.stream_scope(headers, ["a"], registry, db), (None, True))
            self.assertEqual(serve.stream_scope(headers, None, registry, db), (["*"], False))
            self.assertEqual(serve.resolve_stream_slugs(["*"], registry), [])

    def test_star_scope_may_stream(self):
        with TemporaryDirectory() as tmp:
            headers, registry, db = self._token(tmp, ["a"], ["*"])
            self.assertEqual(serve.stream_scope(headers, None, registry, db),
                             (["a"], False))

    @mock.patch.dict(os.environ, TK_API_TOKEN="shared-secret")
    def test_shared_token_keeps_what_it_asked_for(self):
        with TemporaryDirectory() as tmp:
            _, registry, db = self._token(tmp, ["a"], ["read"])
            headers = {"Authorization": "Bearer shared-secret"}
            self.assertEqual(serve.stream_scope(headers, None, registry, db),
                             (None, False))
            self.assertEqual(serve.stream_scope(headers, ["b"], registry, db),
                             (["b"], False))

    def test_stream_over_http_is_bound_to_the_token_project(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            projects = []
            # b's event is the older one, so an unscoped stream would send it first.
            for slug, at in (("a", "2026-01-02T00:00:00Z"), ("b", "2026-01-01T00:00:00Z")):
                todo = root / f"{slug}.json"
                todo.write_text('{"phases": []}', encoding="utf-8")
                Path(str(todo) + ".events.jsonl").write_text(
                    json.dumps({"at": at, "event": "start", "task": "1.0.1"}) + "\n",
                    encoding="utf-8")
                projects.append({"slug": slug, "todo_path": str(todo)})
            registry = str(root / "registry.json")
            Path(registry).write_text(json.dumps({"projects": projects}), encoding="utf-8")
            db = str(root / "tokens.db")
            _, presented, _ = tokens.mint_token(db, ["a"], ["read"])
            auth = {"Authorization": f"Bearer {presented}"}

            server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
            server.daemon_threads = True
            server.registry = registry
            server.sessions_db = str(root / "sessions.db")
            server.tokens_db = db
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                port = server.server_address[1]

                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                conn.request("GET", "/api/stream?slugs=b", headers=auth)
                resp = conn.getresponse()
                self.assertEqual(resp.status, 403)
                resp.read()
                conn.close()

                conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
                conn.request("GET", "/api/stream", headers=auth)
                resp = conn.getresponse()
                self.assertEqual(resp.status, 200)
                frame = []
                while True:
                    line = resp.fp.readline().decode("utf-8")
                    if line in ("\n", ""):
                        break
                    frame.append(line)
                conn.close()
                data = next(l for l in frame if l.startswith("data: "))
                self.assertEqual(json.loads(data[len("data: "):])["slug"], "a")
            finally:
                server.shutdown()
                server.server_close()
                thread.join(timeout=5)


class BoundCredentialsFixture(unittest.TestCase):
    admin = "a" * 64
    person = "b" * 64

    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.registry = str(self.root / "registry.json")
        self.db = str(self.root / "tokens.db")
        self.access = access.database(self.registry)
        self.projects = ["alpha", "beta", "other"]
        todo = self.root / "todo.json"
        todo.write_text(json.dumps({"phases": [{"id": "1.0", "tasks": [
            {"id": "1.0.1", "title": "Test", "status": "pending"}]}]}), encoding="utf-8")
        Path(self.registry).write_text(json.dumps({"projects": [
            {"slug": s, "todo_path": str(todo)} for s in self.projects]}), encoding="utf-8")
        env = mock.patch.dict(os.environ, TK_BOOTSTRAP_ADMIN=self.admin, TK_MULTI_USER="1",
                              TK_API_TOKEN="shared-legacy")
        env.start()
        self.addCleanup(env.stop)
        self.change("bootstrap", name="Admin")
        self.change("invite", target=self.person, name="Sam")
        access.change(self.access, self.person, {"action": "accept"}, self.projects, uuid4().hex)
        self.change("grant", target=self.person, project="alpha", role="Developer")
        self.change("grant", target=self.person, project="beta", role="Viewer")

    def change(self, action: str, **fields: str) -> None:
        access.change(self.access, self.admin, dict(action=action, **fields), self.projects, uuid4().hex)

    def manage(self, action: str, actor: str | None = None, **fields: object) -> dict:
        return mint.manage(self.registry, self.db, actor or self.person, dict(action=action, **fields),
                           uuid4().hex)

    def issue(self) -> dict:
        return self.manage("issue", slugs=["alpha"], scopes=["read", "write"])


class BoundCredentialsTest(BoundCredentialsFixture):
    def test_rotation_and_revocation(self) -> None:
        first = self.issue()
        second = self.manage("rotate", prefix=first["prefix"])
        self.assertIsNone(tokens.identify(self.db, first["token"]))
        self.assertEqual(tokens.identify(self.db, second["token"]).principal, self.person)
        self.assertEqual(tokens.identify(self.db, second["token"]).slugs, ["alpha"])
        self.assertNotEqual(first["prefix"], second["prefix"])
        self.manage("revoke", prefix=second["prefix"])
        self.assertIsNone(tokens.identify(self.db, second["token"]))
        self.assertEqual(self.manage("list")["credentials"], [])

    def test_replay_and_racing_rotations(self) -> None:
        request = dict(action="issue", slugs=["alpha"], scopes=["read"])
        first = mint.manage(self.registry, self.db, self.person, request, "same-request")
        with self.assertRaisesRegex(access.AccessError, "already applied"):
            mint.manage(self.registry, self.db, self.person, request, "same-request")

        def rotate(_: int) -> bool:
            try:
                self.manage("rotate", prefix=first["prefix"])
                return True
            except access.AccessError:
                return False

        with ThreadPoolExecutor(2) as workers:
            self.assertEqual(sum(workers.map(rotate, [1, 2])), 1)
        self.assertEqual(len(self.manage("list")["credentials"]), 1)

    def test_inherited_access_and_scope_intersection(self) -> None:
        self.change("create-team", target="Testers")
        self.change("join", team="Testers", target=self.person)
        self.change("grant", target="Testers", project="beta", role="Developer")
        both = self.manage("issue", slugs=["alpha", "beta"], scopes=["read", "write"])
        read = self.manage("issue", slugs=["alpha"], scopes=["read"])
        self.assertFalse(tokens.resolve(self.db, read["token"], self.access).permits("alpha", "write"))
        self.change("leave", team="Testers", target=self.person)
        current = tokens.resolve(self.db, both["token"], self.access)
        self.assertTrue(current.permits("alpha", "write"))
        self.assertTrue(current.permits("beta", "read"))
        self.assertFalse(current.permits("beta", "write"))
        self.assertFalse(current.permits("other", "read"))

    def test_grant_limits_and_expiry(self) -> None:
        for project, scope in [("beta", "write"), ("other", "read"), ("alpha", "*")]:
            with self.assertRaises(access.AccessError):
                self.manage("issue", slugs=[project], scopes=[scope])
        with self.assertRaises(access.AccessError):
            self.manage("issue", principal=self.admin, slugs=["alpha"], scopes=["read"])
        old = self.issue()
        self.change("grant", target=self.person, project="alpha", role="Viewer")
        with self.assertRaises(access.AccessError):
            self.manage("rotate", prefix=old["prefix"])
        headers = {"Authorization": "Bearer " + old["token"]}
        self.assertEqual(serve.bearer_auth(headers, "alpha", "read", self.registry), (True, False))
        self.assertEqual(serve.bearer_auth(headers, "alpha", "write", self.registry), (False, True))
        self.assertEqual(serve.bearer_auth(headers, "beta", "read", self.registry), (False, True))
        with mock.patch("tidetable.tokens.time.time", return_value=10**10):
            self.assertIsNone(tokens.identify(self.db, old["token"]))
        self.change("disable", target=self.person)
        self.assertEqual(serve.bearer_auth(headers, "alpha", "read", self.registry), (False, False))

    def test_agents_rotation_and_isolation(self) -> None:
        with self.assertRaises(access.AccessError):
            self.manage("grant-agent", name="runner", project="alpha")
        self.manage("grant-agent", self.admin, name="runner", project="alpha")
        cred = self.manage("issue", self.admin, principal="agent:runner",
                           slugs=["alpha"], scopes=["read", "write"])
        self.assertEqual(self.manage("list")["credentials"], [])
        for action in ("rotate", "revoke"):
            with self.assertRaises(access.AccessError):
                self.manage(action, prefix=cred["prefix"])
        new = self.manage("rotate", self.admin, prefix=cred["prefix"])
        token = tokens.resolve(self.db, new["token"], self.access)
        self.assertEqual(token.principal, "agent:runner")
        self.assertTrue(token.permits("alpha", "write"))
        self.assertFalse(token.permits("beta", "read"))
        self.change("revoke", target="agent:runner", project="alpha")
        self.assertFalse(tokens.resolve(self.db, new["token"], self.access).permits("alpha", "read"))

    def test_legacy_database_upgrade(self) -> None:
        with mock.patch.dict(os.environ, TK_MULTI_USER="0"):
            _, old, _ = tokens.mint_token(self.db, ["alpha"], ["read"])
            with closing(sqlite3.connect(self.db)) as conn, conn:
                conn.execute("ALTER TABLE machine_tokens DROP COLUMN principal")
            self.assertIsNotNone(tokens.verify_token(self.db, old))
            new = self.issue()
            self.assertIsNotNone(tokens.verify_token(self.db, old))
        self.assertIsNone(tokens.verify_token(self.db, old))
        self.assertIsNotNone(tokens.identify(self.db, new["token"]))

    def test_open_stream_ends_when_token_is_revoked(self) -> None:
        credential = self.issue()
        server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        server.registry = self.registry
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        with mock.patch.object(serve, "SSE_POLL_INTERVAL", 0.03):
            with closing(http.client.HTTPConnection(*server.server_address, timeout=4)) as conn:
                conn.request("GET", "/api/stream", headers={
                    "Authorization": "Bearer " + credential["token"]})
                with conn.getresponse() as response:
                    self.assertEqual(response.status, 200)
                    self.manage("revoke", prefix=credential["prefix"])
                    self.assertEqual(response.read(), b"")

    def test_hub_uses_live_grants_and_keeps_secrets_out_of_history(self) -> None:
        server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        server.registry = self.registry
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)

        def request(token: str, path: str, body: dict | None = None) -> tuple[int, dict]:
            conn = http.client.HTTPConnection(*server.server_address, timeout=5)
            self.addCleanup(conn.close)
            conn.request("GET" if body is None else "POST", "/api/" + path,
                         None if body is None else json.dumps(body),
                         {"Authorization": "Bearer " + token})
            response = conn.getresponse()
            return response.status, json.load(response)

        _, legacy, _ = tokens.mint_token(self.db, ["alpha"], ["read"])
        for old in (legacy, "shared-legacy"):
            for path in ("projects", "alpha/list", "stream"):
                self.assertEqual(request(old, path)[0], 401)
        credential = self.issue()
        token = credential["token"]
        self.assertEqual(request(token, "admin/tokens", {})[0], 403)
        self.assertEqual(request(token, "credentials", {"action": "list"})[0], 401)
        self.assertEqual(request(token, "alpha/add", {})[0], 403)
        self.assertEqual(request(token, "alpha/start", {"task": "1.0.1", "force": True})[0], 403)
        status, result = request(token, "alpha/start", {"task": "1.0.1", "owner": "worker"})
        self.assertEqual(status, 200, result)
        binding = tokens.resolve(self.db, token, self.access)
        self.assertEqual(result["owner"], binding.worker("alpha"))
        self.assertEqual(request(token, "beta/list")[0], 403)
        self.assertEqual([p["slug"] for p in request(token, "projects")[1]["projects"]], ["alpha"])
        self.change("revoke", target=self.person, project="alpha")
        self.assertEqual(request(token, "projects")[1]["projects"], [])
        self.assertEqual(request(token, "stream?slugs=alpha")[0], 403)
        self.assertEqual(request(token, "alpha/list")[0], 403)
        for file in (self.access, Path(self.db), self.root / "todo.json.events.jsonl"):
            self.assertNotIn(token.split(".")[1].encode(), file.read_bytes())
        self.assertNotIn(token, json.dumps(self.manage("list", self.admin)))


if __name__ == "__main__":
    unittest.main()
