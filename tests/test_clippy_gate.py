import importlib.util
import json
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools" / "clippy-warning-gate.py"
SPEC = importlib.util.spec_from_file_location("clippy_warning_gate", SCRIPT)
GATE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GATE)


def diagnostic(target, code, message, file_name):
    return {
        "reason": "compiler-message",
        "target": {"name": target},
        "message": {
            "level": "warning",
            "code": {"code": code},
            "message": message,
            "spans": [{"is_primary": True, "file_name": file_name}],
        },
    }


class WarningCountsTests(unittest.TestCase):
    def test_counts_only_compiler_warnings_by_target_lint_file_and_message(self):
        events = [
            diagnostic("desktop", "clippy::needless_return", "needless return", "src/main.rs"),
            diagnostic("desktop", "clippy::needless_return", "needless return", "src/main.rs"),
            {
                "reason": "compiler-message",
                "target": {"name": "desktop"},
                "message": {"level": "help", "message": "suggestion", "spans": []},
            },
            {"reason": "build-finished", "success": True},
        ]

        self.assertEqual(
            GATE.warning_counts(json.dumps(event) for event in events),
            {
                "desktop | clippy::needless_return | src/main.rs | needless return": 2,
            },
        )

    def test_reports_only_warning_growth(self):
        baseline = {"existing | clippy::x | src/a.rs | old warning": 2}
        current = {
            "existing | clippy::x | src/a.rs | old warning": 1,
            "new | clippy::y | src/b.rs | new warning": 1,
        }

        self.assertEqual(
            GATE.new_warnings(baseline, current),
            {"new | clippy::y | src/b.rs | new warning": 1},
        )


if __name__ == "__main__":
    unittest.main()
