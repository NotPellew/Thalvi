#!/usr/bin/env bash
# break-it cloud refuses bad requests before creating anything, and deletes the sandbox it created when a later step fails.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/break-it"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
git init -q --bare "$dir/origin.git"
git clone -q "$dir/origin.git" "$dir/work" 2> /dev/null
cd "$dir/work"
git config user.email test@example.com
git config user.name test
git commit -q --allow-empty -m base
git branch -q -M main
git tag -a v1 -m v1
git branch -q behind
git branch -q ahead "$(git commit-tree 'HEAD^{tree}' -p HEAD -m unpushed)"
git push -q origin main v1 HEAD:refs/heads/ahead "$(git commit-tree 'HEAD^{tree}' -p HEAD -m later):refs/heads/behind"

mkdir "$dir/bin"
cat > "$dir/bin/sbx" << 'EOF'
#!/usr/bin/env bash
echo "$*" >> "$SBX_LOG"
[[ $2 != exec ]]
EOF
chmod +x "$dir/bin/sbx"
export PATH="$dir/bin:$PATH" SBX_LOG=$dir/sbx.log BREAK_IT_REPO=$dir/origin.git HOME=$dir/home
status=0

# Expects exit 2, `want` in the message, and the sbx calls `calls` matches.
check() {
  local want=$1 calls=$2 got
  shift 2
  : > "$SBX_LOG"
  if got=$("$script" "$@" 2>&1 < /dev/null); then
    printf 'FAIL %s: exited 0\n' "$*" >&2
    status=1
  elif [[ $got != *"$want"* ]]; then
    printf 'FAIL %s: got %q, want %q\n' "$*" "$got" "$want" >&2
    status=1
  elif ! [[ $(paste -sd ';' "$SBX_LOG") =~ ^$calls$ ]]; then
    printf 'FAIL %s: sbx calls %q, want %q\n' "$*" "$(paste -sd ';' "$SBX_LOG")" "$calls" >&2
    status=1
  fi
}

check 'at most 8' '' cloud --ref main --hours 9
check 'at most 8' '' cloud --ref main --hours 0
check 'at most 8' '' inside --hours 9
check 'xl, large or medium' '' cloud --ref main --size huge
check '--ref is required' '' cloud
check 'not a branch or tag on GitHub' '' cloud --ref missing
check 'has commits' '' cloud --ref ahead
check 'pass --yes' '' cloud --ref behind
check 'pass --yes' '' cloud --ref v1
check 'could not clone' '--cloud create --name (break-it-[0-9-]+) .*;--cloud exec \1 git clone .*;--cloud rm --force \1' \
  cloud --ref main --hours 1 --yes --out "$dir/report"

# `inside --mutants` runs the mutants stage under the same isolation as mutants-local: the eight
# display/DBus/XDG variables unset, HOME a fresh empty temp folder removed afterwards, and the
# caller's CARGO_HOME and RUSTUP_HOME. Fake tools stand in for the toolchain; a fake cargo records
# the environment of its `mutants` invocation.
idir=$dir/inside
repo=$idir/repo
mkdir -p "$repo/.cargo" "$repo/fuzz"
cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
echo 'channel = "stable"' > rust-toolchain.toml
echo '20.11' > .node-version
echo '# mutants config' > .cargo/mutants.toml
mkdir -p crates/demo/src
printf 'proptest! {\n  #[test]\n  fn fails(x in 0..1) {}\n  #[test]\n  fn runs_on(x in 0..1) {}\n}\n' > crates/demo/src/lib.rs
git add -A
git commit -q -m base

ibin=$idir/bin
mkdir "$ibin"
cat > "$ibin/cargo" << 'EOF'
#!/usr/bin/env bash
# The property test run: one test has failed when the time limit ends the other (status 124).
if [[ ${1:-} == test && $* != *--no-run* ]]; then
  echo 'test fails ... FAILED'
  exit 124
fi
if [[ ${1:-} == mutants ]]; then
  for name in WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR \
    XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME CARGO_HOME RUSTUP_HOME \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER; do
    if [[ -v $name ]]; then printf '%s=%s\n' "$name" "${!name}"; fi
  done > "$CARGO_MUTANTS_ENV"
  echo "args: $*" > "$CARGO_MUTANTS_ARGS"
  echo "$HOME" >> "$CARGO_HOMES"
  echo "home-entry-count: $(ls -A "$HOME" | wc -l)" >> "$CARGO_HOMES_INFO"
fi
exit 0
EOF
for tool in cargo-fuzz cargo-mutants rustup npm; do
  printf '#!/usr/bin/env bash\nexit 0\n' > "$ibin/$tool"
done
cat > "$ibin/rustc" << 'EOF'
#!/usr/bin/env bash
if [[ ${1:-} == -vV ]]; then
  echo 'host: x86_64-unknown-linux-gnu'
else
  exit 0
fi
EOF
printf '#!/usr/bin/env bash\necho v20.11.0\n' > "$ibin/node"
printf '#!/usr/bin/env bash\necho "install ok installed"\n' > "$ibin/dpkg-query"
chmod +x "$ibin"/*

home=$idir/home
mkdir "$home"
if env PATH="$ibin:$PATH" HOME="$home" CARGO_HOME="$home/cargo-home" RUSTUP_HOME="$home/rustup-home" \
  WAYLAND_DISPLAY=wayland-9 DISPLAY=:0 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket \
  XDG_RUNTIME_DIR=/run/user/1001 XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/share" \
  XDG_CACHE_HOME="$home/.cache" XDG_STATE_HOME="$home/.state" \
  CARGO_MUTANTS_ENV="$idir/mutants.env" CARGO_MUTANTS_ARGS="$idir/mutants.args" \
  CARGO_HOMES="$idir/homes" CARGO_HOMES_INFO="$idir/homes-info" \
  "$script" inside --hours 0.01 --mutants --no-install --out "$idir/report" > "$idir/out" 2>&1; then
  printf 'FAIL inside --mutants: exited 0\n' >&2
  status=1
fi
for v in WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS XDG_RUNTIME_DIR \
  XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME; do
  if grep -q "^$v=" "$idir/mutants.env"; then
    printf 'FAIL inside --mutants: %s is still set for cargo mutants\n' "$v" >&2
    status=1
  fi
done
temp_home=$(tail -1 "$idir/homes")
if [[ -z $temp_home || $temp_home == "$home" ]]; then
  printf 'FAIL inside --mutants: HOME is not a new temp folder (got %q)\n' "$temp_home" >&2
  status=1
elif [[ -e $temp_home ]]; then
  printf 'FAIL inside --mutants: the temp HOME %s was not removed\n' "$temp_home" >&2
  status=1
fi
[[ $(tail -1 "$idir/homes-info") == 'home-entry-count: 0' ]] || {
  printf 'FAIL inside --mutants: the temp HOME was not empty\n' >&2
  status=1
}
grep -Fxq "CARGO_HOME=$home/cargo-home" "$idir/mutants.env" || {
  printf 'FAIL inside --mutants: CARGO_HOME not pinned to the caller value\n' >&2
  status=1
}
grep -Fxq "RUSTUP_HOME=$home/rustup-home" "$idir/mutants.env" || {
  printf 'FAIL inside --mutants: RUSTUP_HOME not pinned to the caller value\n' >&2
  status=1
}
grep -q '^CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=.*/\.github/scripts/capped$' "$idir/mutants.env" || {
  printf 'FAIL inside --mutants: the capped runner is not set\n' >&2
  status=1
}
[[ $(cat "$idir/mutants.args") == 'args: mutants --config'* ]] || {
  printf 'FAIL inside --mutants: unexpected cargo mutants arguments: %q\n' "$(cat "$idir/mutants.args")" >&2
  status=1
}
grep -q -- '--timeout 600' "$idir/mutants.args" || {
  printf 'FAIL inside --mutants: cargo mutants is not passed its own --timeout 600\n' >&2
  status=1
}
[[ -f $idir/report/summary.md ]] || {
  printf 'FAIL inside --mutants: no report summary\n' >&2
  status=1
}
if ! grep -q '^| property tests | FAILED (1 finding) .*stopped at its time limit' "$idir/report/summary.md" ||
  ! grep -Fxq 'test fails ... FAILED' "$idir/report/summary.md"; then
  printf 'FAIL inside: a test that failed before the time limit is not reported\n' >&2
  status=1
fi

exit "$status"
