#!/usr/bin/env bash
# gates desktop-ui installs the pinned browsers and launches both once right after npm ci, so a
# missing WebKit system library fails before lint, tests and build, not at the layout sweep.
# Fake npm and node record their call order; a failing browser launch stops the gate early.
# gates issue-sync discovers shell and Python scripts itself; fake shellcheck, ruff and the other
# commands record their arguments so a newly added script is seen in the linter's input.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/gates"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
status=0

repo=$scratch/repo
mkdir -p "$repo/.github/scripts" "$repo/crates/thalvi-app/ui"
cp "$script" "$repo/.github/scripts/gates"
cd "$repo"
git init -q .
git config user.email test@test.test
git config user.name test

# Fake npm and node that record their arguments; node fails when FAKE_NODE_FAIL is set.
bin=$scratch/bin
mkdir "$bin"
cat > "$bin/npm" << 'EOF'
#!/usr/bin/env bash
echo "npm $*" >> "$CALL_LOG"
EOF
cat > "$bin/node" << 'EOF'
#!/usr/bin/env bash
echo "node browser-launch" >> "$CALL_LOG"
if [[ -n ${FAKE_NODE_FAIL:-} ]]; then
  echo "Host system is missing dependencies to run browsers." >&2
  echo "Please install them with:" >&2
  echo "npx playwright install-deps" >&2
  exit 1
fi
EOF
chmod +x "$bin/npm" "$bin/node"

export PATH="$bin:$PATH" CALL_LOG=$scratch/calls.log

fail() {
  printf 'FAIL %s\n' "$*" >&2
  status=1
}

# 1. With working browsers, the order is: npm ci, browser installs, browser launch, then the
#    node checks (typecheck, lint, test, build), then layout, accessibility, explore.
: > "$CALL_LOG"
if .github/scripts/gates desktop-ui > "$scratch/out1" 2>&1; then
  mapfile -t calls < "$CALL_LOG"
  expected=(
    "npm ci"
    "npm exec -- playwright-core install --only-shell chromium"
    "npm exec -- playwright-core install webkit"
    "node browser-launch"
    "npm run typecheck"
    "npm run lint"
    "npm test"
    "npm run build"
    "npm run layout"
    "npm run accessibility"
    "npm run explore"
  )
  [[ ${#calls[@]} == "${#expected[@]}" ]] ||
    fail "order: got ${#calls[@]} calls, want ${#expected[@]}"
  for i in "${!expected[@]}"; do
    [[ ${calls[$i]:-} == "${expected[$i]}" ]] ||
      fail "order: call $i is '${calls[$i]:-missing}', want '${expected[$i]}'"
  done
else
  fail "working browsers: exited $?"
fi

# 2. With a missing browser library, the gate fails at the launch, before lint, tests and build.
: > "$CALL_LOG"
export FAKE_NODE_FAIL=1
if .github/scripts/gates desktop-ui > "$scratch/out2" 2>&1; then
  fail "missing library: exited 0"
else
  mapfile -t calls < "$CALL_LOG"
  # npm ci, two browser installs, the failing node launch: nothing after.
  [[ ${#calls[@]} == 4 ]] ||
    fail "missing library: got ${#calls[@]} calls, want 4 (ci, 2 installs, launch)"
  [[ ${calls[3]:-} == "node browser-launch" ]] ||
    fail "missing library: call 3 is '${calls[3]:-missing}', want the node browser launch"
  grep -q "missing dependencies" "$scratch/out2" ||
    fail "missing library: Playwright's own message is not in the output"
fi
unset FAKE_NODE_FAIL

# 3. issue-sync discovers shell scripts by extension, shebang and shellcheck directive, and
#    Python scripts by extension and shebang, then passes them all to shellcheck and ruff.
#    A new shell script with a problem and a new extensionless Python script with a problem
#    are each reported.
lint_repo=$scratch/lint-repo
mkdir -p "$lint_repo/.github/scripts" "$lint_repo/.githooks"
cp "$script" "$lint_repo/.github/scripts/gates"
cd "$lint_repo"
git init -q .
git config user.email test@test.test
git config user.name test

# A shell script by extension, one by shebang, one by shellcheck directive, and a Python
# script without extension by shebang. The shell scripts carry a problem shellcheck reports;
# the Python script carries a problem ruff reports.
cat > .github/scripts/by-shebang << 'EOF'
#!/usr/bin/env bash
ls "$1"
EOF
cat > .github/scripts/by-directive << 'EOF'
# shellcheck shell=bash
ls "$1"
EOF
cat > .github/scripts/by-extension.sh << 'EOF'
#!/usr/bin/env bash
ls "$1"
EOF
cat > .github/scripts/py-no-ext << 'EOF'
#!/usr/bin/env python3
import os
EOF
cat > .github/scripts/plain.txt << 'EOF'
x = 1
EOF
git add -A

lint_bin=$scratch/lint-bin
mkdir "$lint_bin"
# Fake pipx: the shellcheck run records its file arguments and fails when a file with a
# problem is among them.
cat > "$lint_bin/pipx" << 'EOF'
#!/usr/bin/env bash
echo "shellcheck $*" >> "$CALL_LOG"
for arg in "$@"; do
  case $arg in
    *by-shebang|*by-directive|*by-extension.sh) echo "SC2086: problem in $arg" >&2; exit 1 ;;
  esac
done
EOF
# Fake uv: the ruff run records its file arguments and fails when the extensionless Python
# script with a problem is among them.
cat > "$lint_bin/uv" << 'EOF'
#!/usr/bin/env bash
echo "ruff $*" >> "$CALL_LOG"
for arg in "$@"; do
  case $arg in
    *py-no-ext) echo "F401: problem in $arg" >&2; exit 1 ;;
  esac
done
EOF
# Stub every other command gate_issue_sync runs so the gate reaches the linters.
for cmd in apt-install.test.sh issue-refs.test.sh commit-msg.test.sh break-it.test.sh \
    capped.test.sh gates.test.sh mutants-local.test.sh try.test.sh changed.test.sh \
    appimage-smoke.test.sh; do
  cat > "$lint_bin/$cmd" << 'EOF'
#!/usr/bin/env bash
exit 0
EOF
  chmod +x "$lint_bin/$cmd"
done
cat > "$lint_bin/python3" << 'EOF'
#!/usr/bin/env bash
exit 0
EOF
chmod +x "$lint_bin/pipx" "$lint_bin/uv" "$lint_bin/python3"

export PATH="$lint_bin:$PATH" CALL_LOG=$scratch/lint-calls.log
: > "$CALL_LOG"

# The gate fails because the new shell script has a problem, and shellcheck saw all three
# shell scripts plus the extensionless Python script went to ruff.
if .github/scripts/gates issue-sync > "$scratch/out3" 2>&1; then
  fail "issue-sync: exited 0 with a bad shell script present"
else
  grep -q 'by-shebang' "$CALL_LOG" || fail "issue-sync: shellcheck did not see the shebang script"
  grep -q 'by-directive' "$CALL_LOG" || fail "issue-sync: shellcheck did not see the directive script"
  grep -q 'by-extension.sh' "$CALL_LOG" || fail "issue-sync: shellcheck did not see the .sh script"
  grep -q 'SC2086' "$scratch/out3" || fail "issue-sync: shellcheck problem not in output"
fi

# Without the bad shell script, the gate reaches ruff, which sees the extensionless Python
# script and fails on it.
rm .github/scripts/by-shebang .github/scripts/by-directive .github/scripts/by-extension.sh
cat > .github/scripts/good.sh << 'EOF'
#!/usr/bin/env bash
true
EOF
git add -A
: > "$CALL_LOG"
if .github/scripts/gates issue-sync > "$scratch/out4" 2>&1; then
  fail "issue-sync: exited 0 with a bad Python script present"
else
  grep -q 'py-no-ext' "$CALL_LOG" || fail "issue-sync: ruff did not see the extensionless Python script"
  grep -q 'F401' "$scratch/out4" || fail "issue-sync: ruff problem not in output"
  # The .txt file is not a script and must not reach either linter.
  if grep -q 'plain.txt' "$CALL_LOG"; then
    fail "issue-sync: plain.txt was passed to a linter"
  fi
fi

cd "$repo"
exit "$status"
