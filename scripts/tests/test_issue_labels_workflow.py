#!/usr/bin/env python3
"""Regression checks for issue labels and paginated issue queries."""

import json
import re
import shutil
import subprocess
import unittest
from pathlib import Path

import yaml


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/issue-labels.yml"

JOB_RE = re.compile(r"^  (?P<name>[a-z0-9-]+):$", re.MULTILINE)
TIMEOUT_RE = re.compile(r"^    timeout-minutes: (?P<minutes>\d+)$", re.MULTILINE)


def job_timeouts(workflow: str) -> dict[str, int]:
    """Map each top-level job name to its declared `timeout-minutes`.

    Counting raw occurrences of a timeout value cannot tell which job carries it, so a job that
    silently loses its cap still matches as long as some other job happens to use the same number.
    """
    jobs = list(JOB_RE.finditer(workflow))
    timeouts: dict[str, int] = {}
    for index, job in enumerate(jobs):
        end = jobs[index + 1].start() if index + 1 < len(jobs) else len(workflow)
        found = TIMEOUT_RE.search(workflow, job.end(), end)
        if found:
            timeouts[job.group("name")] = int(found.group("minutes"))
    return timeouts


class IssueLabelsWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.workflow = WORKFLOW.read_text(encoding="utf-8")

    def test_events_of_different_kinds_never_cancel_each_other(self) -> None:
        # The event name is part of the group key on purpose: `area` only runs on the `issues`
        # event, so an `issue_comment` run sharing a group would cancel it and drop the `area/*`
        # labels for good — the backfill cannot repair that, since it only visits issues carrying
        # no labels at all and the comment run has already added one.
        self.assertIn(
            "group: ${{ github.workflow }}-${{ github.event_name }}-"
            "${{ github.event.issue.number || 'backfill' }}",
            self.workflow,
        )
        # The backfill walks the whole unlabeled backlog and nothing retriggers a half-finished
        # one, so it is the single path that must survive a newer run.
        self.assertIn(
            "cancel-in-progress: ${{ github.event_name != 'workflow_dispatch' }}",
            self.workflow,
        )

    def test_response_state_uses_environment_and_propagates_failures(self) -> None:
        for binding in (
            "ISSUE_NUMBER: ${{ github.event.issue.number }}",
            "EVENT_NAME: ${{ github.event_name }}",
            "COMMENT_ASSOC: ${{ github.event.comment.author_association }}",
        ):
            self.assertIn(binding, self.workflow)
        self.assertNotIn('ISSUE="${{ github.event.issue.number }}"', self.workflow)
        self.assertNotIn("2>/dev/null || true", self.workflow)
        self.assertIn("labels_json=$(gh issue view", self.workflow)

    def test_reopened_issues_clear_stale_response_state(self) -> None:
        self.assertIn("github.event.action == 'reopened'", self.workflow)
        self.assertIn('if [ "$EVENT_NAME" = "issues" ]', self.workflow)

    def test_backfill_paginates_every_open_issue(self) -> None:
        self.assertIn("gh api --paginate --slurp", self.workflow)
        self.assertIn("select(.pull_request == null)", self.workflow)
        self.assertNotIn("--limit 1000", self.workflow)

    def test_jobs_have_proportional_timeouts(self) -> None:
        # Every job is capped, and the caps match the work: the single-issue label paths finish in
        # seconds, while the backfill walks the whole open backlog one API page at a time.
        self.assertEqual(
            job_timeouts(self.workflow),
            {"test-labeler": 5, "area": 5, "response-state": 5, "backfill": 15},
        )


class IssuePaginationTests(unittest.TestCase):
    JOBS = {"issue-inactive.yml": "check", "issue-labels.yml": "backfill"}

    def run_job(self, name: str, pages: list, api_status: int = 0) -> subprocess.CompletedProcess:
        workflow = yaml.safe_load((WORKFLOW.parent / name).read_text(encoding="utf-8"))
        steps = workflow["jobs"][self.JOBS[name]]["steps"]
        (script,) = (step["run"] for step in steps if "run" in step)
        # Run the real filters and loops offline. gh rejects --slurp combined with --jq.
        stub = r"""
        REPO=owner/repo
        # Native jq.exe defaults to CRLF, unlike jq on the Ubuntu runner.
        case "$OSTYPE" in
          msys*|cygwin*) jq() { command jq -b "$@"; } ;;
        esac
        gh() {
          case "$1 $2" in
            "api --paginate")
              [[ $# == 4 && $3 == --slurp && $4 == "repos/$REPO/issues?"* ]] || {
                echo "unexpected gh api arguments: $*" >&2
                return 2
              }
              cat
              return "$api_status" ;;
            "issue comment"|"issue edit") printf 'gh %s %s %s\n' "$2" "$3" "$7" ;;
            *) return 2 ;;
          esac
        }
        """
        return subprocess.run(
            [shutil.which("bash") or "bash", "-c", f"api_status={api_status}\n{stub}\n{script}"],
            cwd=ROOT,
            input=json.dumps(pages),
            capture_output=True,
            encoding="utf-8",
            timeout=20,
        )

    def test_reminders_only_target_stale_assigned_issues_across_pages(self) -> None:
        old = {"number": 1, "assignees": [{"login": "alice"}], "updated_at": "2001-01-01T00:00:00Z"}
        pages = [
            [old, dict(old, number=2, pull_request={})],
            [dict(old, number=3, assignees=[]), dict(old, number=4, updated_at="2099-01-01T00:00:00Z")],
            [dict(old, number=5, assignees=[{"login": "bob"}])],
        ]
        result = self.run_job("issue-inactive.yml", pages)
        self.assertEqual(result.returncode, 0, result.stderr)
        comments = re.findall(r"gh comment (\d+) .*?@(\w+)", result.stdout)
        self.assertEqual(comments, [("1", "alice"), ("5", "bob")])

    def test_backfill_only_labels_unlabeled_issues_across_pages(self) -> None:
        first = {"number": 1, "title": "docs: example", "body": "a\nb", "labels": []}
        pages = [
            [first, dict(first, number=2, pull_request={})],
            [
                dict(first, number=3, labels=[{"name": "bug"}]),
                dict(first, number=4, title="feat: example", body=None),
            ],
        ]
        result = self.run_job("issue-labels.yml", pages)
        self.assertEqual(result.returncode, 0, result.stderr)
        edits = re.findall(r"gh edit (\d+) (\S+)", result.stdout)
        self.assertEqual(edits, [("1", "area/docs"), ("4", "enhancement")])

    def test_empty_pages_and_api_failures(self) -> None:
        for name in self.JOBS:
            for status in (0, 42):
                with self.subTest(workflow=name, status=status):
                    result = self.run_job(name, [[]], api_status=status)
                    self.assertEqual(result.returncode, status, result.stderr)
                    self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
