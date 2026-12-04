#!/usr/bin/env bash
set -euo pipefail

workflow=$(dirname "$0")/../workflows/release.yml
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
awk '
  /^      - id: commit$/ { step = 1 }
  step && /^        run: \|$/ { script = 1; next }
  script && /^          / { print substr($0, 11); next }
  script && /^$/ { print; next }
  script { exit }
' "$workflow" > "$scratch/gate"

gh() {
  local paginate=false
  [[ $1 == api ]] || return 2
  shift
  if [[ $1 == --paginate ]]; then
    paginate=true
    shift
  fi
  [[ $2 == --jq ]] || return 2
  case $1 in
    */workflows/heavy.yml/runs\?*)
      jq -r "$3" <<< '{"workflow_runs":[{"id":123}]}'
      if $paginate; then jq -r "$3" <<< '{"workflow_runs":[{"id":456}]}'; fi
      ;;
    */runs/123/jobs*)
      jq -r "$3" <<< '{"jobs":[{"name":"verified","conclusion":"skipped"}]}'
      ;;
    */runs/456/jobs*)
      jq -r "$3" <<< '{"jobs":[{"name":"tests","conclusion":"success"}]}'
      if $paginate; then
        jq -r "$3" <<< "{\"jobs\":[{\"name\":\"verified\",\"conclusion\":\"$VERIFIED_CONCLUSION\"}]}"
      fi
      ;;
    *) return 2 ;;
  esac
}
export -f gh

cd "$scratch"
git init -q
git -c user.name=Test -c user.email=test@example.com -c commit.gpgsign=false commit --allow-empty -qm Test
git update-ref refs/remotes/origin/main HEAD
export GITHUB_REPOSITORY=example/thalvi GITHUB_OUTPUT=$scratch/output PRERELEASE=false

VERIFIED_CONCLUSION=success bash -eo pipefail gate
[[ $(< "$GITHUB_OUTPUT") == "sha=$(git rev-parse HEAD)" ]]
if result=$(VERIFIED_CONCLUSION=skipped bash -eo pipefail gate 2>&1) ||
  [[ $result != *'has no green full heavy run on main'* ]]; then
  echo "Expected the release gate to reject a run without a green verified job: $result" >&2
  exit 1
fi
