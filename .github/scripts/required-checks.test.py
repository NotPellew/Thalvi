#!/usr/bin/env python3
"""Each PR workflow ends in one `*-ok` job, the only check of it that branch protection
requires. It must wait for every other job of its workflow, so a job added later can't
merge while it fails."""

import json
import re
import subprocess
import unittest
from pathlib import Path

WORKFLOWS = Path(__file__).resolve().parents[1] / "workflows"
SCRIPTS = Path(__file__).resolve().parent
# Each workflow's -ok job and the jobs it does not wait for, with the reason.
OK_JOBS = {
    # A failed detection makes every job run everything, so it fails nothing itself.
    "ci.yml": ("ci-ok", {"changes"}),
    "commits.yml": ("commits-ok", set()),
}


def jobs(text: str) -> dict[str, str]:
    """Each top-level job id with its lines, from a workflow indented by two spaces."""
    parts = re.split(
        r"^  ([A-Za-z0-9_-]+):[ \t]*\n",
        text.split("\njobs:\n", 1)[1],
        flags=re.MULTILINE,
    )
    return dict(zip(parts[1::2], parts[2::2], strict=True))


class OkJobs(unittest.TestCase):
    def test_each_ok_job_runs_always_and_waits_for_every_other_job(self) -> None:
        for name, (ok, exempt) in OK_JOBS.items():
            with self.subTest(workflow=name):
                found = jobs((WORKFLOWS / name).read_text())
                needs = re.search(r"^    needs: \[([^\]]*)\]", found[ok], re.MULTILINE)
                self.assertIsNotNone(needs, f"{ok} needs a one-line needs list")
                self.assertEqual(
                    {job.strip() for job in needs.group(1).split(",")},
                    set(found) - {ok} - exempt,
                )
                self.assertIn("    if: ${{ always() }}\n", found[ok])


class MutantsModels(unittest.TestCase):
    """The mutants run the wake tests, which download pinned models when the cached copy is missing.
    An outage of their host then fails a shard without testing its mutants."""

    def test_each_job_that_runs_mutants_first_restores_the_desktop_jobs_models(self) -> None:
        step = r"uses: actions/cache%s@.*\n +with:\n +path: target/tmp/models\n +key: (.+)\n"
        setup = "uses: ./.github/actions/desktop-setup\n"
        self.assertIn(setup, jobs((WORKFLOWS / "ci.yml").read_text())["desktop-linux"])
        saved = re.search(step % "", (WORKFLOWS.parent / "actions/desktop-setup/action.yml").read_text())
        self.assertIsNotNone(saved, "the desktop jobs save no test models")
        tested = 0
        for workflow in sorted(WORKFLOWS.glob("*.yml")):
            for name, job in jobs(workflow.read_text()).items():
                run = re.search(r"^ +cargo mutants (?!--list)", job, re.MULTILINE)
                if run is None:
                    continue
                tested += 1
                with self.subTest(workflow=workflow.name, job=name):
                    restored = re.search(step % "/restore", job[: run.start()])
                    self.assertIsNotNone(restored, "no step restores target/tmp/models")
                    self.assertEqual(restored.group(1), saved.group(1))
        self.assertGreater(tested, 0, "no job runs cargo mutants")


class TryWorkflow(unittest.TestCase):
    """try.yml runs commands on code nobody reviewed, so it can only read."""

    def test_it_can_write_nothing_and_gets_no_secret(self) -> None:
        text = (WORKFLOWS / "try.yml").read_text()
        self.assertEqual(re.findall(r"permissions:.*\n(?:[ ]+.*\n)*", text), ["permissions:\n  contents: read\n"])
        self.assertEqual(re.findall(r"cache-mode: .*", text), ["cache-mode: read"])
        self.assertEqual(text.count("persist-credentials: false"), text.count("uses: actions/checkout@"))
        self.assertNotIn("secrets", text)


class MutantsShards(unittest.TestCase):
    """mutants-shards turns a planned mutant count into a capped shard count and matrix."""

    def test_count_becomes_a_capped_shard_matrix(self) -> None:
        # 3 mutants per shard, capped at 8 shards: past 24 mutants the per-shard target is
        # exceeded but the cap holds and the matrix still names every shard index.
        cases = {0: 0, 1: 1, 3: 1, 4: 2, 23: 8, 24: 8, 25: 8, 200: 8}
        for count, shards in cases.items():
            with self.subTest(count=count):
                done = subprocess.run(
                    ["bash", str(SCRIPTS / "mutants-shards"), str(count)],
                    check=True, capture_output=True, text=True,
                )
                fields = dict(line.split("=", 1) for line in done.stdout.splitlines())
                self.assertEqual(fields["mutants"], str(count))
                self.assertEqual(fields["shards"], str(shards))
                self.assertEqual(json.loads(fields["matrix"]), list(range(shards)))

    def test_packages_split_respects_the_shard_cap(self) -> None:
        cases = [
            (0, 0, 0, 0),
            (5, 0, 2, 0),
            (0, 4, 0, 2),
            (12, 8, 4, 3),
            (30, 30, 4, 4),
            (30, 1, 7, 1),
            (90, 10, 7, 1),
        ]
        for desktop, app, d_shards, a_shards in cases:
            with self.subTest(desktop=desktop, app=app):
                done = subprocess.run(
                    ["bash", str(SCRIPTS / "mutants-shards"), "--packages", str(desktop), str(app)],
                    check=True, capture_output=True, text=True,
                )
                fields = dict(line.split("=", 1) for line in done.stdout.splitlines())
                self.assertEqual(fields["mutants"], str(desktop + app))
                self.assertEqual(fields["shards"], str(d_shards + a_shards))
                entries = json.loads(fields["matrix"])
                self.assertEqual(len(entries), d_shards + a_shards)
                self.assertEqual([e["shard"] for e in entries if e["package"] == "thalvi-desktop"], list(range(d_shards)))
                self.assertEqual([e["shard"] for e in entries if e["package"] == "thalvi-app"], list(range(a_shards)))

    def test_rejects_a_non_count(self) -> None:
        for args in (["many"], ["--packages", "1", "many"]):
            with self.subTest(args=args):
                done = subprocess.run(
                    ["bash", str(SCRIPTS / "mutants-shards"), *args], capture_output=True, text=True,
                )
                self.assertEqual(done.returncode, 2)


if __name__ == "__main__":
    unittest.main()
