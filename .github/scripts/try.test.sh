#!/usr/bin/env bash
# try against a local origin and a fake GitHub that runs the last step of try.yml on the uploaded commit.
# shellcheck disable=SC2016 # the commands under test expand their own words
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export SCRIPT=$dir/try
export STATE=$dir/state
origin=$dir/github.com/demo/demo.git
mkdir -p "$dir/bin" "$STATE"
case $(uname -s) in Linux) here=linux there=windows ;; *) here=windows there=linux ;; esac

awk '
  /^      - name: / { step = $0 ~ /name: Run the command$/; body = 0 }
  body { sub(/^          /, ""); print }
  step && /^        run: \|$/ { body = 1 }
' "$root/.github/workflows/try.yml" > "$STATE/step"
grep -q 'bash -c' "$STATE/step" || { echo 'FAIL try.yml has no step "Run the command"' >&2; exit 1; }

cat > "$dir/bin/gh" <<'GH'
#!/usr/bin/env bash
set -euo pipefail
case "$*" in
  *'/dispatches '*)
    for arg in "$@"; do
      case $arg in ref=*) ref=${arg#ref=} ;; 'inputs[id]='*) id=${arg#*=} ;; 'inputs[os]='*) echo "${arg#*=}" > "$STATE/os" ;; esac
    done
    cat > "$STATE/command"
    [[ ! -e $STATE/edit-the-script ]] || printf '"' > "$SCRIPT"
    git clone -q --branch "$ref" "$ORIGIN" "$STATE/machine" 2> /dev/null
    (
      cd "$STATE/machine"
      COMMAND=$(cat "$STATE/command") ID=$id GITHUB_ENV=$STATE/env bash -e -o pipefail "$STATE/step"
    ) > "$STATE/output" 2>&1 || true
    sed 's/^/try\tRun the command\t2026-01-01T00:00:00.0000000Z /' "$STATE/output" > "$STATE/log"
    [[ ! -e $STATE/lose-origin ]] || mv "$ORIGIN" "$ORIGIN.away"
    if [[ -e $STATE/kill-at-dispatch ]]; then
      kill -TERM "$(cat "$STATE/pid")"
      exit 1
    fi
    echo 42
    ;;
  *'/workflows/try.yml/runs?'*) cat "$STATE/active" ;;
  # Like GitHub, it knows a new run only at the second call.
  *'/runs?branch='*) if [[ -e $STATE/listed ]]; then echo 42; else touch "$STATE/listed"; fi ;;
  *'/runs/42/cancel')
    if [[ ! -e $STATE/queued ]]; then
      touch "$STATE/queued"
      echo 'gh: Cannot cancel a workflow run that has not been queued yet. (HTTP 409)' >&2
      exit 1
    fi
    touch "$STATE/cancelled"
    ;;
  *'/runs/42/jobs '*)
    if [[ -e $STATE/kill-at-jobs ]]; then
      kill -TERM "$(cat "$STATE/pid")"
      printf -- '-\tin_progress\t-\tRun the command\n'
    else
      printf '7\tcompleted\t%s\t-\n' "$(cat "$STATE/conclusion")"
    fi
    ;;
  'run view --job 7 --log') cat "$STATE/log" ;;
  *'/check-runs/7/annotations '*) cat "$STATE/notes" ;;
  *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
GH
cat > "$dir/bin/dev-job" <<'DEVJOB'
#!/usr/bin/env bash
if [[ $1 == slots ]]; then
  cat "$STATE/slots"
else
  pwd > "$STATE/local"
  while [[ $1 != -- ]]; do shift; done
  "${@:2}"
fi
DEVJOB
printf '#!/usr/bin/env bash\n' > "$dir/bin/sleep"
cp "$dir/bin/sleep" "$dir/bin/gitleaks"
chmod +x "$dir/bin/"*
export PATH=$dir/bin:$PATH ORIGIN=$origin

git init -q --bare "$origin"
git init -q -b main "$dir/work"
cd "$dir/work"
git config user.email test@example.com
git config user.name test
git config core.autocrlf false
git remote add origin "$origin"
mkdir -p .github/workflows sub
touch .github/workflows/try.yml sub/file
echo old > tracked
echo old > removed
git add -A
git commit -qm base
git push -q origin main

status=0
flunk() {
  printf 'FAIL %s: %s\n' "$name" "$1" >&2
  sed 's/^/    /' "$STATE/stderr" >&2
  status=1
}

# Each case starts with a taken build slot, no active run and a job that ends well.
start() {
  name=$1
  rm -rf "$STATE"/{machine,local,command,cancelled,listed,queued,lose-origin,edit-the-script,kill-at-*}
  cp "$root/.github/scripts/try" "$SCRIPT"
  echo 'build slot 0: held by someone' > "$STATE/slots"
  echo 0 > "$STATE/active"
  echo success > "$STATE/conclusion"
  : > "$STATE/notes"
}

# try WANT_EXIT ARG... ; leaves its output in $out.
try() {
  local want=$1 got=0
  shift
  out=$(bash -c 'echo $$ > "$STATE/pid"; exec "$0" "$@"' "$SCRIPT" "$@" 2> "$STATE/stderr") || got=$?
  [[ $got == "$want" ]] || flunk "exit $got, want $want"
  [[ -z $(git ls-remote origin 'refs/heads/try/*') ]] || flunk 'a try branch is left'
}

says() { [[ $(cat "$STATE/stderr") == *"$1"* ]] || flunk "stderr lacks '$1'"; }
ran_on() {
  local got=nowhere
  if [[ -e $STATE/local ]]; then got=here; elif [[ -e $STATE/command ]]; then got=$(cat "$STATE/os"); fi
  [[ $got == "$1" ]] || flunk "ran on $got, want $1"
}

start 'arguments arrive unchanged and set nothing for later steps'
args=('a b' "it's" '"q"' '$HOME; exit 9' '`id`' '$(id)' $'two\nlines' '/usr/bin' '%PATH%' '' '*' '::warning::x')
try 0 -- printf '<%s>\n' "${args[@]}"
[[ $out == "$(printf '<%s>\n' "${args[@]}")" ]] || flunk "got $out"
first=$(head -n 1 "$STATE/output") last=$(tail -n 1 "$STATE/output")
[[ $first == ::stop-commands::?* && $last == "::${first#::stop-commands::}::" ]] || flunk 'the runner would act on the output'
start 'arguments arrive unchanged here too'
echo 'build slot 0: free' > "$STATE/slots"
try 0 -- printf '<%s>\n' "${args[@]}"
[[ $out == "$(printf '<%s>\n' "${args[@]}")" ]] || flunk "got $out"
ran_on here
start 'the runner files are out of reach'
try 0 -- bash -c 'echo "${GITHUB_ENV-unset} ${COMMAND-unset}"'
[[ $out == 'unset unset' ]] || flunk "got $out"

start 'a failing command gives its output and its exit code'
echo failure > "$STATE/conclusion"
try 101 -- bash -c 'echo "test x ... FAILED"; echo why >&2; exit 101'
[[ $out == $'test x ... FAILED\nwhy' ]] || flunk "got $out"
start 'output without a last line break stays whole'
try 0 -- printf 'one\n\ntwo'
[[ $out == $'one\n\ntwo' ]] || flunk "got $out"
start 'colors are dropped, however gh writes them'
try 0 -- printf '\033[1mred\033[0m ^[[31mtoo^[[0m\n'
[[ $out == 'red too' ]] || flunk "got $out"
start 'the command runs in the folder of the call'
cd sub && try 0 -- ls && cd ..
[[ $out == file ]] || flunk "got $out"
start 'also when five active runs keep it here'
echo 5 > "$STATE/active"
cd sub && try 0 -- ls && cd ..
[[ $out == file ]] || flunk "got $out"
ran_on here

start 'edits, deletions and staged files are uploaded without a trace here'
echo secret-draft > draft
git add draft
git commit -qm 'unpushed commit'
git rm -q draft
git commit -qm 'without the draft'
echo new > tracked
rm removed
echo staged > added
git add added
before=$(git rev-parse HEAD; git status --porcelain; sha256sum .git/index tracked added)
export TZ=Etc/GMT-5
try 0 -- bash -c 'cat tracked added; ls; git log --format="%an %ae %cn %ce"; git log -1 --date=format:%z --format="%ad %cd"'
unset TZ
[[ $out == $'new\nstaged\nadded\nsub\ntracked\ntry try@example.invalid try try@example.invalid
test test@example.com test test@example.com\n+0000 +0000' ]] || flunk "got $out"
[[ $(git rev-parse HEAD; git status --porcelain; sha256sum .git/index tracked added) == "$before" ]] ||
  flunk 'the branch, index or working tree changed'

start 'an edit of the script during the run does not break the call'
touch "$STATE/edit-the-script"
try 0 -- echo unharmed
[[ $out == unharmed ]] || flunk "got $out"

start 'an untracked file stops it before the upload'
touch 'my notes'
try 120 -- true
says 'my notes'
ran_on nowhere
rm 'my notes'

start 'a secret stops it before the upload'
printf '#!/usr/bin/env bash\nexit 1\n' > "$dir/bin/gitleaks"
try 120 -- true
ran_on nowhere
printf '#!/usr/bin/env bash\n' > "$dir/bin/gitleaks"

# where SLOTS ACTIVE WANT_EXIT WANT_PLACE ARG...
where() {
  start "slot $1, $2 active runs: ${*:5}"
  echo "build slot 0: $1" > "$STATE/slots"
  echo "$2" > "$STATE/active"
  try "$3" "${@:5}"
  ran_on "$4"
}
where free 0 0 here -- true
where 'held by x' 0 0 "$here" -- true
where 'held by x' 0 0 here --local -- true
where free 0 0 "$here" --github -- true
where free 0 0 "$there" --os "$there" -- true
where free 0 2 nowhere --os "$there" --local -- true
where free 0 127 "$here" -- .github/scripts/gates docs
where free 0 127 "$here" -- env TESTS=none .github/scripts/gates desktop-linux
where free 4 0 "$here" --github -- true
where free 5 120 nowhere --github -- true
where free 5 120 nowhere -- .github/scripts/gates docs
where 'held by x' 5 0 here -- true
printf '#!/usr/bin/env bash\n' > "$dir/bin/npm"
chmod +x "$dir/bin/npm"
where free 0 0 "$here" -- npm run layout
where free 0 0 here -- npm run typecheck
start 'the Linux dev-job names its slots differently'
echo 'slot 1/1: free' > "$STATE/slots"
try 0 -- true
ran_on here

start 'a branch it could not delete is named'
touch "$STATE/lose-origin"
"$SCRIPT" -- true > /dev/null 2> "$STATE/stderr" || flunk "exit $?"
mv "$origin.away" "$origin"
says 'could not delete the branch try/'
git push -q origin --delete "$(git ls-remote origin 'refs/heads/try/*' | cut -f 2)"

start 'a cancelled run'
echo cancelled > "$STATE/conclusion"
sed -i 's/^printf .*ends with.*$/exit 1/' "$STATE/step"
try 122 -- echo partial
[[ $out == partial ]] || flunk "got $out"
start 'a run over the time limit'
echo cancelled > "$STATE/conclusion"
echo 'The job has exceeded the maximum execution time of 45m0s' > "$STATE/notes"
try 124 -- true
start 'a run that failed outside the command'
echo failure > "$STATE/conclusion"
echo 'No space left on device' > "$STATE/notes"
try 123 -- true
says 'No space left on device'

for moment in dispatch jobs; do
  start "a signal at $moment"
  touch "$STATE/kill-at-$moment"
  try 143 -- true
  [[ -e $STATE/cancelled ]] || flunk 'the run was not cancelled'
done

start 'branches of killed calls go after a day'
young=try/$(date -u +%Y%m%dT%H%M%S)-00000000
git push -q origin main:refs/heads/try/20200101T000000-00000000 "main:refs/heads/$young" main:refs/heads/try/mine 2> /dev/null
bash "$root/.github/scripts/try" -- true > /dev/null 2>&1 || true
left=$(git ls-remote origin 'refs/heads/try/*' | cut -f 2 | paste -sd ' ')
[[ $left == "refs/heads/$young refs/heads/try/mine" ]] || flunk "left $left"

exit "$status"
