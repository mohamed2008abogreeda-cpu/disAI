#!/bin/sh
set -eu
cd "$(dirname "$0")"

if [ -f ./fleet.env ]; then
  set -a
  . ./fleet.env
  set +a
fi

TMP_BIN=""
TMP_SHA=""

cleanup() {
  if [ -n "$TMP_BIN" ] && [ -e "$TMP_BIN" ]; then
    rm -f "$TMP_BIN"
  fi
  if [ -n "$TMP_SHA" ] && [ -e "$TMP_SHA" ]; then
    rm -f "$TMP_SHA"
  fi
}

trap cleanup EXIT HUP INT TERM

is_valid_sha256() {
  val="$1"
  (
    LC_ALL=C
    export LC_ALL
    case "$val" in
      *[!0-9a-f]*|"") exit 1 ;;
    esac
  ) || return 1
  [ "${#val}" -eq 64 ]
}

is_valid_version() {
  ver="$1"
  [ -n "$ver" ] || return 1
  ver_lower="$(LC_ALL=C printf '%s' "$ver" | LC_ALL=C tr '[:upper:]' '[:lower:]')"
  case "$ver_lower" in
    latest) return 1 ;;
  esac
  (
    LC_ALL=C
    export LC_ALL
    case "$ver" in
      *..*|*[!A-Za-z0-9._+-]*) exit 1 ;;
    esac
  )
}

is_https_url() {
  case "$1" in
    https://*) return 0 ;;
    *) return 1 ;;
  esac
}

is_pinned_url() {
  lower="$(LC_ALL=C printf '%s' "$1" | LC_ALL=C tr '[:upper:]' '[:lower:]')"
  case "$lower" in
    */latest/*|*/latest|*/latest\?*|*/latest#*|\
    *\?*/latest*|*#*/latest*) return 1 ;;
    *) return 0 ;;
  esac
}

download_file() {
  src_url="$1"
  dest_path="$2"
  if command -v curl >/dev/null 2>&1; then
    curl --proto '=https' --proto-redir '=https' -fsSL -o "$dest_path" -- "$src_url"
  elif command -v wget >/dev/null 2>&1; then
    wget --https-only -qO "$dest_path" -- "$src_url"
  else
    echo "[fleet-boot] ERROR: neither curl nor wget is available" >&2
    return 1
  fi
}

if [ "${FLEET_AUTO_UPDATE:-0}" = "1" ]; then
  VERSION="${FLEET_VERSION:-}"
  BINARY_URL="${FLEET_BINARY_URL:-}"

  if [ -n "$VERSION" ]; then
    if ! is_valid_version "$VERSION"; then
      echo "[fleet-boot] ERROR: FLEET_VERSION must be a pinned release tag, got '$VERSION'" >&2
      exit 1
    fi
  fi

  if [ -z "$BINARY_URL" ]; then
    if [ -z "$VERSION" ]; then
      echo "[fleet-boot] ERROR: FLEET_AUTO_UPDATE=1 requires FLEET_VERSION or an explicit pinned FLEET_BINARY_URL" >&2
      exit 1
    fi
    BINARY_URL="https://github.com/mohamed2008abogreeda-cpu/disAI/releases/download/${VERSION}/fleet-linux-musl"
  fi

  if ! is_https_url "$BINARY_URL"; then
    echo "[fleet-boot] ERROR: FLEET_BINARY_URL must use https://" >&2
    exit 1
  fi

  if ! is_pinned_url "$BINARY_URL"; then
    echo "[fleet-boot] ERROR: refusing unpinned /latest/ URL: $BINARY_URL" >&2
    exit 1
  fi

  if ! command -v sha256sum >/dev/null 2>&1; then
    echo "[fleet-boot] ERROR: sha256sum is required for verified auto-update" >&2
    exit 1
  fi

  EXPECTED_SHA256="${FLEET_BINARY_SHA256:-${FLEET_SHA256:-}}"
  if [ -z "$EXPECTED_SHA256" ]; then
    SHA256_URL="${FLEET_SHA256_URL:-${BINARY_URL}.sha256}"
    if ! is_https_url "$SHA256_URL" || ! is_pinned_url "$SHA256_URL"; then
      echo "[fleet-boot] ERROR: checksum URL must be a pinned https:// URL: $SHA256_URL" >&2
      exit 1
    fi
    TMP_SHA="$(mktemp ./fleet.sha256.XXXXXX)"
    if ! download_file "$SHA256_URL" "$TMP_SHA" || [ ! -s "$TMP_SHA" ]; then
      echo "[fleet-boot] ERROR: failed to download SHA-256 checksum from $SHA256_URL" >&2
      exit 1
    fi
    EXPECTED_SHA256="$(awk 'NR==1 { print $1 }' "$TMP_SHA")"
  fi

  if ! is_valid_sha256 "$EXPECTED_SHA256"; then
    echo "[fleet-boot] ERROR: missing or malformed SHA-256 digest (expected 64 lowercase hex chars)" >&2
    exit 1
  fi

  echo "[fleet-boot] Downloading pinned static binary from $BINARY_URL"
  TMP_BIN="$(mktemp ./fleet.tmp.XXXXXX)"
  if ! download_file "$BINARY_URL" "$TMP_BIN" || [ ! -s "$TMP_BIN" ]; then
    echo "[fleet-boot] ERROR: failed to download binary from $BINARY_URL" >&2
    exit 1
  fi

  ACTUAL_SHA256="$(sha256sum "$TMP_BIN" | awk '{ print $1 }')"
  if ! is_valid_sha256 "$ACTUAL_SHA256"; then
    echo "[fleet-boot] ERROR: sha256sum returned malformed digest" >&2
    exit 1
  fi

  if [ "$ACTUAL_SHA256" != "$EXPECTED_SHA256" ]; then
    echo "[fleet-boot] ERROR: SHA-256 mismatch (expected $EXPECTED_SHA256, got $ACTUAL_SHA256)" >&2
    exit 1
  fi

  chmod +x "$TMP_BIN"
  mv -f "$TMP_BIN" ./fleet
  TMP_BIN=""
  cleanup
  TMP_SHA=""
fi

if [ ! -x ./fleet ]; then
  echo "[fleet-boot] ERROR: ./fleet binary not found or not executable" >&2
  exit 1
fi

trap - EXIT HUP INT TERM
exec ./fleet
