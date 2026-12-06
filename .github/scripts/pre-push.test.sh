#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
hook="$root/.githooks/pre-push"
zeros=0000000000000000000000000000000000000000
repo=$(mktemp -d)
trap 'rm -rf "$repo"' EXIT
status=0

cd "$repo"
git init -q
git config user.email test@example.com
git config user.name test
cp "$root/rust-toolchain.toml" .
mkdir -p src .github/scripts
printf '[package]\nname = "demo"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n' > Cargo.toml
cat > .github/scripts/formal-source-hashes.py <<'PY'
import pathlib
import sys

if pathlib.Path("drift").exists():
    print("SOURCE DRIFT demo")
    sys.exit(1)
PY
formatted='pub fn one() -> u32 {
    1
}'
unformatted='pub fn one()->u32{1}'
printf '%s\n' "$formatted" > src/lib.rs
git add -A
git commit -qm base

# check NAME WANT_STATUS LIB DRIFT PUSHED_OID EXPECTED_OUTPUT... ; PUSHED_OID is head, other or delete.
check() {
  local name=$1 want=$2 lib=$3 drift=$4 pushed=$5 oid out got=0
  shift 5
  printf '%s\n' "$lib" > src/lib.rs
  git commit -qam "$name" --allow-empty
  rm -f drift
  [[ $drift == drift ]] && : > drift
  case $pushed in
    head) oid=$(git rev-parse HEAD) ;;
    other) oid=$(git rev-parse HEAD~1) ;;
    delete) oid=$zeros ;;
  esac
  out=$(printf 'refs/heads/x %s refs/heads/x %s\n' "$oid" "$zeros" | "$hook" 2>&1) || got=$?
  if [[ $got != "$want" ]]; then
    printf 'FAIL %s: exit %s, want %s\n' "$name" "$got" "$want" >&2
    status=1
  fi
  for expected in "$@"; do
    if [[ $out != *"$expected"* ]]; then
      printf 'FAIL %s: output lacks %q: %s\n' "$name" "$expected" "$out" >&2
      status=1
    fi
  done
  if [[ $# -eq 0 && -n $out ]]; then
    printf 'FAIL %s: unexpected output: %s\n' "$name" "$out" >&2
    status=1
  fi
}

check 'formatted code passes' 0 "$formatted" clean head
check 'unformatted code is refused' 1 "$unformatted" clean head 'cargo fmt --all'
check 'stale formal source map is refused' 1 "$formatted" drift head 'SOURCE DRIFT demo'
check 'both problems are reported together' 1 "$unformatted" drift head 'cargo fmt --all' 'SOURCE DRIFT demo'
check 'a commit that is not checked out is not checked' 0 "$unformatted" drift other 'not checked out'
check 'deleting a ref checks nothing' 0 "$unformatted" drift delete

exit "$status"
