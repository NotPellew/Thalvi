#!/usr/bin/env bash
# Exercise the installer without writing to the system package database.
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/apt-install"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
export APT_MIRRORS_FILE="$scratch/apt-mirrors.txt"
export APT_TEST_LOG="$scratch/calls" APT_TEST_FIFO="$scratch/stall"
export APT_TEST_DOWNLOAD_COUNT="$scratch/downloads" APT_TEST_UPDATE_COUNT="$scratch/updates"
APT_TEST_TIMEOUT=$(command -v timeout)
export APT_TEST_TIMEOUT
mkfifo "$APT_TEST_FIFO"

cat > "$scratch/timeout" <<'STUB'
#!/usr/bin/env bash
echo "$*" >> "$APT_TEST_LOG"
seconds=${2%s}
case $seconds in
  30|60|70) real=0.75 ;;
  *) real=4 ;;
esac
exec "$APT_TEST_TIMEOUT" --kill-after=1s "${real}s" "${@:3}"
STUB
cat > "$scratch/apt-get" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
args=" $* "
if [[ -n ${APT_TEST_SLOW_INSTALL:-} && $args == *" --no-download "* ]]; then
  exec sleep 1.25
fi
if [[ -n ${APT_TEST_MISSING:-} && $args == *" --download-only "* && $args == *" $APT_TEST_MISSING "* ]]; then
  printf 'E: Unable to locate package %s\n' "$APT_TEST_MISSING" >&2
  exit 100
fi
if [[ $args == *" update "* ]]; then
  if [[ -n ${APT_TEST_FAIL_UPDATE:-} ]]; then
    printf 'E: Failed to fetch\n' >&2
    exit 100
  fi
  count=0
  if [[ -f $APT_TEST_UPDATE_COUNT ]]; then read -r count < "$APT_TEST_UPDATE_COUNT"; fi
  count=$((count + 1))
  printf '%s\n' "$count" > "$APT_TEST_UPDATE_COUNT"
  if [[ " ${APT_TEST_STALL_UPDATES:-} " == *" $count "* ]]; then
    read -r _ < "$APT_TEST_FIFO"
  fi
fi
if [[ $args == *" --download-only "* ]]; then
  count=0
  if [[ -f $APT_TEST_DOWNLOAD_COUNT ]]; then read -r count < "$APT_TEST_DOWNLOAD_COUNT"; fi
  count=$((count + 1))
  printf '%s\n' "$count" > "$APT_TEST_DOWNLOAD_COUNT"
  if [[ " ${APT_TEST_STALL_DOWNLOADS:-} " == *" $count "* ]]; then
    read -r _ < "$APT_TEST_FIFO"
  fi
fi
STUB
chmod +x "$scratch/timeout" "$scratch/apt-get"
export PATH="$scratch:$PATH"

options='apt-get -o Acquire::Retries=2 -o Acquire::http::Timeout=25 -o Acquire::https::Timeout=25'
update_default="--kill-after=5s 30s $options update -o APT::Update::Error-Mode=any"
download_first="--kill-after=5s 60s $options install -y --no-install-recommends --download-only minisign jq"
download_second="--kill-after=5s 70s $options install -y --no-install-recommends --download-only minisign jq"
install_default="--kill-after=5s 75s $options install -y --no-install-recommends --no-download minisign jq"
update_own="--kill-after=5s 180s $options update -o APT::Update::Error-Mode=any"
download_own="--kill-after=5s 420s $options install -y --no-install-recommends --download-only minisign jq"
install_own="--kill-after=5s 180s $options install -y --no-install-recommends --no-download minisign jq"

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  exit 1
}

reset() {
  : > "$APT_TEST_LOG"
  rm -f "$APT_TEST_DOWNLOAD_COUNT" "$APT_TEST_UPDATE_COUNT"
  printf '%s\n' 'http://azure.archive.ubuntu.com/ubuntu/' > "$APT_MIRRORS_FILE"
}

expect_log() {
  diff -u <(printf '%s\n' "$@") "$APT_TEST_LOG" || fail 'unexpected apt-get calls'
}

# Too slow on the default mirror, then the switch to archive.ubuntu.com works.
reset
output=$(env APT_TEST_STALL_DOWNLOADS=1 "$script" minisign jq 2>&1) ||
  fail "switching install failed: $output"
[[ $(cat "$APT_MIRRORS_FILE") == 'https://archive.ubuntu.com/ubuntu/' ]] ||
  fail "mirror file was not switched: $(cat "$APT_MIRRORS_FILE")"
[[ $output == *'switching to https://archive.ubuntu.com/ubuntu/'* ]] ||
  fail "switch was not logged: $output"
expect_log "$update_default" "$download_first" "$update_default" "$download_second" "$install_default"

# The first mirror works without switching.
reset
output=$("$script" minisign jq 2>&1) || fail "normal install failed: $output"
[[ $output != *'switching to'* ]] || fail "switch logged on a working mirror: $output"
[[ $(cat "$APT_MIRRORS_FILE") == 'http://azure.archive.ubuntu.com/ubuntu/' ]] ||
  fail 'working default mirror was changed'
expect_log "$update_default" "$download_first" "$install_default"

# Both mirrors fail: the error names both.
reset
status=0
output=$(env APT_TEST_STALL_DOWNLOADS='1 2' "$script" minisign jq 2>&1) || status=$?
(( status == 124 )) || fail "expected timeout exit 124, got $status: $output"
[[ $output == *'both mirrors failed'* ]] || fail "both-mirrors error missing: $output"
[[ $output == *'http://azure.archive.ubuntu.com/ubuntu/'* &&
  $output == *'https://archive.ubuntu.com/ubuntu/'* ]] ||
  fail "failed error does not name both mirrors: $output"
expect_log "$update_default" "$download_first" "$update_default" "$download_second"

# An update failure that is not a timeout fails with apt's error and no switch.
reset
status=0
output=$(env APT_TEST_FAIL_UPDATE=1 "$script" minisign jq 2>&1) || status=$?
(( status == 100 )) || fail "expected update exit 100, got $status: $output"
[[ $output == *'E: Failed to fetch'* ]] || fail "apt's update error is missing: $output"
[[ $output == *'::error::apt-get update failed with exit 100 (limit 30s)'* ]] ||
  fail "update failure error is missing: $output"
[[ $(cat "$APT_MIRRORS_FILE") == 'http://azure.archive.ubuntu.com/ubuntu/' ]] ||
  fail 'failed update switched the mirror'
expect_log "$update_default"

# A slow update switches once; two slow updates fail naming both mirrors.
reset
status=0
output=$(env APT_TEST_STALL_UPDATES='1 2' "$script" update 2>&1) || status=$?
(( status == 124 )) || fail "expected update timeout exit 124, got $status: $output"
[[ $output == *'both mirrors failed'* ]] || fail "update both-mirrors error missing: $output"
[[ $(cat "$APT_MIRRORS_FILE") == 'https://archive.ubuntu.com/ubuntu/' ]] ||
  fail 'slow update did not switch the mirror'
expect_log "$update_default" "$update_default"

# A package that does not exist fails with apt's own error and no switch.
reset
status=0
output=$(env APT_TEST_MISSING=nonexistent "$script" nonexistent 2>&1) || status=$?
(( status == 100 )) || fail "expected apt exit 100, got $status: $output"
[[ $output == *'E: Unable to locate package nonexistent'* ]] ||
  fail "apt's own error is missing: $output"
[[ $(cat "$APT_MIRRORS_FILE") == 'http://azure.archive.ubuntu.com/ubuntu/' ]] ||
  fail 'missing package switched the mirror'
expect_log "$update_default" \
  "--kill-after=5s 60s $options install -y --no-install-recommends --download-only nonexistent"

# update then install, as the GNOME and Hyprland jobs call it, keeps their mirror.
reset
printf '%s\n' 'https://archive.ubuntu.com/ubuntu/' > "$APT_MIRRORS_FILE"
"$script" update
"$script" install minisign jq
[[ $(cat "$APT_MIRRORS_FILE") == 'https://archive.ubuntu.com/ubuntu/' ]] ||
  fail 'caller mirror was changed'
expect_log "$update_own" "$download_own" "$install_own"

# Unpacking and configuring are not cut off by the shorter download limit.
reset
output=$(env APT_TEST_SLOW_INSTALL=1 "$script" minisign jq 2>&1) ||
  fail "local install was cut off: $output"
expect_log "$update_default" "$download_first" "$install_default"
