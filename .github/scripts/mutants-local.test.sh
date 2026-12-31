#!/usr/bin/env bash
# mutants-local runs cargo mutants on git diff BASE...HEAD (default origin/main) with CI's capped
# runner, isolated from the caller's session: the eight display/DBus/XDG variables unset, HOME a
# fresh empty temp folder that is removed afterwards even on failure, CARGO_HOME and RUSTUP_HOME
# pinned to the caller's values, and RUST_TEST_THREADS defaulted to 4 (a caller's value wins).
# A fake cargo records what it sees; non-Linux is refused.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/mutants-local"
scripts=$(dirname "$script")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
status=0

# A fixture checkout with origin/main one commit behind HEAD, changing a Rust file.
repo=$scratch/repo
mkdir -p "$repo/.cargo" "$repo/crates/x/src"
cd "$repo"
repo=$(pwd -P)
git init -q
git config user.email test@example.com
git config user.name test
echo '# mutants config' > .cargo/mutants.toml
echo 'fn base() {}' > crates/x/src/lib.rs
git add -A
git commit -q -m base
git update-ref refs/remotes/origin/main HEAD
echo 'fn changed() {}' > crates/x/src/lib.rs
git add -A
git commit -q -m change

# A fake cargo that records its arguments, the --in-diff file's content and the environment.
bin=$scratch/bin
mkdir "$bin"
cat > "$bin/cargo" << 'EOF'
#!/usr/bin/env bash
{
  echo "args: $*"
  prev=
  for a in "$@"; do
    if [[ $prev == --in-diff ]]; then
      echo "diff-content-begin"
      cat "$a"
      echo "diff-content-end"
    fi
    prev=$a
  done
  for v in WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR \
    XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME HOME CARGO_HOME RUSTUP_HOME \
    RUST_TEST_THREADS; do
    if [[ -n ${!v+x} ]]; then echo "$v=${!v}"; else echo "$v=<unset>"; fi
  done
  echo "home-entry-count: $(ls -A "$HOME" | wc -l)"
  printf 'runner: %s\n' "${CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER:-}"
} >> "$CARGO_LOG"
if [[ -n ${CARGO_INTERRUPT_GROUP:-} ]]; then
  kill -INT -- "-$CARGO_INTERRUPT_GROUP"
fi
exit "${CARGO_EXIT:-0}"
EOF
cat > "$bin/rustc" << 'EOF'
#!/usr/bin/env bash
if [[ ${1:-} == -vV ]]; then
  echo 'host: x86_64-unknown-linux-gnu'
else
  exit 0
fi
EOF
chmod +x "$bin/cargo" "$bin/rustc"

export PATH="$bin:$PATH" CARGO_LOG=$scratch/cargo.log
caller_home=$scratch/home
mkdir "$caller_home"
export HOME=$caller_home
export CARGO_HOME=$caller_home/cargo-home RUSTUP_HOME=$caller_home/rustup-home
export WAYLAND_DISPLAY=wayland-9 DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket
export XDG_RUNTIME_DIR=/run/user/1001 XDG_CONFIG_HOME=$caller_home/.config XDG_DATA_HOME=$caller_home/share \
  XDG_CACHE_HOME=$caller_home/.cache XDG_STATE_HOME=$caller_home/.state

fail() {
  printf 'FAIL %s\n' "$*" >&2
  status=1
}

# Checks the env block the fake cargo recorded last: all eight session variables unset, a fresh
# empty HOME that no longer exists, and the caller's CARGO_HOME and RUSTUP_HOME.
check_isolated_env() {
  local label=$1 block home
  block=$(awk '/^args: /{ n++ } n == '"$2"' ' "$CARGO_LOG" 2>/dev/null || true)
  for v in WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR \
    XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME; do
    grep -Fxq "$v=<unset>" <<< "$block" || fail "$label: $v is not unset"
  done
  home=$(sed -n 's/^HOME=//p' <<< "$block")
  [[ -n $home && $home != "$caller_home" ]] || fail "$label: HOME is not a new folder (got '$home')"
  [[ $(sed -n 's/^home-entry-count: //p' <<< "$block") == 0 ]] || fail "$label: the temp HOME is not empty"
  [[ ! -e $home ]] || fail "$label: the temp HOME $home was not removed"
  grep -Fxq "CARGO_HOME=$caller_home/cargo-home" <<< "$block" || fail "$label: CARGO_HOME not pinned to the caller's"
  grep -Fxq "RUSTUP_HOME=$caller_home/rustup-home" <<< "$block" || fail "$label: RUSTUP_HOME not pinned to the caller's"
}

# 1. Default base origin/main, extra runner as in CI, exit 0.
if "$script" > "$scratch/out1" 2>&1; then
  check_isolated_env 'default base' 1
  block=$(awk '/^args: /{ n++ } n == 1 ' "$CARGO_LOG" 2>/dev/null || true)
  [[ $block == *'--in-diff'* ]] || fail 'default base: missing --in-diff'
  expected_timeout=$(sed -n 's/^MUTANTS_TIMEOUT=//p' "$scripts/mutants-timeout")
  [[ -n $expected_timeout && $block == *"--timeout $expected_timeout"* ]] ||
    fail "default base: --timeout does not match mutants-timeout ($expected_timeout)"
  [[ $block == *'diff-content-begin'* && $block == *'+fn changed() {}'* ]] ||
    fail 'default base: the diff is not origin/main...HEAD'
  grep -Fxq "runner: $repo/.github/scripts/capped" <<< "$block" ||
    fail 'default base: the capped runner is not set'
else
  fail "default base: exited $?"
fi

# 2. The temp HOME is removed even when cargo mutants exits non-zero.
export CARGO_EXIT=1
if "$script" > "$scratch/out2" 2>&1; then
  fail 'failing cargo: exited 0'
fi
check_isolated_env 'failing cargo' 2

# 3. An explicit BASE and extra arguments after -- reach cargo mutants.
unset CARGO_EXIT
if "$script" HEAD -- --jobs 4 --colors always > "$scratch/out3" 2>&1; then
  check_isolated_env 'explicit base' 3
  block=$(awk '/^args: /{ n++ } n == 3 ' "$CARGO_LOG" 2>/dev/null || true)
  [[ $block == *'--jobs 4 --colors always'* ]] || fail 'explicit base: extra arguments were not passed through'
  [[ $block == *$'diff-content-begin\ndiff-content-end'* ]] || fail 'explicit base: HEAD...HEAD should be empty'
else
  fail "explicit base: exited $?"
fi

# 4. RUST_TEST_THREADS defaults to 4, as on CI's 4-core runners (block 1, the default-base run).
block=$(awk '/^args: /{ n++ } n == 1 ' "$CARGO_LOG" 2>/dev/null || true)
grep -Fxq "RUST_TEST_THREADS=4" <<< "$block" ||
  fail "default threads: expected RUST_TEST_THREADS=4, got $(sed -n 's/^RUST_TEST_THREADS=//p' <<< "$block")"

# 5. A caller's own RUST_TEST_THREADS wins over the default.
export RUST_TEST_THREADS=8
if "$script" > "$scratch/out5" 2>&1; then
  block=$(awk '/^args: /{ n++ } n == 4 ' "$CARGO_LOG" 2>/dev/null || true)
  grep -Fxq "RUST_TEST_THREADS=8" <<< "$block" ||
    fail "caller threads: expected RUST_TEST_THREADS=8, got $(sed -n 's/^RUST_TEST_THREADS=//p' <<< "$block")"
else
  fail "caller threads: exited $?"
fi
unset RUST_TEST_THREADS

# With its own process group, fake Cargo can send the same interrupt as Ctrl+C.
interrupted=0
setsid --wait bash -c 'export CARGO_INTERRUPT_GROUP=$$; exec "$@"' bash "$script" > "$scratch/interrupt" 2>&1 ||
  interrupted=$?
[[ $interrupted == 130 ]] || fail "interrupt: exited $interrupted instead of 130"
check_isolated_env 'interrupt' 5

# Non-Linux is refused with the reason.
mkdir "$scratch/darwin"
printf '#!/usr/bin/env bash\necho Darwin\n' > "$scratch/darwin/uname"
chmod +x "$scratch/darwin/uname"
if got=$(PATH="$scratch/darwin:$PATH" "$script" 2>&1); then
  fail 'non-Linux: exited 0'
elif [[ $got != *'only on Linux'* ]]; then
  fail "non-Linux: expected the Linux-only reason, got '$got'"
fi

# An unknown base is refused.
if got=$("$script" missing-ref 2>&1); then
  fail 'unknown base: exited 0'
elif [[ $got != *'missing-ref'* ]]; then
  fail "unknown base: expected the missing ref to be named, got '$got'"
fi

exit "$status"
