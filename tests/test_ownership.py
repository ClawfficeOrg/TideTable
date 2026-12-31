"""Verified workers over HTTP. Each request reconnects with a real credential."""
from __future__ import annotations

try:
    from . import hermetic
except ImportError:
    import hermetic

import http.client
import json
import os
import copy
import threading
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path
from unittest import mock

from tidetable import jsonio, serve, tkrun

try:
    from .test_tokens import BoundCredentialsFixture
except ImportError:
    from test_tokens import BoundCredentialsFixture


class OwnershipTests(BoundCredentialsFixture):
    def setUp(self) -> None:
        super().setUp()
        self.first = self.issue()["token"]
        self.sibling = self.issue()["token"]
        self.change("grant", target=self.admin, project="alpha", role="Maintainer")
        self.manager = self.manage("issue", self.admin, slugs=["alpha"],
                                   scopes=["read", "write"])["token"]
        self.address = self.start_hub()

    def start_hub(self) -> tuple[str, int]:
        self.server = serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler)
        self.server.registry = self.registry
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        return self.server.server_address

    def call(self, token: str, verb: str, expected: int | None = 200, **fields: object) -> dict:
        read = verb.split("?")[0] in ("next", "sessions", "history", "base", "list", "sidebar")
        body = None if read else json.dumps({"task": "1.0.1", "owner": "same", **fields})
        with closing(http.client.HTTPConnection(*self.address, timeout=6)) as conn:
            conn.request("GET" if read else "POST", "/api/alpha/" + verb, body,
                         {"Authorization": "Bearer " + token})
            with conn.getresponse() as res:
                data = json.load(res)
                if expected is not None:
                    self.assertEqual(res.status, expected, (verb, data))
                return dict(data, code=res.status)

    def test_client_access_follows_grants_and_credentials(self):
        access = self.call(self.first, "list")["access"]
        self.assertEqual(access["principal"], self.person)
        self.assertEqual(access["roles"], ["Developer"])
        self.assertIn("look-clear", access["actions"])
        self.assertNotIn("add", access["actions"])
        self.assertEqual(access, self.call(self.first, "sidebar")["access"])
        self.assertNotEqual(access["worker"], self.call(self.sibling, "list")["access"]["worker"])
        self.assertEqual(self.call(self.first, "start")["owner"], access["worker"])
        reader = self.manage("issue", slugs=["alpha"], scopes=["read"])["token"]
        self.assertEqual(self.call(reader, "list")["access"]["actions"], [])
        self.change("grant", target=self.person, project="alpha", role="Viewer")
        self.assertEqual(self.call(self.first, "list")["access"]["actions"], [])

    def test_parallel_runner_credentials_across_cli_processes(self):
        runner = object.__new__(tkrun.Runner)
        runner.owner, runner.tt_exe, runner.root = "label", None, Path.cwd()
        runner.job_count, runner.dry_run = 2, False
        runner.hub = {"server": "http://%s:%s" % self.address, "project": "alpha", "token": self.first}
        access = self.call(self.first, "list")["access"]
        with mock.patch.dict(os.environ, TKRUN_WORKER_TOKENS=json.dumps([self.first])):
            with self.assertRaisesRegex(RuntimeError, "distinct"):
                runner.check_workers(access)
        with mock.patch.dict(os.environ, TKRUN_WORKER_TOKENS=json.dumps([self.sibling])):
            runner.check_workers(access)
        self.assertEqual(runner.worker_tokens, [self.first, self.sibling])
        job = copy.copy(runner)
        job.hub = dict(runner.hub, token=runner.worker_tokens[1])
        started = job.tk("start", "alpha", "1.0.1")
        self.assertEqual(started.code, 0, started.err)
        self.assertNotEqual(runner.tk("done", "alpha", "1.0.1").code, 0)
        finished = job.tk("done", "alpha", "1.0.1")
        self.assertEqual(finished.code, 0, finished.err)

    def test_concurrent_siblings_and_reconnect(self) -> None:
        barrier = threading.Barrier(2)

        def start(token: str) -> dict:
            barrier.wait(timeout=4)
            return self.call(token, "start", None)

        with ThreadPoolExecutor(2) as pool:
            results = list(pool.map(start, [self.first, self.sibling]))
        self.assertEqual(sorted(x["code"] for x in results), [200, 409])
        winner, other = ((self.first, self.sibling) if results[0]["code"] == 200
                         else (self.sibling, self.first))
        claim = self.call(winner, "start", owner="new-host", actor="impersonator")
        self.assertTrue(claim["refreshed"])
        self.assertTrue(self.call(winner, "next?owner=changed")["resumed"])
        self.call(other, "next?owner=" + claim["owner"], 404)
        for token in (other, self.manager):
            for verb in ("start", "done", "look-defer", "reset"):
                self.call(token, verb, 409, owner=claim["owner"], actor=self.person,
                          agent_id=claim["owner"], host="same", base=2)
        self.call(other, "reset", 403, base=2, force=True, reason="copied")
        self.call(winner, "done", owner="another-label")
        self.assertEqual(self.call(winner, "history")["events"][-1]["actor"], self.person)

    def test_expired_claim_requires_a_new_start(self) -> None:
        for verb in ("done", "reset", "look-defer"):
            self.call(self.first, verb, 409, base=0)
        first = self.call(self.first, "start")
        def expire(path: Path) -> None:
            with jsonio.FileLock(path):
                data = json.loads(path.read_text(encoding="utf-8"))
                data["phases"][0]["tasks"][0]["lease_expires_at"] = "2000-01-01T00:00:00Z"
                jsonio.write_json(data, path)

        expire(self.root / "todo.json")
        for verb in ("done", "reset", "look-defer"):
            self.call(self.first, verb, 409, base=1)
        self.assertFalse(self.call(self.first, "start")["refreshed"])
        expire(self.root / "todo.json")
        claimed = self.call(self.sibling, "start")
        self.assertEqual(claimed["stolen_from"], first["owner"])
        self.call(self.first, "done", 409)
        self.call(self.sibling, "look-defer")
        for row in self.call(self.first, "sessions")["sessions"]:
            self.assertIsNone(row["task_id"])
            self.assertIsNone(row["lease_expires_at"])

    def test_force_recovery_is_explicit_and_audited(self) -> None:
        holder = self.call(self.first, "start")["owner"]
        self.call(self.manager, "reset", 400, base=1, force=True, reason=" ")
        self.call(self.manager, "reset", 428, force=True, reason="missing base")
        self.call(self.manager, "reset", 409, base=0, force=True, reason="stale")
        self.call(self.manager, "heartbeat", 400, force=True, reason="unsupported")
        for verb in ("start", "done", "look-defer", "status"):
            self.call(self.manager, verb, 409, base=1, force=True,
                      status="cancelled", reason="cannot take over")
        self.call(self.manager, "reset", base=1, force=True, reason=" retired laptop ",
                  owner=holder, actor="fake", worker="fake", previous_holder="fake")
        events = self.call(self.first, "history")["events"]
        self.assertEqual(len(events), 2)
        event = events[-1]
        self.assertEqual(event["actor"], self.admin)
        self.assertEqual(event["previous_holder"], holder)
        self.assertEqual(event["worker"], event["owner"])
        self.assertNotEqual(event["worker"], holder)
        self.assertTrue(event["forced"])
        self.assertEqual((event["reason"], event["outcome"]), ("retired laptop", "applied"))
        self.assertNotIn(self.manager, json.dumps(events))
        self.assertIsNone(self.call(self.first, "sessions")["sessions"][0]["task_id"])
        self.call(self.sibling, "start")

    def test_presence_cannot_fake_a_lease(self) -> None:
        claim = self.call(self.first, "start")
        fake = dict(agent_id=claim["owner"], lease_expires_at="2099-01-01T00:00:00Z")
        row = self.call(self.sibling, "heartbeat", **fake)["session"]
        self.assertNotEqual(row["agent_id"], claim["owner"])
        self.assertIsNone(row["task_id"])
        self.assertIsNone(row["lease_expires_at"])
        own = self.call(self.first, "heartbeat", task="other", **fake)["session"]
        self.assertEqual(own["task_id"], "1.0.1")
        self.assertEqual(own["lease_expires_at"], claim["lease_expires_at"])
        with mock.patch.dict(os.environ, TK_MULTI_USER="0"):
            self.call("shared-legacy", "done", 403, owner=claim["owner"])
            self.call("shared-legacy", "reset", 409, force=True, base=1)
        self.call(self.first, "reset", base=1)
