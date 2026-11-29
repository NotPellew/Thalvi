#!/usr/bin/env bash
set -euo pipefail

hook="$(cd "$(dirname "$0")/../.." && pwd)/.githooks/commit-msg"
message=$(mktemp)
trap 'rm -f "$message"' EXIT
status=0

check() {
  local want=$1 subject=$2 got=pass
  printf '%s\n\nbody\n' "$subject" > "$message"
  "$hook" "$message" 2>/dev/null || got=fail
  if [[ $got != "$want" ]]; then
    printf 'FAIL %q: got %s, want %s\n' "$subject" "$got" "$want" >&2
    status=1
  fi
}

check pass 'fix(desktop): show the draft'
check pass 'ci: run the gates'
check pass 'feat(desktop)!: drop the old format'
check pass 'test(docs): 2 rows'
check pass "Merge branch 'main' into fix/x"
check pass 'Revert "fix(desktop): Show"'
check fail 'fix(desktop): Show the draft'
check fail 'fix(desktop):  Show the draft'
check fail 'fix(desktop):  '
check fail 'fix(desktop):show the draft'
check fail 'Fix(desktop): show the draft'
check fail 'fix(app): show the draft'
check fail 'wip'

exit "$status"
