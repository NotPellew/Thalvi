#!/usr/bin/env bash
# Exercises Hyprland and GNOME startup through the rig's public up command with compositor stubs.
set -euo pipefail

rig=$(cd "$(dirname "$0")" && pwd)/thalvi-desktop-rig
scratch=$(mktemp -d)
UID_NUM=$(id -u)
status=0
stubs=()
# The developer's own refusal file must not decide these cases.
export HOME=$scratch/home

pass() { printf 'PASS %s\n' "$1"; }
fail() { printf 'FAIL %s\n' "$1" >&2; status=1; }

# shellcheck disable=SC2329  # invoked by the EXIT trap
cleanup() {
  local stub pid
  for stub in "${stubs[@]}"; do
    if [ -s "$stub/compositor.pid" ]; then
      IFS= read -r pid < "$stub/compositor.pid"
      kill -- "-$pid" 2>/dev/null || true
    fi
  done
  rm -rf -- "$scratch"
}
trap cleanup EXIT

monotonic_ms() {
  local uptime
  read -r uptime _ < /proc/uptime
  printf '%s\n' "$(( 10#${uptime/./} * 10 ))"
}

# The sandbox stub: runs the supervisor outside bwrap with its sandbox paths pointed into the run directory.
# The supervisor invocation's bwrap arguments are recorded in $run/bwrap-args, null-separated per argument.
stub_bwrap() {
  cat > "$1/bwrap" <<'STUB'
#!/usr/bin/env bash
set -eu
if [ "${!#}" != /tmp/supervisor.sh ]; then
  printf 'Monitor fixture\n'
  exit
fi
run=${LOG%/*}
{ printf '%s\0' "$@"; printf '\0\0'; } >> "$run/bwrap-args"
printf '%s\n' "$PPID" > "${0%/*}/compositor.pid"
if [ "$RIG_TEST_PAUSE" = 1 ]; then
  up_pid=$(ps -o ppid= -p "$PPID" | tr -d ' ')
  kill -STOP "$up_pid"
  (
    timeout 10s bash -c 'until [ -s "$1" ]; do sleep 0.1; done' _ "$run/out/inner.display" || true
    kill -CONT "$up_pid" 2>/dev/null || true
  ) </dev/null >/dev/null 2>&1 &
fi
export RIG_W=1920 RIG_H=1080
while [ "$1" != /tmp/supervisor.sh ]; do
  if [ "$1" = --setenv ] && [ "$2" = DBUS_SESSION_BUS_ADDRESS ]; then
    export DBUS_SESSION_BUS_ADDRESS="$3"
  fi
  shift
done
mkdir -p "$run/sysbus"
export RIG_TEST_RUN=$run
sed -e "s|/home/rig|$run/home|g" -e "s|/tmp/out|$run/out|g" -e "s|/run/dbus|$run/sysbus|g" \
  -e "s|/tmp/thalvi-gnome-rig.py|${0%/*}/helper|g" -e "s|/usr/libexec/|${0%/*}/|g" \
  -e "s|^RUN=.*|export RUN=$run/rt|" "$run/supervisor.sh" > "$run/fixture-supervisor.sh"
exec bash "$run/fixture-supervisor.sh"
STUB
}

# The compositor stubs: a fake cat answers the DRM vendor reads (RIG_TEST_NO_RENDER=1 makes render-node reads
# fail, RIG_TEST_CARD_VENDOR answers primary-node reads), the rest stands in for the compositors.
write_hyprland_fixture() {
  cat > "$1/fixture" <<'STUB'
#!/usr/bin/env bash
set -eu
case ${0##*/} in
  cat)
    case ${1:-} in
      */renderD*/device/vendor) [ "${RIG_TEST_NO_RENDER:-0}" = 1 ] && exit 1; echo 0x1002 ;;
      */card*/device/vendor) [ -n "${RIG_TEST_CARD_VENDOR:-}" ] && echo "$RIG_TEST_CARD_VENDOR" || exit 1 ;;
      *) exec /bin/cat "$@" ;;
    esac ;;
  dbus-daemon)
    for arg in "$@"; do
      case $arg in
        --config-file=*)
          listen=$(sed -n 's|.*<listen>unix:path=\([^<]*\)</listen>.*|\1|p' "${arg#--config-file=}")
          if [ -n "$listen" ]; then
            cd "$RUN"
            exec python3 -c 'import signal,socket,sys
socket.socket(socket.AF_UNIX).bind(sys.argv[1])
signal.pause()' "${listen##*/}"
          fi ;;
      esac
    done ;;
  wayland-info) echo "interface: 'wl_output'" ;;
  kwin_wayland) cd "$RUN"; exec python3 -c 'import socket; socket.socket(socket.AF_UNIX).bind("rig-outer")' ;;
  Hyprland)
    [ -n "$DBUS_SESSION_BUS_ADDRESS" ]
    for i in $(seq 25); do echo "hyprland log line $i"; done
    cd "$RUN"
    mkdir -p hypr/fixture
    exec python3 -c 'import signal,socket
for path in ["wayland-1", "hypr/fixture/.socket.sock"]:
    socket.socket(socket.AF_UNIX).bind(path)
signal.pause()' ;;
  hyprctl)
    read -r uptime _ < /proc/uptime
    now=$(( 10#${uptime/./} * 10 ))
    [ -e "$RUN/monitor-probe" ] || printf '%s 0\n' "$now" > "$RUN/monitor-probe"
    read -r first probes < "$RUN/monitor-probe"
    (( probes += 1 ))
    printf '%s %s\n' "$first" "$probes" > "$RUN/monitor-probe"
    # Under load the old 100 probes may take longer than 10 s, so require another probe in that case.
    if [ "$RIG_TEST_MONITOR_DELAY" != never ] &&
        (( now - first >= RIG_TEST_MONITOR_DELAY && (RIG_TEST_PAUSE || probes > 100) )); then
      echo '[{"name":"fixture"}]'
    else
      echo '[]'
    fi ;;
esac
STUB
  chmod +x "$1/fixture"
}

test_hyprland_startup() {
  local monitor_delay=$1 deadline=$2 pause=${3:-0} fixture stub start elapsed rc=0
  fixture=$(mktemp -d "$scratch/case.XXXXXX")
  stub=$fixture/stubs
  mkdir "$stub"
  export THALVI_RIG_BASE=$fixture/base
  mkdir "$THALVI_RIG_BASE"
  stubs+=("$stub")
  stub_bwrap "$stub"
  write_hyprland_fixture "$stub"
  chmod +x "$stub/bwrap"
  local command
  for command in cat dbus-daemon kwin_wayland wayland-info Hyprland hyprctl; do
    ln -s fixture "$stub/$command"
  done

  start=$(monotonic_ms)
  PATH="$stub:$PATH" THALVI_RIG_RENDER=hardware THALVI_RIG_STARTUP_TIMEOUT="$deadline" \
    RIG_TEST_MONITOR_DELAY="$monitor_delay" RIG_TEST_PAUSE="$pause" timeout --kill-after=1s 30s "$rig" up \
    > "$THALVI_RIG_BASE/stdout" 2> "$THALVI_RIG_BASE/stderr" || rc=$?
  elapsed=$(( $(monotonic_ms) - start ))
  local description='Hyprland up times out at the monitor step and prints the last 20 Hyprland log lines'
  [ "$pause" = 0 ] || description='Hyprland up rejects a monitor that appeared after the deadline while up was paused'
  if [ "$monitor_delay" != never ] && [ "$pause" = 0 ]; then
    if [ "$rc" = 0 ] && [ "$elapsed" -ge 11000 ] && grep -q '^RUN_DIR=' "$THALVI_RIG_BASE/stdout"; then
      pass 'Hyprland up waits for a monitor that appears after the old 10 s limit'
      local run pid
      run=$(sed -n 's/^RUN_DIR=//p' "$THALVI_RIG_BASE/stdout")
      IFS= read -r pid < "$run/compositor.pid"
      if "$rig" down "$run/." > /dev/null && timeout 2s tail --pid="$pid" -s 0.1 -f /dev/null; then
        pass 'down stops the holder of a live run'
      else
        fail 'down left the holder of a live run running'
      fi
    else
      cat "$THALVI_RIG_BASE/stderr" >&2
      fail "Hyprland up did not wait for the late monitor (exit $rc in ${elapsed}ms)"
    fi
  elif [ "$rc" = 1 ] && [ "$elapsed" -lt 8000 ] &&
      grep -Fq 'timed out waiting for Hyprland monitors' "$THALVI_RIG_BASE/stderr" &&
      diff -u <(seq -f 'hyprland log line %g' 6 25) <(grep '^hyprland log line ' "$THALVI_RIG_BASE/stderr"); then
    pass "$description"
  else
    cat "$THALVI_RIG_BASE/stderr" >&2
    fail "$description (exit $rc in ${elapsed}ms)"
  fi
}

# shell: seconds until GNOME Shell logs its start-up message, or never (it hangs) or exit (it crashes). 16 passes on
# a fake clock, so host load cannot decide that case: sleeps return at once, and probe 151 moves the clock on;
# shm: 1 when its Xwayland still offers MIT-SHM.
test_gnome_startup() {
  local shell=$1 deadline=$2 shm=${3:-0} controls=${4:-0} fixture stub start elapsed rc=0 gnome_rig=$rig pid=
  fixture=$(mktemp -d "$scratch/case.XXXXXX")
  stub=$fixture/stubs
  mkdir "$stub"
  export THALVI_RIG_BASE=$fixture/base
  mkdir "$THALVI_RIG_BASE"
  stubs+=("$stub")
  stub_bwrap "$stub"
  cat > "$stub/gnome-fixture" <<'STUB'
#!/usr/bin/env bash
set -eu
hold() { exec python3 -c 'import signal; signal.pause()'; }
bind() {
  cd "$(dirname "$1")"
  exec python3 -c 'import signal,socket,sys
socket.socket(socket.AF_UNIX).bind(sys.argv[1])
signal.pause()' "$(basename "$1")"
}
case ${0##*/} in
  dbus-daemon)
    listen=$(sed -n 's|.*<listen>unix:path=\([^<]*\)</listen>.*|\1|p' "${1#--config-file=}")
    case ${1#--config-file=} in */accessibility.conf) listen="$RUN/${listen##*/}" ;; esac
    bind "$listen" ;;
  pipewire) mkfifo "$RIG_TEST_RUN/home/mic.fifo"; bind "$RUN/rig-pipewire" ;;
  wireplumber | xdg-desktop-portal | xdg-desktop-portal-gnome) hold ;;
  gdbus) echo '(true,)' ;;
  xdpyinfo)
    echo '    BIG-REQUESTS  (opcode: 133)'
    [ "$RIG_TEST_SHM" = 0 ] || echo '    MIT-SHM  (opcode: 130, base event: 65, base error: 128)' ;;
  grep)
    if [[ $RIG_TEST_SHELL = 16 && ${2:-} = 'GNOME Shell started' ]]; then
      probes=0
      [ ! -e "$RUN/gnome-probes" ] || read -r probes < "$RUN/gnome-probes"
      printf '%s\n' "$(( probes + 1 ))" > "$RUN/gnome-probes"
      # The old limit was 150 probes and a final check, which must all miss.
      (( probes >= 151 )) || exit 1
      echo 1016.00 > "$RIG_TEST_CLOCK.new"
      mv "$RIG_TEST_CLOCK.new" "$RIG_TEST_CLOCK"
    fi
    exec /bin/grep "$@" ;;
  sleep) [ "$RIG_TEST_SHELL" = 16 ] || exec /bin/sleep "$@" ;;
  helper)
    case $1 in
      input) bind "$RUN/rig-input.sock" ;;
      execd) bind "$RUN/rig-exec.sock" ;;
      *) hold ;;
    esac ;;
  gnome-shell)
    case $RIG_TEST_SHELL in
      never) for i in $(seq 25); do echo "gnome-shell log line $i"; done; hold ;;
      exit) echo "gnome-shell log line crash"; exit 1 ;;
    esac
    touch "$RUN/.mutter-Xwaylandauth.fixture"
    echo 'Using public X11 display :0, (using :1 for managed X11 display)'
    echo 'GNOME Shell started at fixture'
    hold ;;
esac
STUB
  chmod +x "$stub/bwrap" "$stub/gnome-fixture"
  local command
  for command in dbus-daemon pipewire wireplumber xdg-desktop-portal xdg-desktop-portal-gnome gdbus xdpyinfo grep sleep helper gnome-shell; do
    ln -s gnome-fixture "$stub/$command"
  done
  if [ "$shell" = 16 ]; then
    gnome_rig=$fixture/rig
    echo 1000.00 > "$fixture/clock"
    sed "s|/proc/uptime|$fixture/clock|g" "$rig" > "$gnome_rig"
    chmod +x "$gnome_rig"
  fi

  local -a controls_arg=()
  [ "$controls" = 0 ] || controls_arg+=(--controls)
  start=$(monotonic_ms)
  # The rig's own deadline (60 s by default) ends a failed start; the outer timeout only stops a rig that hangs.
  env PATH="$stub:$PATH" THALVI_RIG_STARTUP_TIMEOUT="$deadline" RIG_TEST_SHELL="$shell" RIG_TEST_SHM="$shm" RIG_TEST_PAUSE=0 \
    RIG_TEST_CLOCK="$fixture/clock" timeout --kill-after=1s 120s "$gnome_rig" up --gnome --software "${controls_arg[@]}" \
    > "$THALVI_RIG_BASE/stdout" 2> "$THALVI_RIG_BASE/stderr" || rc=$?
  elapsed=$(( $(monotonic_ms) - start ))
  [ ! -s "$stub/compositor.pid" ] || IFS= read -r pid < "$stub/compositor.pid"
  if [ "$shm" = 1 ]; then
    if [ "$rc" = 1 ] && grep -Fq 'exited early while waiting for Xwayland without MIT-SHM' "$THALVI_RIG_BASE/stderr" &&
        grep -Fq 'did not start it through the rig wrapper' "$THALVI_RIG_BASE/stderr"; then
      pass 'GNOME up refuses an Xwayland that offers MIT-SHM across the sandboxes'"'"' IPC namespaces'
    else
      cat "$THALVI_RIG_BASE/stderr" >&2
      fail "GNOME up accepted an Xwayland that offers MIT-SHM (exit $rc)"
    fi
    return
  fi
  local description='GNOME up waits for a shell that starts after the old 15 s limit, returns RUN_DIR and unshares the compositor network namespace'
  if [ "$shell" != never ] && [ "$shell" != exit ]; then
    local run
    run=$(sed -n 's/^RUN_DIR=//p' "$THALVI_RIG_BASE/stdout")
    local controls_ok=1
    if [ "$controls" = 1 ]; then
      if ! grep -qF '<apparmor mode="disabled"/>' "$run/home/accessibility.conf" ||
          ! grep -qF "unix:path=/run/user/$UID_NUM/atspi-bus" "$run/home/accessibility.conf" ||
          [ ! -S "$run/rt/atspi-bus" ] ||
          ! tr '\0' '\n' < "$run/bwrap-args" | grep -qF "$run/home/accessibility.conf" ||
          ! tr '\0' '\n' < "$run/bwrap-args" | grep -qF 'AT_SPI_BUS_ADDRESS'; then
        controls_ok=0
      fi
    fi
    if [ "$rc" = 0 ] && [ -n "$run" ] && [ "$controls_ok" = 1 ] &&
        { [ "$shell" != 16 ] || grep -qx 1016.00 "$run/out/ready.at"; } &&
        tr '\0' '\n' < "$run/bwrap-args" | grep -qx -- '--unshare-net'; then
      pass "$description"
    else
      cat "$THALVI_RIG_BASE/stderr" >&2
      fail "$description (exit $rc in ${elapsed}ms)"
    fi
    return
  fi
  local reason='timed out waiting for the GNOME Shell start-up message'
  description='GNOME up times out at the shell step, prints the last 20 GNOME Shell log lines and stops the holder'
  if [ "$shell" = exit ]; then
    reason='exited early while waiting for the GNOME Shell start-up message'
    description='GNOME up reports a crashed shell at once with its log and stops the holder'
  fi
  local -a expected=('gnome-shell log line crash')
  [ "$shell" = exit ] || mapfile -t expected < <(seq -f 'gnome-shell log line %g' 6 25)
  if [ "$rc" = 1 ] && [ "$elapsed" -lt 8000 ] && grep -Fq "$reason" "$THALVI_RIG_BASE/stderr" &&
      diff -u <(printf '%s\n' "${expected[@]}") <(grep '^gnome-shell log line ' "$THALVI_RIG_BASE/stderr") &&
      timeout 2s tail --pid="$pid" -s 0.1 -f /dev/null; then
    pass "$description"
  else
    cat "$THALVI_RIG_BASE/stderr" >&2
    fail "$description (exit $rc in ${elapsed}ms)"
  fi
}

# proof compares the GNOME compositor's network namespace with the host's: equal namespaces fail,
# different ones pass. The stubbed exec client answers readlink, and the stubbed bwrap runs the
# sandbox-side proof shell as a no-op since only the host-side check is under test.
test_proof_gnome_netns() {
  local fixture stub run host_net rc=0
  fixture=$(mktemp -d "$scratch/case.XXXXXX")
  stub=$fixture/stubs
  mkdir "$stub"
  stub_bwrap "$stub"
  chmod +x "$stub/bwrap"
  cat > "$stub/python3" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$RIG_TEST_NETNS"
STUB
  chmod +x "$stub/python3"
  run=$fixture/run-proof
  mkdir -p "$run/out" "$run/rt"
  touch "$run/gnome" "$run/software"
  python3 -c 'import socket,sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$run/rt/rig-exec.sock"
  host_net=$(readlink /proc/self/ns/net)

  PATH="$stub:$PATH" RIG_TEST_NETNS="$host_net" "$rig" proof "$run" > /dev/null 2> "$fixture/shared.err" || rc=$?
  if [ "$rc" = 1 ] && grep -Fq "shares the host's network namespace" "$fixture/shared.err" &&
      grep -Fq 'FAIL:' "$run/out/isolation.txt"; then
    pass 'proof fails when the GNOME compositor shares the host network namespace'
  else
    cat "$fixture/shared.err" >&2
    fail "proof accepted a compositor sharing the host network namespace (exit $rc)"
  fi

  rc=0
  PATH="$stub:$PATH" RIG_TEST_NETNS='net:[999999999]' "$rig" proof "$run" > /dev/null 2> "$fixture/private.err" || rc=$?
  if [ "$rc" = 0 ] && grep -Fq 'ok:' "$run/out/isolation.txt"; then
    pass 'proof passes when the GNOME compositor has its own network namespace'
  else
    cat "$fixture/private.err" >&2
    fail "proof rejected a compositor with its own network namespace (exit $rc)"
  fi
}

# The render-node choice, run against a faked DRM layout (THALVI_RIG_DRM_CLASS/THALVI_RIG_DRI): a host with a
# render node keeps today's behavior (the render node is bound at its own path); a primary-node-only host (a
# GitHub-hosted runner's Hyper-V card) has no route without vgem and `up` says so; with THALVI_RIG_VGEM at the
# vgem card node, the device is bound at its own path and at its advertised render path, in software.
test_render_node_choice() {
  local mode=$1 fixture stub rc=0 run args
  fixture=$(mktemp -d "$scratch/case.XXXXXX")
  stub=$fixture/stubs
  mkdir "$stub"
  export THALVI_RIG_BASE=$fixture/base
  mkdir "$THALVI_RIG_BASE"
  stubs+=("$stub")
  stub_bwrap "$stub"
  write_hyprland_fixture "$stub"
  chmod +x "$stub/bwrap"
  local command
  for command in cat dbus-daemon kwin_wayland wayland-info Hyprland hyprctl; do
    ln -s fixture "$stub/$command"
  done
  local drm=$fixture/drm dev=$fixture/dev
  mkdir -p "$drm" "$dev"
  local -a env=(PATH="$stub:$PATH" THALVI_RIG_DRI="$dev" THALVI_RIG_DRM_CLASS="$drm" \
    THALVI_RIG_STARTUP_TIMEOUT=60 RIG_TEST_MONITOR_DELAY=0 RIG_TEST_PAUSE=1)
  case $mode in
    render-node)
      mkdir -p "$drm/renderD128/device"
      echo 0x1002 > "$drm/renderD128/device/vendor"
      touch "$dev/renderD128"
      env+=(THALVI_RIG_RENDER=hardware)
      ;;
    vgem)
      mkdir -p "$drm/card2/device/drm/renderD129"
      echo 0x1b36 > "$drm/card2/device/vendor"
      touch "$dev/card2"
      chmod 666 "$dev/card2"
      env+=(THALVI_RIG_VGEM="$dev/card2")
      ;;
    primary-only)
      mkdir -p "$drm/card1/device"
      echo 0x1414 > "$drm/card1/device/vendor"
      touch "$dev/card1"
      chmod 666 "$dev/card1"
      env+=(RIG_TEST_NO_RENDER=1 RIG_TEST_CARD_VENDOR=0x1414)
      ;;
  esac
  env "${env[@]}" timeout --kill-after=1s 30s "$rig" up \
    > "$THALVI_RIG_BASE/stdout" 2> "$THALVI_RIG_BASE/stderr" || rc=$?
  run=$(sed -n 's/^RUN_DIR=//p' "$THALVI_RIG_BASE/stdout")
  if [ "$mode" = primary-only ]; then
    if [ "$rc" != 0 ] && grep -Fq 'no non-NVIDIA render node' "$THALVI_RIG_BASE/stderr" &&
        grep -Fq 'THALVI_RIG_VGEM' "$THALVI_RIG_BASE/stderr"; then
      pass 'render-node choice (primary-only): up refuses a render-node-less host and names the vgem route'
    else
      cat "$THALVI_RIG_BASE/stderr" >&2
      fail "render-node choice (primary-only): expected the vgem refusal (exit $rc)"
    fi
    return
  fi
  if [ "$rc" != 0 ] || [ -z "$run" ] || [ ! -s "$run/bwrap-args" ]; then
    cat "$THALVI_RIG_BASE/stderr" >&2
    fail "render-node choice ($mode): up did not reach the sandboxed supervisor (exit $rc)"
    return
  fi
  args=$(tr '\0' ' ' < "$run/bwrap-args")
  case $mode in
    render-node)
      if [[ "$args" == *"--dev-bind $dev/renderD128 $dev/renderD128 "* ]] &&
          [[ "$args" == *"--setenv WLR_RENDER_DRM_DEVICE $dev/renderD128 "* ]]; then
        pass "render-node choice (render-node): the sandbox binds $dev/renderD128 at its own path"
      else
        printf '%s\n' "$args" >&2
        fail "render-node choice (render-node): expected --dev-bind $dev/renderD128 at its own path and WLR_RENDER_DRM_DEVICE"
      fi
      ;;
    vgem)
      if [[ "$args" == *"--dev-bind $dev/card2 $dev/card2 "* ]] &&
          [[ "$args" == *"--dev-bind $dev/card2 /dev/dri/renderD129 "* ]] &&
          [[ "$args" == *"--setenv LIBGL_ALWAYS_SOFTWARE 1 "* ]]; then
        pass 'render-node choice (vgem): the vgem device is bound at its card path and its advertised render path, in software'
      else
        printf '%s\n' "$args" >&2
        fail "render-node choice (vgem): expected --dev-bind $dev/card2 at $dev/card2 and /dev/dri/renderD129 plus LIBGL_ALWAYS_SOFTWARE=1"
      fi
      ;;
  esac
}

# A stale PID file whose number now belongs to another process: here a sleep this test started.
test_down_stale_pid() {
  local run other
  run=$(mktemp -d "$scratch/run-XXXXXX")
  sleep 60 &
  other=$!
  echo "$other" > "$run/compositor.pid"
  echo "$other" > "$run/app.pid"
  "$rig" app-stop "$run"
  echo "$other" > "$run/app.pid"
  "$rig" down "$run" > /dev/null
  if kill -0 "$other" 2>/dev/null; then
    pass 'app-stop and down leave a process that is not the run'"'"'s holder running'
  else
    fail 'app-stop or down signalled a process that is not the run'"'"'s holder'
  fi
  kill "$other" 2>/dev/null || true
}

# A holder that does not end: a sleep that ignores SIGTERM and carries the run's name, as a holder does.
test_down_unstopped() {
  local run holder rc=0
  run=$(mktemp -d "$scratch/run-XXXXXX")
  bash -c 'trap "" TERM; exec -a "$0" sleep 60' "$run/rt" &
  holder=$!
  echo "$holder" > "$run/compositor.pid"
  # shellcheck disable=SC2016 # $0 and $1 expand in the inner bash, not here
  timeout 2s bash -c 'until grep -qF "$0" "/proc/$1/cmdline"; do sleep 0.05; done' "$run/rt" "$holder"
  "$rig" down "$run" > /dev/null 2>&1 || rc=$?
  if [ "$rc" != 0 ] && [ "$(cat "$run/compositor.pid")" = "$holder" ]; then
    pass 'down fails and keeps the record while the holder is still running'
  else
    fail "down reported a running holder as stopped (exit $rc)"
  fi
  kill -KILL "$holder"
}

test_up_refused() {
  local cmd=$1 base=$scratch/refused home=$scratch/refusing-home stub=$scratch/refusing-stubs rc=0
  mkdir -p "$home/.config/thalvi-rig" "$stub"
  echo 'run it in the test account' > "$home/.config/thalvi-rig/refuse"
  # An `up` that wrongly goes ahead must not start real compositors.
  printf '#!/bin/sh\nexit 1\n' > "$stub/bwrap"
  chmod +x "$stub/bwrap"
  HOME=$home THALVI_RIG_BASE=$base PATH="$stub:$PATH" THALVI_RIG_RENDER=hardware \
    "$rig" "$cmd" > /dev/null 2> "$scratch/refused.err" || rc=$?
  if [ "$rc" = 1 ] && grep -Fq 'run it in the test account' "$scratch/refused.err" && [ ! -e "$base" ]; then
    pass "$cmd starts nothing in an account that refuses rig runs and says why"
  else
    cat "$scratch/refused.err" >&2
    fail "$cmd in a refusing account (exit $rc)"
  fi
}

# --controls gives every sandbox the shared accessibility bus, its AppArmor-free config and AT_SPI_BUS_ADDRESS.
test_up_controls() {
  local fixture stub run args rc=0
  fixture=$(mktemp -d "$scratch/case.XXXXXX")
  stub=$fixture/stubs
  mkdir "$stub"
  export THALVI_RIG_BASE=$fixture/base
  mkdir "$THALVI_RIG_BASE"
  stubs+=("$stub")
  stub_bwrap "$stub"
  write_hyprland_fixture "$stub"
  chmod +x "$stub/bwrap"
  local command
  for command in cat dbus-daemon kwin_wayland wayland-info Hyprland hyprctl; do
    ln -s fixture "$stub/$command"
  done
  PATH="$stub:$PATH" THALVI_RIG_RENDER=hardware THALVI_RIG_STARTUP_TIMEOUT=30 RIG_TEST_MONITOR_DELAY=0 RIG_TEST_PAUSE=0 \
    timeout --kill-after=1s 30s "$rig" up --controls > "$THALVI_RIG_BASE/stdout" 2> "$THALVI_RIG_BASE/stderr" || rc=$?
  run=$(sed -n 's/^RUN_DIR=//p' "$THALVI_RIG_BASE/stdout")
  if [ "$rc" = 0 ] && [ -n "$run" ] && [ -f "$run/home/controls" ] &&
      grep -qF '<apparmor mode="disabled"/>' "$run/home/accessibility.conf" &&
      grep -qF "unix:path=/run/user/$UID_NUM/atspi-bus" "$run/home/accessibility.conf" &&
      [ -S "$run/rt/atspi-bus" ] &&
      grep -qF 'the accessibility bus' "$run/out/supervisor.log" &&
      tr '\0' ' ' < "$run/bwrap-args" | grep -qF -- "--ro-bind $run/home/accessibility.conf /usr/share/defaults/at-spi2/accessibility.conf" &&
      tr '\0' '\n' < "$run/bwrap-args" | grep -qxF -- 'AT_SPI_BUS_ADDRESS' &&
      tr '\0' '\n' < "$run/bwrap-args" | grep -qF -- "unix:path=/run/user/$UID_NUM/atspi-bus"; then
    pass 'up --controls shares an AppArmor-free accessibility bus and sets AT_SPI_BUS_ADDRESS'
    "$rig" down "$run" > /dev/null || true
  else
    cat "$THALVI_RIG_BASE/stderr" >&2
    fail "up --controls (exit $rc)"
  fi
}

test_preflight() {
  local bin=$scratch/tools base=$scratch/new-base tool
  mkdir "$bin"
  for tool in bash id readlink dirname; do ln -s "$(command -v "$tool")" "$bin/$tool"; done
  for tool in bwrap dbus-daemon python3 kwin_wayland Hyprland hyprctl wayland-info grim wtype; do
    ln -s /bin/true "$bin/$tool"
  done
  if PATH=$bin THALVI_RIG_BASE=$base THALVI_RIG_VGEM=/dev/null "$rig" preflight && [ ! -e "$base" ]; then
    pass 'preflight accepts a Hyprland-only host and creates no run directory'
  else
    fail 'preflight on a Hyprland-only host'
  fi
  rm "$bin/bwrap"
  if PATH=$bin THALVI_RIG_BASE=$base THALVI_RIG_VGEM=/dev/null "$rig" preflight 2>"$scratch/missing.err"; then
    fail 'preflight accepted a missing sandbox tool'
  elif grep -q bwrap "$scratch/missing.err"; then
    pass 'preflight names the missing sandbox tool'
  else
    fail 'preflight did not explain the missing tool'
  fi
}

test_down_stale_pid
test_down_unstopped
test_up_refused up
test_up_refused preflight
test_preflight
test_hyprland_startup 11000 60
test_hyprland_startup never 3
test_hyprland_startup 4000 3 1
test_gnome_startup 16 ''
test_gnome_startup never 3
test_gnome_startup exit ''
test_gnome_startup 0 '' 1
test_gnome_startup 0 '' 0 1
test_up_controls
test_proof_gnome_netns
test_render_node_choice render-node
test_render_node_choice vgem
test_render_node_choice primary-only
exit "$status"
