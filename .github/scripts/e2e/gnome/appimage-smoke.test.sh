#!/usr/bin/env bash
# Exercises the GNOME AppImage teardown and the shared models-ready check used by both packaged-app entry points.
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

# shellcheck disable=SC2016 # literal string being matched, not an expansion
if ! grep -Fxq 'source "$root/.github/scripts/e2e/gnome/unmount-appimage"' "$dir/appimage-smoke" ||
   ! grep -Fxq '  unmount_image || rc=1' "$dir/appimage-smoke"; then
  echo "appimage-smoke does not use shared unmount teardown" >&2
  exit 1
fi
for entry in "$dir/appimage-smoke" "$dir/../../e2e-linux"; do
  name=$(basename "$entry")
  # shellcheck disable=SC2016 # literal string being matched, not an expansion
  if ! grep -Fxq 'source "$root/.github/scripts/e2e/gnome/models-ready"' "$entry"; then
    echo "$name does not use the shared models-ready check" >&2
    exit 1
  fi
  if grep -q '^models_ready()' "$entry"; then
    echo "$name still defines its own models_ready" >&2
    exit 1
  fi
done

out=$(mktemp -d)
models_dir=$(mktemp -d)
case_pid=
cleanup_driver() {
  if [[ -n $case_pid ]]; then
    kill -KILL -- "-$case_pid" 2>/dev/null || true
  fi
  rm -rf "$out" "$models_dir"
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

# The shared models-ready check: every pinned file at its pinned size, and nothing less.
# Sizes come from models_pinned, which reads models.rs — the same source models_ready uses.
# shellcheck disable=SC1091 # sourced at runtime from the same directory
source "$dir/models-ready"

root=$(cd "$dir/../../../.." && pwd)
models_rs=$root/crates/thalvi-desktop/src/models.rs

write_pinned_models() {
  local dir=$1 name size
  mkdir -p "$dir"
  while read -r name size; do
    truncate -s "$size" "$dir/$name"
  done < <(models_pinned "$models_rs")
}

# Every pinned file at its pinned size counts as ready.
write_pinned_models "$models_dir/ready"
if ! models_ready "$models_dir/ready"; then
  echo "models_ready rejected a complete pinned model directory" >&2
  exit 1
fi

# An old wake model file (a version that is not pinned) does not count as ready.
write_pinned_models "$models_dir/old-wake"
hey_current=$(models_pinned "$models_rs" | grep '^hey_thalvi' | cut -d' ' -f1)
rm "$models_dir/old-wake/$hey_current"
truncate -s 395406 "$models_dir/old-wake/hey_thalvi_v0.0.13.onnx"
if models_ready "$models_dir/old-wake"; then
  echo "models_ready accepted an old wake model file" >&2
  exit 1
fi

# A cut-off file (right name, wrong size) does not count as ready.
write_pinned_models "$models_dir/cut-off"
truncate -s 1000 "$models_dir/cut-off/nemotron_160ms.encoder.int8.onnx"
if models_ready "$models_dir/cut-off"; then
  echo "models_ready accepted a cut-off model file" >&2
  exit 1
fi

# A missing file does not count as ready.
write_pinned_models "$models_dir/missing"
rm "$models_dir/missing/melspectrogram.onnx"
if models_ready "$models_dir/missing"; then
  echo "models_ready accepted a directory with a missing file" >&2
  exit 1
fi

# A changed pin in models.rs makes the old directory not ready, so a cache
# restored by restore-keys after a models.rs change does not start the run offline.
modified_rs=$models_dir/modified-models.rs
sed "s/$hey_current/hey_thalvi_changed.onnx/g" "$models_rs" > "$modified_rs"
grep -q 'hey_thalvi_changed.onnx' "$modified_rs" || {
  echo "test setup: sed did not change the hey_thalvi pin in models.rs" >&2
  exit 1
}
if models_ready "$models_dir/ready" "$modified_rs"; then
  echo "models_ready accepted the old cache after a models.rs pin change" >&2
  exit 1
fi

# Pins that cannot be read do not count as ready.
unreadable_rs=$models_dir/unreadable-models.rs
sed "s/$hey_current/thalvi_changed.onnx/g" "$models_rs" > "$unreadable_rs"
if models_ready "$models_dir/ready" "$unreadable_rs" 2> "$models_dir/unreadable.err"; then
  echo "models_ready accepted a directory without reading the pins" >&2
  exit 1
fi
grep -Fq 'models_pinned: expected one hey_thalvi pin' "$models_dir/unreadable.err"

echo "models-ready tests passed"
