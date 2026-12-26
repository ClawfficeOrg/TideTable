"""Keep the Phase 6 policy fixture complete before enforcement lands."""

from __future__ import annotations

try:  # before anything reads the environment; see tests/hermetic.py
    from . import hermetic
except ImportError:
    import hermetic

import json
import unittest
from pathlib import Path

from tidetable import serve


POLICY = json.loads((Path(__file__).parent / "fixtures" / "permissions.json").read_text(
    encoding="utf-8"
))


class TestPermissionContract(unittest.TestCase):
    def test_route_coverage(self) -> None:
        routes = {f"{method} {path}" for method, path in serve.ROUTES}
        routes.update(f"{method} {path}" for method, path in serve.ADMIN_ROUTES)
        self.assertEqual(set(POLICY["routes"]), routes)
        self.assertEqual(POLICY["default"], "deny")
        for group in [*POLICY["routes"].values(), *POLICY["actions"].values()]:
            self.assertIn(group, POLICY["grants"])

    def test_role_boundaries(self) -> None:
        grants = POLICY["grants"]
        self.assertEqual(grants["admin"], ["Admin"])
        self.assertEqual(grants["manage"], ["Maintainer"])
        for route, group in POLICY["routes"].items():
            if "/admin/" in route:
                self.assertEqual(group, "admin")
            elif route == "POST /api/credentials":
                self.assertEqual(group, "personal")
            elif route.startswith("GET "):
                self.assertEqual(group, "read")
            else:
                self.assertTrue(set(grants[group]) <= {"Maintainer", "Developer", "Agent"})
        self.assertEqual(POLICY["actions"]["force"], "manage")
        self.assertEqual(POLICY["actions"]["claim.recover"], "manage")
        self.assertNotIn("Agent", grants["review"])
        self.assertNotIn("Agent", grants["personal"])

    def test_example_memberships(self) -> None:
        for case in POLICY["examples"]:
            for action, route in (("visible", "GET /api/projects"),
                                  ("start", "POST /api/{slug}/start")):
                with self.subTest(actor=case["actor"], action=action):
                    roles = POLICY["grants"][POLICY["routes"][route]]
                    visible = {slug for slug, role in case["projects"].items() if role in roles}
                    self.assertEqual(visible, set(case[action]))
