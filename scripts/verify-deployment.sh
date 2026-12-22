#!/usr/bin/env bash
#
# verify-deployment.sh — verify a deployed KeyLeaseRegistry against .env.
#
# Reads KEYLEASE_CONTRACT_ID (and optional network/source settings) from .env or
# the environment, then checks version, schema_version, code_schema_version,
# is_paused, get_admin, get_token, get_protocol_fee and the demo service. Prints
# PASS/WARN/FAIL per check and exits non-zero on any mismatch.
#
# Usage
#   ./scripts/verify-deployment.sh [--env-file .env] [--dry-run]
#
# Options
#   --env-file <path>   Env file to read. Default: .env
#   --dry-run           Validate inputs and print the checks that would run.
#   -h, --help          Show this help.
#
# Environment
#   KEYLEASE_CONTRACT_ID            Required. Registry contract id (C...).
#   KEYLEASE_NETWORK                Network name. Default: testnet
#   SOURCE_ACCOUNT                  stellar CLI identity for read invocations. Default: keylease-admin
#   KEYLEASE_ADMIN                  Expected admin address (optional check target).
#   KEYLEASE_TOKEN_ADDRESS          Expected escrow token (optional check target).
#   KEYLEASE_SERVICE_ID             Service id to verify. Default: 1
#   KEYLEASE_EXPECTED_VERSION       Expected version() output (optional).
#   KEYLEASE_EXPECTED_FEE_BPS       Expected protocol fee in bps (optional).
#   KEYLEASE_EXPECTED_FEE_RECIPIENT Expected fee recipient address or "none" (optional).
#   KEYLEASE_EXPECTED_WASM_HASH     Expected 64-hex-char on-chain Wasm SHA-256 hash (optional).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# Sourced at runtime; standalone shellcheck without -x does not follow external files.
# shellcheck source=scripts/lib/common.sh disable=SC1091
. "$REPO_ROOT/scripts/lib/common.sh"

ENV_FILE=".env"
DRY_RUN=0

usage() { sed -n '2,28p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }
die() { kl_die "$@"; }
info() { kl_info "$@"; }
need_value() { kl_need_value "$@"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --env-file) kl_need_value "$@"; ENV_FILE="$2"; shift ;;
    --env-file=*) ENV_FILE="${1#*=}" ;;
    --dry-run) DRY_RUN=1 ;;
    -h|--help) usage; exit 0 ;;
    *) kl_unknown_arg "$1" usage ;;
  esac
  shift
done

kl_load_env_file "$ENV_FILE" '^(KEYLEASE_.*|SOURCE_ACCOUNT|NETWORK)$'

KEYLEASE_CONTRACT_ID="${KEYLEASE_CONTRACT_ID:-}"
KEYLEASE_NETWORK="${KEYLEASE_NETWORK:-${NETWORK:-testnet}}"
SOURCE_ACCOUNT="${SOURCE_ACCOUNT:-keylease-admin}"
KEYLEASE_SERVICE_ID="${KEYLEASE_SERVICE_ID:-1}"
KEYLEASE_ADMIN="${KEYLEASE_ADMIN:-}"
KEYLEASE_TOKEN_ADDRESS="${KEYLEASE_TOKEN_ADDRESS:-}"
KEYLEASE_EXPECTED_VERSION="${KEYLEASE_EXPECTED_VERSION:-}"
KEYLEASE_EXPECTED_FEE_BPS="${KEYLEASE_EXPECTED_FEE_BPS:-${KEYLEASE_PROTOCOL_FEE_BPS:-}}"
KEYLEASE_EXPECTED_FEE_RECIPIENT="${KEYLEASE_EXPECTED_FEE_RECIPIENT:-${KEYLEASE_FEE_RECIPIENT:-}}"
KEYLEASE_EXPECTED_WASM_HASH="${KEYLEASE_EXPECTED_WASM_HASH:-}"

[ -n "$KEYLEASE_CONTRACT_ID" ] || die "KEYLEASE_CONTRACT_ID is required (set it in $ENV_FILE or the environment)"
printf '%s' "$KEYLEASE_CONTRACT_ID" | grep -Eq '^C[A-Z0-9]{55}$' \
  || die "KEYLEASE_CONTRACT_ID must be a contract id starting with C, got: $KEYLEASE_CONTRACT_ID"
printf '%s' "$KEYLEASE_SERVICE_ID" | grep -Eq '^[0-9]+$' \
  || die "KEYLEASE_SERVICE_ID must be a whole number, got: $KEYLEASE_SERVICE_ID"
if [ -n "$KEYLEASE_EXPECTED_FEE_BPS" ]; then
  printf '%s' "$KEYLEASE_EXPECTED_FEE_BPS" | grep -Eq '^[0-9]+$' \
    || die "KEYLEASE_EXPECTED_FEE_BPS must be a whole number, got: $KEYLEASE_EXPECTED_FEE_BPS"
fi
if [ -n "$KEYLEASE_EXPECTED_WASM_HASH" ]; then
  KEYLEASE_EXPECTED_WASM_HASH="$(printf '%s' "$KEYLEASE_EXPECTED_WASM_HASH" | tr 'A-F' 'a-f')"
  printf '%s' "$KEYLEASE_EXPECTED_WASM_HASH" | grep -Eq '^[0-9a-f]{64}$' \
    || die "KEYLEASE_EXPECTED_WASM_HASH must be 64 hex characters, got: $KEYLEASE_EXPECTED_WASM_HASH"
fi

if [ "$DRY_RUN" = "1" ]; then
  fee_expect=""
  if [ -n "$KEYLEASE_EXPECTED_FEE_BPS" ] || [ -n "$KEYLEASE_EXPECTED_FEE_RECIPIENT" ]; then
    fee_expect=" (expect bps=${KEYLEASE_EXPECTED_FEE_BPS:-any}, recipient=${KEYLEASE_EXPECTED_FEE_RECIPIENT:-any})"
  fi
  wasm_dry_note="skipped: KEYLEASE_EXPECTED_WASM_HASH unset"
  if [ -n "$KEYLEASE_EXPECTED_WASM_HASH" ]; then
    wasm_dry_note="expect $KEYLEASE_EXPECTED_WASM_HASH"
  fi
  cat <<EOF
dry run: no network calls will be made
  env file: $ENV_FILE
  contract: $KEYLEASE_CONTRACT_ID
  network:  $KEYLEASE_NETWORK
  source:   $SOURCE_ACCOUNT
  checks:
    - version${KEYLEASE_EXPECTED_VERSION:+ (expect $KEYLEASE_EXPECTED_VERSION)}
    - schema_version
    - code_schema_version (must match schema_version)
    - is_paused (warn if paused)
    - get_admin${KEYLEASE_ADMIN:+ (expect $KEYLEASE_ADMIN)}
    - get_token${KEYLEASE_TOKEN_ADDRESS:+ (expect $KEYLEASE_TOKEN_ADDRESS)}
    - get_protocol_fee${fee_expect}
    - get_service --service_id $KEYLEASE_SERVICE_ID
    - wasm_hash ($wasm_dry_note)
EOF
  exit 0
fi

command -v stellar >/dev/null 2>&1 || die "stellar CLI not found. See https://developers.stellar.org/docs/tools/cli/stellar-cli"

unquote() { tail -n1 | tr -d '"[:space:]'; }

FAILURES=0
PASSES=0
WARNINGS=0

check() {
  local name="$1"
  shift
  local output
  if output="$("$@" 2>&1)"; then
    printf 'PASS %s\n' "$name"
    printf '%s\n' "$output" | sed 's/^/  /'
    PASSES=$((PASSES + 1))
    return 0
  else
    printf 'FAIL %s\n' "$name"
    printf '%s\n' "$output" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    return 1
  fi
}

invoke_read() {
  stellar contract invoke \
    --id "$KEYLEASE_CONTRACT_ID" \
    --source-account "$SOURCE_ACCOUNT" \
    --network "$KEYLEASE_NETWORK" \
    -- "$@"
}

check_eq() {
  local name="$1"
  local expected="$2"
  shift 2
  local output
  if ! output="$("$@" 2>&1)"; then
    printf 'FAIL %s\n' "$name"
    printf '%s\n' "$output" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  local actual
  actual="$(printf '%s\n' "$output" | unquote)"
  if [ -n "$expected" ] && [ "$actual" != "$expected" ]; then
    printf 'FAIL %s\n' "$name"
    printf '  expected: %s\n  actual:   %s\n' "$expected" "$actual"
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  printf 'PASS %s\n' "$name"
  printf '  %s\n' "$actual"
  PASSES=$((PASSES + 1))
}

check_schema() {
  local stored_out code_out stored="" code="" stored_ok=1 code_ok=1

  if stored_out="$(invoke_read schema_version 2>&1)"; then
    stored="$(printf '%s\n' "$stored_out" | unquote)"
    if printf '%s' "$stored" | grep -Eq '^[0-9]+$'; then
      printf 'PASS schema_version\n  %s\n' "$stored"
      PASSES=$((PASSES + 1))
    else
      printf 'FAIL schema_version\n  unexpected output: %s\n' "$stored_out"
      FAILURES=$((FAILURES + 1))
      stored_ok=0
    fi
  else
    printf 'FAIL schema_version\n'
    printf '%s\n' "$stored_out" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    stored_ok=0
  fi

  if code_out="$(invoke_read code_schema_version 2>&1)"; then
    code="$(printf '%s\n' "$code_out" | unquote)"
    if ! printf '%s' "$code" | grep -Eq '^[0-9]+$'; then
      printf 'FAIL code_schema_version\n  unexpected output: %s\n' "$code_out"
      FAILURES=$((FAILURES + 1))
      code_ok=0
    fi
  else
    printf 'FAIL code_schema_version\n'
    printf '%s\n' "$code_out" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    code_ok=0
  fi

  if [ "$code_ok" = "1" ]; then
    if [ "$stored_ok" = "1" ] && [ "$stored" != "$code" ]; then
      printf 'FAIL code_schema_version\n'
      printf '  schema mismatch: stored=%s, code=%s (run migrate or roll back Wasm)\n' "$stored" "$code"
      FAILURES=$((FAILURES + 1))
    else
      printf 'PASS code_schema_version\n  %s\n' "$code"
      PASSES=$((PASSES + 1))
    fi
  fi
}

check_pause_state() {
  local output actual
  if ! output="$(invoke_read is_paused 2>&1)"; then
    printf 'FAIL is_paused\n'
    printf '%s\n' "$output" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    return 1
  fi
  actual="$(printf '%s\n' "$output" | unquote)"
  case "$actual" in
    false)
      printf 'PASS is_paused\n  false\n'
      PASSES=$((PASSES + 1))
      ;;
    true)
      printf 'WARN is_paused\n'
      printf '  contract is PAUSED (new service registrations and leases are blocked)\n'
      WARNINGS=$((WARNINGS + 1))
      ;;
    *)
      printf 'FAIL is_paused\n  unexpected output: %s\n' "$output"
      FAILURES=$((FAILURES + 1))
      ;;
  esac
}

normalize_recipient() {
  case "${1:-}" in
    ""|null|NULL|none|None) printf 'none' ;;
    *) printf '%s' "$1" ;;
  esac
}

check_protocol_fee() {
  local output compact inner actual_bps actual_recipient expected_recipient
  if ! output="$(invoke_read get_protocol_fee 2>&1)"; then
    printf 'FAIL get_protocol_fee\n'
    printf '%s\n' "$output" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  compact="$(printf '%s' "$output" | tr -d '[:space:]')"
  inner="${compact#\[}"
  inner="${inner%\]}"
  inner="${inner#\(}"
  inner="${inner%\)}"

  if [[ "$inner" != *,* ]]; then
    printf 'FAIL get_protocol_fee\n  unexpected output: %s\n' "$output"
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  actual_bps="${inner%%,*}"
  actual_bps="${actual_bps//\"/}"
  actual_recipient="${inner#*,}"
  actual_recipient="${actual_recipient//\"/}"
  actual_recipient="$(normalize_recipient "$actual_recipient")"

  if ! printf '%s' "$actual_bps" | grep -Eq '^[0-9]+$'; then
    printf 'FAIL get_protocol_fee\n  unexpected fee_bps: %s\n' "$output"
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  local failed=0
  if [ -n "$KEYLEASE_EXPECTED_FEE_BPS" ] && [ "$actual_bps" != "$KEYLEASE_EXPECTED_FEE_BPS" ]; then
    printf 'FAIL get_protocol_fee\n'
    printf '  expected fee_bps: %s\n  actual fee_bps:   %s\n' "$KEYLEASE_EXPECTED_FEE_BPS" "$actual_bps"
    failed=1
  fi
  if [ -n "$KEYLEASE_EXPECTED_FEE_RECIPIENT" ]; then
    expected_recipient="$(normalize_recipient "$KEYLEASE_EXPECTED_FEE_RECIPIENT")"
    if [ "$actual_recipient" != "$expected_recipient" ]; then
      if [ "$failed" -eq 0 ]; then
        printf 'FAIL get_protocol_fee\n'
      fi
      printf '  expected recipient: %s\n  actual recipient:   %s\n' "$expected_recipient" "$actual_recipient"
      failed=1
    fi
  fi

  if [ "$failed" -ne 0 ]; then
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  printf 'PASS get_protocol_fee\n'
  printf '  fee_bps=%s, recipient=%s\n' "$actual_bps" "$actual_recipient"
  PASSES=$((PASSES + 1))
}

check_wasm_hash() {
  if [ -z "$KEYLEASE_EXPECTED_WASM_HASH" ]; then
    printf 'SKIP wasm_hash (KEYLEASE_EXPECTED_WASM_HASH is unset)\n'
    return 0
  fi

  local output
  if ! output="$(stellar contract info hash --id "$KEYLEASE_CONTRACT_ID" --network "$KEYLEASE_NETWORK" 2>&1)"; then
    printf 'FAIL wasm_hash\n'
    printf '  expected: %s\n' "$KEYLEASE_EXPECTED_WASM_HASH"
    printf '%s\n' "$output" | sed 's/^/  /'
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  local observed
  observed="$(printf '%s\n' "$output" | unquote | tr 'A-F' 'a-f')"
  if ! printf '%s' "$observed" | grep -Eq '^[0-9a-f]{64}$'; then
    printf 'FAIL wasm_hash (unexpected stellar contract info hash output)\n'
    printf '  expected: %s\n  observed: %s\n' "$KEYLEASE_EXPECTED_WASM_HASH" "$observed"
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  if [ "$observed" != "$KEYLEASE_EXPECTED_WASM_HASH" ]; then
    printf 'FAIL wasm_hash\n'
    printf '  expected: %s\n  observed: %s\n' "$KEYLEASE_EXPECTED_WASM_HASH" "$observed"
    FAILURES=$((FAILURES + 1))
    return 1
  fi

  printf 'PASS wasm_hash\n'
  printf '  expected: %s\n  observed: %s\n' "$KEYLEASE_EXPECTED_WASM_HASH" "$observed"
  PASSES=$((PASSES + 1))
}

printf 'Verifying KeyLease deployment\n'
info "contract: $KEYLEASE_CONTRACT_ID"
info "network:  $KEYLEASE_NETWORK"
info "source:   $SOURCE_ACCOUNT"

check_eq "version" "$KEYLEASE_EXPECTED_VERSION" invoke_read version || true
check_schema || true
check_pause_state || true
check_eq "get_admin" "$KEYLEASE_ADMIN" invoke_read get_admin || true
check_eq "get_token" "$KEYLEASE_TOKEN_ADDRESS" invoke_read get_token || true
check_protocol_fee || true
check "get_service(service_id=$KEYLEASE_SERVICE_ID)" invoke_read get_service --service_id "$KEYLEASE_SERVICE_ID" || true
check_wasm_hash || true

printf '\nSummary: %d passed, %d warned, %d failed\n' "$PASSES" "$WARNINGS" "$FAILURES"
[ "$FAILURES" -eq 0 ]
