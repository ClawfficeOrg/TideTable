"""The golden tests must detect contract changes without freezing human prose."""
from __future__ import annotations

try:
    from . import hermetic
    from .parity.run import compare
except ImportError:
    import hermetic
    from parity.run import compare

import unittest


class ParityRules(unittest.TestCase):
    def test_json_keys_types_and_nesting_are_strict_but_order_is_free(self) -> None:
        case = {"argv": ["--local", "next", "todo.json", "--json"], "exit": 0,
                "stdout": '{"task":{"id":1},"resumed":true}'}
        compare(case, {"exit": 0, "stdout": '{"resumed": true, "task":{"id":1}}'})
        for changed in [
            '{"task":{"id":1}}',
            '{"task":{"id":1,"extra":null},"resumed":true}',
            '{"task":{"id":"1"},"resumed":true}',
            '{"task":{"id":1},"resumed":1}',
            '{"task":[{"id":1}],"resumed":true}',
            '{"task":{"id":1,"id":1},"resumed":true}',
        ]:
            with self.subTest(changed=changed), self.assertRaises(AssertionError):
                compare(case, {"exit": 0, "stdout": changed})

    def test_refusals_and_exit_codes_are_exact(self) -> None:
        case = {"argv": ["--local", "start", "todo.json", "1.0.1"], "exit": 1,
                "stdout": "Error: task 1.0.1 not found\n"}
        with self.assertRaises(AssertionError):
            compare(case, dict(case, exit=0))
        with self.assertRaises(AssertionError):
            compare(case, dict(case, stdout=case["stdout"].rstrip()))

    def test_human_prose_can_change_but_sections_width_and_task_ids_matter(self) -> None:
        case = {"argv": ["--local", "sidebar", "todo.json", "--width", "20"], "exit": 0,
                "stdout": "Current\nConcurrent\nUpcoming\nPhase 1.0\nOverall\n"}
        compare(case, dict(case, stdout=case["stdout"].replace("Current", "Current work")))
        for invalid in [case["stdout"] + "x" * 21, case["stdout"].replace("Phase 1.0", "")]:
            with self.assertRaises(AssertionError):
                compare(case, dict(case, stdout=invalid))
        case = {"argv": ["--local", "convert", "todo.json"], "exit": 0,
                "stdout": "# Project\n## Phase 1.0\n- [ ] **1.0.1** Work\n"}
        compare(case, dict(case, stdout=case["stdout"].replace("Work", "Reworded")))
        with self.assertRaises(AssertionError):
            compare(case, dict(case, stdout=case["stdout"].replace("1.0.1", "1.0.2")))
