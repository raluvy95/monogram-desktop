#!/bin/sh
# Runs Prosody, and stops the container when no client has been connected for IDLE_SECONDS (default: one hour).
# Anything that connects to the c2s port counts as use, so the tests keep the server alive while they run.
IDLE_SECONDS="${IDLE_SECONDS:-3600}"
CHECK_EVERY=30

prosody &
PROSODY=$!
trap 'kill "$PROSODY" 2>/dev/null' TERM INT

idle=0
while kill -0 "$PROSODY" 2>/dev/null; do
  sleep "$CHECK_EVERY" &
  wait $!
  # Established connections (state 01) whose local port is 5222, which is 1466 in hex.
  connections=$(cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | awk '$4 == "01" && $2 ~ /:1466$/ {n++} END {print n + 0}')
  if [ "$connections" -gt 0 ]; then
    idle=0
  else
    idle=$((idle + CHECK_EVERY))
  fi
  if [ "$idle" -ge "$IDLE_SECONDS" ]; then
    echo "idle for ${IDLE_SECONDS}s: stopping Prosody"
    kill "$PROSODY"
  fi
done
wait "$PROSODY"
