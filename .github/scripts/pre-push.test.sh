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
cp "$root/.github/scripts/quick-checks" .github/scripts/
printf '[package]\nname = "demo"\nversion = "0.0.0"\nedition = "2021"\n\n[workspace]\n' > Cargo.toml
for script in formal-source-hashes.py rust-layout lint-exceptions test-hygiene; do
  cat > ".github/scripts/$script" <<'PY'
import pathlib
import sys

name = pathlib.Path(sys.argv[0]).name
if name in pathlib.Path("failing").read_text().split():
    print(f"src/lib.rs:1: {name} demo")
    sys.exit(1)
PY
done
formatted='pub fn one() -> u32 {
    1
}'
unformatted='pub fn one()->u32{1}'
printf '%s\n' "$formatted" > src/lib.rs
git add -A
git commit -qm base

# check NAME WANT_STATUS LIB FAILING PUSHED_OID EXPECTED_OUTPUT... ; FAILING names the stub checks
# that fail, PUSHED_OID is head, other or delete. The hook runs with PATH=$hook_path and pushes to $branch.
hook_path=$PATH
branch=x
check() {
  local name=$1 want=$2 lib=$3 failing=$4 pushed=$5 oid out got=0
  shift 5
  printf '%s\n' "$lib" > src/lib.rs
  git commit -qam "$name" --allow-empty
  echo "$failing" > failing
  case $pushed in
    head) oid=$(git rev-parse HEAD) ;;
    other) oid=$(git rev-parse HEAD~1) ;;
    delete) oid=$zeros ;;
  esac
  out=$(printf 'refs/heads/x %s refs/heads/%s %s\n' "$oid" "$branch" "$zeros" | PATH=$hook_path "$hook" 2>&1) || got=$?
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

check 'formatted code passes' 0 "$formatted" '' head
check 'unformatted code is refused' 1 "$unformatted" '' head 'cargo fmt --all'
check 'stale formal source map is refused' 1 "$formatted" formal-source-hashes.py head 'formal-source-hashes.py demo'
check 'broken Rust layout is refused' 1 "$formatted" rust-layout head 'src/lib.rs:1: rust-layout demo'
check 'an unbudgeted lint exception is refused' 1 "$formatted" lint-exceptions head 'src/lib.rs:1: lint-exceptions demo'
check 'a test hygiene violation is refused' 1 "$formatted" test-hygiene head 'src/lib.rs:1: test-hygiene demo'
check 'two failing checks are reported together' 1 "$formatted" 'rust-layout test-hygiene' head 'rust-layout demo' 'test-hygiene demo'
check 'formatting and a check are reported together' 1 "$unformatted" formal-source-hashes.py head 'cargo fmt --all' 'formal-source-hashes.py demo'
check 'a commit that is not checked out is not checked' 0 "$unformatted" rust-layout other 'not checked out'
check 'deleting a ref checks nothing' 0 "$unformatted" rust-layout delete
branch=try/1
check 'a snapshot may be unfinished' 0 "$unformatted" rust-layout head
branch=x

# A PATH with git alone: neither cargo nor python3.
mkdir bin
printf '#!/bin/sh\nexec "%s" "$@"\n' "$(command -v git)" > bin/git
chmod +x bin/git
hook_path=$repo/bin
check 'missing Python is reported' 0 "$formatted" rust-layout head \
  'python3 is not installed, so formal source maps, Rust layout, lint exceptions and test hygiene were not checked'

exit "$status"
