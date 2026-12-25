#!/bin/sh
# Offline regression test suite for start.sh supply-chain hardening (Task A5).
# Uses fake curl, wget, and sha256sum stubs on a temporary PATH so no network
# calls are made and no real binaries are touched.
#
# Expected environment variable contract for start.sh:
#   FLEET_AUTO_UPDATE    Defaults to 0 (off). Must be explicitly set to 1 to download.
#   FLEET_VERSION        Pinned release version (e.g. v0.1.0); required unless
#                        FLEET_BINARY_URL is explicitly pinned (must not use /latest/).
#   FLEET_BINARY_URL     Binary download URL; must not contain /latest/.
#   FLEET_BINARY_SHA256  Expected lowercase 64-hex SHA-256 digest (or fetched from
#                        a .sha256 sidecar URL by start.sh when verified).
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)"
TARGET_SCRIPT="$REPO_ROOT/start.sh"

if [ ! -f "$TARGET_SCRIPT" ]; then
  echo "FAIL: start.sh not found at $TARGET_SCRIPT" >&2
  exit 1
fi

PASS_COUNT=0
FAIL_COUNT=0
TMP_BASE="$(mktemp -d)"
trap 'rm -rf "$TMP_BASE"' EXIT

EXPECTED_SHA="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
WRONG_SHA="0000000000000000000000000000000000000000000000000000000000000000"
ACTUAL_MISMATCH_SHA="1111111111111111111111111111111111111111111111111111111111111111"

setup_case() {
  case_name="$1"
  CASE_DIR="$TMP_BASE/$case_name"
  WORKDIR="$CASE_DIR/work"
  STUB_BIN="$CASE_DIR/bin"
  CURL_LOG="$CASE_DIR/curl.log"
  WGET_LOG="$CASE_DIR/wget.log"
  SHA_LOG="$CASE_DIR/sha256sum.log"
  MARKER_FILE="$CASE_DIR/marker.log"
  OUT_LOG="$CASE_DIR/out.log"
  ERR_LOG="$CASE_DIR/err.log"

  mkdir -p "$WORKDIR" "$STUB_BIN"
  : > "$CURL_LOG"
  : > "$WGET_LOG"
  : > "$SHA_LOG"
  : > "$MARKER_FILE"
  : > "$OUT_LOG"
  : > "$ERR_LOG"

  # Strip CR so the script executes cleanly on Windows CRLF checkouts;
  # this is a no-op on Linux LF checkouts.
  tr -d '\r' < "$TARGET_SCRIPT" > "$WORKDIR/start.sh"
  chmod +x "$WORKDIR/start.sh"

  # Existing cached fake ./fleet binary.
  cat > "$WORKDIR/fleet" <<EOF
#!/bin/sh
echo "OLD_FLEET_RAN" >> "$MARKER_FILE"
exit 0
EOF
  chmod +x "$WORKDIR/fleet"

  # Fake curl stub: supports -o <file> <url>, <url> -o <file>, and stdout mode.
  cat > "$STUB_BIN/curl" <<'EOF'
#!/bin/sh
set -eu
out_file=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o|--output)
      shift
      out_file="${1:-}"
      ;;
    -*)
      ;;
    http://*|https://*|file://*)
      url="$1"
      ;;
  esac
  shift || true
done

echo "$url" >> "$STUB_CURL_LOG"

if [ "${STUB_CURL_FAIL_ALL:-0}" = "1" ]; then
  exit 22
fi

case "$url" in
  *.sha256|*.sha256sum|*checksums*)
    if [ "${STUB_CURL_FAIL_SHA:-0}" = "1" ]; then
      exit 22
    fi
    if [ -n "$out_file" ]; then
      printf '%s  fleet-linux-musl\n' "$STUB_REMOTE_SHA_CONTENT" > "$out_file"
    else
      printf '%s  fleet-linux-musl\n' "$STUB_REMOTE_SHA_CONTENT"
    fi
    exit 0
    ;;
  *)
    payload="$(printf '#!/bin/sh\necho "NEW_FLEET_RAN" >> "%s"\nexit 0\n' "$STUB_MARKER_FILE")"
    if [ -n "$out_file" ]; then
      printf '%s' "$payload" > "$out_file"
    else
      printf '%s' "$payload"
    fi
    exit 0
    ;;
esac
EOF
  chmod +x "$STUB_BIN/curl"

  # Fake wget stub: never touches the network; logs calls and fails closed.
  cat > "$STUB_BIN/wget" <<'EOF'
#!/bin/sh
echo "$*" >> "$STUB_WGET_LOG"
exit 8
EOF
  chmod +x "$STUB_BIN/wget"

  # Fake sha256sum stub: logs invocation and returns configured digest.
  cat > "$STUB_BIN/sha256sum" <<'EOF'
#!/bin/sh
set -eu
echo "$*" >> "$STUB_SHA_LOG"
if [ "${1:-}" = "-c" ] || [ "${1:-}" = "--check" ]; then
  checkfile="${2:-}"
  if [ -n "$checkfile" ] && grep -q "$STUB_COMPUTED_SHA" "$checkfile"; then
    echo "fleet.tmp: OK"
    exit 0
  fi
  echo "fleet.tmp: FAILED" >&2
  exit 1
fi
target="${1:-fleet.tmp}"
printf '%s  %s\n' "$STUB_COMPUTED_SHA" "$target"
exit 0
EOF
  chmod +x "$STUB_BIN/sha256sum"
}

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  echo "PASS: $1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  echo "FAIL: $1 — $2" >&2
}

run_start_sh() {
  rc=0
  env -u FLEET_AUTO_UPDATE -u FLEET_BINARY_URL -u FLEET_VERSION \
      -u FLEET_BINARY_SHA256 -u FLEET_SHA256_URL \
      PATH="$STUB_BIN:$PATH" \
      STUB_CURL_LOG="$CURL_LOG" \
      STUB_WGET_LOG="$WGET_LOG" \
      STUB_SHA_LOG="$SHA_LOG" \
      STUB_MARKER_FILE="$MARKER_FILE" \
      "$@" \
      sh "$WORKDIR/start.sh" >"$OUT_LOG" 2>"$ERR_LOG" || rc=$?
}

# ---------------------------------------------------------------------------
# Case 1: Default behaviour — auto-update must be OFF by default.
# ---------------------------------------------------------------------------
setup_case "case1_no_auto_update_default"
run_start_sh \
  STUB_CURL_FAIL_ALL=1 \
  STUB_COMPUTED_SHA="$EXPECTED_SHA" \
  STUB_REMOTE_SHA_CONTENT="$EXPECTED_SHA"

if [ "$rc" -ne 0 ]; then
  fail "case1_no_auto_update_default" "expected exit 0, got $rc (stderr: $(tr '\n' ' ' < "$ERR_LOG"))"
elif [ -s "$CURL_LOG" ] || [ -s "$WGET_LOG" ]; then
  fail "case1_no_auto_update_default" "downloader was invoked by default (curl=$(cat "$CURL_LOG"), wget=$(cat "$WGET_LOG"))"
elif ! grep -q "OLD_FLEET_RAN" "$MARKER_FILE"; then
  fail "case1_no_auto_update_default" "existing ./fleet was not executed"
else
  pass "case1_no_auto_update_default (no download by default, existing binary ran)"
fi

# ---------------------------------------------------------------------------
# Case 2: Auto-update enabled without pinned version must refuse /latest/.
# ---------------------------------------------------------------------------
setup_case "case2_refuse_latest_unpinned"
run_start_sh \
  FLEET_AUTO_UPDATE=1 \
  STUB_CURL_FAIL_ALL=0 \
  STUB_COMPUTED_SHA="$EXPECTED_SHA" \
  STUB_REMOTE_SHA_CONTENT="$EXPECTED_SHA"

if [ "$rc" -eq 0 ]; then
  fail "case2_refuse_latest_unpinned" "expected non-zero exit when fetching latest without pinned version, got 0"
elif grep -q "/latest/" "$CURL_LOG" 2>/dev/null; then
  fail "case2_refuse_latest_unpinned" "curl attempted to fetch unpinned /latest/ URL: $(cat "$CURL_LOG")"
elif [ -s "$MARKER_FILE" ]; then
  fail "case2_refuse_latest_unpinned" "binary was executed despite unpinned latest refusal: $(cat "$MARKER_FILE")"
else
  pass "case2_refuse_latest_unpinned (failed closed, did not fetch /latest/ or run binary)"
fi

# ---------------------------------------------------------------------------
# Case 3: Auto-update with pinned URL but missing checksum must fail closed.
# ---------------------------------------------------------------------------
setup_case "case3_missing_checksum_fails_closed"
run_start_sh \
  FLEET_AUTO_UPDATE=1 \
  FLEET_VERSION="v0.1.0" \
  FLEET_BINARY_URL="https://example.invalid/releases/download/v0.1.0/fleet-linux-musl" \
  STUB_CURL_FAIL_ALL=0 \
  STUB_CURL_FAIL_SHA=1 \
  STUB_COMPUTED_SHA="$EXPECTED_SHA" \
  STUB_REMOTE_SHA_CONTENT=""

if [ "$rc" -eq 0 ]; then
  fail "case3_missing_checksum_fails_closed" "expected non-zero exit when checksum is missing, got 0"
elif grep -q "NEW_FLEET_RAN" "$WORKDIR/fleet"; then
  fail "case3_missing_checksum_fails_closed" "existing ./fleet was replaced despite missing checksum"
elif [ -s "$MARKER_FILE" ]; then
  fail "case3_missing_checksum_fails_closed" "binary was executed despite missing checksum: $(cat "$MARKER_FILE")"
else
  pass "case3_missing_checksum_fails_closed (failed closed, binary untouched and not executed)"
fi

# ---------------------------------------------------------------------------
# Case 4: SHA-256 mismatch must fail closed without replacing/running binary.
# ---------------------------------------------------------------------------
setup_case "case4_checksum_mismatch_fails_closed"
run_start_sh \
  FLEET_AUTO_UPDATE=1 \
  FLEET_VERSION="v0.1.0" \
  FLEET_BINARY_URL="https://example.invalid/releases/download/v0.1.0/fleet-linux-musl" \
  FLEET_BINARY_SHA256="$WRONG_SHA" \
  STUB_CURL_FAIL_ALL=0 \
  STUB_CURL_FAIL_SHA=0 \
  STUB_COMPUTED_SHA="$ACTUAL_MISMATCH_SHA" \
  STUB_REMOTE_SHA_CONTENT="$WRONG_SHA"

if [ "$rc" -eq 0 ]; then
  fail "case4_checksum_mismatch_fails_closed" "expected non-zero exit on SHA-256 mismatch, got 0"
elif grep -q "NEW_FLEET_RAN" "$WORKDIR/fleet"; then
  fail "case4_checksum_mismatch_fails_closed" "existing ./fleet was replaced despite SHA-256 mismatch"
elif [ -s "$MARKER_FILE" ]; then
  fail "case4_checksum_mismatch_fails_closed" "binary was executed despite SHA-256 mismatch: $(cat "$MARKER_FILE")"
else
  pass "case4_checksum_mismatch_fails_closed (failed closed, binary untouched and not executed)"
fi

# ---------------------------------------------------------------------------
# Case 5: Pinned version + explicit auto-update + matching SHA-256 succeeds.
# ---------------------------------------------------------------------------
setup_case "case5_pinned_matching_sha_succeeds"
run_start_sh \
  FLEET_AUTO_UPDATE=1 \
  FLEET_VERSION="v0.1.0" \
  FLEET_BINARY_URL="https://example.invalid/releases/download/v0.1.0/fleet-linux-musl" \
  FLEET_BINARY_SHA256="$EXPECTED_SHA" \
  STUB_CURL_FAIL_ALL=0 \
  STUB_CURL_FAIL_SHA=0 \
  STUB_COMPUTED_SHA="$EXPECTED_SHA" \
  STUB_REMOTE_SHA_CONTENT="$EXPECTED_SHA"

if [ "$rc" -ne 0 ]; then
  fail "case5_pinned_matching_sha_succeeds" "expected exit 0, got $rc (stderr: $(tr '\n' ' ' < "$ERR_LOG"))"
elif [ ! -s "$SHA_LOG" ]; then
  fail "case5_pinned_matching_sha_succeeds" "sha256sum was not invoked to verify downloaded binary"
elif ! grep -q "NEW_FLEET_RAN" "$MARKER_FILE"; then
  fail "case5_pinned_matching_sha_succeeds" "verified new ./fleet binary was not executed"
else
  pass "case5_pinned_matching_sha_succeeds (checksum verified and new binary ran)"
fi

echo "---"
echo "Results: $PASS_COUNT passed, $FAIL_COUNT failed"
if [ "$FAIL_COUNT" -gt 0 ]; then
  exit 1
fi
exit 0
