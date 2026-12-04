#!/usr/bin/env bash
# Exercise the installer without writing to the system package database.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/apt-install"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export APT_TEST_LOG="$scratch/calls" APT_TEST_FIFO="$scratch/stall"
APT_TEST_TIMEOUT=$(command -v timeout)
export APT_TEST_TIMEOUT
mkfifo "$APT_TEST_FIFO"

cat > "$scratch/timeout" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "$APT_TEST_LOG"
if [[ ${APT_TEST_STALL:-0} == 1 ]]; then
  exec "$APT_TEST_TIMEOUT" "$1" 1s "${@:3}"
fi
exec "${@:3}"
STUB
cat > "$scratch/apt-get" <<'STUB'
#!/usr/bin/env bash
if [[ ${APT_TEST_STALL:-0} == 1 ]]; then
  read -r _ < "$APT_TEST_FIFO"
fi
if [[ -n ${APT_TEST_FAIL:-} && " $* " == *" $APT_TEST_FAIL "* ]]; then
  exit 100
fi
STUB
chmod +x "$scratch/timeout" "$scratch/apt-get"
export PATH="$scratch:$PATH"

options='apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=25 -o Acquire::https::Timeout=25'
update="--kill-after=15s 180s $options update -o APT::Update::Error-Mode=any"
install="--kill-after=15s 420s $options install -y --no-install-recommends minisign jq"
"$script" minisign jq
diff -u <(printf '%s\n' "$update" "$install") "$APT_TEST_LOG"

check_failure() {
  local expected_status=$1 expected_message=$2 expected_call=$3
  shift 3
  local status=0 output
  : > "$APT_TEST_LOG"
  output=$("$@" 2>&1) || status=$?
  diff -u <(printf '%s\n' "$expected_call") "$APT_TEST_LOG"
  if [[ $status != "$expected_status" || $output != *"$expected_message"* ||
    $output != *'The Ubuntu package mirror may be stalled. Rerun the job.'* ]]; then
    printf 'Expected exit %s and %s, got exit %s and %s\n' \
      "$expected_status" "$expected_message" "$status" "$output" >&2
    exit 1
  fi
}

check_failure 100 '::error::apt-get update failed with exit 100 (limit 180s)' "$update" \
  env APT_TEST_FAIL=update "$script" minisign jq
check_failure 100 '::error::apt-get install failed with exit 100 (limit 420s)' "$install" \
  env APT_TEST_FAIL=install "$script" install minisign jq
check_failure 124 '::error::apt-get update timed out (limit 180s)' "$update" \
  env APT_TEST_STALL=1 "$script" update
