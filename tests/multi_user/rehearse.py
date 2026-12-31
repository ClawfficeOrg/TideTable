"""Opt-in Authentik rehearsal. Run from the repository root with Docker Desktop."""
import os
from pathlib import Path
import secrets
import subprocess
import sys
import time
import unittest
from urllib.request import urlopen

root = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(root / "tests"), str(root)]
from multi_user.test_rollout import Rollout


def main():
    project = "tt-rehearse-" + secrets.token_hex(6)
    os.environ.update(TT_KEY=secrets.token_hex(32), TT_PASS=secrets.token_hex(24))

    def compose(*args):
        return subprocess.check_output(["docker", "compose", "-p", project, "-f",
                                        str(Path(__file__).with_name("compose.yaml")), *args],
                                       text=True).strip()

    try:
        compose("up", "-d")
        endpoint = compose("port", "server", "9000")
        assert endpoint.startswith("127.0.0.1:")
        os.environ.update(TT_PORT=endpoint.split(":")[1], TT_SERVER=compose("ps", "-q", "server"))
        for attempt in range(150):
            try:
                with urlopen("http://" + endpoint + "/-/health/ready/", timeout=3) as ready:
                    if ready.status == 200:
                        break
            except OSError:
                pass
            time.sleep(2)
        else:
            raise TimeoutError("Authentik did not start")
        Rollout.live = True
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(Rollout)
        if not unittest.TextTestRunner().run(suite).wasSuccessful():
            raise SystemExit(1)
    finally:
        compose("down", "-v")


if __name__ == "__main__":
    main()
