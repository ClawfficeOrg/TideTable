"""Codex panel contract against a temporary local roadmap."""

from __future__ import annotations

try:
    from . import hermetic
except ImportError:
    import hermetic

import json
import runpy
import shlex
import subprocess
import sys
import threading
import unittest
from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory

from tidetable import cli

ROOT = Path(__file__).resolve().parents[1] / "integrations" / "codex"
PANEL = runpy.run_path(str(ROOT / "tidetable/skills/tidetable-panel/panel.py"))


class TestPanel(unittest.TestCase):
    @unittest.skipIf(sys.version_info < (3, 11), "tomllib requires Python 3.11")
    def test_project_action(self) -> None:
        import tomllib

        repo = ROOT.parents[1]
        config = repo / ".codex/environments/environment.toml"
        actions = tomllib.loads(config.read_text(encoding="utf-8"))["actions"]
        action = next(a for a in actions if a["name"] == "TideTable")
        command = shlex.split(action["command"])
        self.assertEqual(command[0], "python")
        self.assertEqual(command[-1], "docs/todo.json")
        result = subprocess.run([sys.executable, *command[1:], "--help"], cwd=repo,
                                capture_output=True, text=True, timeout=15, check=True)
        self.assertIn("--read-only", result.stdout)

    def setUp(self) -> None:
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "todo.json"
        tasks = [{"id": f"1.0.{i}", "title": str(i), "status": "pending", "touches": ["a"]}
                 for i in range(1, 4)]
        tasks[2]["prerequisites"] = ["1.0.1"]
        self.path.write_text(json.dumps({"phases": [{"id": "1.0", "tasks": tasks}]}), encoding="utf-8")

    def test_schedule_and_actions(self) -> None:
        def act(verb: str, owner: str = "alice") -> str:
            return PANEL["act"](self.path, {"action": verb, "id": "1.0.1", "note": "check"}, owner)

        view = PANEL["snapshot"](self.path, False)
        self.assertEqual(view["ready"], ["1.0.1"])
        self.assertEqual(view["deferred"], {"1.0.2": ["1.0.1"]})
        self.assertIn("1.0.3", view["blocked"])
        act("start")
        with self.assertRaisesRegex(ValueError, "alice"):
            act("done", "bob")
        act("look-defer")
        self.assertEqual(cli.look_queue(cli.load_todo(str(self.path)))[0]["note"], "check")
        act("reject")
        act("start")
        act("look-defer")
        act("look-clear")
        self.assertNotIn("1.0.3", PANEL["snapshot"](self.path, False)["blocked"])
        with self.assertRaises(ValueError):
            act("reset")

    def test_loopback_access(self) -> None:
        with PANEL["serve"](self.path, True, "alice") as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                conn = HTTPConnection(*server.server_address, timeout=5)
                headers = {"X-Panel": server.url.split("#")[1]}
                for method, auth, expected in [
                    ("GET", {}, 403), ("GET", headers, 200),
                    ("GET", dict(headers, Origin="https://example.org"), 403),
                    ("POST", headers, 403),
                ]:
                    conn.request(method, "/api", "{}", auth)
                    with conn.getresponse() as response:
                        self.assertEqual(response.status, expected)
                        response.read()
                conn.close()
            finally:
                server.shutdown()
                thread.join()
