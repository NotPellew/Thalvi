#!/usr/bin/env bash
# perf-ab's table from fixture samples, its latencies from a fixture metrics log, and its block in a PR
# description: added, replaced alone, and refused once edited by hand. Also what a run survives: a sandbox that fails
# to start a few times, and an app that does not say it listens after a paste. Needs no rig; fakes stand in for it and gh.
set -euo pipefail

# shellcheck source=.github/scripts/perf-ab
source "$(dirname "$0")/perf-ab"

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
status=0

check() {
  local label=$1 expected=$2 got=$3
  if [[ $got != "$expected" ]]; then
    printf 'FAIL %s\n--- expected\n%s\n--- got\n%s\n' "$label" "$expected" "$got" >&2
    status=1
  fi
}

# Two holds: the release is 4000 ms after the press at 1000 and 5000 ms after the press at 9000.
cat > "$scratch/metrics.jsonl" << 'LOG'
{"ts_ms":900,"event":"desktop_speech_load","outcome":"ok","duration_ms":700}
{"ts_ms":1005,"event":"desktop_host_call","outcome":"ok","call":"capture_target","duration_ms":5}
{"ts_ms":5290,"event":"desktop_hold_end","outcome":"released","duration_ms":4000}
{"ts_ms":5295,"event":"desktop_local_stt","outcome":"ok","duration_ms":1500}
{"ts_ms":5312,"event":"desktop_host_call","outcome":"ok","call":"deliver","duration_ms":15}
{"ts_ms":5800,"event":"desktop_host_call","outcome":"ok","call":"restore_clipboard","duration_ms":1}
{"ts_ms":9002,"event":"desktop_host_call","outcome":"ok","call":"capture_target","duration_ms":2}
{"ts_ms":14280,"event":"desktop_hold_end","outcome":"released","duration_ms":5000}
{"ts_ms":14298,"event":"desktop_host_call","outcome":"ok","call":"deliver","duration_ms":15}
{"ts_ms":14299,"event":"desktop_local_stt","outcome":"ok","duration_ms":1600}
LOG
check 'hold samples' $'model 1500\npaste 312\npaste 298\nmodel 1600' "$(hold_samples "$scratch/metrics.jsonl")"

samples() {
  local name=$1 build=$2 value
  shift 2
  for value in "$@"; do echo "$name $build $value"; done
}

{
  samples cpu base 1.8 1.7 2.2
  samples cpu head 1.7 1.6 1.8
  samples memory base 412 410 414
  samples memory head 418 418 418
  samples start base 2.31 2.30 2.34
  samples start head 2.29 2.29 2.30
  samples paste base 312 300 320 340
  samples paste head 298 290 300 312
  samples model base 1500 1500
  samples model head 1500.2 1500.2
} > "$scratch/samples"
table=$(report "$scratch/samples" abc123 'def456 + edits' 3)
check 'table' "Release builds in the Hyprland rig, median ± interquartile range over 3 round(s) with 3 holds each.

| case | base (abc123) | head (def456 + edits) | change |
| --- | ---: | ---: | ---: |
| idle CPU over 10 s listening | 1.8 % ±0.2 | 1.7 % ±0.1 | −0.1 |
| RSS + swap while listening | 412 MiB ±2 | 418 MiB ±0 | +6 |
| start → listening | 2.31 s ±0.02 | 2.29 s ±0.00 | −0.02 |
| release → pasted (the user's wait) | 316 ms ±16 | 299 ms ±7 | −17 |
| recognizer compute per hold (the model) | 1500 ms ±0 | 1500 ms ±0 | 0 |" "$table"

# One round has one start, so there is no spread to show.
for name in cpu memory start paste model; do samples "$name" base 2; samples "$name" head 3; done > "$scratch/samples"
check 'single sample' '| start → listening | 2.00 s | 3.00 s | +1.00 |' \
  "$(report "$scratch/samples" a b 1 | grep start)"

# A rig whose sandbox fails to start as often as asked, and whose app pastes each hold but answers no question
# about its state, which also reads `failed` after a harmless notice.
run=$scratch/run
mkdir -p "$run/out"
: > "$run/out/typed.txt"
: > "$run/out/mic.log"
# shellcheck disable=SC2329 # perf-ab calls it as its rig
fake_rig() {
  case $1 in
    up)
      echo up >> "$scratch/starts"
      (($(wc -l < "$scratch/starts") > failures)) || return 1
      echo "RUN_DIR=$run"
      ;;
    say) echo 'played clip' >> "$run/out/mic.log" && echo QUEUED=clip ;;
    ctl)
      case $3 in
        hold-start) echo '{"event":"desktop_transcription_ready"}' ;;
        hold-end)
          echo '{"event":"desktop_host_call","call":"deliver"}{"event":"desktop_local_stt"}'
          echo 'The blue umbrella.' >> "$run/out/typed.txt"
          ;;
        *) return 1 ;;
      esac >> "$scratch/holds.jsonl"
      ;;
  esac
}
rig=fake_rig
for failures in 0 4; do
  rm -f "$scratch/starts"
  check "sandbox after $failures failed starts" "$run" "$(start_sandbox)"
done
failures=5
rm -f "$scratch/starts"
if (start_sandbox) > /dev/null; then check 'every start fails' 'a failure' 'exit 0'; fi
hold "$scratch/holds.jsonl" 1
hold "$scratch/holds.jsonl" 2

# A gh that keeps the description in a file.
gh() {
  case "$1 $2 $3" in
    'pr view 7') [[ ! -e $scratch/offline ]] && cat "$scratch/body" ;;
    'pr edit 7') cat > "$scratch/body" ;;
    *) return 2 ;;
  esac
}

refused() {
  local label=$1 reason=$2 before got
  before=$(< "$scratch/body")
  # Its own shell keeps errexit, which a condition would switch off.
  set +e
  got=$(set -e; update_pr 7 'new table' 2>&1)
  local code=$?
  set -e
  [[ $code != 0 && $got == *"$reason"* ]] || check "$label" "a refusal: $reason" "exit $code: $got"
  check "$label keeps the description" "$before" "$(< "$scratch/body")"
}

printf 'Intro.\n' > "$scratch/body"
update_pr 7 "$table"
check 'block added' "Intro.

$(block_of "$table")" "$(< "$scratch/body")"

# GitHub's editor sends CRLF, and text after the block stays.
printf '%s\r\n' "Edited intro." '' > "$scratch/body"
block_of "$table" | sed 's/$/\r/' >> "$scratch/body"
printf '\n\r\nCloses #1.' >> "$scratch/body"
update_pr 7 'new table'
check 'block replaced' "Edited intro.

$(block_of 'new table')

Closes #1." "$(< "$scratch/body")"

written=$(< "$scratch/body")
echo "${written/new table/better table}" > "$scratch/body"
refused 'edited text' 'edited by hand'
echo "${written/new table/new table$'\n'}" > "$scratch/body"
refused 'added line' 'edited by hand'
echo "${written/"$block_end"/}" > "$scratch/body"
refused 'missing end' 'edited by hand'
echo "${written/"$block_start"/}" > "$scratch/body"
refused 'missing start' 'edited by hand'

echo "$written" > "$scratch/body"
touch "$scratch/offline"
refused 'unreadable description' ''

exit "$status"
