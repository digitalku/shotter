#!/bin/sh
# Run Shotter in a headless GNOME Shell, away from the desktop you work on,
# for the test hooks (README, Development). It runs in its own D-Bus session
# with its own runtime, config and data folders, stops after a few seconds,
# and prints Shotter's own lines.
#
#   scripts/headless.sh [VAR=value ...] [-- shotter arguments]
#   scripts/headless.sh SHOTTER_TEST_HISTORY=snapshot,open
#   scripts/headless.sh SHOTTER_TEST_TRIM=1,3,snapshot -- video.mp4
#
# WAIT (seconds, default 6) sets how long it runs; SHOTTER_BIN the binary
# (default target/debug/shotter, built first by `cargo build`). MONITORS
# lists the virtual monitors' sizes (default "1280x800"; "1280x800 1024x768"
# gives two, side by side), and ACTION names an app action to start a
# second after Shotter, as the panel's buttons do:
#
#   MONITORS="1280x800 1024x768" ACTION=capture-area \
#     scripts/headless.sh SHOTTER_TEST_AREA=1400,100,300,200
# The folders
# are kept in $TMPDIR/shotter-headless, so data from one run (History items,
# say) is there for the next; delete it to start clean. Snapshots land in
# the temp folder, as the hooks print.
#
# The headless shell has no keyboard, so nothing in it ever gets keyboard
# focus: copying to the clipboard can't be tried this way.
set -eu

root=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
work=${TMPDIR:-/tmp}/shotter-headless
# A Wayland socket path must fit in 108 bytes, so the runtime folder stays short.
runtime=/run/user/$(id -u)/shotter-headless
if [ -z "${INSIDE_HEADLESS:-}" ]; then
  # The folders are set before the D-Bus session starts: the services it
  # starts on demand inherit them. With the desktop's runtime folder, the
  # documents portal started here took over /run/user/<uid>/doc, and on
  # leaving it unmounted the desktop's own, breaking `flatpak run` for
  # every app until xdg-document-portal was restarted.
  mkdir -p "$work/config" "$work/data" "$work/cache" "$work/state" "$work/pictures" "$work/videos" "$runtime"
  chmod 700 "$runtime"
  # Without them, screenshots and recordings fall back to the real home folder.
  printf 'XDG_PICTURES_DIR="%s"\nXDG_VIDEOS_DIR="%s"\n' "$work/pictures" "$work/videos" >"$work/config/user-dirs.dirs"
  : >"$work/shotter.log"
  export XDG_RUNTIME_DIR="$runtime" XDG_CONFIG_HOME="$work/config" XDG_DATA_HOME="$work/data" \
    XDG_CACHE_HOME="$work/cache" XDG_STATE_HOME="$work/state"
  unset DBUS_SESSION_BUS_ADDRESS DISPLAY WAYLAND_DISPLAY
  # The shell and its services talk a lot; only Shotter's own lines are
  # shown, once the session has ended.
  INSIDE_HEADLESS=1 dbus-run-session -- "$0" "$@" >"$work/session.log" 2>&1 || true
  # The session's own documents portal can leave its mount behind.
  fusermount3 -u -z "$runtime/doc" 2>/dev/null || true
  rm -rf "$runtime"
  grep '^shotter:' "$work/shotter.log" || true
  exit 0
fi

vars=""
while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  vars="$vars $1"
  shift
done
[ "${1:-}" = "--" ] && shift

monitors=""
for m in ${MONITORS:-1280x800}; do monitors="$monitors --virtual-monitor $m"; done
# shellcheck disable=SC2086 # $monitors is a list of options
gnome-shell --headless --wayland --no-x11 $monitors >"$work/shell.log" 2>&1 &
shell=$!
i=0
while [ ! -S "$runtime/wayland-0" ] && [ $i -lt 50 ]; do sleep 0.2; i=$((i + 1)); done
export WAYLAND_DISPLAY=wayland-0 GDK_BACKEND=wayland
# A screenshot without a dialog needs permission, which the portal would
# ask for in a dialog nobody can answer here. It is granted only in this
# private session's own permission store, to Shotter's app ID (which it
# registers with the portals) and, should that fail, to the one the portal
# gives a host program: the one in its systemd scope (app-<id>-<n>.scope,
# the terminal or app this runs from), or none.
scope_id=$(sed -n 's|.*/app-\(.*\)-[0-9]*\.scope$|\1|p' /proc/self/cgroup | sed 's|^gnome-||')
for id in com.digitalku.shotter "" "$scope_id"; do
  gdbus call --session --dest org.freedesktop.impl.portal.PermissionStore \
    --object-path /org/freedesktop/impl/portal/PermissionStore \
    --method org.freedesktop.impl.portal.PermissionStore.SetPermission \
    screenshot true screenshot "$id" "['yes']" >/dev/null 2>&1 || true
done

# shellcheck disable=SC2086 # $vars is a list of VAR=value words
env $vars "${SHOTTER_BIN:-$root/target/debug/shotter}" "$@" >"$work/shotter.log" 2>&1 &
app=$!
if [ -n "${ACTION:-}" ]; then
  sleep 1
  gapplication action com.digitalku.shotter "$ACTION" >>"$work/shotter.log" 2>&1 || true
fi
sleep "${WAIT:-6}"
kill "$app" 2>/dev/null || true
sleep 0.5
kill "$shell" 2>/dev/null || true
wait 2>/dev/null || true
