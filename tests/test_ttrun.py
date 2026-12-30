"""The runner command aliases share one supervisor and one pinned core."""
from __future__ import annotations

try:
    from . import hermetic
except ImportError:
    import hermetic

import io
import json
import os
import shutil
import subprocess
import sys
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import mock

from tidetable import cli, tkrun

try:
    from .test_tkrun import Scratch
except ImportError:
    from test_tkrun import Scratch


class RunnerCommandTests(unittest.TestCase):
    def test_aliases_select_the_same_handlers(self) -> None:
        parser = cli.build_parser()
        for prefix in ([], ["tkrun"], ["overnight"]):
            for verb in ("init", "run", "stop", "kill", "adjudicate"):
                with self.subTest(prefix=prefix, verb=verb):
                    extra = ["ls"] if verb == "adjudicate" else []
                    args = parser.parse_args([*prefix, verb, *extra])
                    self.assertIs(args.func, getattr(tkrun, "cmd_" + verb))

    def test_missing_build_ignores_path_and_uses_python(self) -> None:
        with TemporaryDirectory() as folder:
            root = Path(folder)
            (root / tkrun.RUST_EXE).touch(mode=0o755)
            with mock.patch.dict(os.environ, {"PATH": folder}), mock.patch("subprocess.run") as probe:
                self.assertIsNone(tkrun.resolve_rust(root))
                probe.assert_not_called()

    def test_override_is_explicit_and_checked(self) -> None:
        with TemporaryDirectory() as folder:
            root = Path(folder)
            binary = root / "custom build" / tkrun.RUST_EXE
            binary.parent.mkdir()
            binary.touch()
            with mock.patch.dict(os.environ, {"TIDETABLE_RUST": str(binary)}):
                with mock.patch("subprocess.run") as probe:
                    probe.return_value.returncode = 0
                    probe.return_value.stdout = "tidetable 0.13.0 (rust)\n"
                    self.assertEqual(tkrun.resolve_rust(root), str(binary.resolve()))
                    probe.return_value.stdout = "tidetable 0.13.0\n"
                    with self.assertRaisesRegex(ValueError, "Rust"):
                        tkrun.resolve_rust(root)
                binary.unlink()
                with self.assertRaisesRegex(ValueError, "TIDETABLE_RUST"):
                    tkrun.resolve_rust(root)
            with mock.patch.dict(os.environ, {"TIDETABLE_RUST": "tidetable"}):
                with self.assertRaisesRegex(ValueError, "absolute"):
                    tkrun.resolve_rust(root)

    def test_hub_write_failure_is_not_retried(self) -> None:
        hub = {"server": "https://hub.example", "token": "fixture"}
        runner = mock.Mock(tt_exe="rust-cli", hub=hub, owner="me", root=Path.cwd())
        with mock.patch.object(tkrun, "run_proc") as run:
            run.return_value.returncode = 1
            result = tkrun.Runner.tk(runner, "done", "demo", "1.1")
        self.assertIs(result, run.return_value)
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0], [
            "rust-cli", "--server", hub["server"], "done", "demo", "1.1"])
        self.assertEqual(run.call_args.kwargs["env"]["TIDETABLE_TOKEN"], hub["token"])

    def test_forced_python_uses_the_supervisor_interpreter(self) -> None:
        with mock.patch.dict(os.environ, {"TIDETABLE_RUST": "python"}):
            self.assertIsNone(tkrun.resolve_rust())
            runner = mock.Mock(tt_exe=None, hub=None, owner="me", root=Path.cwd())
            with mock.patch.object(tkrun, "run_proc") as run:
                tkrun.Runner.tk(runner, "list", "todo.json", "--json")
            self.assertEqual(run.call_args.args[0], [
                sys.executable, "-m", "tidetable", "--local", "list", "todo.json", "--json"])


class RustRunnerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.binary = tkrun.resolve_rust()
        if not self.binary:
            self.skipTest("build crates/tidetable-core for live runner tests")
        self.s = Scratch()
        self.addCleanup(self.s.close)

    def run_task(self, *args: str, **settings: str) -> None:
        env = {**self.s.env, "STUB_MODE": "done", "TIDETABLE_RUST": self.binary, **settings}
        output = io.StringIO()
        argv = [*args, "--model", "anthropic/stub", "--hours", "1"]
        with mock.patch.dict(os.environ, env), redirect_stdout(output), \
                mock.patch.object(tkrun, "resolve_rust", wraps=tkrun.resolve_rust) as resolve, \
                mock.patch.object(tkrun, "run_proc", wraps=tkrun.run_proc) as run:
            code = cli.main(argv)
        self.assertEqual(code, 0, output.getvalue())
        resolve.assert_called_once()
        calls = [c.args[0] for c in run.call_args_list if c.args[0][0] == self.binary]
        self.assertTrue(all(any(verb in c for c in calls) for verb in ("ready", "start", "done")))
        self.assertTrue(all(c[1] == args[0] for c in calls))
        self.assertTrue((self.s.work / "work.txt").is_file())

    def test_local_with_no_python_on_path(self) -> None:
        git = Path(shutil.which("git"))
        if os.name == "nt":
            path = str(git.parent)
        else:
            tools = self.s.root.parent / "tools"
            tools.mkdir()
            (tools / "git").symlink_to(git)
            path = str(tools)
        self.assertIsNone(shutil.which("python", path=path))
        self.run_task("--local", "run", str(self.s.todo), PATH=path,
                      TIDETABLE_SERVER="http://127.0.0.1:1")
        self.assertEqual(self.s.status(), "done")

    def test_hub_run_against_rust(self) -> None:
        root = self.s.root.parent
        todo = root / "hub.json"
        shutil.copyfile(self.s.todo, todo)
        registry = root / "registry.json"
        registry.write_text(json.dumps({"projects": [{"slug": "demo", "todo_path": str(todo)}]}),
                            encoding="utf-8")
        with subprocess.Popen([self.binary, "serve", "--registry", str(registry), "--port", "0"],
                              cwd=root, stdout=subprocess.PIPE, encoding="utf-8",
                              env=dict(os.environ, TK_API_TOKEN="fixture")) as server:
            try:
                url = "http://" + server.stdout.readline().strip().split()[-1]
                self.run_task("--server", url, "run", "demo", "--repo", str(self.s.root),
                              TIDETABLE_TOKEN="fixture")
                self.assertEqual(json.loads(todo.read_text(encoding="utf-8"))
                                 ["phases"][0]["tasks"][0]["status"], "done")
                self.assertEqual(self.s.status(), "pending")
            finally:
                server.terminate()
