#!/usr/bin/env bash
# Exercises try-app's arguments, AT-SPI name matching, check failures, build staleness and down after an
# interrupted up, with stubs instead of a compositor and a Cargo build.
set -uo pipefail

scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
real_try="$scripts/try-app"
real_helper="$scripts/try-app-atspi.py"
scratch=$(mktemp -d)
status=0
background=()

# shellcheck disable=SC2329  # invoked by the EXIT trap
cleanup() {
  local pid
  for pid in "${background[@]}"; do
    kill -9 "$pid" 2>/dev/null || true
  done
  rm -rf -- "$scratch"
}
trap cleanup EXIT

pass() { printf 'PASS %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1" >&2; status=1; }

expect_status() {
  local expected=$1 description=$2
  shift 2
  local out rc=0
  out=$("$@" 2>&1) || rc=$?
  if [ "$rc" = "$expected" ]; then
    pass "$description"
  else
    printf '%s\n' "$out" >&2
    fail "$description (exit $rc, wanted $expected)"
  fi
}

test_arguments() {
  local out rc
  out=$(bash "$real_try" 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 2 ] && printf '%s' "$out" | grep -q '^usage: try-app check'; then
    pass 'try-app with no command prints usage and exits 2'
  else
    fail "try-app with no command (exit $rc)"
  fi
  out=$(bash "$real_try" bogus 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 2 ]; then pass 'try-app rejects an unknown command'; else fail 'try-app accepted an unknown command'; fi
  out=$(bash "$real_try" check --desktop nope 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'unknown desktop'; then
    pass 'check rejects an unknown desktop'
  else
    fail "check --desktop nope (exit $rc)"
  fi
  out=$(bash "$real_try" up --desktop nope 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'unknown desktop'; then
    pass 'up rejects an unknown desktop'
  else
    fail "up --desktop nope (exit $rc)"
  fi
  expect_status 1 'press without a name fails' bash "$real_try" press
  expect_status 1 'type without text fails' bash "$real_try" type 'Entries to keep'
  expect_status 1 'look with an extra argument fails' bash "$real_try" look extra
  expect_status 1 'down with an extra argument fails' bash "$real_try" down extra
  out=$(bash "$real_try" feed "$scratch/missing.wav" 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'no WAV file'; then
    pass 'feed names a missing WAV file'
  else
    fail "feed missing.wav (exit $rc)"
  fi
  expect_status 1 'up --config without a file fails' bash "$real_try" up --config
}

write_fake_gi() {
  local dir=$1
  mkdir -p "$dir/gi/repository"
  cat > "$dir/gi/__init__.py" <<'EOF'
def require_version(*_args):
    pass
EOF
  cat > "$dir/gi/repository/__init__.py" <<'EOF'
import json
import os


class State:
    def __init__(self, name):
        self.value_nick = name


class StateSet:
    def __init__(self, names):
        self._states = [State(name) for name in names]

    def get_states(self):
        return self._states


def _selected_map():
    path = os.environ.get("FAKE_GI_SELECTED_FILE")
    if not path:
        return {}
    try:
        with open(path) as handle:
            return json.load(handle)
    except (OSError, ValueError):
        return {}


class Accessible:
    def __init__(self, role, name, states=None, text=None, children=None, group=None, state_key=None):
        self.role = role
        self.name = name
        self.states = list(states or [])
        self.text = text
        self.children = list(children or [])
        for child in self.children:
            child.parent = self
        self.parent = None
        self.group = group if group is not None else [self]
        self.state_key = state_key

    def get_role_name(self):
        return self.role

    def get_name(self):
        return self.name

    def get_parent(self):
        return self.parent

    def get_child_count(self):
        return len(self.children)

    def get_child_at_index(self, index):
        if 0 <= index < len(self.children):
            return self.children[index]
        return None

    def get_state_set(self):
        return StateSet(self.states)

    def get_text_iface(self):
        return True if self.text is not None else None

    def get_value_iface(self):
        return None

    def get_component_iface(self):
        return True

    def get_n_actions(self):
        return len(self.action_names())

    def action_names(self):
        if self.role == "table cell":
            return ["expand or contract", "edit", "activate"]
        if self.role == "combo box":
            return ["select"]
        return ["press"]

    def get_action_name(self, index):
        return self.action_names()[index]

    def toggle_checked(self):
        if "checked" in self.states:
            self.states.remove("checked")
        else:
            self.states.append("checked")
        path = os.environ.get("FAKE_GI_STATE")
        if path:
            with open(path, "w") as handle:
                handle.write("on" if "checked" in self.states else "off")


class Text:
    @staticmethod
    def get_character_count(accessible):
        return len(accessible.text or "")

    @staticmethod
    def get_text(accessible, start, count):
        return (accessible.text or "")[start:start + count]


class Value:
    @staticmethod
    def get_current_value(accessible):
        return 0


class Action:
    @staticmethod
    def do_action(accessible, _index):
        if accessible.role == "toggle button":
            accessible.toggle_checked()
            return True
        if accessible.role == "table cell":
            for sibling in accessible.group:
                if "selected" in sibling.states:
                    sibling.states.remove("selected")
            accessible.states.append("selected")
            path = os.environ.get("FAKE_GI_SELECTED_FILE")
            if path:
                selected = _selected_map()
                selected[accessible.state_key] = accessible.name
                with open(path, "w") as handle:
                    json.dump(selected, handle)
            return True
        if accessible.role in ("button", "radio button", "combo box", "entry"):
            return True
        return False


class Component:
    @staticmethod
    def grab_focus(_accessible):
        return True


def _options(key, names, selected):
    options = []
    for option_name in names:
        states = ["transient", "selectable"]
        if option_name == selected:
            states.append("selected")
        options.append(Accessible("table cell", option_name, states, state_key=key))
    for option in options:
        option.group = options
    return options


class Atspi:
    _wake_states = ["checkable", "showing"]
    _state_path = os.environ.get("FAKE_GI_STATE")
    if _state_path:
        try:
            with open(_state_path) as _handle:
                if _handle.read().strip() == "on":
                    _wake_states.append("checked")
        except OSError:
            pass
    wake = Accessible("toggle button", "Wake sound", _wake_states)
    copies = [
        Accessible("button", "Copy", ["showing"]),
        Accessible("button", "Copy", ["showing"]),
    ]
    entries = Accessible("entry", "Entries to keep", ["editable", "showing"], text="200")
    _selected = _selected_map()
    _theme_options = _options("theme", ["System", "Light", "Dark"], _selected.get("theme", "System"))
    _app_options = _options(
        "app",
        ["Everywhere", "Your own model folder\u2026"],
        _selected.get("app", "Everywhere"),
    )
    theme = Accessible("combo box", "Theme", ["showing"], children=[
        Accessible("tree table", "", ["showing"], children=_theme_options),
    ])
    app_choice = Accessible("combo box", "App for this replacement", ["showing"], children=[
        Accessible("tree table", "", ["showing"], children=_app_options),
    ])
    frame = Accessible("frame", "Thalvi settings", ["showing"], children=[
        Accessible("entry", "Search settings", ["editable", "showing"], text=""),
        Accessible("button", "Overlay & sounds", ["showing"]),
        wake,
        copies[0],
        copies[1],
        entries,
        theme,
        app_choice,
    ])
    app = Accessible("application", "app-bin", children=[frame])
    desktop = Accessible("application", "desktop", children=[app])

    @staticmethod
    def get_desktop(_index):
        return Atspi.desktop


Atspi.Text = Text
Atspi.Value = Value
Atspi.Action = Action
Atspi.Component = Component
EOF
}

test_atspi_matching() {
  local fakegi="$scratch/fakegi" out rc
  write_fake_gi "$fakegi"
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" look 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && printf '%s\n' "$out" | grep -q 'switch      Wake sound  off' &&
    printf '%s\n' "$out" | grep -q 'text field  Entries to keep  200' &&
    printf '%s\n' "$out" | grep -q 'drop-down   Theme  System' &&
    printf '%s\n' "$out" | grep -q 'drop-down   App for this replacement  Everywhere'; then
    pass 'AT-SPI look prints switch, values and both drop-downs'
  else
    printf '%s\n' "$out" >&2
    fail "AT-SPI look (exit $rc)"
  fi
  local statefile="$scratch/fake-gi-state"
  out=$(PYTHONPATH="$fakegi" FAKE_GI_STATE="$statefile" python3 "$real_helper" press 'Wake sound' 2>&1) && rc=0 || rc=$?
  local after
  after=$(PYTHONPATH="$fakegi" FAKE_GI_STATE="$statefile" python3 "$real_helper" look 2>&1)
  if [ "$rc" = 0 ] && printf '%s\n' "$out" | grep -q 'pressed: Wake sound' &&
    printf '%s\n' "$after" | grep -q 'switch      Wake sound  on'; then
    pass 'AT-SPI press flips a control'
  else
    fail "AT-SPI press (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" press 'Nope' 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'no control named "Nope"' &&
    printf '%s' "$out" | grep -q 'Wake sound' && printf '%s' "$out" | grep -q 'Entries to keep'; then
    pass 'AT-SPI press with no match exits 1 and lists the control names'
  else
    fail "AT-SPI press no match (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" press 'Copy' 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'several controls match "Copy"'; then
    pass 'AT-SPI press with several matches exits 1 and lists them'
  else
    fail "AT-SPI press several matches (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" focus 'Entries to keep' 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && printf '%s' "$out" | grep -q 'text field'; then
    pass 'AT-SPI focus names the field kind'
  else
    fail "AT-SPI focus (exit $rc)"
  fi
  expect_status 0 'AT-SPI wait-value accepts the field value' env PYTHONPATH="$fakegi" python3 "$real_helper" wait-value 'Entries to keep' 200 1
  expect_status 1 'AT-SPI wait-value rejects another value' env PYTHONPATH="$fakegi" python3 "$real_helper" wait-value 'Entries to keep' 50 1
  local selected_file="$scratch/fake-gi-selected"
  out=$(PYTHONPATH="$fakegi" FAKE_GI_SELECTED_FILE="$selected_file" python3 "$real_helper" choose 'Theme' 'Dark' 2>&1) && rc=0 || rc=$?
  after=$(PYTHONPATH="$fakegi" FAKE_GI_SELECTED_FILE="$selected_file" python3 "$real_helper" look 2>&1)
  if [ "$rc" = 0 ] && printf '%s\n' "$after" | grep -q 'drop-down   Theme  Dark' &&
    printf '%s\n' "$after" | grep -q 'drop-down   App for this replacement  Everywhere'; then
    pass 'AT-SPI choose selects one drop-down without changing the other'
  else
    printf '%s\n' "$out" "${after[@]}" >&2
    fail "AT-SPI choose (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" FAKE_GI_SELECTED_FILE="$selected_file" python3 "$real_helper" choose 'App for this replacement' 'Your own model folder…' 2>&1) && rc=0 || rc=$?
  after=$(PYTHONPATH="$fakegi" FAKE_GI_SELECTED_FILE="$selected_file" python3 "$real_helper" look 2>&1)
  if [ "$rc" = 0 ] && printf '%s\n' "$after" | grep -q 'drop-down   Theme  Dark' &&
    printf '%s\n' "$after" | grep -q 'drop-down   App for this replacement  Your own model folder…'; then
    pass 'AT-SPI choose changes the named drop-down and keeps the other value'
  else
    printf '%s\n' "$out" "${after[@]}" >&2
    fail "AT-SPI choose second drop-down (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" choose 'Theme' 'Purple elephant' 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'no option "Purple elephant"' &&
    printf '%s' "$out" | grep -q 'Options: System, Light, Dark'; then
    pass 'AT-SPI choose exits 1 and lists only its drop-down options when there is no match'
  else
    printf '%s\n' "$out" >&2
    fail "AT-SPI choose no match (exit $rc)"
  fi
  out=$(PYTHONPATH="$fakegi" python3 "$real_helper" choose 'App for this replacement' 'Dark' 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'no option "Dark"' &&
    printf '%s' "$out" | grep -q 'Options: Everywhere, Your own model folder…'; then
    pass 'AT-SPI choose on the second drop-down lists its own options'
  else
    printf '%s\n' "$out" >&2
    fail "AT-SPI choose second no match (exit $rc)"
  fi
}

write_fake_repo() {
  local repo=$1 stubs=$2
  local scripts="$repo/.agents/skills/verify-thalvi/scripts"
  mkdir -p "$scripts" "$repo/.github/scripts/e2e/gnome" "$repo/crates/thalvi-app/ui/src" \
    "$repo/crates/thalvi-app/ui/dist" "$repo/crates/thalvi-app/src" "$repo/.cargo" "$stubs"
  cp "$real_try" "$scripts/try-app"
  chmod +x "$scripts/try-app"
  cp "$real_helper" "$scripts/try-app-atspi.py"
  cat > "$repo/.github/scripts/e2e/gnome/models-ready" <<'EOF'
models_pinned() {
  printf '%s\n' \
    'nemotron_160ms.encoder.int8.onnx 1' \
    'nemotron_160ms.decoder.int8.onnx 1' \
    'nemotron_160ms.joiner.int8.onnx 1' \
    'nemotron_160ms.tokens.txt 1' \
    'melspectrogram.onnx 1' \
    'embedding_model.onnx 1' \
    'hey_thalvi_v0.0.14.onnx 1'
}
EOF
  cat > "$scripts/thalvi-desktop-rig" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
command=${1:-}
shift || true
printf '%s %s\n' "$command" "$*" >> "${RIG_TEST_LOG:?}"
case $command in
  up)
    if [ -e "${RIG_TEST_HANG_FILE:-}" ]; then
      rm "$RIG_TEST_HANG_FILE"
      echo 'thalvi-desktop-rig: timed out waiting for Hyprland monitors' >&2
      exit 1
    fi
    run=$(mktemp -d "${THALVI_RIG_BASE:?}/run-XXXXXX")
    mkdir -p "$run/out" "$run/home"
    printf '%s\n' "$$" > "$run/compositor.pid"
    printf 'RUN_DIR=%s\n' "$run"
    ;;
  app-start)
    if [ -n "${RIG_TEST_HOLD_FILE:-}" ]; then
      printf '%s\n' "$$" > "$RIG_TEST_HOLD_FILE"
      exec sleep 60
    fi
    exit 0
    ;;
  ctl)
    if [ "${2:-}" = "state" ]; then
      printf '%s\n' '{"ok":true,"state":"failed","failure":{"headline":"Microphone not connected - Settings"},"recognizer":{"status":"ready"},"feeding":false}'
    else
      printf '%s\n' '{"ok":true,"took_effect":true}'
    fi
    ;;
  hypr)
    if [ "${2:-}" = "clients" ]; then
      printf '%s\n' '[{"title":"Thalvi settings","at":[0,0],"size":[800,600]}]'
    elif [ "${2:-}" = "activewindow" ]; then
      printf '%s\n' 'Window 1 -> Thalvi settings:'
    else
      printf '%s\n' 'ok'
    fi
    ;;
  sh)
    printf '%s\n' 'button      Overlay & sounds'
    ;;
  down)
    run=${1:-}
    : > "$run/compositor.pid"
    : > "$run/app.pid"
    printf 'down: %s\n' "$run"
    ;;
  *)
    exit 0
    ;;
esac
EOF
  chmod +x "$scripts/thalvi-desktop-rig"
  printf 'fn main() {}\n' > "$repo/crates/thalvi-app/src/main.rs"
  printf '{}\n' > "$repo/crates/thalvi-app/ui/package.json"
  printf 'settings\n' > "$repo/crates/thalvi-app/ui/settings.html"
  printf 'source\n' > "$repo/crates/thalvi-app/ui/src/main.ts"
  printf 'vite\n' > "$repo/crates/thalvi-app/ui/vite.config.ts"
  printf '{}\n' > "$repo/crates/thalvi-app/ui/package-lock.json"
  printf 'dist\n' > "$repo/crates/thalvi-app/ui/dist/settings.html"
  touch -d '2020-01-01 00:00:00' "$repo/crates/thalvi-app/ui/settings.html" \
    "$repo/crates/thalvi-app/ui/src/main.ts" "$repo/crates/thalvi-app/ui/vite.config.ts" \
    "$repo/crates/thalvi-app/ui/package-lock.json" "$repo/crates/thalvi-app/src/main.rs"
  touch -d '2021-01-01 00:00:00' "$repo/crates/thalvi-app/ui/dist/settings.html"
  printf '[workspace]\n' > "$repo/Cargo.toml"
  printf '#\n' > "$repo/Cargo.lock"
  printf '[toolchain]\n' > "$repo/rust-toolchain.toml"
  printf '[build]\n' > "$repo/.cargo/config.toml"
  local sys_tool
  for sys_tool in awk basename bash cat chmod cp cut dirname env find grep head id ln mkdir mktemp mv rm \
    sed seq sha256sum sleep stat tail timeout touch tr uname wc; do
    ln -s "$(command -v "$sys_tool")" "$stubs/$sys_tool"
  done
  cat > "$stubs/python3" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "-c" ] || [ "${1:-}" = "-I" ]; then exit 0; fi
exec /usr/bin/python3 "$@"
EOF
  cat > "$stubs/git" <<'EOF'
#!/usr/bin/env bash
if [ "${1:-}" = "-C" ]; then shift 2; fi
if [ "${1:-}" = "rev-parse" ]; then
  printf '%s\n' '0123456789abcdef0123456789abcdef01234567'
  exit 0
fi
exec /usr/bin/git "$@"
EOF
  cat > "$stubs/cargo" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${CARGO_TEST_LOG:?}"
count=0
if [ -f "${CARGO_TEST_COUNT:?}" ]; then read -r count < "$CARGO_TEST_COUNT"; fi
count=$((count + 1))
printf '%s\n' "$count" > "$CARGO_TEST_COUNT"
if [ -n "${CARGO_TEST_HOLD_FILE:-}" ]; then
  printf '%s\n' "$$" > "$CARGO_TEST_HOLD_FILE"
  sleep 60
fi
mkdir -p target/debug
printf 'fake-app-%s\n' "$count" > target/debug/thalvi-desktop
chmod +x target/debug/thalvi-desktop
printf 'fake-lib\n' > target/debug/libwebgpu_dawn.so
EOF
  chmod +x "$stubs/python3" "$stubs/git" "$stubs/cargo"
  local tool
  for tool in bwrap dbus-daemon foot kwin_wayland Hyprland hyprctl wayland-info grim wtype at-spi2-registryd; do
    ln -s /bin/true "$stubs/$tool"
  done
}

test_check_failures() {
  local repo=$1 stubs=$2 base=$3
  local out rc
  mv "$stubs/foot" "$stubs/foot.hidden"
  out=$(PATH="$stubs" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" \
    bash "$repo/.agents/skills/verify-thalvi/scripts/try-app" check 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'foot' && printf '%s' "$out" | grep -q 'install:'; then
    pass 'check exits 1 and names the install command for a missing tool'
  else
    printf '%s\n' "$out" >&2
    fail "check with a missing tool (exit $rc)"
  fi
  mv "$stubs/foot.hidden" "$stubs/foot"
  mv "$base/models/hey_thalvi_v0.0.14.onnx" "$scratch/head.onnx"
  out=$(PATH="$stubs" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" \
    bash "$repo/.agents/skills/verify-thalvi/scripts/try-app" check 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && printf '%s' "$out" | grep -q 'hey_thalvi_v0.0.14.onnx' && printf '%s' "$out" | grep -q 'install -D'; then
    pass 'check exits 1 and names the install command for a missing model'
  else
    printf '%s\n' "$out" >&2
    fail "check with a missing model (exit $rc)"
  fi
  mv "$scratch/head.onnx" "$base/models/hey_thalvi_v0.0.14.onnx"
  local fresh="$scratch/fresh-base"
  out=$(PATH="$stubs" HOME="$scratch/home" THALVI_RIG_BASE="$fresh" THALVI_RIG_VGEM="$scratch/vgem" \
    bash "$repo/.agents/skills/verify-thalvi/scripts/try-app" check 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 1 ] && [ ! -e "$fresh" ]; then
    pass 'check fails on absent models without creating the rig base'
  else
    fail "check created the rig base or passed without models (exit $rc)"
  fi
}

test_up_stale_and_down() {
  local repo=$1 base=$2
  local try="$repo/.agents/skills/verify-thalvi/scripts/try-app"
  local cargo_log="$scratch/cargo.log" cargo_count="$scratch/cargo.count"
  local rig_log="$scratch/rig.log"
  local -a env_args=(PATH="$stubs_test_path" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" CARGO_TEST_LOG="$cargo_log" CARGO_TEST_COUNT="$cargo_count" RIG_TEST_LOG="$rig_log")
  local out rc first_sha second_sha stamp run
  out=$(env "${env_args[@]}" bash "$try" up 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && printf '%s' "$out" | grep -q '^commit: 0123456789abcdef' &&
    printf '%s' "$out" | grep -q '^binary sha256: [0-9a-f]\{64\}$' &&
    printf '%s' "$out" | grep -q '^state: failed (Microphone not connected'; then
    pass 'up builds with stubs and prints the commit and binary SHA256'
  else
    printf '%s\n' "$out" >&2
    fail "stub up (exit $rc)"
  fi
  if grep -q '^up .*--controls' "$rig_log" && grep -q '^app-start .*--hosted' "$rig_log" &&
    [ "$(wc -l < "$cargo_log")" = 1 ]; then
    pass 'up asks the rig for controls and builds once'
  else
    cat "$rig_log" "$cargo_log" >&2 2>/dev/null || true
    fail 'up did not pass --controls/--hosted or did not build once'
  fi
  touch "$scratch/hang"
  out=$(env "${env_args[@]}" RIG_TEST_HANG_FILE="$scratch/hang" bash "$try" up 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && [ ! -e "$scratch/hang" ] && printf '%s' "$out" | grep -q 'did not start within 30 s'; then
    pass 'up starts the rig again when its compositor hangs'
  else
    printf '%s\n' "$out" >&2
    fail "up after a hung rig start (exit $rc)"
  fi
  first_sha=$(sed -n 's/^binary sha256: //p' <<< "$out")
  stamp=$(find "$base"/w-* -name build.stamp | head -n 1)
  touch -d '2020-01-01 00:00:00' "$stamp"
  touch "$repo/crates/thalvi-app/src/main.rs"
  out=$(env "${env_args[@]}" bash "$try" up 2>&1) && rc=0 || rc=$?
  second_sha=$(sed -n 's/^binary sha256: //p' <<< "$out")
  if [ "$rc" = 0 ] && [ "$(wc -l < "$cargo_log")" = 2 ] && [ "$first_sha" != "$second_sha" ]; then
    pass 'up rebuilds when a source is newer than its build stamp'
  else
    printf '%s\n' "$out" >&2
    fail 'up did not rebuild a stale binary'
  fi
  run=$(find "$base" -path '*/run-*/compositor.pid' -size +0c -print | head -n 1)
  run=$(dirname "$run")
  out=$(env "${env_args[@]}" bash "$try" down 2>&1) && rc=0 || rc=$?
  local out2 rc2=0
  out2=$(env "${env_args[@]}" bash "$try" down 2>&1) || rc2=$?
  if [ "$rc" = 0 ] && [ "$rc2" = 0 ] && printf '%s' "$out" | grep -q '^down: stopped' &&
    printf '%s' "$out2" | grep -q 'nothing to stop' &&
    [ ! -s "$run/compositor.pid" ]; then
    pass 'down stops the run and a second down is a no-op'
  else
    printf '%s\n%s\n' "$out" "$out2" >&2
    fail "down twice (exit $rc, $rc2)"
  fi
  local missing_out missing_rc=0
  missing_out=$(env "${env_args[@]}" bash "$try" up --config "$scratch/missing.json" 2>&1) || missing_rc=$?
  if [ "$missing_rc" = 1 ] && printf '%s' "$missing_out" | grep -q 'config file not found'; then
    pass 'up refuses a missing --config file'
  else
    fail "up --config missing (exit $missing_rc)"
  fi
}

test_cut_off_up() {
  local repo=$1 base=$2
  local try="$repo/.agents/skills/verify-thalvi/scripts/try-app"
  local cargo_log="$scratch/cargo.log" cargo_count="$scratch/cargo.count"
  local rig_log="$scratch/rig.log" hold="$scratch/hold"
  local up_pid stub_pid run rc=0
  rm -f "$hold"
  env "PATH=$stubs_test_path" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" \
    CARGO_TEST_LOG="$cargo_log" CARGO_TEST_COUNT="$cargo_count" RIG_TEST_LOG="$rig_log" RIG_TEST_HOLD_FILE="$hold" \
    bash "$try" up > "$scratch/cut-up.out" 2> "$scratch/cut-up.err" &
  up_pid=$!
  background+=("$up_pid")
  local _
  for _ in $(seq 1 200); do
    [ -s "$hold" ] && break
    sleep 0.05
  done
  if [ ! -s "$hold" ]; then
    fail 'cut-off test did not reach app-start'
    kill -9 "$up_pid" 2>/dev/null || true
    return
  fi
  stub_pid=$(cat "$hold")
  kill -9 "$up_pid" 2>/dev/null || true
  wait "$up_pid" 2>/dev/null || true
  kill -9 "$stub_pid" 2>/dev/null || true
  run=$(find "$base" -path '*/run-*/compositor.pid' -size +0c -print | head -n 1)
  run=$(dirname "$run")
  local out
  out=$(PATH="$stubs_test_path" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" \
    CARGO_TEST_LOG="$cargo_log" CARGO_TEST_COUNT="$cargo_count" RIG_TEST_LOG="$rig_log" \
    bash "$try" down 2>&1) || rc=$?
  if [ "$rc" = 0 ] && printf '%s' "$out" | grep -q '^down: stopped' && [ -d "$run" ] &&
    [ ! -s "$run/compositor.pid" ] && grep -q "^down $run" "$rig_log"; then
    pass 'down stops a run left by an interrupted up'
  else
    printf '%s\n' "$out" >&2
    fail "down after interrupted up (exit $rc)"
  fi
}

test_down_during_build() {
  local repo=$1 base=$2
  local try="$repo/.agents/skills/verify-thalvi/scripts/try-app"
  local rig_log="$scratch/build-rig.log" hold="$scratch/build-hold"
  local -a env_args=(PATH="$stubs_test_path" HOME="$scratch/home" THALVI_RIG_BASE="$base" THALVI_RIG_VGEM="$scratch/vgem" CARGO_TEST_LOG="$scratch/cargo.log" CARGO_TEST_COUNT="$scratch/cargo.count" RIG_TEST_LOG="$rig_log")
  local up_pid cargo_pid out rc _
  : > "$rig_log"
  touch "$repo/crates/thalvi-app/src/main.rs"
  env "${env_args[@]}" CARGO_TEST_HOLD_FILE="$hold" bash "$try" up > "$scratch/build-up.out" 2>&1 &
  up_pid=$!
  background+=("$up_pid")
  for _ in $(seq 1 200); do
    [ -s "$hold" ] && break
    sleep 0.05
  done
  cargo_pid=$(cat "$hold")
  background+=("$cargo_pid")
  out=$(env "${env_args[@]}" bash "$try" down 2>&1) && rc=0 || rc=$?
  if [ "$rc" = 0 ] && printf '%s' "$out" | grep -q 'stopped the up' && ! kill -0 "$up_pid" 2>/dev/null &&
    ! kill -0 "$cargo_pid" 2>/dev/null && ! grep -q '^up ' "$rig_log"; then
    pass 'down during a build ends up and its build, and no rig starts'
  else
    printf '%s\n' "$out" >&2
    fail "down during a build (exit $rc)"
  fi
}

test_arguments
test_atspi_matching

fake_repo="$scratch/repo"
stubs_test_path="$scratch/stubs"
write_fake_repo "$fake_repo" "$stubs_test_path"
base="$scratch/base"
mkdir -p "$base/models" "$scratch/home/.config/thalvi-rig"
: > "$scratch/vgem"
chmod 666 "$scratch/vgem"
for model in nemotron_160ms.encoder.int8.onnx nemotron_160ms.decoder.int8.onnx nemotron_160ms.joiner.int8.onnx \
  nemotron_160ms.tokens.txt melspectrogram.onnx embedding_model.onnx hey_thalvi_v0.0.14.onnx; do
  printf 'x' > "$base/models/$model"
done

test_check_failures "$fake_repo" "$stubs_test_path" "$base"
test_up_stale_and_down "$fake_repo" "$base"
test_cut_off_up "$fake_repo" "$base"
test_down_during_build "$fake_repo" "$base"
exit "$status"
