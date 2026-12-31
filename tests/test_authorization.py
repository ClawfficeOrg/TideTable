"""Project permissions at the HTTP boundary, including live subscriptions."""
from __future__ import annotations

try:
    from . import hermetic
except ImportError:
    import hermetic

import http.client
import json
import os
import threading
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock
from uuid import uuid4

from tidetable import access, mint, serve, sessions

try:
    from . import test_auth
    from .test_permission_contract import POLICY
except ImportError:
    import test_auth
    from test_permission_contract import POLICY


class RoutePolicyTests(unittest.TestCase):
    def test_all_routes_and_roles(self) -> None:
        self.assertEqual(set(access.ROUTE_POLICY), set(serve.ROUTES) | set(serve.ADMIN_ROUTES))
        for (method, route), group in access.ROUTE_POLICY.items():
            expected = POLICY["routes"][f"{method} {route}"]
            self.assertEqual(group, expected)
            for role in ("Viewer", "Developer", "Maintainer", "Agent", "Admin", "unknown"):
                with self.subTest(route=route, method=method, role=role):
                    self.assertEqual(access.permits(method, route, [role]),
                                     role in POLICY["grants"][expected])
        self.assertFalse(access.permits("GET", "/api/{slug}/future", ["Maintainer"]))


class AuthorizationTests(unittest.TestCase):
    admin = "b" * 64
    user = test_auth.SAM

    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.registry = str(root / "registry.json")
        self.projects = ["alpha", "private"]
        entries = []
        for slug in self.projects:
            todo = root / (slug + ".json")
            todo.write_text('{"phases":[]}', encoding="utf-8")
            Path(str(todo) + ".events.jsonl").write_text(
                json.dumps({"event": slug, "at": "2026-01-01T00:00:00Z"}) + "\n", encoding="utf-8")
            entries.append({"slug": slug, "todo_path": str(todo)})
        Path(self.registry).write_text(json.dumps({"projects": entries}), encoding="utf-8")
        env = mock.patch.dict(os.environ, TK_MULTI_USER="1", TK_BOOTSTRAP_ADMIN=self.admin,
                              AUTHENTIK_ISSUER=test_auth.ISSUER, TK_DASHBOARD_KEY=test_auth.KEY,
                              TK_DASHBOARD_READERS=json.dumps({self.user: ["alpha"]}))
        env.start()
        self.addCleanup(env.stop)
        self.change("bootstrap", name="Admin")
        self.change("grant", target=self.user, project="alpha", role="Maintainer")
        db = serve.tokens_db_for_registry(self.registry)
        self.token = mint.manage(self.registry, db, self.user, {
            "action": "issue", "slugs": ["alpha"], "scopes": ["read", "write"]}, uuid4().hex)["token"]
        self.address = self.start_hub()

    def start_hub(self):
        self.server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        self.server.registry = self.registry
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        return self.server.server_address

    def change(self, action: str, **fields: str) -> None:
        access.change(access.database(self.registry), self.admin, dict(action=action, **fields),
                      self.projects, uuid4().hex)

    def request(self, path: str, body: dict | None = None, *,
                dashboard: bool = False) -> http.client.HTTPResponse:
        conn = http.client.HTTPConnection(*self.address, timeout=5)
        self.addCleanup(conn.close)
        headers = ({"X-TideTable-Proof": test_auth.proof(path)} if dashboard else
                   {"Authorization": "Bearer " + self.token})
        conn.request("GET" if body is None else "POST", path,
                     None if body is None else json.dumps(body), headers)
        response = conn.getresponse()
        self.addCleanup(response.close)
        return response

    def test_discovery_and_reads_are_filtered_before_loading(self) -> None:
        for dashboard in (False, True):
            projects = json.load(self.request("/api/projects", dashboard=dashboard))["projects"]
            self.assertEqual([p["slug"] for p in projects], ["alpha"])
            with mock.patch.object(serve, "todo_path_for_slug") as lookup:
                for method, route in serve.ROUTES:
                    if "{slug}" in route:
                        response = self.request(route.format(slug="private"),
                                                {} if method == "POST" else None, dashboard=dashboard)
                        self.assertEqual(response.status, 401 if dashboard and method == "POST" else 403)
                lookup.assert_not_called()
            self.assertEqual(self.request("/api/stream?slugs=alpha,private", dashboard=dashboard).status, 403)
        self.change("revoke", target=self.user, project="alpha")
        for dashboard in (False, True):
            self.assertEqual(json.load(self.request("/api/projects", dashboard=dashboard))["projects"], [])
            self.assertEqual(self.request("/api/stream", dashboard=dashboard).status, 403)

    def test_live_role_changes_gate_writes_before_dispatch(self) -> None:
        with mock.patch.object(serve, "handle_post", return_value=(200, {})):
            for role in ("Maintainer", "Developer", "Viewer"):
                self.change("grant", target=self.user, project="alpha", role=role)
                for method, route in serve.ROUTES:
                    if method != "POST":
                        continue
                    path = route.format(slug="alpha")
                    group = POLICY["routes"][f"POST {route}"]
                    with self.subTest(role=role, path=path):
                        expected = 200 if role in POLICY["grants"][group] else 403
                        self.assertEqual(self.request(path, {}).status, expected)
                        if route.split("/")[-1] in POLICY["forceRoutes"]:
                            self.assertEqual(self.request(path, {"force": "true"}).status,
                                             200 if role == "Maintainer" else 403)

    def test_effective_action_contract(self):
        db = serve.tokens_db_for_registry(self.registry)
        mint.manage(self.registry, db, self.admin, {
            "action": "grant-agent", "name": "bot", "project": "alpha"}, uuid4().hex)
        for role in ("Maintainer", "Developer", "Viewer", "Agent"):
            if role == "Agent":
                self.token = mint.manage(self.registry, db, self.admin, {
                    "action": "issue", "principal": "agent:bot", "slugs": ["alpha"],
                    "scopes": ["read", "write"]}, uuid4().hex)["token"]
            else:
                self.change("grant", target=self.user, project="alpha", role=role)
            info = json.load(self.request("/api/alpha/list"))["access"]
            expected = []
            for route, group in POLICY["routes"].items():
                if not route.startswith("POST /api/{slug}/"):
                    continue
                verb = route.split("/")[-1]
                path = "/api/alpha/" + verb
                with self.subTest(role=role, verb=verb):
                    if role in POLICY["grants"][group]:
                        expected.append(verb)
                    else:
                        self.assertEqual(self.request(path, {}).status, 403)
                    if role != "Maintainer" and verb in POLICY["forceRoutes"]:
                        self.assertEqual(self.request(path, {"force": True}).status, 403)
            self.assertEqual(info["actions"], sorted(expected))
            self.assertEqual(info["roles"], [role])
            dashboard = json.load(self.request("/api/alpha/list", dashboard=True))["access"]
            self.assertEqual(dashboard["actions"], [])
            self.assertIsNone(dashboard["worker"])

    def test_missing_policy_denies_known_route(self) -> None:
        with mock.patch.dict(access.ROUTE_POLICY):
            del access.ROUTE_POLICY["GET", "/api/{slug}/sessions"]
            self.assertEqual(self.request("/api/alpha/sessions").status, 403)

    def test_recheck_grant_before_dispatching_a_slow_write(self) -> None:
        resolve = serve._credential
        initial = threading.Event()

        def revoke_after_auth(*args: object) -> object:
            credential = resolve(*args)
            if not initial.is_set():
                initial.set()
                self.change("revoke", target=self.user, project="alpha")
            return credential

        with mock.patch.object(serve, "_credential", side_effect=revoke_after_auth), \
                mock.patch.object(serve, "handle_post") as write:
            self.assertEqual(self.request("/api/alpha/add", {"title": "task"}).status, 403)
            write.assert_not_called()

    def test_agent_reads_only_its_project_and_cannot_clear_review(self) -> None:
        db = serve.tokens_db_for_registry(self.registry)
        mint.manage(self.registry, db, self.admin, {
            "action": "grant-agent", "name": "bot", "project": "alpha"}, uuid4().hex)
        self.token = mint.manage(self.registry, db, self.admin, {
            "action": "issue", "principal": "agent:bot", "slugs": ["alpha"],
            "scopes": ["read", "write"]}, uuid4().hex)["token"]
        self.assertEqual(self.request("/api/alpha/heartbeat", {}).status, 200)
        self.assertEqual(self.request("/api/alpha/look-clear", {}).status, 403)
        sessions.upsert_heartbeat(serve.sessions_db_for_registry(self.registry), "other", "private")
        for dashboard in (False, True):
            for route in ("history", "sessions"):
                response = self.request("/api/alpha/" + route, dashboard=dashboard)
                self.assertEqual(response.status, 200)
                self.assertNotIn(b"private", response.read())
        self.change("revoke", target="agent:bot", project="alpha")
        self.assertEqual(self.request("/api/alpha/sessions").status, 403)

    def test_replay_uses_registry_slug_even_if_log_has_a_slug(self) -> None:
        log = Path(self.registry).with_name("alpha.json.events.jsonl")
        log.write_text('{"event":"start","slug":"private"}\n', encoding="utf-8")
        stream = self.request("/api/stream?slugs=alpha")
        self.assertEqual(stream.status, 200)
        frame = stream.readline() + stream.readline() + stream.readline()
        self.assertIn(b"alpha", frame)
        self.assertNotIn(b"private", frame)

    def test_revoke_during_backlogged_replay(self) -> None:
        log = Path(self.registry).with_name("alpha.json.events.jsonl")
        # Exceed socket buffers so the server cannot enqueue the entire replay.
        row = json.dumps({"event": "payload", "text": "x" * 65536}) + "\n"
        log.write_text(row * 160 + '{"event":"last-frame"}\n', encoding="utf-8")
        stream = self.request("/api/stream?slugs=alpha")
        self.assertEqual(stream.status, 200)
        self.assertIn(b"payload", stream.readline() + stream.readline())
        self.change("revoke", target=self.user, project="alpha")
        self.assertFalse(b"last-frame" in stream.read(), "replay continued after revocation")

    def test_idle_dashboard_and_token_streams_close_on_grant_loss(self) -> None:
        with mock.patch.object(serve, "SSE_POLL_INTERVAL", 0.03):
            streams = [self.request("/api/stream?since=private:123", dashboard=d) for d in (True, False)]
            for stream in streams:
                self.assertEqual(stream.status, 200)
                frame = stream.readline() + stream.readline() + stream.readline()
                self.assertIn(b"alpha", frame)
                self.assertNotIn(b"private", frame)
            self.change("revoke", target=self.user, project="alpha")
            for stream in streams:
                self.assertEqual(stream.read(), b"")

    def test_recheck_during_replay(self) -> None:
        original = serve.format_sse

        def revoke_after_first(payload: dict, event_id: str) -> str:
            self.change("revoke", target=self.user, project="alpha")
            return original(payload, event_id)

        events = [({"event": "first"}, "alpha:1"), ({"event": "second"}, "alpha:2")]
        with mock.patch.object(serve, "stream_events_since", return_value=(events, {})), \
                mock.patch.object(serve, "format_sse", side_effect=revoke_after_first):
            result = self.request("/api/stream").read()
            self.assertIn(b"first", result)
            self.assertNotIn(b"second", result)
