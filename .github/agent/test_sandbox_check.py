import os
from pathlib import Path
import signal
import subprocess
import tempfile
import time
import unittest

SCRIPT = Path(__file__).with_name("sandbox-check.sh")


class SandboxCheckTest(unittest.TestCase):
    """Runs the real script with a stand-in for cargo."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        self.tools = self.folder / "bin"
        self.tools.mkdir()
        self.tool("cc", "exit 0")
        self.addCleanup(self.stop)

    def tool(self, name, body):
        path = self.tools / name
        path.write_text(f"#!/bin/bash\n{body}\n")
        path.chmod(0o755)

    def pid(self):
        return int((self.folder / "state/pid").read_text())

    def stop(self):
        try:
            os.killpg(self.pid(), signal.SIGKILL)
        except (OSError, ValueError):
            pass

    def run_script(self, *arguments, path=None, **environment):
        return subprocess.run(
            ["/bin/bash", str(SCRIPT), *arguments],
            env={
                "PATH": path or f"{self.tools}:/usr/bin:/bin",
                "HOME": str(self.folder),
                "CHECK_STATE_DIR": str(self.folder / "state"),
                "CHECK_WAIT_SECONDS": "10",
                **environment,
            },
            capture_output=True,
            text=True,
            timeout=15,
        )

    def test_clippy_runs_the_ci_command_in_the_workspace(self):
        self.tool("cargo", 'echo "$PWD $*" >"$HOME/call"')
        started = self.run_script("start", "clippy")
        self.assertIn("STARTED", started.stdout)
        result = self.run_script("wait")
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("PASSED", result.stdout)
        workspace = SCRIPT.resolve().parents[2] / "rust"
        self.assertEqual(
            (self.folder / "call").read_text().strip(),
            f"{workspace} clippy --workspace --all-targets --locked -- -D warnings",
        )

    def test_a_failure_shows_the_errors_and_stays_short(self):
        self.tool(
            "cargo",
            "seq 1 5000; echo 'error[E0382]: use of moved value'; seq 1 5000; exit 101",
        )
        self.run_script("start", "test", "-p", "infinidysk-stream")
        result = self.run_script("wait")
        self.assertEqual(result.returncode, 1)
        self.assertIn("FAILED (exit 101)", result.stdout)
        self.assertIn("E0382", result.stdout)
        self.assertLess(len(result.stdout.splitlines()), 140)

    def test_a_long_check_reports_running_then_its_result(self):
        self.tool("cargo", 'while [ ! -f "$HOME/go" ]; do sleep 0.1; done')
        self.run_script("start", "clippy")
        waiting = self.run_script("wait", CHECK_WAIT_SECONDS="0")
        self.assertEqual(waiting.returncode, 3)
        self.assertIn("RUNNING", waiting.stdout)
        (self.folder / "go").touch()
        self.assertEqual(self.run_script("wait").returncode, 0)

    def test_a_new_check_replaces_the_running_one(self):
        self.tool("cargo", 'echo $$ >"$HOME/cargo-pid"; exec sleep 60')
        self.run_script("start", "clippy")
        self.assertEqual(self.run_script("wait", CHECK_WAIT_SECONDS="1").returncode, 3)
        first = int((self.folder / "cargo-pid").read_text())
        self.tool("cargo", "exit 0")
        self.run_script("start", "clippy")
        self.assertEqual(self.run_script("wait").returncode, 0)
        for _ in range(50):
            try:
                os.kill(first, 0)
            except ProcessLookupError:
                return
            time.sleep(0.1)
        self.fail("the first check is still running")

    def test_a_killed_check_is_lost_and_not_passed(self):
        self.tool("cargo", "exec sleep 60")
        self.run_script("start", "clippy")
        os.killpg(self.pid(), signal.SIGKILL)
        result = self.run_script("wait")
        self.assertEqual(result.returncode, 4)
        self.assertIn("LOST", result.stdout)

    def test_a_hung_check_ends_at_the_limit(self):
        self.tool("cargo", "exec sleep 60")
        self.run_script("start", "clippy", CHECK_LIMIT_SECONDS="1")
        result = self.run_script("wait")
        self.assertEqual(result.returncode, 1)
        self.assertIn("exit 124", result.stdout)

    def test_missing_compiler_is_unavailable(self):
        self.tool("cargo", "exit 0")
        (self.tools / "cc").unlink()
        for name in ("bash", "dirname", "cat"):
            (self.tools / name).symlink_to(f"/bin/{name}")
        result = self.run_script("start", "clippy", path=str(self.tools))
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("UNAVAILABLE", result.stdout)

    def test_a_launcher_that_cannot_start_does_not_hang(self):
        self.tool("cargo", "exit 0")
        self.tool("setsid", "echo 'no setsid here' >&2; exit 127")
        result = self.run_script("start", "clippy", CHECK_START_SECONDS="1")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("UNAVAILABLE", result.stdout)
        self.assertIn("no setsid here", result.stdout)

    def test_tests_need_a_crate(self):
        self.tool("cargo", "exit 0")
        self.assertEqual(self.run_script("start", "test").returncode, 64)


if __name__ == "__main__":
    unittest.main()
