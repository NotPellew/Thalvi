#!/usr/bin/env python3
"""Publish or withdraw desktop test builds from the trusted main workflow."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlencode
from zipfile import ZipFile

TAG = "desktop-test-builds"
LABEL = "try"
PACKAGES = {"desktop-linux": ("_amd64.AppImage", ".AppImage"),
            "desktop-windows": ("_x64-setup.exe", "-setup.exe")}


class GitHub:
    def __init__(self, repo):
        self.repo = repo

    def api(self, route, *, method="GET", paginate=False, missing_ok=False):
        command = ["gh", "api", "--method", method, f"repos/{self.repo}/{route}"]
        if paginate:
            command.extend(["--paginate", "--slurp"])
        result = subprocess.run(command, capture_output=True, check=False)
        if result.returncode:
            if missing_ok and b"(HTTP 404)" in result.stderr:
                return None
            raise RuntimeError(result.stderr.decode(errors="replace").strip())
        return json.loads(result.stdout) if result.stdout else None

    def pr(self, number):
        return self.api(f"pulls/{number}")

    def release(self):
        release = self.api(f"releases/tags/{TAG}", missing_ok=True)
        if release and (not release["prerelease"] or release["draft"]):
            raise RuntimeError(f"{TAG} must be a public prerelease.")
        return release

    def release_command(self, command, *args):
        subprocess.run(["gh", "release", command, TAG, "--repo", self.repo, *args],
                       check=True)

    def download_artifact(self, artifact_id, path):
        with path.open("wb") as stream:
            subprocess.run(
                ["gh", "api", f"repos/{self.repo}/actions/artifacts/{artifact_id}/zip"],
                stdout=stream, check=True,
            )


def open_head(pr, head):
    return (pr["state"] == "open" and pr["base"]["ref"] == "main"
            and pr["head"]["repo"] is not None and pr["head"]["sha"] == head)


def labeled(pr):
    return any(label["name"] == LABEL for label in pr["labels"])


def fork(pr):
    return pr["head"]["repo"]["id"] != pr["base"]["repo"]["id"]


def run_matches(run, pr):
    return (run["event"] == "pull_request" and run["head_sha"] == pr["head"]["sha"]
            and run["head_branch"] == pr["head"]["ref"]
            and pr["head"]["repo"] is not None
            and (run.get("head_repository") or {}).get("id") == pr["head"]["repo"]["id"])


def artifacts(github, run_id):
    pages = github.api(f"actions/runs/{run_id}/artifacts?per_page=100", paginate=True)
    found = {}
    for page in pages:
        for artifact in page["artifacts"]:
            name = artifact["name"]
            if name in PACKAGES and not artifact["expired"]:
                if name in found:
                    raise RuntimeError(f"Run {run_id} has multiple artifacts named {name}.")
                found[name] = artifact["id"]
    return found if found.keys() == PACKAGES.keys() else {}


def eligible_run(github, pr, wait):
    head = pr["head"]["sha"]
    deadline = time.monotonic() + 50 * 60 if wait else time.monotonic()
    while open_head(pr, head) and labeled(pr):
        page = github.api(f"actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}")
        matching = [run for run in page["workflow_runs"] if run_matches(run, pr)]
        if matching:
            run = max(matching, key=lambda run: run["run_number"])
            if run["status"] == "completed":
                return run["id"] if run["conclusion"] == "success" and artifacts(github, run["id"]) else None
        if time.monotonic() >= deadline:
            return None
        time.sleep(20)
        pr = github.pr(pr["number"])
    return None


def resolve(github, event_name, event):
    action = event.get("action")
    if event_name == "pull_request_target":
        if action == "closed" or (action == "unlabeled" and event["label"]["name"] == LABEL):
            return {"pr": event["number"], "action": action}
        if action != "labeled" or event["label"]["name"] != LABEL:
            return {}
        requested = event["pull_request"]
        pr = github.pr(requested["number"])
        head = requested["head"]["sha"]
        if not open_head(pr, head) or not labeled(pr):
            return {}
        # A fork approval belongs to the head from this label event.
        is_fork = fork(pr)
        run_id = eligible_run(github, pr, wait=is_fork)
        return {"pr": pr["number"], "head": head, "run": run_id,
                "action": "fork" if is_fork else "publish"} if run_id else {}

    run = event["workflow_run"]
    workflow = github.api("actions/workflows/ci.yml")
    repo_id = event["repository"]["id"]
    if (run["workflow_id"] != workflow["id"] or run["event"] != "pull_request"
            or run["conclusion"] != "success"
            or (run.get("head_repository") or {}).get("id") != repo_id):
        return {}
    owner = github.repo.split("/")[0]
    # The run's pull_requests field can be empty, even when it came from a PR.
    filters = urlencode({"head": f"{owner}:{run['head_branch']}", "base": "main", "state": "open"})
    candidates = [pr for pr in github.api(f"pulls?{filters}")
                  if run_matches(run, pr) and labeled(pr)]
    if len(candidates) != 1 or not artifacts(github, run["id"]):
        return {}
    return {"pr": candidates[0]["number"], "head": run["head_sha"],
            "run": run["id"], "action": "publish"}


def stage_package(archive, target, suffix, pr, run_number):
    name = re.compile(rf"Thalvi_[0-9]+\.[0-9]+\.[0-9]+-pr\.{pr}\.{run_number}{re.escape(suffix)}")
    with ZipFile(archive) as source:
        entries = [item for item in source.infolist() if name.fullmatch(item.filename)]
        if len(entries) != 1 or not 0 < entries[0].file_size < 2 * 1024**3:
            raise RuntimeError(f"Expected one {suffix} for PR #{pr}, run {run_number}.")
        with source.open(entries[0]) as package, target.open("wb") as output:
            shutil.copyfileobj(package, output)


def remove_assets(github, release, pr, keep=()):
    if not release:
        return
    names = re.compile(rf"Thalvi-pr{pr}-[0-9a-f]{{7}}(?:\.AppImage|-setup\.exe)")
    pages = github.api(f"releases/{release['id']}/assets?per_page=100", paginate=True)
    for page in pages:
        for asset in page:
            if names.fullmatch(asset["name"]) and asset["name"] not in keep:
                github.api(f"releases/assets/{asset['id']}", method="DELETE", missing_ok=True)


def publish(github, pr, head, run_id, *, consume):
    current = github.pr(pr)
    if not open_head(current, head) or not labeled(current) or fork(current) != consume:
        return
    run = github.api(f"actions/runs/{run_id}")
    workflow = github.api("actions/workflows/ci.yml")
    if (run["workflow_id"] != workflow["id"] or run["conclusion"] != "success"
            or not run_matches(run, current)):
        return
    package_ids = artifacts(github, run_id)
    if not package_ids:
        return
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        outputs = []
        for package, (source_suffix, output_suffix) in PACKAGES.items():
            output = root / f"Thalvi-pr{pr}-{head[:7]}{output_suffix}"
            archive = root / "artifact.zip"
            github.download_artifact(package_ids[package], archive)
            stage_package(archive, output, source_suffix, pr, run["run_number"])
            archive.unlink()
            outputs.append(output)

        # Staging can take minutes. Re-read the PR before any write.
        current = github.pr(pr)
        if not open_head(current, head) or not labeled(current):
            return
        release = github.release()
        if release is None:
            try:
                github.release_command(
                    "create", "--target", "main", "--prerelease", "--latest=false",
                    "--title", "Desktop test builds",
                    "--notes", "Unsigned test builds requested from open pull requests.",
                )
            except subprocess.CalledProcessError:
                # The per-PR lock allows another PR to create the release first.
                if github.release() is None:
                    raise
            release = github.release()
            if release is None:
                raise RuntimeError(f"GitHub did not return the {TAG} release after creation.")

        try:
            github.release_command("upload", *(str(path) for path in outputs), "--clobber")
        except subprocess.CalledProcessError:
            remove_assets(github, release, pr)
            raise
        current = github.pr(pr)
        if not open_head(current, head) or not labeled(current):
            remove_assets(github, release, pr)
            return
        remove_assets(github, release, pr, keep={path.name for path in outputs})
        if consume:
            github.api(f"issues/{pr}/labels/{LABEL}", method="DELETE", missing_ok=True)
            if not open_head(github.pr(pr), head):
                remove_assets(github, release, pr)
                return
        print(f"Published test builds for PR #{pr} at {head[:7]}.")


def apply(github, action, pr, head, run_id):
    if action in {"closed", "unlabeled"}:
        current = github.pr(pr)
        if current["state"] == "closed" or (action == "unlabeled" and not labeled(current)):
            remove_assets(github, github.release(), pr)
    elif action in {"publish", "fork"} and re.fullmatch(r"[0-9a-f]{40}", head):
        publish(github, pr, head, run_id, consume=action == "fork")
    else:
        raise ValueError(f"Invalid operation: {action}")


def main():
    github = GitHub(os.environ["GITHUB_REPOSITORY"])
    if sys.argv[1:] == ["resolve"]:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
        result = resolve(github, os.environ["GITHUB_EVENT_NAME"], event)
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            for key, value in result.items():
                print(f"{key}={value}", file=output)
    elif sys.argv[1:] == ["apply"]:
        apply(github, os.environ["ACTION"], int(os.environ["PR"]),
              os.environ["HEAD"], int(os.environ["BUILD_RUN"] or 0))
    else:
        raise SystemExit("usage: test-builds.py resolve|apply")


if __name__ == "__main__":
    main()
