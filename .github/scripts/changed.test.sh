#!/usr/bin/env bash
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/changed"
scripts=$(dirname "$script")
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
mkdir -p .github/scripts decisions
cp "$scripts"/{changed,gates,agent-docs,agent-docs.test.py,settings-pages,settings-pages.test.py,test-hygiene,test-hygiene.test.py,lint-exceptions,before-push,before-push.test.py,ci-checks.txt,quick-checks} .github/scripts/
mkdir -p crates/thalvi-app/ui/src
printf 'const PAGES = [\n    ["app", "App updates", "", []],\n  ];\n' > crates/thalvi-app/ui/src/settings-pages.ts
echo '# Repository' > decisions/repository.md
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

# Hermetic cargo-xwin/llvm-rc: strip them from PATH so existing plan cases see the
# SKIPPED row, and provide fakes for the windows-lint plan cases. windows_lint_missing_tool
# checks for cargo-xwin, clang-cl and llvm-rc, so all three need fakes.
# Only filter by cargo-xwin and llvm-rc: clang-cl lives in /usr/bin alongside git on some
# systems, and llvm-rc lives in versioned LLVM dirs that must not leak into the test.
fake_bin=$(mktemp -d)
trap 'rm -rf "$repo" "$fake_bin"' EXIT
for tool in cargo-xwin clang-cl llvm-rc; do
  cat > "$fake_bin/$tool" <<'EOF'
#!/usr/bin/env bash
echo "fake tool: $(basename "$0") $*"
EOF
  chmod +x "$fake_bin/$tool"
done
no_xwin_path=""
IFS=':' read -ra path_dirs <<< "$PATH"
for dir in "${path_dirs[@]}"; do
  if [[ ! -x $dir/cargo-xwin && ! -x $dir/llvm-rc ]]; then
    no_xwin_path="${no_xwin_path:+$no_xwin_path:}$dir"
  fi
done
PATH=$no_xwin_path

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
check speech speech/asr/app.py
check 'speech issues' speech/nemotron-asr.sh
check issues .github/scripts/issue-refs.test.sh
check issues .github/scripts/issue-hold.test.py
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
    desktop_gate=desktop-windows
    fuzz_plan=''
    formal_plan=''
    all_plan='PLAN gates docs PLAN gates desktop-windows PLAN gates package-windows'
    ;;
  Linux)
    desktop_gate=desktop-linux
    fuzz_plan='PLAN gates fuzz-build'
    formal_plan='PLAN gates formal'
    all_plan='PLAN gates docs PLAN gates desktop-linux PLAN gates package-linux PLAN gates desktop-ui PLAN gates fuzz-build PLAN gates speech PLAN gates issue-sync PLAN gates release PLAN gates formal'
    ;;
  *)
    desktop_gate=desktop-linux
    fuzz_plan=''
    formal_plan=''
    all_plan=''
    ;;
esac

plan "PLAN gates docs PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $desktop_gate${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/config.rs
plan "PLAN gates docs PLAN TESTS='-p thalvi-app' gates $desktop_gate" crates/thalvi-app/src/update.rs
plan "PLAN gates docs PLAN TESTS='-p thalvi-app' gates $desktop_gate PLAN gates desktop-ui" crates/thalvi-app/ui/src/main.ts
plan 'PLAN gates docs PLAN gates speech' speech/asr/app.py
plan 'PLAN gates docs PLAN gates speech PLAN gates issue-sync' speech/nemotron-asr.sh
plan 'PLAN gates docs PLAN gates issue-sync' .github/scripts/issue-refs.test.sh
plan 'PLAN gates docs PLAN gates issue-sync' .github/scripts/issue-hold
plan 'PLAN gates docs PLAN gates issue-sync' .github/scripts/mutants-local
plan "PLAN gates docs${formal_plan:+ $formal_plan}" .agents/skills/formal-hold-keys/scripts/check.py
if [[ -n $all_plan ]]; then
  plan "$all_plan" Cargo.toml
fi
plan 'PLAN gates docs' README.md
plan "PLAN gates docs PLAN TESTS='-p thalvi-desktop -p thalvi-app' gates $desktop_gate PLAN gates speech${fuzz_plan:+ $fuzz_plan}" crates/thalvi-desktop/src/a.rs speech/asr/app.py

# windows-lint: with cargo-xwin on PATH, a desktop change plans the windows-lint row (Linux only).
if [[ $(uname -s) == Linux ]]; then
  git switch -q --detach main
  mkdir -p crates/thalvi-desktop/src
  echo 'pub fn x() {}' > crates/thalvi-desktop/src/x.rs
  git add -A
  git commit -q -m change
  out=$(PATH="$fake_bin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  if [[ $out != *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint not planned for desktop change with cargo-xwin: %q\n' "$out" >&2
    status=1
  fi

  # windows-lint: an app-only change also plans windows-lint with cargo-xwin.
  git switch -q --detach main
  mkdir -p crates/thalvi-app/src
  echo 'pub fn y() {}' > crates/thalvi-app/src/y.rs
  git add -A
  git commit -q -m change
  out=$(PATH="$fake_bin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  if [[ $out != *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint not planned for app change with cargo-xwin: %q\n' "$out" >&2
    status=1
  fi

  # windows-lint: without cargo-xwin, the SKIPPED line appears and no PLAN row is emitted.
  git switch -q --detach main
  mkdir -p crates/thalvi-desktop/src
  echo 'pub fn z() {}' > crates/thalvi-desktop/src/z.rs
  git add -A
  git commit -q -m change
  out=$(GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  if [[ $out != *"SKIPPED windows-lint (cargo-xwin is not installed)"* ]]; then
    printf 'FAIL windows-lint SKIPPED line missing without cargo-xwin: %q\n' "$out" >&2
    status=1
  fi
  if [[ $out == *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint planned without cargo-xwin: %q\n' "$out" >&2
    status=1
  fi

  # windows-lint: with cargo-xwin and clang-cl but without llvm-rc, the SKIPPED line names llvm-rc.
  partial_bin=$(mktemp -d)
  for tool in cargo-xwin clang-cl; do
    cp "$fake_bin/$tool" "$partial_bin/$tool"
  done
  out=$(PATH="$partial_bin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  rm -rf "$partial_bin"
  if [[ $out != *"SKIPPED windows-lint (llvm-rc is not installed)"* ]]; then
    printf 'FAIL windows-lint SKIPPED line does not name llvm-rc when it is the missing tool: %q\n' "$out" >&2
    status=1
  fi
  if [[ $out == *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint planned without llvm-rc: %q\n' "$out" >&2
    status=1
  fi

  # windows-lint: a speech-only change does not plan windows-lint even with cargo-xwin.
  git switch -q --detach main
  mkdir -p speech/asr
  echo 'x' > speech/asr/app.py
  git add -A
  git commit -q -m change
  out=$(PATH="$fake_bin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  if [[ $out == *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint planned for speech-only change: %q\n' "$out" >&2
    status=1
  fi

  # windows-lint: gates all includes the row in the plan with cargo-xwin.
  git switch -q --detach main
  echo '# change' > Cargo.toml
  git add -A
  git commit -q -m change
  out=$(PATH="$fake_bin:$PATH" GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
  if [[ $out != *"PLAN gates windows-lint"* ]]; then
    printf 'FAIL windows-lint not in gates all plan with cargo-xwin: %q\n' "$out" >&2
    status=1
  fi
fi

# hooks warning: printed when core.hooksPath is unset and CI is unset.
# GIT_CONFIG_GLOBAL/SYSTEM isolate from the host's git config.
git switch -q --detach main
git config --unset core.hooksPath 2>/dev/null || true
echo note > README.md
git add -A
git commit -q --allow-empty -m change
out=$(env -u CI GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
if [[ $out != *"WARNING: git hooks are off"* ]]; then
  printf 'FAIL hooks warning not printed when core.hooksPath unset: %q\n' "$out" >&2
  status=1
fi

# hooks warning: printed exactly once when units resolve to all (run_changed delegates to run_all).
git switch -q --detach main
echo '# change' > Cargo.toml
git add -A
git commit -q -m change
out=$(env -u CI GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
warning_count=$(grep -c 'WARNING: git hooks are off' <<<"$out" || true)
if [[ $warning_count != 1 ]]; then
  printf 'FAIL hooks warning printed %s times (want 1) when units=all: %q\n' "$warning_count" "$out" >&2
  status=1
fi

# hooks warning: not printed when core.hooksPath is .githooks.
git config core.hooksPath .githooks
out=$(env -u CI GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
if [[ $out == *"WARNING: git hooks are off"* ]]; then
  printf 'FAIL hooks warning printed when core.hooksPath=.githooks: %q\n' "$out" >&2
  status=1
fi
git config --unset core.hooksPath

# hooks warning: not printed when CI is set.
out=$(CI=true GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GATES_DRY_RUN=1 .github/scripts/gates changed HEAD~1 HEAD 2>&1)
if [[ $out == *"WARNING: git hooks are off"* ]]; then
  printf 'FAIL hooks warning printed when CI=true: %q\n' "$out" >&2
  status=1
fi

# hooks warning: gates all prints it exactly once when core.hooksPath is unset.
out=$(env -u CI GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null GATES_DRY_RUN=1 .github/scripts/gates all 2>&1)
warning_count=$(grep -c 'WARNING: git hooks are off' <<<"$out" || true)
if [[ $warning_count != 1 ]]; then
  printf 'FAIL gates all hooks warning printed %s times (want 1): %q\n' "$warning_count" "$out" >&2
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
