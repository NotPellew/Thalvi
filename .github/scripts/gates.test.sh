#!/usr/bin/env bash
# gates desktop-ui installs the pinned browsers and launches both once right after npm ci, so a
# missing WebKit system library fails before lint, tests and build, not at the layout sweep.
# Fake npm and node record their call order; a failing browser launch stops the gate early.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/gates"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
status=0

repo=$scratch/repo
mkdir -p "$repo/.github/scripts" "$repo/crates/thalvi-app/ui"
cp "$script" "$repo/.github/scripts/gates"
cd "$repo"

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

exit "$status"
