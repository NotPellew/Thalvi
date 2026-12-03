#!/usr/bin/env bash
set -euo pipefail

scripts=$(cd "$(dirname "$0")" && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

cd "$scratch"
git init -q -b main
git config user.email test@thalvi.invalid
git config user.name test
git config commit.gpgsign false
git config tag.gpgsign false
git commit -qm first --allow-empty
first=$(git rev-parse HEAD)
git commit -qm second --allow-empty
second=$(git rev-parse HEAD)

main=refs/heads/main
stable=desktop-v0.1.4
export GITHUB_OUTPUT=$scratch/outputs GITHUB_RUN_NUMBER=219

check() {
  local scenario=$1 cargo=$2 ref=$3 input_tag=$4 expected=$5 prerelease=$6
  : >"$GITHUB_OUTPUT"
  if [[ -z $expected ]]; then
    if TAG="$input_tag" GITHUB_REF="$ref" "$scripts/release-version" "$cargo" >failure ||
      ! grep -q '^::error::' failure || [[ -s $GITHUB_OUTPUT ]]; then
      printf 'FAIL %s: expected a workflow error and no outputs\n' "$scenario" >&2
      exit 1
    fi
    return
  fi
  TAG="$input_tag" GITHUB_REF="$ref" "$scripts/release-version" "$cargo"
  if [[ $(<"$GITHUB_OUTPUT") != "$(printf 'version=%s\ntag=desktop-v%s\nprerelease=%s' "$expected" "$expected" "$prerelease")" ]]; then
    printf 'FAIL %s: expected %s, got [%s]\n' "$scenario" "$expected" "$(<"$GITHUB_OUTPUT")" >&2
    exit 1
  fi
}

git checkout -q --detach "$first"
check 'unreleased Cargo version' 0.1.4 "$main" '' 0.1.4-dev.219 true

git tag "$stable" "$second"
check 'pinned build from before the tag' 0.1.4 "$main" '' 0.1.4-dev.219 true
git tag -f "$stable" "$first" >/dev/null
check 'build from the tagged commit' 0.1.4 "$main" '' 0.1.4-dev.219 true
check 'stable tag push' 0.1.4 "refs/tags/$stable" "$stable" 0.1.4 false
check 'manual stable release' 0.1.4 "$main" "$stable" 0.1.4 false

git checkout -q --detach "$second"
check 'build from after the tag' 0.1.4 "$main" '' 0.1.5-dev.219 true
check 'staged Cargo bump' 0.1.5 "$main" '' 0.1.5-dev.219 true

check 'mismatched stable tag' 0.1.5 "$main" "$stable" '' ''
check 'malformed stable tag' 0.1.4 "$main" v0.1.4 '' ''
check 'prerelease tag' 0.1.4 "$main" desktop-v0.1.4-dev.219 '' ''
check 'malformed Cargo version' 0.1 "$main" '' '' ''
check 'build outside main' 0.1.4 refs/heads/other '' '' ''
