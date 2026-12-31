#!/usr/bin/env bash
# try-pr against a fake GitHub and a running fake Thalvi, with a home folder of its own.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
dir=$(mktemp -d)
trap 'rm -rf "${dir:?}"' EXIT
export STATE=$dir
mkdir -p "$dir/bin"

fail() { echo "FAIL $name: $*" >&2; exit 1; }

cat > "$dir/image" <<'APP'
#!/usr/bin/env bash
if [[ ${1:-} == quit ]]; then rm "$STATE/running"; else echo "$*" > "$STATE/started"; fi
APP
chmod +x "$dir/image"
sha=$(printf 'a%.0s' {1..40})
asset=Thalvi-pr12-aaaaaaa.AppImage
jq -n --arg name "$asset" --arg label "$asset at $sha" --arg digest "sha256:$(sha256sum "$dir/image" | cut -d' ' -f1)" \
  '{assets: [{$name, $label, $digest}]}' > "$dir/release"
jq -n --arg sha "$sha" '{state: "open", head: {$sha}}' > "$dir/pull"

cat > "$dir/bin/curl" <<'CURL'
#!/usr/bin/env bash
while [[ $# -gt 0 ]]; do
  case $1 in -o) out=$2; shift ;; https://*) url=$1 ;; esac
  shift
done
case $url in
  */pulls/12) cat "$STATE/pull" ;;
  */releases/tags/*) cp "$STATE/release" "$out"; printf 200 ;;
  *) cp "$STATE/image" "$out" ;;
esac
CURL
cat > "$dir/bin/pgrep" <<'PGREP'
#!/usr/bin/env bash
[[ -e $STATE/running ]]
PGREP
chmod +x "$dir"/bin/*

# try CONFIG: runs try-pr 12 in a new home with desktop.json holding CONFIG and Thalvi running.
try() {
  local home
  home=$(mktemp -d "$dir/home.XXXXXX")
  applications=$home/Applications
  settings=$home/.config/thalvi
  trial=$settings/desktop.pr-12.json
  mkdir -p "$applications" "$settings"
  cp "$dir/image" "$applications/Thalvi.AppImage"
  touch "$dir/running"
  : > "$dir/started"
  printf '%s' "$1" > "$settings/desktop.json"
  echo '{"records":["kept"]}' > "$settings/words.json"
  cp -r "$settings" "$home/before"
  code=0
  output=$(HOME=$home XDG_CONFIG_HOME=$home/.config PATH=$dir/bin:$PATH \
    "$root/.github/scripts/try-pr" 12 2>&1) || code=$?
  for file in desktop.json words.json; do
    cmp "$home/before/$file" "$settings/$file" || fail "the normal $file changed"
  done
}

started() {
  [[ $code == 0 && ! -e $dir/running ]] || fail "the trial did not start: $output"
  for ((attempt=0; attempt<100; attempt++)); do
    [[ ! -s $dir/started ]] || break
    sleep .1
  done
  [[ $(cat "$dir/started") == "$trial" ]] || fail 'the test build did not start with its own config'
  cmp "$settings/words.json" "${trial%.json}.words.json" || fail 'the trial has other words'
}

name='a config without a sync folder is used as it is'
for config in \
  '{ "recordings": {"audio": false, "audio": true} }' \
  '{ "recordings": {"audio": false, "audio": true}, "stt": {"words_folder": null} }'; do
  try "$config"
  started
  cmp "$settings/desktop.json" "$trial" || fail "the trial has another config than $config"
done

name='only the sync folder is removed'
try '{"look":"neon","stt":{"words_folder":"/sync","entries":[{"id":"a","tags":[]},{"id":"b","tags":[]}]},"none":null}'
started
[[ $(jq -c . "$trial") == '{"look":"neon","stt":{"entries":[{"id":"a","tags":[]},{"id":"b","tags":[]}]},"none":null}' ]] ||
  fail "$(cat "$trial")"

name='a sync folder that cannot be removed safely stops the trial before the normal app'
while IFS='|' read -r config message; do
  try "$config"
  [[ $code == 1 && $output == *"$message"* ]] || fail "$config ended with $code: $output"
  [[ -e $dir/running && ! -s $dir/started ]] || fail "$config stopped the normal app"
  left=$(cd "$settings" && echo * && cd "$applications" && echo *)
  [[ $left == $'desktop.json words.json\nThalvi.AppImage' ]] || fail "$config left $left"
done <<'CASES'
{"recordings":{"audio":false,"audio":true},"stt":{"words_folder":"/sync"}}|the field "recordings.audio" twice
{"recordings":{"audio":false,"\u0061udio":true},"stt":{"words_folder":"/sync"}}|the field "recordings.audio" twice
{"stt":{"words_folder":"/sync"},"stt":{"words_folder":null}}|the field "stt" twice
{"stt":{"words_folder":"/sync","words_folder":null}}|the field "stt.words_folder" twice
{"stt":{"words_folder":"/sync","entries":[{"id":"a"},{"id":"b","id":"c"}]}}|the field "stt.entries.1.id" twice
{"apps":{"T3 Code":{},"T3 Code":[]},"stt":{"words_folder":"/sync"}}|the field "apps.T3 Code" twice
{"stt":{"words_folder":"/sync"}|unclear whether word sync is on
CASES

echo 'try-pr tests passed'
