"""Exercise a stopped backup, mode cutover, restart, restore and rollback."""
import hermetic

import http.client
import json
import os
import shutil
import sqlite3
import subprocess
import threading
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager, ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch
from uuid import uuid4

from tidetable import access, mint, serve, tokens


class Rollout(unittest.TestCase):
    live = False

    @contextmanager
    def server(self):
        with serve.ThreadingHTTPServer(("127.0.0.1", 0), serve._Handler) as httpd:
            httpd.registry = self.registry
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            try:
                yield httpd.server_port
            finally:
                httpd.shutdown()
                thread.join()

    def test_upgrade(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        temp = stack.enter_context(TemporaryDirectory())
        root = self.root = Path(temp) / "hub"
        root.mkdir()
        projects = ["alpha", "beta"]
        self.registry = str(root / "registry.json")
        db = str(root / "tokens.db")
        acl = access.database(self.registry)
        for slug in projects:
            (root / slug).write_text(json.dumps({"phases": [{"id": "1.0", "tasks": [
                {"id": "1.0.1", "title": "Test", "status": "pending"}]}]}))
        Path(self.registry).write_text(json.dumps({"projects": [
            {"slug": s, "todo_path": str(root / s)} for s in projects]}))
        admin, user = "a"*64, "b"*64
        env = stack.enter_context(patch.dict(os.environ, TK_MULTI_USER="0", TK_API_TOKEN="shared"))
        if self.live:
            env.update(AUTHENTIK_ISSUER="https://127.0.0.1:" + env["TT_PORT"] + "/application/o/tidetable/",
                       TK_DASHBOARD_KEY=env["TT_KEY"])
            client = stack.enter_context(subprocess.Popen(
                ["node", str(Path(__file__).with_name("login.mjs"))],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
            stack.callback(client.kill)
            admin, user = json.loads(client.stdout.readline())
        env["TK_BOOTSTRAP_ADMIN"] = admin

        def change(action, **fields):
            access.change(acl, admin, dict(action=action, **fields), projects, uuid4().hex)

        def manage(action, actor=admin, **fields):
            return mint.manage(self.registry, db, actor, dict(action=action, **fields), uuid4().hex)

        def call(token, path, expected=200, **fields):
            with closing(http.client.HTTPConnection("127.0.0.1", port, timeout=8)) as conn:
                body = json.dumps(fields) if fields else None
                conn.request("POST" if body else "GET", "/api/" + path, body,
                             {"Authorization": "Bearer " + token})
                with conn.getresponse() as response:
                    result = json.load(response)
                    if expected is not None:
                        self.assertEqual(response.status, expected, (path, result))
                    return response.status, result

        _, legacy, _ = tokens.mint_token(db, ["alpha"], ["read", "write"])
        with closing(sqlite3.connect(db)) as conn, conn:
            conn.execute("ALTER TABLE machine_tokens DROP COLUMN principal")
        task = dict(task="1.0.1", owner="old")
        with self.server() as port:
            call(legacy, "alpha/start", **task)
            call(legacy, "alpha/reset", base=1, **task)
            if self.live:
                client.stdin.write(str(port) + "\n")
                client.stdin.close()
                self.assertEqual(client.wait(timeout=30), 0)
            else:
                change("bootstrap", name="Alice")
                change("invite", name="Bob", target=user)
                access.change(acl, user, {"action": "accept"}, projects, uuid4().hex)
                change("grant", target=admin, project="beta", role="Developer")
            change("grant", target=user, project="alpha", role="Developer")
            scopes = dict(slugs=["alpha"], scopes=["read", "write"])
            person = manage("issue", user, **scopes)["token"]
            manage("grant-agent", name="bot", project="alpha")
            bot = manage("issue", principal="agent:bot", **scopes)
            call(legacy, "alpha/list")

        env.update(TK_MULTI_USER="1", TK_BOOTSTRAP_ADMIN="")
        with self.server() as port:
            call(legacy, "alpha/list", 401)
            call("shared", "projects", 401)
            call(person, "beta/list", 403)
            call(bot["token"], "beta/list", 403)
            with ThreadPoolExecutor(2) as pool:
                results = list(pool.map(lambda t: call(t, "alpha/start", None, actor="spoof", **task),
                                        [person, bot["token"]]))
            self.assertEqual(sorted(r[0] for r in results), [200, 409])
            if results[1][0] == 200:
                call(bot["token"], "alpha/reset", base=3, **task)
                call(person, "alpha/start", **task)
            change("grant", target=user, project="alpha", role="Viewer")
            call(person, "alpha/done", 403, **task)
            change("grant", target=user, project="alpha", role="Developer")
            manage("revoke", prefix=bot["prefix"])
            call(bot["token"], "alpha/list", 401)

        backup = Path(temp) / "backup"
        shutil.copytree(root, backup)
        with self.server() as port:
            call(person, "alpha/done", **task)
            call(bot["token"], "alpha/list", 401)
        root.rename(Path(temp) / "after-restart")
        shutil.copytree(backup, root)
        env["TK_MULTI_USER"] = "0"
        with self.server() as port:
            call(legacy, "alpha/list")
            call(bot["token"], "alpha/list", 401)
            self.assertEqual(access.overview(acl, admin, projects)["mode"], "admin")
            holder = call(person, "alpha/list")[1]["access"]["worker"]
            call(legacy, "alpha/done", 403, task="1.0.1", owner=holder)
            for name in ("alpha", "beta", "alpha.events.jsonl"):
                self.assertEqual((root / name).read_bytes(), (backup / name).read_bytes())
            call(person, "alpha/done", actor="spoof", **task)
            events = call(person, "alpha/history")[1]["events"]
            self.assertEqual(events[-1]["actor"], user)
            self.assertEqual(events[-1]["worker"], holder)
            self.assertEqual(events[0]["owner"], "old")
