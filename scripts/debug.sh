#!/usr/bin/env bash
# Sends one command to the running browser's debug socket and prints the JSON reply.
# Start the browser with scripts/dev.sh first.
#
# Usage: scripts/debug.sh COMMAND [ARGS...]   (scripts/debug.sh help lists the commands)

set -euo pipefail
cd "$(dirname "$0")/.."

SOCKET="$PWD/target/debug.sock"
if [ ! -S "$SOCKET" ]; then
    echo "No debug socket at $SOCKET; start the browser with scripts/dev.sh" >&2
    exit 1
fi
printf '%s\n' "$*" | nc -U "$SOCKET"
