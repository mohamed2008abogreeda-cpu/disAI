#!/bin/sh
set -eu
cd "$(dirname "$0")"

if [ -f ./fleet.env ]; then
  set -a
  . ./fleet.env
  set +a
fi

BINARY_URL="${FLEET_BINARY_URL:-https://github.com/mohamed2008abogreeda-cpu/disAI/releases/latest/download/fleet-linux-musl}"

if [ ! -x ./fleet ] || [ "${FLEET_AUTO_UPDATE:-0}" = "1" ]; then
  echo "[fleet-boot] Downloading latest static binary from $BINARY_URL"
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$BINARY_URL" -o ./fleet.tmp
  elif command -v wget >/dev/null 2>&1; then
    wget -qO ./fleet.tmp "$BINARY_URL"
  else
    echo "[fleet-boot] ERROR: neither curl nor wget is available" >&2
    exit 1
  fi
  chmod +x ./fleet.tmp
  mv ./fleet.tmp ./fleet
fi

exec ./fleet
