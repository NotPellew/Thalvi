#!/usr/bin/env bash
# Exercises Recognition screenshot checking and the shared GNOME AppImage teardown.
set -euo pipefail

dir=$(dirname "$0")
source "$dir/unmount-appimage"

printf 'Recognizer\n| Wordlist |\n' | "$dir/check" page
if printf 'Recognizer\n| Add a name or term |\n' | "$dir/check" page 2>/dev/null; then
  echo 'Recognition screenshot passed without the Word list' >&2
  exit 1
fi

for entry in appimage-smoke spoken-endings; do
  if ! grep -Fxq 'source "$root/.github/scripts/e2e/gnome/unmount-appimage"' "$dir/$entry" ||
     ! grep -Fxq '  unmount_image || rc=1' "$dir/$entry"; then
    echo "$entry does not use shared unmount teardown" >&2
    exit 1
  fi
done

out=$(mktemp -d)
mount_dir=$out/mount
mount_pid=
attempts=0
fixture_pid=$BASHPID

# A background child inherits this EXIT trap until it execs; only the fixture's own shell cleans up.
cleanup_fixture() {
  [[ $BASHPID == "$fixture_pid" ]] || return 0
  if [[ -n $mount_pid ]]; then
    kill "$mount_pid" 2>/dev/null || true
    wait "$mount_pid" 2>/dev/null || true
  fi
  rm -rf "$out"
}
trap cleanup_fixture EXIT

mountpoint() { [[ $1 == -q && -d $2 ]]; }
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

while read -r scenario expected_status expected_method expected_gone expected_evidence; do
  attempts=0
  mkdir "$mount_dir"
  sleep infinity &
  mount_pid=$!
  # Teardown's TERM must reach sleep itself: one that lands before the exec is lost, and its wait never returns.
  for ((polls = 0; polls < 1000; polls++)); do
    [[ $(ps -o comm= -p "$mount_pid") == sleep ]] && break
  done
  [[ $(ps -o comm= -p "$mount_pid") == sleep ]]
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
  mount_pid=
done <<'CASES'
normal 0 detached yes -
busy_first_attempt 0 detached-after-wait yes target is busy
detached_during_error 0 failed yes detached while the call failed
still_mounted 1 still-mounted no target is busy
CASES
