#!/usr/bin/env python3
"""Harness lifecycle regressions; python3 tests/headless_harness.py (requires KWin)."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

HARNESS = Path(__file__).resolve().parents[1] / "tools/headless-gtk-test.sh"


class HeadlessHarness(unittest.TestCase):
    def run_harness(self, root, *args, **overrides):
        env = dict(os.environ, HEADLESS_BACKEND="kwin", TMPDIR=str(root), **overrides)
        env.pop("HEADLESS_INNER", None)
        return subprocess.run([str(HARNESS), *args], env=env, text=True,
                              capture_output=True, timeout=30)

    def test_compositor_start_failure_is_reported_and_sandbox_removed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            executable = root / "kwin_wayland"
            executable.write_text("#!/bin/sh\necho 'deliberate compositor failure' >&2\nexit 42\n")
            executable.chmod(0o755)
            result = self.run_harness(root, "--command", "true",
                                      PATH=f"{root}:{os.environ['PATH']}")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("deliberate compositor failure", result.stdout + result.stderr)
            self.assertEqual(list(root.glob("headless-gtk*")), [])

    def test_test_failure_keeps_exit_status_and_removes_private_runtime(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            marker = root / "runtime"
            code = (
                "import os,pathlib,sys;"
                "assert 'DISPLAY' not in os.environ;"
                "assert 'WAYLAND_SOCKET' not in os.environ;"
                "assert os.environ['GDK_BACKEND']=='wayland';"
                "pathlib.Path(sys.argv[1]).write_text(os.environ['XDG_RUNTIME_DIR']);"
                "print('private test output');sys.exit(7)"
            )
            result = self.run_harness(root, "--command", "python3", "-c", code, str(marker),
                                      DISPLAY=":999", WAYLAND_DISPLAY="not-the-test-compositor",
                                      WAYLAND_SOCKET="999")
            self.assertEqual(result.returncode, 7, result.stdout + result.stderr)
            self.assertIn("private test output", result.stdout)
            self.assertFalse(Path(marker.read_text()).exists())
            self.assertEqual(list(root.glob("headless-gtk*")), [])


if __name__ == "__main__":
    unittest.main()
