#!/bin/sh
# Run the display-needing (ignored) GTK tests without a visible display or your desktop session.
#
#     tools/headless-gtk-test.sh <cargo test args>
#     tools/headless-gtk-test.sh --bin monogram-desktop -- --ignored the_dialog_crops
#     tools/headless-gtk-test.sh --bin monogram-desktop -- --ignored --exact native_input::wayland_input_reaches_real_widgets
#
# Nothing appears on your screen and the tests get their own private D-Bus session. Backends, in
# the order they are auto-detected:
#   kwin      KWin's virtual compositor: a real Wayland compositor with no output, so GTK gets the
#             frame clock and mapping that row rendering and animation need.
#   weston    Weston's headless backend with the pixman renderer: the same idea without KWin, and
#             what NixOS (default.nix) uses. No GPU, no input device, no X server.
#   broadway  GTK's in-memory Broadway display. Fine for widget-only tests, but with no viewer
#             connected it never ticks the frame clock, so timeline rendering stalls.
# Configuration is isolated too: HOME, XDG_* and the runtime dir point at a temp sandbox that is
# deleted afterwards, so your real settings are never read or modified.
# Set HEADLESS_BACKEND=kwin|weston|broadway to force one. Real input tests use KWin's native
# Wayland protocols; Weston/Broadway are for rendering/widget tests only. No X server is used.
set -eu
# Everything below, the compositor included, runs inside a private D-Bus session, so nothing
# registers on or talks to your real session bus.
# The private bus must not start anything on demand. With the stock session configuration it
# activates desktop services (xdg-desktop-portal, ksecretd, ...) through your user systemd, and
# those outlive the run: hundreds of idle processes after a few hundred runs. So the bus gets the
# system session policy with every service directory removed, as tests/keyring_fixture.sh does;
# a client that asks for a service that is not there just does without it.
# Anything else that did get started would also keep the log pipe open and hang whoever reads it,
# so the session's output goes to a log file, which is printed once the session is gone; the exit
# status is the tests'.
if [ -z "${HEADLESS_INNER:-}" ]; then
    log="$(mktemp "${TMPDIR:-/tmp}/headless-gtk.XXXXXX")"
    conf="$(mktemp "${TMPDIR:-/tmp}/headless-gtk-bus.XXXXXX")"
    status=0
    # The stock session policy: /etc on most systems, /usr/share on Arch. HEADLESS_BUS_CONFIG
    # overrides it. Without one the run is refused: a bus that can start services leaks processes.
    source_config=""
    for candidate in "${HEADLESS_BUS_CONFIG:-}" /etc/dbus-1/session.conf /usr/share/dbus-1/session.conf; do
        if [ -n "$candidate" ] && [ -r "$candidate" ]; then
            source_config="$candidate"
            break
        fi
    done
    if [ -z "$source_config" ] || ! python3 -I - "$source_config" "$conf" <<'PY'
import sys
import xml.etree.ElementTree as ET
tree = ET.parse(sys.argv[1])
root = tree.getroot()
for child in list(root):
    if child.tag in {"standard_session_servicedirs", "servicedir", "includedir", "include", "servicehelper"}:
        root.remove(child)
tree.write(sys.argv[2], encoding="utf-8", xml_declaration=True)
PY
    then
        rm -f "$log" "$conf"
        echo "headless-gtk-test: no D-Bus session.conf found to derive a no-activation bus from." >&2
        echo "Set HEADLESS_BUS_CONFIG=/path/to/session.conf. Refusing to run: the stock bus starts" >&2
        echo "desktop services (portals, ksecretd) that are never cleaned up." >&2
        exit 1
    fi
    trap 'rm -f "$log" "$conf"' EXIT
    HEADLESS_INNER=1 HEADLESS_LOG="$log" dbus-run-session --config-file="$conf" -- "$0" "$@" >>"$log" 2>&1 </dev/null || status=$?
    cat "$log"
    rm -f "$log" "$conf"
    exit "$status"
fi
exec >>"$HEADLESS_LOG" 2>&1
project="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
# Isolate configuration: KWin, GTK, GSettings and the app itself get a throwaway HOME and XDG tree
# (and a private runtime dir for the Wayland socket), so nothing reads or writes your real
# ~/.config, ~/.local/share, ~/.cache or $XDG_RUNTIME_DIR. Cargo and rustup keep using the real
# toolchain and registry through explicit CARGO_HOME/RUSTUP_HOME. The build dir is the project's.
real_home="${HOME:-}"
export CARGO_HOME="${CARGO_HOME:-$real_home/.cargo}"
export RUSTUP_HOME="${RUSTUP_HOME:-$real_home/.rustup}"
sandbox="$(mktemp -d "${TMPDIR:-/tmp}/headless-gtk-home.XXXXXX")"
compositor=
input_pid=
cleanup() {
    status=$?
    trap - EXIT
    if [ -n "$input_pid" ]; then kill "$input_pid" 2>/dev/null || true; wait "$input_pid" 2>/dev/null || true; fi
    if [ -n "$compositor" ]; then kill "$compositor" 2>/dev/null || true; wait "$compositor" 2>/dev/null || true; fi
    if [ "$status" -ne 0 ]; then
        for diagnostic in "$sandbox/compositor.log" "$sandbox/input.log"; do
            [ ! -f "$diagnostic" ] || cat "$diagnostic"
        done
    fi
    rm -rf "$sandbox"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
mkdir -p "$sandbox/home" "$sandbox/config" "$sandbox/data" "$sandbox/cache" "$sandbox/state" "$sandbox/runtime"
chmod 700 "$sandbox/runtime"
export HOME="$sandbox/home" XDG_CONFIG_HOME="$sandbox/config" XDG_DATA_HOME="$sandbox/data" \
    XDG_CACHE_HOME="$sandbox/cache" XDG_STATE_HOME="$sandbox/state" XDG_RUNTIME_DIR="$sandbox/runtime" \
    GSETTINGS_BACKEND=memory
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET XAUTHORITY XDG_SESSION_TYPE \
    XDG_CONFIG_DIRS SSH_AUTH_SOCK GNOME_KEYRING_CONTROL KDE_FULL_SESSION KDE_SESSION_VERSION \
    MONOGRAM_NATIVE_INPUT MONOGRAM_HEADLESS_INPUT_SOCKET
export LIBGL_ALWAYS_SOFTWARE=1
backend="${HEADLESS_BACKEND:-}"
if [ -z "$backend" ]; then
    if command -v kwin_wayland >/dev/null 2>&1; then backend=kwin
    elif command -v weston >/dev/null 2>&1; then backend=weston
    else
        echo "Install kwin_wayland (input + rendering) or weston (rendering only)." >&2
        exit 1
    fi
fi
runtime="${XDG_RUNTIME_DIR:-/tmp}"
case "$backend" in
kwin)
    socket="monogram-headless-$$"
    kwin_wayland --virtual --socket "$socket" --width 1600 --height 1000 --no-lockscreen \
        --no-global-shortcuts --no-kactivities >"$sandbox/compositor.log" 2>&1 &
    compositor=$!
    i=0
    while [ ! -S "$runtime/$socket" ] && [ "$i" -lt 100 ]; do
        kill -0 "$compositor" 2>/dev/null || break
        sleep 0.1; i=$((i + 1))
    done
    [ -S "$runtime/$socket" ] || { echo "kwin_wayland --virtual did not start" >&2; exit 1; }
    gdk="GDK_BACKEND=wayland WAYLAND_DISPLAY=$socket"
    export WAYLAND_DISPLAY="$socket"
    export MONOGRAM_HEADLESS_INPUT_SOCKET="$runtime/input.sock"
    export MONOGRAM_NATIVE_INPUT="$project/tools/native-input.py"
    for protocol in fake-input plasma-window-management; do
        wayland-scanner client-header "$project/tests/wayland/$protocol.xml" "$sandbox/$protocol.h"
        wayland-scanner private-code "$project/tests/wayland/$protocol.xml" "$sandbox/$protocol.c"
    done
    # Test tooling only: no new application dependency or build-script changes.
    # shellcheck disable=SC2046
    "${CC:-cc}" -std=c11 -Wall -Wextra -Werror -I"$sandbox" "$project/tests/wayland/input.c" \
        "$sandbox/fake-input.c" "$sandbox/plasma-window-management.c" \
        $(pkg-config --cflags --libs wayland-client xkbcommon) -o "$sandbox/native-input"
    "$sandbox/native-input" >"$sandbox/input.log" 2>&1 &
    input_pid=$!
    i=0
    while [ ! -S "$MONOGRAM_HEADLESS_INPUT_SOCKET" ] && [ "$i" -lt 100 ]; do
        kill -0 "$input_pid" 2>/dev/null || break
        sleep 0.1; i=$((i + 1))
    done
    [ -S "$MONOGRAM_HEADLESS_INPUT_SOCKET" ] || { echo "Wayland input service did not start" >&2; exit 1; }
    ;;
weston)
    socket="monogram-headless-$$"
    weston --backend=headless --renderer=pixman --socket="$socket" --width=1600 --height=1000 \
        >"$sandbox/compositor.log" 2>&1 &
    compositor=$!
    i=0
    while [ ! -S "$runtime/$socket" ] && [ "$i" -lt 100 ]; do
        kill -0 "$compositor" 2>/dev/null || break
        sleep 0.1; i=$((i + 1))
    done
    [ -S "$runtime/$socket" ] || { echo "weston --backend=headless did not start" >&2; exit 1; }
    gdk="GDK_BACKEND=wayland WAYLAND_DISPLAY=$socket GSK_RENDERER=cairo"
    ;;
broadway)
    display=":${BROADWAY_TEST_DISPLAY:-47}"
    gtk4-broadwayd "$display" >"$sandbox/compositor.log" 2>&1 &
    compositor=$!
    sleep 1
    gdk="GDK_BACKEND=broadway BROADWAY_DISPLAY=$display GSK_RENDERER=cairo"
    ;;
*) echo "unknown HEADLESS_BACKEND '$backend'" >&2; exit 1 ;;
esac
status=0
if [ "${1:-}" = "--command" ]; then
    shift
    [ "$#" -gt 0 ] || { echo "--command requires a program" >&2; exit 1; }
else
    set -- cargo test "$@"
fi
# shellcheck disable=SC2086
env $gdk GTK_A11Y=none NO_AT_BRIDGE=1 "$@" || status=$?
exit "$status"
