#!/usr/bin/env bash
# capped runs its command under a 4 GiB address-space cap that stops a larger allocation.
set -euo pipefail

script="$(dirname "$0")/capped"
status=0

if [[ $("$script" bash -c 'ulimit -v') != 4194304 ]]; then
  echo "FAIL the command does not run under the 4 GiB cap" >&2
  status=1
fi
if ! "$script" python3 -c 'bytearray(1 << 30)'; then
  echo "FAIL a 1 GiB allocation fails under the cap" >&2
  status=1
fi
if "$script" python3 -c 'bytearray(5 << 30)' 2> /dev/null; then
  echo "FAIL a 5 GiB allocation succeeds under the cap" >&2
  status=1
fi

exit "$status"
