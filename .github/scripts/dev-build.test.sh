#!/usr/bin/env bash
set -euo pipefail

script=$(cd "$(dirname "$0")" && pwd)/dev-build
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
mkdir packages
touch packages/latest.json

# A GitHub with the files `tags` (TAG SHA) and `releases` (TAG), and `main`, the commit main is on. Each commit has
# its own workflow files, so the token may only tag main's commit or name it as a release's target.
gh() {
  local tag sha
  refuse() {
    echo 'gh: Resource not accessible by integration (HTTP 403)' >&2
    return 1
  }
  case "$1 $2" in
    'api repos/example/thalvi/git/refs')
      [[ $3 == -f && $4 == ref=refs/tags/* && $5 == -f && $6 == sha=* ]] || return 2
      tag=${4#ref=refs/tags/} sha=${6#sha=}
      [[ $sha == "$(<main)" ]] || { refuse; return; }
      echo "$tag $sha" >>tags
      ;;
    'api repos/example/thalvi/contents/.github?ref='*)
      sha=${2#*ref=}
      [[ $sha != main ]] || sha=$(<main)
      jq -rn --arg sha "workflows-$sha" "[{name: \"workflows\", sha: \$sha}] | $4"
      ;;
    'api repos/example/thalvi/git/matching-refs/tags/'*)
      jq -Rn --arg prefix "${2##*/}" '[inputs | split(" ")[0] | select(startswith($prefix)) | {ref: "refs/tags/\(.)"}]' tags |
        jq -r "$4"
      ;;
    'api --method')
      [[ $3 == DELETE ]] || return 2
      tag=${4#repos/example/thalvi/git/refs/tags/}
      grep -q "^$tag " tags || return 1
      sed -i "/^$tag /d" tags
      ;;
    'release create')
      tag=$3
      if [[ " $* " == *' --target '* ]] && [[ $SHA != "$(<main)" ]]; then refuse; return; fi
      if [[ " $* " == *' --verify-tag '* ]]; then grep -q "^$tag " tags || return 1; fi
      [[ " $* " == *' packages/latest.json '* && " $* " == *' --prerelease --latest=false '* ]] || return 2
      echo "$tag" >>releases
      ;;
    'release list')
      jq -Rn '[inputs | {tagName: ., isDraft: false}]' releases | jq -r "${*: -1}"
      ;;
    *) return 2 ;;
  esac
}
export -f gh
export GITHUB_REPOSITORY=example/thalvi VERSION=0.1.6-dev.23 TAG=desktop-v0.1.6-dev.23 SHA=built

fail() {
  printf 'FAIL %s\n' "$1" >&2
  exit 1
}

# start COMMIT: main is on COMMIT, and a longer-numbered build is already out.
start() {
  echo "$1" >main
  echo "${TAG}5 older" >tags
  echo "${TAG}5" >releases
}

expect() {
  [[ $(<tags) == "$2" ]] || fail "$1: tags are [$(<tags)], want [$2]"
  [[ $(<releases) == "$3" ]] || fail "$1: releases are [$(<releases)], want [$3]"
}

older="${TAG}5 older"
tagged="$older"$'\n'"$TAG built"
published="${TAG}5"$'\n'"$TAG"

start built
"$script" tag
expect created "$tagged" "${TAG}5"
[[ -z $("$script" check) ]] || fail 'check: warned although main has the same workflows'

echo changed >main
[[ $("$script" check) == '::warning::main has changed its workflows'* ]] || fail 'check: no warning after main changed its workflows'
"$script" publish
expect 'published after main changed its workflows' "$tagged" "$published"
"$script" untag >/dev/null
expect 'untag after publishing' "$tagged" "$published"

start built
"$script" tag
"$script" untag >/dev/null
expect rejected "$older" "${TAG}5"
"$script" untag
expect 'rejected again' "$older" "${TAG}5"

start changed
if out=$("$script" tag 2>/dev/null) || [[ $out != '::error::'*'start a new development build.' ]]; then
  fail "tag refused: got [$out]"
fi
expect 'tag refused' "$older" "${TAG}5"
