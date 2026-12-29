#!/usr/bin/env bash
# Runs Knead inside a hidden Sway on the real GPU, away from the live desktop,
# then runs the given script with these set:
#   OUTER_RUNTIME, OUTER_DISPLAY   the hidden Sway, for screenshots and input
#   XDG_RUNTIME_DIR, WAYLAND_DISPLAY, KNEAD_SOCKET   Knead itself
#   KNEAD_PID, KNEAD_LOGFILE
# Usage: scripts/hidden.sh SCRIPT [ARGS...]
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
knead=${KNEAD_BIN:-$root/target/release/knead}
# Socket paths have a length limit, so keep this short.
run=$(mktemp -d /tmp/kn.XXXX)
mkdir -m700 "$run/o" "$run/k" "$run/home"
pids=()
cleanup() {
    for ((i = ${#pids[@]} - 1; i >= 0; i--)); do
        kill "${pids[i]}" 2>/dev/null || true
    done
    wait 2>/dev/null || true
    # Apps may still be leaving, and writing as they go.
    rm -rf "$run" 2>/dev/null || { sleep 1; rm -rf "$run"; }
}
trap cleanup EXIT

unset WAYLAND_DISPLAY DISPLAY SWAYSOCK
# Left by a Knead this is run in, which would seem to look after the new one.
unset KNEAD_KEPT KNEAD_RECOVER
# Kept only when it is a private one made for a test.
[ -n "${KNEAD_SHELL:-}" ] || unset DBUS_SESSION_BUS_ADDRESS
unset HYPRLAND_INSTANCE_SIGNATURE HYPRLAND_CMD KITTY_LISTEN_ON KITTY_PID KITTY_WINDOW_ID

wait_for() {
    for _ in $(seq 100); do
        [ -S "$1" ] && return 0
        sleep 0.05
    done
    echo "timed out waiting for $1" >&2
    return 1
}

# Xwayland stays off: it would share /tmp/.X11-unix with the live session.
cat > "$run/sway" <<'CONF'
xwayland disable
output HEADLESS-1 resolution 1920x1200
default_border none
for_window [app_id=".*"] fullscreen enable
CONF
XDG_RUNTIME_DIR=$run/o WLR_BACKENDS=headless WLR_RENDERER=gles2 \
    WLR_RENDER_DRM_DEVICE=${GPU:-/dev/dri/renderD128} WLR_LIBINPUT_NO_DEVICES=1 \
    sway -c "$run/sway" >"$run/sway.log" 2>&1 &
pids+=($!)
wait_for "$run/o/wayland-1"

# No bar unless a test asks, so that window positions stay simple.
export KNEAD_SHELL=${KNEAD_SHELL:-}
# Never the real locker: wrong passwords count against the real account.
# Quoted: Knead runs it as a shell command, and the checkout may be under a
# folder with a space in its name.
if [ -z "${KNEAD_LOCKER:-}" ]; then
    printf -v KNEAD_LOCKER '%q' "$root/target/release/examples/locker"
fi
export KNEAD_LOCKER
# Off unless a test asks, since display numbers are shared with the live desktop.
export KNEAD_X11=${KNEAD_X11:-0}
export KNEAD_LOGFILE=${KNEAD_LOGFILE:-$run/knead.log}
# A copy, so that tests can change it.
mkdir "$run/config" "$run/lua"
cp "${KNEAD_CONFIG_DIR:-$HOME/.config/hypr}"/{binds,settings}.json "$run/config/"
cat > "$run/config/autostart.json" <<'JSON'
{"extra": [
  {"command": "echo \"$KNEAD_SOCKET $XDG_SESSION_TYPE\" >> \"$HOME/started\"", "enabled": true},
  {"command": "touch \"$HOME/disabled\"", "enabled": false},
  {"command": "touch \"$HOME/left-out\"; breadbar", "enabled": true}
]}
JSON
export KNEAD_AUTOSTART=1
export KNEAD_CONFIG_DIR=$run/config KNEAD_LUA_DIR=$run/lua
# Low power turns blur off, so do not depend on how the laptop is set.
if [ -z "${KNEAD_POWER_PROFILE:-}" ]; then
    echo balanced > "$run/profile"
    export KNEAD_POWER_PROFILE=$run/profile
fi
export HOME=$run/home XDG_CONFIG_HOME=$run/home/.config
unset XDG_CACHE_HOME XDG_DATA_HOME XDG_STATE_HOME
# An absolute display path lets Knead keep its own runtime directory.
XDG_RUNTIME_DIR=$run/k WAYLAND_DISPLAY=$run/o/wayland-1 "$knead" 2>"$KNEAD_LOGFILE" &
export KNEAD_PID=$!
pids+=("$KNEAD_PID")
wait_for "$run/k/knead-wayland-1.sock" || { cat "$KNEAD_LOGFILE" >&2; exit 1; }

export OUTER_RUNTIME=$run/o OUTER_DISPLAY=wayland-1
export XDG_RUNTIME_DIR=$run/k WAYLAND_DISPLAY=wayland-1 KNEAD_BIN=$knead
export KNEAD_SOCKET=$run/k/knead-wayland-1.sock
"$@"
