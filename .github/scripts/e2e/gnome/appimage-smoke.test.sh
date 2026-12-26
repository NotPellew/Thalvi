#!/usr/bin/env bash
# Exercises the GNOME AppImage teardown shared by both entry points.
set -euo pipefail

dir=$(dirname "$0")

if [[ $# -gt 0 ]]; then
  out=$1
  scenario=$2 expected_status=$3 expected_method=$4 expected_gone=$5 expected_evidence=$6
  # shellcheck disable=SC1091 # sourced at runtime from the same directory
  source "$dir/unmount-appimage"

  mount_dir=$out/mount
  mount_pid=
  attempts=0

  # shellcheck disable=SC2329 # invoked indirectly by the sourced unmount-appimage
  mountpoint() { [[ $1 == -q && -d $2 ]]; }
  # shellcheck disable=SC2329 # invoked indirectly by the sourced unmount-appimage
  fusermount3() {
    attempts=$((attempts + 1))
    case $scenario in
      normal) rmdir "$2" ;;
      busy_first_attempt)
        if (( attempts == 1 )) || kill -0 "$mount_pid" 2>/dev/null; then
          echo 'mock fusermount3: target is busy' >&2
          return 1
        fi
        rmdir "$2"
        ;;
      detached_during_error)
        if [[ -d $2 ]]; then rmdir "$2"; fi
        echo 'mock fusermount3: detached while the call failed' >&2
        return 1
        ;;
      still_mounted)
        echo 'mock fusermount3: target is busy' >&2
        return 1
        ;;
    esac
  }

  mkdir "$mount_dir"
  sleep infinity &
  mount_pid=$!
  status=0
  unmount_image 2>"$out/stderr" || status=$?
  printf '%s: exit=%s\n' "$scenario" "$status"
  cat "$out/teardown-mount.txt" "$out/stderr"
  [[ $status == "$expected_status" ]]
  diff -u <(printf 'unmount=%s\nmount_gone=%s\n' "$expected_method" "$expected_gone") "$out/teardown-mount.txt"
  if [[ $expected_gone == yes ]]; then
    [[ ! -e $mount_dir && ! -s $out/stderr ]]
  else
    [[ -d $mount_dir ]]
    grep -Fq "$mount_dir" "$out/stderr"
  fi
  if [[ $expected_evidence == - ]]; then
    [[ ! -s $out/unmount.err ]]
  else
    grep -Fq "$expected_evidence" "$out/unmount.err"
  fi
  [[ ! -d $mount_dir ]] || rmdir "$mount_dir"
  if kill -0 "$mount_pid" 2>/dev/null; then
    echo "$scenario left the mount process running" >&2
    exit 1
  fi
  exit 0
fi

for entry in appimage-smoke spoken-endings; do
  # shellcheck disable=SC2016 # literal string being matched, not an expansion
  if ! grep -Fxq 'source "$root/.github/scripts/e2e/gnome/unmount-appimage"' "$dir/$entry" ||
     ! grep -Fxq '  unmount_image || rc=1' "$dir/$entry"; then
    echo "$entry does not use shared unmount teardown" >&2
    exit 1
  fi
done

out=$(mktemp -d)
case_pid=
cleanup_driver() {
  if [[ -n $case_pid ]]; then
    kill -KILL -- "-$case_pid" 2>/dev/null || true
  fi
  rm -rf "$out"
}
trap cleanup_driver EXIT

while read -r scenario expected_status expected_method expected_gone expected_evidence; do
  # No EXIT trap in the case: with one, bash catches SIGTERM in the stand-in until it execs sleep.
  timeout -k 1 5 bash "$0" "$out" "$scenario" "$expected_status" "$expected_method" "$expected_gone" "$expected_evidence" &
  case_pid=$!
  status=0
  wait "$case_pid" || status=$?
  kill -KILL -- "-$case_pid" 2>/dev/null || true
  case_pid=
  if [[ $status == 124 || $status == 137 ]]; then
    echo "$scenario: timed out after 5s" >&2
    exit 1
  fi
  if [[ $status != 0 ]]; then
    echo "$scenario: failed (exit $status)" >&2
    exit 1
  fi
done <<'CASES'
normal 0 detached yes -
busy_first_attempt 0 detached-after-wait yes target is busy
detached_during_error 0 failed yes detached while the call failed
still_mounted 1 still-mounted no target is busy
CASES
