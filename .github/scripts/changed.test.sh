#!/usr/bin/env bash
set -euo pipefail

# The hooks-warning cases set or clear CI per invocation; an inherited CI (CI
# runners set CI=true) would silence the warning and fail them.
unset CI

script="$(cd "$(dirname "$0")" && pwd)/changed"
scripts=$(dirname "$script")
repo=$(mktemp -d)
fakebin=$(mktemp -d)
trap 'rm -rf "$repo" "$fakebin"' EXIT
# A fake cargo-xwin so the plan cases see the windows-lint row regardless of the
# host's install; the skipped case below pins PATH without it.
printf '#!/bin/sh\nexit 0\n' > "$fakebin/cargo-xwin"
chmod +x "$fakebin/cargo-xwin"
cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
mkdir -p .github/scripts decisions
cp "$scripts"/{changed,gates,agent-docs,agent-docs.test.py} .github/scripts/
touch decisions/repository.md
cat > AGENTS.md <<'EOF'
<!-- agent-docs-routing-table -->
| Area | Code | Decisions |
| --- | --- | --- |
| Repository | .github/scripts/gates | [Repository](decisions/repository.md) |
<!-- /agent-docs-routing-table -->
EOF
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
check formal .agents/skills/formal-hold-keys/scripts/check.py .agents/skills/formal-capture-cancel/CaptureCancel.tla
check none desktop/browse-bench/bench_browse.py desktop/browse-bench/README.md
check all desktop/other/bench.py

# Renaming a tracked Rust file into an ignored or formal-only folder must still trigger its old unit.
git switch -q --detach main
mkdir -p crates/thalvi-desktop/src desktop/browse-bench
echo 'pub fn moved() {}' > crates/thalvi-desktop/src/moved.rs
git add crates/thalvi-desktop/src/moved.rs
git commit -q -m 'add desktop file'
git mv crates/thalvi-desktop/src/moved.rs desktop/browse-bench/moved.rs
git commit -q -m 'move desktop file to bench'
got=$("$script" HEAD~1 HEAD)
if [[ $got != 'desktop app' ]]; then
  printf 'FAIL rename into browse-bench: got %q, want %q\n' "$got" 'desktop app' >&2
  status=1
fi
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
  if ! out=$(PATH="$fakebin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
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
    desktop_gate=desktop-windows
    fuzz_plan=''
    formal_plan=''
    winlint_plan=''
    all_plan='PLAN gates docs PLAN gates desktop-windows PLAN gates package-windows'
    ;;
  Linux)
    desktop_gate=desktop-linux
    fuzz_plan='PLAN gates fuzz-build'
    formal_plan='PLAN gates formal'
    winlint_plan='PLAN windows-lint'
    all_plan='PLAN gates docs PLAN gates desktop-linux PLAN gates package-linux PLAN gates desktop-ui PLAN gates fuzz-build PLAN gates speech PLAN gates issue-sync PLAN gates release PLAN gates formal PLAN windows-lint'
    ;;
  *)
    desktop_gate=desktop-linux
    fuzz_plan=''
    formal_plan=''
    winlint_plan=''
    all_plan=''
    ;;
esac

plan "PLAN gates docs PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $desktop_gate${winlint_plan:+ $winlint_plan}${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/config.rs
plan "PLAN gates docs PLAN TESTS='-p thalvi-app' gates $desktop_gate${winlint_plan:+ $winlint_plan}" crates/thalvi-app/src/update.rs
plan "PLAN gates docs PLAN TESTS='-p thalvi-app' gates $desktop_gate${winlint_plan:+ $winlint_plan} PLAN gates desktop-ui" crates/thalvi-app/ui/src/main.ts
plan 'PLAN gates docs PLAN gates speech' speech/asr/app.py
plan 'PLAN gates docs PLAN gates issue-sync' .github/scripts/issue-refs.test.sh
plan 'PLAN gates docs PLAN gates issue-sync' .github/scripts/mutants-local
plan "PLAN gates docs${formal_plan:+ $formal_plan}" .agents/skills/formal-hold-keys/scripts/check.py
if [[ -n $all_plan ]]; then
  plan "$all_plan" Cargo.toml
fi
plan 'PLAN gates docs' README.md
plan "PLAN gates docs PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $desktop_gate${winlint_plan:+ $winlint_plan} PLAN gates speech${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/a.rs speech/asr/app.py

# Without cargo-xwin on PATH the desktop plan carries the SKIPPED windows-lint line
# instead of a row. PATH is pinned so a host install cannot leak in.
if [[ $(uname -s) == Linux ]]; then
  git switch -q --detach main
  mkdir -p crates/thalvi-desktop/src
  echo x > crates/thalvi-desktop/src/config.rs
  git add -A
  git commit -q -m change
  if ! out=$(PATH=/usr/bin:/bin GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
    printf 'FAIL windows-lint skipped: gates changed failed: %q\n' "$out" >&2
    status=1
  elif [[ $out != *"SKIPPED windows-lint (cargo-xwin is not installed); it did not run and is not reported as passed"* ]]; then
    printf 'FAIL windows-lint skipped line missing: %q\n' "$out" >&2
    status=1
  fi
fi

# The hooks warning: one line when core.hooksPath is not .githooks and CI is unset.
git switch -q --detach main
echo note > README.md
git add -A
git commit -q -m change
if ! out=$(GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL hooks warning with hooks off: gates changed failed: %q\n' "$out" >&2
  status=1
elif [[ $(grep -c 'WARNING: core.hooksPath' <<<"$out") != 1 ]]; then
  printf 'FAIL hooks warning with hooks off: %q\n' "$out" >&2
  status=1
fi
git config core.hooksPath .githooks
if ! out=$(GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL hooks warning with core.hooksPath set: gates changed failed: %q\n' "$out" >&2
  status=1
elif [[ $out == *"WARNING: core.hooksPath"* ]]; then
  printf 'FAIL hooks warning with core.hooksPath set: %q\n' "$out" >&2
  status=1
fi
git config --unset core.hooksPath
if ! out=$(CI=true GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL hooks warning with CI set: gates changed failed: %q\n' "$out" >&2
  status=1
elif [[ $out == *"WARNING: core.hooksPath"* ]]; then
  printf 'FAIL hooks warning with CI set: %q\n' "$out" >&2
  status=1
fi
# The all path (an empty diff) warns exactly once too.
git switch -q --detach main
git commit -q --allow-empty -m change
if ! out=$(GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL hooks warning on the all path: gates changed failed: %q\n' "$out" >&2
  status=1
elif [[ $(grep -c 'WARNING: core.hooksPath' <<<"$out") != 1 ]]; then
  printf 'FAIL hooks warning on the all path: %q\n' "$out" >&2
  status=1
fi

# A real Markdown-only dispatch still checks the agent docs.
git switch -q --detach main
echo note > README.md
git add -A
git commit -q --allow-empty -m change
if ! out=$(.github/scripts/gates changed HEAD~1 HEAD 2>&1); then
  printf 'FAIL real dispatch over no affected units failed: %q\n' "$out" >&2
  status=1
elif [[ $out != *"Changed units: none"* || $out != *"agent-docs.test.py"* || $out == *PLAN* ]]; then
  printf 'FAIL real dispatch over no affected units: %q\n' "$out" >&2
  status=1
fi

sed 's@| .github/scripts/gates |@| missing/path |@' AGENTS.md > edited.md
mv edited.md AGENTS.md
git add AGENTS.md
git commit -q -m 'break the routing path'
if out=$(.github/scripts/gates changed HEAD~1 HEAD 2>&1) ||
  [[ $out != *"Changed units: none"* || $out != *"matches no file: missing/path"* ]]; then
  printf 'FAIL Markdown-only dispatch let a broken route through: %q\n' "$out" >&2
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
