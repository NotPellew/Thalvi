#!/usr/bin/env bash
set -euo pipefail

script="$(cd "$(dirname "$0")" && pwd)/rust-layout"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
status=0
fixture=0

# check WANT FILE...: lays out the files as crates/c/src/FILE, each given as `path=content`
# (\n expands), and runs the script on them.
# It must succeed when WANT is empty, otherwise fail with WANT in its output.
check() {
  local want=$1 dir="$work/$((++fixture))" out spec
  shift
  mkdir -p "$dir/crates/c/src"
  for spec in "$@"; do
    mkdir -p "$dir/crates/c/src/$(dirname "${spec%%=*}")"
    printf '%b' "${spec#*=}" >"$dir/crates/c/src/${spec%%=*}"
  done
  if out=$("$script" "$dir" 2>&1); then
    [[ -z $want ]] || { printf 'FAIL %s: succeeded, want %q\n' "$want" "$want" >&2; status=1; }
  elif [[ -z $want || $out != *"$want"* ]]; then
    printf 'FAIL want %q, got %q\n' "${want:-success}" "$out" >&2
    status=1
  fi
}

doc='//! A module.\n'
os_fn='#[cfg(target_os = "linux")]\nfn a() {}\n'

check 'crates/c/src/shared.rs:2: OS cfg in shared code: move the OS-specific part' "shared.rs=$doc$os_fn"
check '' "shared.rs=$doc"'#[cfg(windows)]\nmod w;\n#[cfg(target_os = "linux")]\npub(crate) use self::l as native;\n'
check '' "linux.rs=$doc$os_fn" "host/windows/place.rs=$doc$os_fn" "gnome/x.rs=$doc$os_fn"
check '' "shared.rs=$doc"'fn a() {}\n#[cfg(test)]\nmod tests {\n    #[cfg(unix)]\n    fn t() {}\n}\n#[cfg(test)]\nmod more;\n'
check 'inline test module is not the end of the file' "shared.rs=$doc"'#[cfg(test)]\nmod tests {\n}\nfn after() {}\n'
check 'shared.rs:2: OS cfg in shared code' "shared.rs=$doc"'fn a() -> bool { cfg!(unix) }\n'
check '' "main.rs=$doc"'#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]\n'
check 'shared.rs:1: the file does not start with a' 'shared.rs=fn a() {}\n'
check 'lib.rs:3: lib.rs holds more than module declarations' "lib.rs=${doc}pub mod a;\nfn b() {}\n"
check '' "lib.rs=$doc"'#[cfg(test)]\nmod x;\n' "x.rs=$doc$os_fn"
check '' "lib.rs=$doc"'#[cfg(test)]\nmod x;\n' "x.rs=$doc"'mod y;\n' "x/y.rs=$doc$os_fn"
check 'crates/c/src/x.rs:2: OS cfg in shared code' "lib.rs=$doc"'mod x;\n' "x.rs=$doc$os_fn"
check 'crates/c/src/x.rs:2: OS cfg in shared code' \
  "lib.rs=$doc"'#[cfg(test)]\nmod x;\n' "main.rs=$doc"'mod x;\n' "x.rs=$doc$os_fn"
check 'crates/c/src/x.rs:2: OS cfg in shared code' \
  "lib.rs=$doc"'#[cfg(test)]\nmod x;\n' "main.rs=$doc"'mod r#x;\n' "x.rs=$doc$os_fn"
check '' "shared.rs=$doc"'#[cfg(test)]\nmod tests {\n    mod x;\n}\n' "shared/tests/x.rs=$doc$os_fn"

# check_tree WANT FILE...: lays the files out in a fresh tree, each given as `path=content`
# (\n expands), and runs the script on it; same contract as check.
check_tree() {
  local want=$1 dir="$work/$((++fixture))" out spec
  shift
  mkdir -p "$dir"
  git init -q "$dir"
  for spec in "$@"; do
    mkdir -p "$dir/$(dirname "${spec%%=*}")"
    printf '%b' "${spec#*=}" >"$dir/${spec%%=*}"
  done
  if out=$("$script" "$dir" 2>&1); then
    [[ -z $want ]] || { printf 'FAIL %s: succeeded, want %q\n' "$want" "$want" >&2; status=1; }
  elif [[ -z $want || $out != *"$want"* ]]; then
    printf 'FAIL want %q, got %q\n' "${want:-success}" "$out" >&2
    status=1
  fi
}

pkg='[package]\nname = "c"\nedition.workspace = true\nversion.workspace = true\npublish.workspace = true\nlicense.workspace = true\n'
lints='[lints]\nworkspace = true\n'
deps_ok='[dependencies]\nserde.workspace = true\nlocal = { path = "../local" }\n[dev-dependencies]\nproptest.workspace = true\n[build-dependencies]\ntauri-build.workspace = true\n[target."cfg(windows)".dependencies]\nwin.workspace = true\n'
good_toml="${pkg}${lints}${deps_ok}"

check_tree '' "crates/c/Cargo.toml=$good_toml"
check_tree '' "crates/c/Cargo.toml=$good_toml" '.gitignore=node_modules/\n' \
  'crates/c/ui/node_modules/native-addon/Cargo.toml=[package]\nname = "native-addon"\n'
check_tree '' "crates/c/Cargo.toml=${pkg}${lints}[dependencies]\nort = { workspace = true, features = [\"webgpu\"] }\n"
check_tree 'crates/ must be flat' "crates/a/b/Cargo.toml=$good_toml"
check_tree 'crate directory name must equal' "crates/other/Cargo.toml=$good_toml"
check_tree 'lints are managed at the workspace root' "crates/c/Cargo.toml=${pkg}${deps_ok}"
check_tree 'package.version must use workspace = true' "crates/c/Cargo.toml=[package]\nname = \"c\"\nedition.workspace = true\nversion = \"0.1.0\"\npublish.workspace = true\nlicense.workspace = true\n${lints}${deps_ok}"
check_tree 'foo sets a version directly' "crates/c/Cargo.toml=${pkg}${lints}[dependencies]\nfoo = \"1.0\"\n"
check_tree 'serde sets version:' "crates/c/Cargo.toml=${pkg}${lints}[dependencies]\nserde = { version = \"1.0\" }\n"
check_tree 'does not inherit from workspace' "crates/c/Cargo.toml=${pkg}${lints}[dependencies]\nbar = { optional = true }\n"
check_tree 'pp sets a version directly' "crates/c/Cargo.toml=${pkg}${lints}[dev-dependencies]\npp = \"2.0\"\n"
check_tree 'bb sets version:' "crates/c/Cargo.toml=${pkg}${lints}[build-dependencies]\nbb = { version = \"2.0\" }\n"
check_tree 'win sets a version directly' "crates/c/Cargo.toml=${pkg}${lints}[target.\"cfg(windows)\".dependencies]\nwin = \"1.0\"\n"

# lines N: the content of an N-line module, for a `path=content` spec.
lines() {
  local i
  printf '%s' "$doc"
  for ((i = 1; i < $1; i++)); do printf '%s' '//\n'; done
}

big='crates/c/src/big.rs'
test_lib="crates/c/src/lib.rs=$doc"'#[cfg(test)]\nmod x;\n'
split='split it by concern, one file per thing a reader looks for'

check_tree '' "$big=$(lines 1000)"
check_tree "$big:1: 1001 lines, over the cap of 1000: $split; do not make it fit by cutting comments, joining lines or moving code into an unrelated file" \
  "$big=$(lines 1001)"
check_tree '' "crates/c/tests/it.rs=$(lines 1500)"
check_tree "crates/c/tests/it.rs:1: 1501 lines, over the cap of 1500: $split" "crates/c/tests/it.rs=$(lines 1501)"
check_tree '' "$test_lib" "crates/c/src/x.rs=$(lines 1500)"
check_tree "crates/c/src/x.rs:1: 1501 lines, over the cap of 1500: $split" "$test_lib" "crates/c/src/x.rs=$(lines 1501)"

limits='.github/scripts/file-sizes.toml'
listed="$limits=# Limits.\n\"$big\" = "

check_tree '' "$big=$(lines 1200)" "${listed}1200\n"
check_tree '' "$big=$(lines 1100)" "${listed}1200\n"
check_tree "$big:1: 1201 lines, over its limit of 1200: $split, or raise the limit in $limits and name that under Guard changes in the PR" \
  "$big=$(lines 1201)" "${listed}1200\n"
check_tree "$big:1: 1099 lines, more than 100 under its limit of 1200: lower the limit in $limits to 1099" \
  "$big=$(lines 1099)" "${listed}1200\n"
check_tree "$big:1: 1000 lines, at or under its cap of 1000: remove its entry from $limits" \
  "$big=$(lines 1000)" "${listed}1050\n"
check_tree "$big:1: no such Rust file: remove its entry from $limits" "${listed}1200\n"
for limit in 0 -1 1200.5 true '"1200"'; do
  check_tree "$limits:2: not a limit: write one \`\"path\" = lines\` per line" "$big=$(lines 1200)" "$listed$limit\n"
done
check_tree "$limits:3: the path is listed twice: keep one entry" \
  "$big=$(lines 1200)" "${listed}1200\n\"$big\" = 1200\n"


# modules DIR N: `path=content` specs for N modules directly in DIR.
modules() {
  local i
  for ((i = 1; i <= $2; i++)); do printf '%s\n' "$1/m$i.rs=$doc"; done
}

src='crates/c/src'
folder="$limits=# Limits.\n\"$src\" = "
group='move related files into a module folder named after their AGENTS.md area'
mapfile -t at_cap < <(modules "$src" 40)
mapfile -t over_cap < <(modules "$src" 41)
mapfile -t at_limit < <(modules "$src" 45)
mapfile -t over_limit < <(modules "$src" 46)
mapfile -t under_limit < <(modules "$src" 44)
mapfile -t tests_over < <(modules crates/c/tests 41)

check_tree '' "${at_cap[@]}"
check_tree "$src: 41 Rust files, over the cap of 40: $group; do not merge unrelated files or add a \`util/\`-style folder to fit" \
  "${over_cap[@]}"
check_tree 'crates/c/tests: 41 Rust files, over the cap of 40' "${tests_over[@]}"
check_tree '' "${at_limit[@]}" "${folder}45\n"
check_tree "$src: 46 Rust files, over its limit of 45: $group, or raise the limit in $limits and name that under Guard changes in the PR" \
  "${over_limit[@]}" "${folder}45\n"
check_tree "$src: 44 Rust files, under its limit of 45: lower the limit in $limits to 44" "${under_limit[@]}" "${folder}45\n"
check_tree "$src: 40 Rust files, at or under its cap of 40: remove its entry from $limits" "${at_cap[@]}" "${folder}41\n"
check_tree "$src: limit of 40 at or under the cap of 40: remove its entry from $limits" "${over_cap[@]}" "${folder}40\n"
check_tree "crates/c/gone: no folder with Rust files directly in it: remove its entry from $limits" "$limits=\"crates/c/gone\" = 45\n"

[[ $status == 0 ]] || exit 1
