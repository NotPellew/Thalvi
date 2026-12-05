#!/usr/bin/env bash
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/changed"
gates="$(cd "$(dirname "$0")" && pwd)/gates"
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
# gates cds into its repo root from its own location, so the fixture carries both scripts.
mkdir -p .github/scripts
cp "$script" .github/scripts/changed
cp "$gates" .github/scripts/gates
git add -A
git commit -q -m base
status=0

check() {
  local want=$1 got
  shift
  git switch -q --detach main
  for file in "$@"; do
    mkdir -p "$(dirname "$file")"
    echo "$file" > "$file"
  done
  git add -A
  git commit -q --allow-empty -m change
  got=$("$script" HEAD~1 HEAD)
  if [[ $got != "$want" ]]; then
    printf 'FAIL %s: got %q, want %q\n' "$*" "$got" "$want" >&2
    status=1
  fi
}

git branch -q main
check 'desktop app' crates/thalvi-desktop/src/config.rs
check app crates/thalvi-app/src/update.rs
check 'app desktop-ui' crates/thalvi-app/ui/src/main.ts
check speech speech/asr/app.py speech/nemotron-asr.sh
check issues .github/scripts/issue-refs.test.sh
check issues .github/scripts/mutants-local.test.sh
check issues .github/scripts/mutants-isolated
check 'desktop app desktop-ui' crates/thalvi-desktop/src/a.rs crates/thalvi-app/src/b.rs crates/thalvi-app/ui/src/c.ts
check none README.md decisions/app.md .agents/skills/verify-thalvi/SKILL.md .github/pull_request_template.md
check speech speech/README.md
check 'app desktop-ui' README.md crates/thalvi-app/ui/src/a.ts
check all crates/thalvi-app/README.md
for file in Cargo.toml Cargo.lock rust-toolchain.toml .cargo/mutants.toml .node-version deny.toml \
  .github/workflows/ci.yml .github/scripts/changed crates/thalvi-app/tauri.conf.json crates/thalvi-asr/src/lib.rs \
  crates/thalvi-asr/README.md unknown.bin; do
  check all speech/asr/app.py "$file"
  check all README.md "$file"
done
check all

# plan WANT FILE...: commits FILEs on the base and wants the dry-run plan of
# `gates changed` (GATES_DRY_RUN=1) to be exactly the space-separated WANT PLAN rows.
plan() {
  local want=$1 got out
  shift
  git switch -q --detach main
  for file in "$@"; do
    mkdir -p "$(dirname "$file")"
    echo "$file" > "$file"
  done
  git add -A
  git commit -q --allow-empty -m change
  if ! out=$(GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
    printf 'FAIL plan %s: gates changed failed: %q\n' "$*" "$out" >&2
    status=1
    return
  fi
  got=$(grep '^PLAN ' <<<"$out" | paste -sd ' ' || true)
  if [[ $got != "$want" ]]; then
    printf 'FAIL plan %s: got %q, want %q\n' "$*" "$got" "$want" >&2
    status=1
  fi
}

case $(uname -s) in
  MINGW* | MSYS* | CYGWIN*)
    server_gate=desktop-windows
    fuzz_plan=''
    all_plan='PLAN gates desktop-windows PLAN gates package-windows'
    ;;
  Linux)
    server_gate=server
    fuzz_plan='PLAN gates fuzz-build'
    all_plan='PLAN gates server PLAN gates package-linux PLAN gates desktop-ui PLAN gates fuzz-build PLAN gates speech PLAN gates issue-sync PLAN gates release PLAN gates formal'
    ;;
  *)
    server_gate=server
    fuzz_plan=''
    all_plan=''
    ;;
esac

plan "PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $server_gate${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/config.rs
plan "PLAN TESTS='-p thalvi-app' gates $server_gate" crates/thalvi-app/src/update.rs
plan "PLAN TESTS='-p thalvi-app' gates $server_gate PLAN gates desktop-ui" crates/thalvi-app/ui/src/main.ts
plan 'PLAN gates speech' speech/asr/app.py
plan 'PLAN gates issue-sync' .github/scripts/issue-refs.test.sh
plan 'PLAN gates issue-sync' .github/scripts/mutants-local
if [[ -n $all_plan ]]; then
  plan "$all_plan" Cargo.toml
fi
plan '' README.md
plan "PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $server_gate PLAN gates speech${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/a.rs speech/asr/app.py

# A real (non-dry) dispatch over a change with no affected units runs no gate and passes.
git switch -q --detach main
echo note > README.md
git add -A
git commit -q --allow-empty -m change
if ! out=$(.github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL real dispatch over no affected units failed: %q\n' "$out" >&2
  status=1
elif [[ $out != *"Changed units: none"* || $out != *"PASSED (no gates affected)"* || $out == *PLAN* ]]; then
  printf 'FAIL real dispatch over no affected units: %q\n' "$out" >&2
  status=1
fi

# Too many arguments are a usage error.
if .github/scripts/gates changed HEAD~1 HEAD extra 2>/dev/null; then
  echo 'FAIL gates changed accepted too many arguments' >&2
  status=1
fi

git switch -q --detach main
if [[ $("$script" HEAD missing 2>/dev/null) != all ]]; then
  echo "FAIL an unreadable diff: want all" >&2
  status=1
fi

git clone -q --depth 1 "file://$repo" shallow
if [[ $(cd shallow && "$script" HEAD HEAD) != all ]]; then
  echo "FAIL a shallow clone: want all" >&2
  status=1
fi

exit "$status"
