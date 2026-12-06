"""Exercise publication and withdrawal with GitHub-shaped PR, CI and artifact data."""

import copy
import re
import runpy
import tempfile
import unittest
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
from zipfile import ZipFile

publisher = runpy.run_path(str(Path(__file__).with_name("test-builds.py")))
REPO = {"id": 71, "full_name": "NotPellew/Thalvi"}
FORK = {"id": 72, "full_name": "contributor/Thalvi"}
HEAD = "a" * 40
PR = 42


class Forge:
    repo = REPO["full_name"]
    release_id = 11

    def __init__(self, source=REPO):
        self.pull = {
            "number": PR, "state": "open", "labels": [{"name": "try"}],
            "base": {"ref": "main", "repo": REPO},
            "head": {"ref": "test", "sha": HEAD, "repo": source},
        }
        self.run = {
            "id": 23, "event": "pull_request", "workflow_id": 17,
            "status": "completed", "conclusion": "success", "head_sha": HEAD,
            "head_branch": "test", "head_repository": source, "run_number": 5,
            "pull_requests": [],
        }
        self.assets = {1: ("Thalvi-pr420-bbbbbbb.AppImage", b"unrelated")}
        self.asset_labels = {}
        self.bytes = b"package bytes"
        self.latest = None
        self.label_events = []
        self.approvals = []

    def approve(self, head):
        created_at = f"2026-12-06T12:00:{len(self.approvals):02}Z"
        self.label_events.append({"id": len(self.approvals) + 1, "event": "labeled",
                                  "label": {"name": "try"}, "created_at": created_at})
        self.approvals.append({"created_at": created_at,
                               "display_title": f"Try PR #{PR} at {head}",
                               "head_branch": self.pull["head"]["ref"],
                               "head_repository": self.pull["head"]["repo"]})
        self.pull["labels"] = [{"name": "try"}]

    def pr(self, number):
        assert number == PR
        return copy.deepcopy(self.pull)

    def release(self):
        return {"id": self.release_id} if self.latest is not None else None

    def api(self, route, *, method="GET", **_):
        if route == "actions/workflows/ci.yml":
            return {"id": self.run["workflow_id"]}
        if route.startswith("actions/workflows/ci.yml/runs?"):
            return {"workflow_runs": [self.run]}
        if route.startswith("actions/workflows/test-builds.yml/runs?"):
            since = parse_qs(urlsplit(route).query)["created"][0].removeprefix(">=")
            return [{"workflow_runs": [run for run in self.approvals if run["created_at"] >= since]}]
        if route == f"issues/{PR}/events?per_page=100":
            return [self.label_events]
        if route.startswith("pulls?"):
            return [self.pr(PR)]
        if route == f"actions/runs/{self.run['id']}":
            return self.run
        if route == f"actions/runs/{self.run['id']}/artifacts?per_page=100":
            return [{"artifacts": [
                {"id": 101, "name": "desktop-linux", "expired": False},
                {"id": 102, "name": "desktop-windows", "expired": False},
            ]}]
        if route == f"releases/{self.release_id}/assets?per_page=100":
            return [[{"id": asset_id, "name": name} for asset_id, (name, _) in self.assets.items()]]
        if method == "DELETE":
            if route == f"issues/{PR}/labels/try":
                self.pull["labels"] = []
                return []
            if re.fullmatch(r"releases/assets/[0-9]+", route):
                del self.assets[int(route.split("/")[-1])]
                return None
        raise AssertionError(f"Unexpected request: {method} {route}")

    def release_command(self, command, *args):
        if command == "create":
            self.latest = "--latest=false" in args and "--prerelease" in args
        elif command == "upload":
            for arg in args:
                if arg == "--clobber":
                    continue
                filename, label = arg.split("#")
                path = Path(filename)
                self.asset_labels[path.name] = label
                self.assets[max(self.assets, default=0) + 1] = (path.name, path.read_bytes())
        else:
            raise AssertionError(command)

    def download_artifact(self, artifact_id, path):
        suffix = {101: "_amd64.AppImage", 102: "_x64-setup.exe"}[artifact_id]
        with ZipFile(path, "w") as archive:
            archive.writestr(f"Thalvi_0.1.5-pr.{PR}.{self.run['run_number']}{suffix}", self.bytes)
            archive.writestr("marker.sh", self.bytes)

    def names(self):
        return {name for name, _ in self.assets.values()}


def request(forge, action=None):
    if action is None:
        return publisher["resolve"](forge, "workflow_run", {
            "repository": REPO, "workflow_run": copy.deepcopy(forge.run),
        })
    return publisher["resolve"](forge, "pull_request_target", {
        "action": action, "number": PR, "label": {"name": "try"},
        "pull_request": forge.pr(PR),
    })


def apply(forge, resolved):
    publisher["apply"](forge, resolved["action"], resolved["pr"],
                       resolved.get("head", ""), resolved.get("run", 0), resolved.get("approval", 0))


class TestBuilds(unittest.TestCase):
    def test_same_repository_publish_replace_and_withdraw(self):
        for withdrawal in ("closed", "unlabeled"):
            with self.subTest(withdrawal=withdrawal):
                forge = Forge()
                apply(forge, request(forge, "labeled"))
                self.assertTrue(forge.latest)
                self.assertIn("Thalvi-pr42-aaaaaaa.AppImage", forge.names())
                self.assertEqual(forge.pull["labels"], [{"name": "try"}])
                old = request(forge)
                forge.pull["head"]["sha"] = forge.run["head_sha"] = "b" * 40
                forge.run["run_number"] += 1
                apply(forge, old)
                self.assertNotIn("Thalvi-pr42-bbbbbbb.AppImage", forge.names())
                apply(forge, request(forge))
                self.assertEqual(forge.names(), {
                    "Thalvi-pr420-bbbbbbb.AppImage",
                    "Thalvi-pr42-bbbbbbb.AppImage", "Thalvi-pr42-bbbbbbb-setup.exe",
                })
                if withdrawal == "closed":
                    forge.pull["state"] = "closed"
                else:
                    forge.pull["labels"] = []
                apply(forge, request(forge, withdrawal))
                self.assertEqual(forge.names(), {"Thalvi-pr420-bbbbbbb.AppImage"})

    def test_fork_needs_an_approval_at_its_head_and_publishes_only_bytes(self):
        forge = Forge(FORK)
        with tempfile.TemporaryDirectory() as directory:
            marker = Path(directory) / "executed"
            forge.bytes = f"#!/bin/sh\ntouch '{marker}'\nexit 93\n".encode()
            self.assertEqual(request(forge), {})
            self.assertEqual(forge.names(), {"Thalvi-pr420-bbbbbbb.AppImage"})
            forge.approve(HEAD)
            queued = request(forge)
            forge.approve("b" * 40)
            apply(forge, queued)
            self.assertEqual(forge.names(), {"Thalvi-pr420-bbbbbbb.AppImage"})
            self.assertEqual(forge.pull["labels"], [{"name": "try"}])
            forge.approve(HEAD)
            forge.approve("b" * 40)
            forge.label_events[-2]["created_at"] = forge.label_events[-1]["created_at"]
            forge.approvals[-2]["created_at"] = forge.approvals[-1]["created_at"]
            pending_run = forge.approvals.pop()
            self.assertEqual(request(forge), {})
            forge.approvals.append(pending_run)
            forge.approve(HEAD)
            apply(forge, request(forge))
            self.assertFalse(marker.exists())
            self.assertIn(("Thalvi-pr42-aaaaaaa.AppImage", forge.bytes), forge.assets.values())
        self.assertEqual(forge.pull["labels"], [])
        forge.pull["head"]["sha"] = forge.run["head_sha"] = "b" * 40
        forge.pull["labels"] = [{"name": "try"}]
        self.assertEqual(request(forge), {})
        self.assertNotIn("Thalvi-pr42-bbbbbbb.AppImage", forge.names())
        forge.approve(forge.pull["head"]["sha"])
        apply(forge, request(forge, "labeled"))
        self.assertIn("Thalvi-pr42-bbbbbbb.AppImage", forge.names())
        self.assertEqual(forge.asset_labels["Thalvi-pr42-bbbbbbb.AppImage"],
                         "Thalvi-pr42-bbbbbbb.AppImage at " + "b" * 40)
        self.assertEqual(forge.pull["labels"], [])


if __name__ == "__main__":
    unittest.main()
