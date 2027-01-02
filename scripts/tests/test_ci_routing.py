"""Exercise the actual CI router against local git histories."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[2]
JOBS = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"))["jobs"]
DIFF = next(step for step in JOBS["changes"]["steps"] if step.get("id") == "diff")


class CiRouting(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        self.git("init", "-q")
        self.base = self.commit("README.md")

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Test", "-c", "user.email=test@example.org",
             "-c", "commit.gpgsign=false", *args],
            cwd=self.repo, text=True,
        ).strip()

    def commit(self, path):
        file = self.repo / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text("fixture\n", encoding="utf-8")
        self.git("add", path)
        self.git("commit", "-qm", "test fixture")
        return self.git("rev-parse", "HEAD")

    def route(self, event="pull_request", base=None):
        output = self.repo / "outputs"
        output.write_text("", encoding="utf-8")
        env = dict(os.environ, EVENT_NAME=event, GITHUB_OUTPUT=output.name,
                   BASE_SHA=self.base if base is None else base, HEAD_SHA=self.git("rev-parse", "HEAD"))
        subprocess.run(
            [shutil.which("bash") or "bash", "-e"], input=DIFF["run"].encode(), cwd=self.repo, env=env,
            stdout=subprocess.DEVNULL, check=True,
        )
        return dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())

    def test_gate_observes_every_other_job(self):
        self.assertEqual(set(JOBS["ci-gate"]["needs"]), set(JOBS) - {"ci-gate"})

    def test_push_includes_earlier_commits(self):
        self.commit("crates/librefang-memory/src/lib.rs")
        self.commit("docs/guide.md")
        flags = self.route("push")
        self.assertEqual(flags["rust"], "true")
        self.assertEqual(flags["docs"], "true")
        self.assertIn("github.event.before", DIFF["env"]["BASE_SHA"])
        self.assertIn("github.sha", DIFF["env"]["HEAD_SHA"])

    def test_missing_push_base_and_merge_queue_run_every_lane(self):
        self.commit("docs/guide.md")
        for event, base in [("push", ""), ("push", "0" * 40), ("push", "1" * 40),
                            ("merge_group", self.base)]:
            with self.subTest(event=event, base=base):
                flags = self.route(event, base)
                for key in JOBS["changes"]["outputs"]:
                    self.assertEqual(flags[key], "" if key == "crates" else "true", key)

    def test_workspace_inputs_run_all_rust_tests_individually(self):
        for path in (".cargo/config.toml", ".config/nextest.toml", "rust-toolchain.toml", "Cargo.lock"):
            with self.subTest(path=path):
                head = self.commit(path)
                flags = self.route()
                self.base = head
                for key in ("rust", "full_run", "full_test"):
                    self.assertEqual(flags[key], "true", key)

    def test_unicode_filename_preserves_selective_crate(self):
        self.commit("crates/librefang-memory/examples/演示.rs")
        flags = self.route()
        self.assertEqual(flags["rust"], "true")
        self.assertEqual(flags["crates"].split(), ["librefang-memory"])
        self.assertEqual(flags["full_test"], "false")

    def test_workflow_and_installer_tests_route_independently(self):
        head = self.commit("scripts/tests/install_ps1_test.ps1")
        flags = self.route()
        self.assertEqual(flags["install"], "true")
        self.assertEqual(flags["ci"], "false")
        self.base = head
        self.commit("scripts/tests/test_ci_routing.py")
        flags = self.route()
        self.assertEqual(flags["ci"], "true")
        self.assertEqual(flags["full_test"], "false")


if __name__ == "__main__":
    unittest.main()
