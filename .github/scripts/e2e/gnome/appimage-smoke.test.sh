#!/usr/bin/env bash
# Exercises GNOME AppImage teardown with deterministic unmount outcomes.
set -euo pipefail

smoke=$(dirname "$0")/appimage-smoke
source <(sed -n '/^unmount_image() {/,/^}/p' "$smoke")

out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
mount_dir=$out/mount
mount_pid=

mountpoint() { [[ $1 == -q && -d $2 ]]; }
fusermount3() {
  case $scenario in
    normal) rmdir "$2" ;;
    detached_during_error)
      if [[ -d $2 ]]; then rmdir "$2"; fi
      return 1
      ;;
    still_mounted) return 1 ;;
  esac
}

while read -r scenario expected_status expected_method expected_gone; do
  mkdir "$mount_dir"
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
done <<'CASES'
normal 0 detached yes
detached_during_error 0 failed yes
still_mounted 1 still-mounted no
CASES
