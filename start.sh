#!/bin/sh
set -eu
cd "$(dirname "$0")"

if [ -f ./fleet.env ]; then
  set -a
  . ./fleet.env
  set +a
fi

BINARY_URL="${FLEET_BINARY_URL:-https://github.com/mohamed2008abogreeda-cpu/disAI/releases/latest/download/fleet-linux-musl}"

if [ "${FLEET_AUTO_UPDATE:-1}" = "1" ] || [ ! -x ./fleet ]; then
  echo "[fleet-boot] Downloading latest static binary from $BINARY_URL"
  if command -v curl >/dev/null 2>&1; then
    if curl -fsSL "$BINARY_URL" -o ./fleet.tmp && [ -s ./fleet.tmp ]; then
      chmod +x ./fleet.tmp
      mv ./fleet.tmp ./fleet
    else
      rm -f ./fleet.tmp
      if [ ! -x ./fleet ]; then
        echo "[fleet-boot] ERROR: failed to download binary and no cached ./fleet exists" >&2
        exit 1
      fi
      echo "[fleet-boot] WARN: download failed, falling back to cached ./fleet" >&2
    fi
  elif command -v wget >/dev/null 2>&1; then
    if wget -qO ./fleet.tmp "$BINARY_URL" && [ -s ./fleet.tmp ]; then
      chmod +x ./fleet.tmp
      mv ./fleet.tmp ./fleet
    else
      rm -f ./fleet.tmp
      if [ ! -x ./fleet ]; then
        echo "[fleet-boot] ERROR: failed to download binary and no cached ./fleet exists" >&2
        exit 1
      fi
      echo "[fleet-boot] WARN: download failed, falling back to cached ./fleet" >&2
    fi
  else
    echo "[fleet-boot] ERROR: neither curl nor wget is available" >&2
    exit 1
  fi
fi

exec ./fleet
