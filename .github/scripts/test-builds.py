#!/usr/bin/env python3
"""Publish or withdraw desktop test builds from the trusted main workflow."""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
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
        if method == "DELETE":
            return True
        return json.loads(result.stdout)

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


def ready_run(github, pr):
    head = pr["head"]["sha"]
    page = github.api(f"actions/workflows/ci.yml/runs?event=pull_request&head_sha={head}&status=success")
    matching = [run for run in page["workflow_runs"] if run_matches(run, pr)]
    if not matching:
        return None
    run = max(matching, key=lambda run: run["run_number"])
    return run["id"] if artifacts(github, run["id"]) else None


def fork_approval(github, pr):
    number = pr["number"]
    events = github.api(f"issues/{number}/events?per_page=100", paginate=True)
    labels = [event for page in events for event in page
              if event["event"] in {"labeled", "unlabeled"} and event["label"]["name"] == LABEL]
    request = max(labels, key=lambda event: event["id"], default=None)
    if not request or request["event"] != "labeled":
        return None
    same_second = [event for event in labels if event["event"] == "labeled"
                   and event["created_at"] == request["created_at"]]
    if len(same_second) != 1:
        return None
    # Only the trusted label workflow can record a PR's exact approved head in its run title.
    prefix = f"Try PR #{number} at "
    filters = urlencode({"event": "pull_request_target", "per_page": 100,
                         "created": f">={request['created_at']}"})
    pages = github.api(f"actions/workflows/test-builds.yml/runs?{filters}", paginate=True)
    titles = {run["display_title"] for page in pages for run in page["workflow_runs"]
              if run["display_title"].startswith(prefix)
              and run["head_branch"] == pr["head"]["ref"]
              and (run.get("head_repository") or {}).get("id") == pr["head"]["repo"]["id"]}
    if titles == {f"{prefix}{pr['head']['sha']}"}:
        return request["id"]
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
        approval = fork_approval(github, pr) if is_fork else None
        if is_fork and approval is None:
            return {}
        run_id = ready_run(github, pr)
        return {"pr": pr["number"], "head": head, "run": run_id,
                "action": "publish", "approval": approval or 0} if run_id else {}

    run = event["workflow_run"]
    workflow = github.api("actions/workflows/ci.yml")
    source = run.get("head_repository")
    if (run["workflow_id"] != workflow["id"] or run["event"] != "pull_request"
            or run["conclusion"] != "success" or not source):
        return {}
    owner = source["full_name"].split("/")[0]
    # The run's pull_requests field can be empty, even when it came from a PR.
    filters = urlencode({"head": f"{owner}:{run['head_branch']}", "base": "main", "state": "open"})
    candidates = [pr for pr in github.api(f"pulls?{filters}")
                  if run_matches(run, pr) and labeled(pr)]
    if len(candidates) != 1:
        return {}
    pr = candidates[0]
    is_fork = fork(pr)
    approval = fork_approval(github, pr) if is_fork else None
    if (is_fork and approval is None) or not artifacts(github, run["id"]):
        return {}
    return {"pr": pr["number"], "head": run["head_sha"], "run": run["id"],
            "action": "publish", "approval": approval or 0}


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


def may_publish(github, pr, head, approval):
    if not open_head(pr, head) or not labeled(pr):
        return False
    if fork(pr):
        return approval > 0 and fork_approval(github, pr) == approval
    return approval == 0


def publish(github, pr, head, run_id, approval):
    current = github.pr(pr)
    if not may_publish(github, current, head, approval):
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
        if not may_publish(github, github.pr(pr), head, approval):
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
            labeled_files = [f"{path}#{path.name} at {head}" for path in outputs]
            github.release_command("upload", *labeled_files, "--clobber")
        except subprocess.CalledProcessError:
            remove_assets(github, release, pr)
            raise
        if not may_publish(github, github.pr(pr), head, approval):
            remove_assets(github, release, pr)
            return
        remove_assets(github, release, pr, keep={path.name for path in outputs})
        if approval:
            if not may_publish(github, github.pr(pr), head, approval):
                remove_assets(github, release, pr)
                return
            removed = github.api(f"issues/{pr}/labels/{LABEL}", method="DELETE", missing_ok=True)
            if removed is None or not open_head(github.pr(pr), head):
                remove_assets(github, release, pr)
                return
        print(f"Published test builds for PR #{pr} at {head[:7]}.")


def apply(github, action, pr, head, run_id, approval):
    if action in {"closed", "unlabeled"}:
        current = github.pr(pr)
        if current["state"] == "closed" or (action == "unlabeled" and not labeled(current)):
            remove_assets(github, github.release(), pr)
    elif action == "publish" and re.fullmatch(r"[0-9a-f]{40}", head):
        publish(github, pr, head, run_id, approval)
    else:
        raise ValueError(f"Invalid operation: {action}")


def main():
    github = GitHub(os.environ["GITHUB_REPOSITORY"])
    if sys.argv[1:] == ["resolve"]:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
        result = resolve(github, os.environ["GITHUB_EVENT_NAME"], event)
        with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
            for key, value in result.items():
                print(f"{key}={value}", file=output)
    elif sys.argv[1:] == ["apply"]:
        apply(github, os.environ["ACTION"], int(os.environ["PR"]),
              os.environ["HEAD"], int(os.environ["BUILD_RUN"] or 0), int(os.environ["APPROVAL"] or 0))
    else:
        raise SystemExit("usage: test-builds.py resolve|apply")


if __name__ == "__main__":
    main()
