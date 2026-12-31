"""Scheduling order and explicit task placement."""
try:
    from . import hermetic
    from .test_cli import TempTodo, cli, phase, run, task, todo
except ImportError:
    import hermetic
    from test_cli import TempTodo, cli, phase, run, task, todo

import unittest
from pathlib import Path


class TestOrder(unittest.TestCase):
    def test_move(self):
        active = task("1.0.2", "in_progress", claimed_by="worker", lease_expires_at="2999-01-01T00:00:00Z")
        data = todo(phase("1.0", task("1.0.1"), active, task("1.0.3", prerequisites=["1.0.1"])))
        with TempTodo(data) as path:
            code, output = run("move", path, "1.0.3", "--before", "1.0.1")
            self.assertEqual(code, 0, output)
            self.assertIn("Unfinished prerequisites", output)
            self.assertEqual(cli.find_next(cli.load_todo(path), resume=False)["id"], "1.0.1")
            self.assertEqual(run("move", path, "1.0.2", "--position", "first")[0], 0)
            self.assertEqual(cli.load_todo(path)["phases"][0]["tasks"][0], active)
            self.assertEqual(cli.read_events(path)[-1]["from_index"], 2)
            original = Path(path).read_bytes()
            for flags in (["--phase", "9.9"], ["--before", "1.0.1"], []):
                self.assertEqual(run("move", path, "1.0.1", *flags)[0], 1)
                self.assertEqual(Path(path).read_bytes(), original)

    def test_next_skips_blocked_work_and_requires_a_destination_if_idle(self):
        data = todo(phase("1.0", task("1.0.1", prerequisites=["1.1.1"])),
                    phase("1.1", task("1.1.1")))
        with TempTodo(data) as path:
            self.assertEqual(run("add", path, "--next", "--title", "New")[0], 0)
            self.assertEqual(cli.find_next(cli.load_todo(path))["id"], "1.1.2")
        with TempTodo(todo(phase("1.0"))) as path:
            self.assertEqual(run("add", path, "--next", "--title", "New")[0], 1)
            self.assertEqual(run("add", path, "--next", "--phase", "1.0", "--title", "New")[0], 0)

    def test_newly_unblocked_work_uses_explicit_order(self):
        data = todo(phase("1.0", task("1.0.1", "done"),
                          task("1.0.3", prerequisites=["1.0.1"]),
                          task("1.0.2", prerequisites=["1.0.1"]), task_order="array"))
        self.assertEqual([t["id"] for t in cli.unblocked_by(data, "1.0.1")], ["1.0.3", "1.0.2"])

    def test_insert(self):
        with TempTodo(todo(phase("1.0", task("1.0.3"), task("1.0.1")))) as path:
            for flags, expected in [
                (["--before", "1.0.3"], [1, 4, 3]),
                (["--after", "1.0.1"], [1, 5, 4, 3]),
                (["--phase", "1.0", "--position", "first"], [6, 1, 5, 4, 3]),
                (["--next"], [7, 6, 1, 5, 4, 3]),
                (["--phase", "1.0", "--position", "last"], [7, 6, 1, 5, 4, 3, 8]),
            ]:
                code, out = run("add", path, "--title", "test", *flags)
                self.assertEqual(code, 0, out)
                data = cli.load_todo(path)
                self.assertEqual([t["id"] for t in cli.ready_tasks(data)],
                                 [f"1.0.{i}" for i in expected])
            original = Path(path).read_bytes()
            for flags in (["--before", "1.0.2"], ["--phase", "1.1", "--after", "1.0.3"], []):
                self.assertEqual(run("add", path, "--title", "test", *flags)[0], 1)
                self.assertEqual(Path(path).read_bytes(), original)


    def test_order_is_opt_in_and_respects_dependencies_and_claims(self):
        p = phase("1.0", task("1.0.4", prerequisites=["1.0.1"]),
                  task("1.0.3", touches=["src"]), task("1.0.1", touches=["src/a"]),
                  task("1.0.2", "in_progress", claimed_by="me"))
        data = todo(phase("1.1", task("1.1.1")), p)
        self.assertEqual(cli.find_next(data, resume=False)["id"], "1.0.1")
        p["task_order"] = "array"
        self.assertEqual(cli.find_next(data, owner="me")["id"], "1.0.2")
        ready = cli.ready_tasks(data)
        self.assertEqual([t["id"] for t in ready], ["1.0.3", "1.0.1", "1.1.1"])
        self.assertEqual([t["id"] for t in cli.disjoint_tasks(ready)[0]], ["1.0.3", "1.1.1"])
