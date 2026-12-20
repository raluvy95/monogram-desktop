#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
case ${1:-all} in
    all)
        failed=
        for scenario in direct room omemo legacy pq room-legacy room-pq; do
            tools/test-xmpp-archive.sh "$scenario" || failed="$failed $scenario"
        done
        if [ -n "$failed" ]; then
            echo "Failed archive tests:$failed" >&2
            exit 1
        fi
        exit 0 ;;
    direct) test=catches_up_across_multiple_real_archive_pages ;;
    room) test=room::catches_up_room ;;
    omemo) test=omemo::catches_up_omemo ;;
    legacy) test=omemo::catches_up_legacy ;;
    pq) test=omemo::catches_up_pq ;;
    room-legacy) test=room::catches_up_room_legacy ;;
    room-pq) test=room::catches_up_room_pq ;;
    *) echo "Usage: $0 [all|direct|room|omemo|legacy|pq|room-legacy|room-pq]" >&2; exit 2 ;;
esac
if [ "$1" != direct ] && ! command -v gnome-keyring-daemon >/dev/null; then
    echo "Room and OMEMO tests require gnome-keyring-daemon on PATH" >&2
    exit 1
fi
test="archive_prosody_native::$test"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cargo test --bin monogram-desktop --no-run --message-format=json-render-diagnostics >"$tmp/build"
binary=$(python3 - "$tmp/build" <<'PY'
import json, sys
with open(sys.argv[1]) as build:
    binary, = (m["executable"] for m in map(json.loads, build)
               if m.get("executable") and m["target"]["name"] == "monogram-desktop")
print(binary)
PY
)
# A stale filter otherwise silently passes with zero tests.
"$binary" --list --ignored --exact "$test" | grep -Fx "$test: test"
compose() {
    docker compose -p "xmpp-archive-$$" -f docker/docker-compose.yml "$@"
}
cleanup() {
    compose down --timeout 3
    rm -rf "$tmp"
}
trap cleanup EXIT
if ! docker image inspect xmpp-test-prosody:latest >/dev/null 2>&1; then
    compose build prosody
fi
compose up -d --wait --wait-timeout 60 || { compose logs --tail 30 prosody; exit 1; }
compose cp prosody:/tmp/xmpp/ca.crt "$tmp/ca.crt"
address=$(compose port prosody 5222)
export MONOGRAM_IT_PORT="${address##*:}" SSL_CERT_FILE="$tmp/ca.crt"
if [ "$1" != direct ]; then
    bus=/usr/share/dbus-1/session.conf
    [ -f "$bus" ] || bus=/etc/dbus-1/session.conf
    tools/headless-gtk-test.sh --command bash tests/keyring_fixture.sh "$binary" "$bus" "$test"
else
    tools/headless-gtk-test.sh --command "$binary" --ignored --exact "$test" --nocapture
fi
