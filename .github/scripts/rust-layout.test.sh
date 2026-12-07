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

[[ $status == 0 ]] || exit 1
