#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/verify-deployment.sh"
  export KEYLEASE_CONTRACT_ID="C$(printf 'A%.0s' $(seq 1 55))"
  export KEYLEASE_NETWORK="testnet"
  export SOURCE_ACCOUNT="keylease-admin"
  export KEYLEASE_SERVICE_ID="1"

  CONTRACT_ID="$KEYLEASE_CONTRACT_ID"
  ZERO_HASH="$(printf '%064d' 0)"
  OTHER_HASH="$(printf 'ab%.0s' $(seq 1 32))"
  ENV_FILE="$BATS_TEST_TMPDIR/verify.env"
  cat >"$ENV_FILE" <<EOF
KEYLEASE_CONTRACT_ID=$CONTRACT_ID
KEYLEASE_NETWORK=testnet
SOURCE_ACCOUNT=keylease-admin
KEYLEASE_SERVICE_ID=1
EOF

  # Per-test wrapper for `stellar` that answers each read view deterministically
  # from STUB_* env vars while still logging every call to $STUB_LOG.
  mkdir -p "$BATS_TEST_TMPDIR/bin"
  cat >"$BATS_TEST_TMPDIR/bin/stellar" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf 'stellar %s\n' "$*" >>"${STUB_LOG:-/dev/null}"
if [ "${1:-} ${2:-} ${3:-}" = "contract info hash" ]; then
  if [ "${STUB_FAIL_INFO_HASH:-0}" = "1" ]; then
    echo "error: failed to fetch contract info hash" >&2
    exit 1
  fi
  printf '%s\n' "${STUB_WASM_HASH:-$(printf '%064d' 0)}"
  exit 0
fi
if [ "${1:-} ${2:-}" != "contract invoke" ]; then
  exit 0
fi
# Extract the contract method name after `--`.
method=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--" ]; then
    shift
    method="${1:-}"
    break
  fi
  shift
done
case "$method" in
  version)
    [ "${STUB_FAIL_METHOD:-}" = "version" ] && { echo "error: version failed"; exit 1; }
    printf '%s\n' "${STUB_VERSION:-\"0.2.1\"}"
    ;;
  schema_version)
    [ "${STUB_FAIL_METHOD:-}" = "schema_version" ] && { echo "error: NotInitialized"; exit 1; }
    printf '%s\n' "${STUB_SCHEMA_VERSION:-1}"
    ;;
  code_schema_version)
    [ "${STUB_FAIL_METHOD:-}" = "code_schema_version" ] && { echo "error: code_schema_version failed"; exit 1; }
    printf '%s\n' "${STUB_CODE_SCHEMA_VERSION:-1}"
    ;;
  is_paused)
    [ "${STUB_FAIL_METHOD:-}" = "is_paused" ] && { echo "error: is_paused failed"; exit 1; }
    printf '%s\n' "${STUB_IS_PAUSED:-false}"
    ;;
  get_admin)
    printf '%s\n' "${STUB_ADMIN:-\"GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF\"}"
    ;;
  get_token)
    printf '%s\n' "${STUB_TOKEN:-\"CDMLFMKMMD7MWZP3FKUBZPVHTUEDLSX4BYGYKH4GCESXYHS3IHQ4EIG4\"}"
    ;;
  get_protocol_fee)
    [ "${STUB_FAIL_METHOD:-}" = "get_protocol_fee" ] && { echo "error: get_protocol_fee failed"; exit 1; }
    printf '%s\n' "${STUB_PROTOCOL_FEE:-[0,null]}"
    ;;
  get_service)
    printf '%s\n' '{"service_id":1,"is_active":true}'
    ;;
  *)
    printf '%s\n' '1'
    ;;
esac
EOF
  chmod +x "$BATS_TEST_TMPDIR/bin/stellar"
  export PATH="$BATS_TEST_TMPDIR/bin:$PATH"
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "--help documents the new env options" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"KEYLEASE_EXPECTED_FEE_BPS"* ]]
  [[ "$output" == *"KEYLEASE_EXPECTED_FEE_RECIPIENT"* ]]
}

@test "rejects missing or malformed KEYLEASE_CONTRACT_ID and non-numeric fee bps" {
  run env -u KEYLEASE_CONTRACT_ID "$SCRIPT" --env-file /nonexistent --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_CONTRACT_ID is required"* ]]

  run env KEYLEASE_CONTRACT_ID=bad "$SCRIPT" --env-file /nonexistent --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_CONTRACT_ID must be a contract id"* ]]

  run env KEYLEASE_EXPECTED_FEE_BPS=abc "$SCRIPT" --env-file /nonexistent --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_EXPECTED_FEE_BPS must be a whole number"* ]]
}

@test "dry run lists schema_version, code_schema_version, is_paused and get_protocol_fee" {
  run env \
    KEYLEASE_EXPECTED_FEE_BPS=250 \
    KEYLEASE_EXPECTED_FEE_RECIPIENT=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF \
    "$SCRIPT" --env-file /nonexistent --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"- version"* ]]
  [[ "$output" == *"- schema_version"* ]]
  [[ "$output" == *"- code_schema_version"* ]]
  [[ "$output" == *"- is_paused"* ]]
  [[ "$output" == *"- get_protocol_fee (expect bps=250, recipient=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF)"* ]]
  no_network_calls
}

@test "passes all checks when schema matches, unpaused, and fee matches defaults" {
  run "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 0 ]
  [[ "$output" == *"PASS schema_version"* ]]
  [[ "$output" == *"PASS code_schema_version"* ]]
  [[ "$output" == *"PASS is_paused"* ]]
  [[ "$output" == *"PASS get_protocol_fee"* ]]
  [[ "$output" == *"fee_bps=0, recipient=none"* ]]
  [[ "$output" == *"Summary: 8 passed, 0 warned, 0 failed"* ]]
}

@test "passes protocol fee check when configured bps and recipient match expected env" {
  local recipient="GBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBHP4"
  run env \
    STUB_PROTOCOL_FEE="[250,\"$recipient\"]" \
    KEYLEASE_EXPECTED_FEE_BPS=250 \
    KEYLEASE_EXPECTED_FEE_RECIPIENT="$recipient" \
    "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 0 ]
  [[ "$output" == *"PASS get_protocol_fee"* ]]
  [[ "$output" == *"fee_bps=250, recipient=$recipient"* ]]
}

@test "fails clearly when stored schema_version mismatches code_schema_version" {
  run env \
    STUB_SCHEMA_VERSION=1 \
    STUB_CODE_SCHEMA_VERSION=2 \
    "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL code_schema_version"* ]]
  [[ "$output" == *"schema mismatch: stored=1, code=2"* ]]
}

@test "warns clearly when contract is paused without failing" {
  run env STUB_IS_PAUSED=true "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 0 ]
  [[ "$output" == *"WARN is_paused"* ]]
  [[ "$output" == *"contract is PAUSED"* ]]
  [[ "$output" == *"Summary: 7 passed, 1 warned, 0 failed"* ]]
}

@test "fails when protocol fee bps or recipient mismatches expected env values" {
  run env \
    STUB_PROTOCOL_FEE='[500,"GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"]' \
    KEYLEASE_EXPECTED_FEE_BPS=250 \
    "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL get_protocol_fee"* ]]
  [[ "$output" == *"expected fee_bps: 250"* ]]
  [[ "$output" == *"actual fee_bps:   500"* ]]

  run env \
    STUB_PROTOCOL_FEE='[250,"GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"]' \
    KEYLEASE_EXPECTED_FEE_BPS=250 \
    KEYLEASE_EXPECTED_FEE_RECIPIENT=none \
    "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL get_protocol_fee"* ]]
  [[ "$output" == *"expected recipient: none"* ]]
  [[ "$output" == *"actual recipient:   GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"* ]]
}

@test "fails when schema_version or get_protocol_fee invocation errors" {
  run env STUB_FAIL_METHOD=schema_version "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL schema_version"* ]]

  run env STUB_FAIL_METHOD=get_protocol_fee "$SCRIPT" --env-file /nonexistent
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL get_protocol_fee"* ]]
}

@test "--help documents KEYLEASE_EXPECTED_WASM_HASH" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"KEYLEASE_EXPECTED_WASM_HASH"* ]]
}

@test "--dry-run reports skipped wasm_hash when KEYLEASE_EXPECTED_WASM_HASH is unset" {
  run "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"wasm_hash (skipped: KEYLEASE_EXPECTED_WASM_HASH unset)"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "--dry-run shows expected wasm_hash when KEYLEASE_EXPECTED_WASM_HASH is set" {
  run env KEYLEASE_EXPECTED_WASM_HASH="$OTHER_HASH" "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"wasm_hash (expect $OTHER_HASH)"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "rejects a malformed KEYLEASE_EXPECTED_WASM_HASH" {
  run env KEYLEASE_EXPECTED_WASM_HASH=deadbeef "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_EXPECTED_WASM_HASH must be 64 hex characters"* ]]
}

@test "skips wasm_hash check with a clear message when KEYLEASE_EXPECTED_WASM_HASH is unset" {
  run "$SCRIPT" --env-file "$ENV_FILE"
  [ "$status" -eq 0 ]
  [[ "$output" == *"SKIP wasm_hash (KEYLEASE_EXPECTED_WASM_HASH is unset)"* ]]
  ! grep -q 'contract info hash' "$STUB_LOG"
}

@test "passes and prints expected and observed hashes when KEYLEASE_EXPECTED_WASM_HASH matches" {
  UPPER_ZERO="$(printf '%064d' 0)"
  UPPER_AB="$(printf 'AB%.0s' $(seq 1 32))"
  run env KEYLEASE_EXPECTED_WASM_HASH="$UPPER_AB" STUB_WASM_HASH="$OTHER_HASH" \
    "$SCRIPT" --env-file "$ENV_FILE"
  [ "$status" -eq 0 ]
  [[ "$output" == *"PASS wasm_hash"* ]]
  [[ "$output" == *"expected: $OTHER_HASH"* ]]
  [[ "$output" == *"observed: $OTHER_HASH"* ]]
  grep -q "stellar contract info hash --id $CONTRACT_ID --network testnet" "$STUB_LOG"
  [ -n "$UPPER_ZERO" ]
}

@test "fails and prints both expected and observed hashes on wasm_hash mismatch" {
  run env KEYLEASE_EXPECTED_WASM_HASH="$OTHER_HASH" STUB_WASM_HASH="$ZERO_HASH" \
    "$SCRIPT" --env-file "$ENV_FILE"
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL wasm_hash"* ]]
  [[ "$output" == *"expected: $OTHER_HASH"* ]]
  [[ "$output" == *"observed: $ZERO_HASH"* ]]
  [[ "$output" == *"1 failed"* ]]
}

@test "fails wasm_hash check when stellar contract info hash errors" {
  run env KEYLEASE_EXPECTED_WASM_HASH="$OTHER_HASH" STUB_FAIL_INFO_HASH=1 \
    "$SCRIPT" --env-file "$ENV_FILE"
  [ "$status" -eq 1 ]
  [[ "$output" == *"FAIL wasm_hash"* ]]
  [[ "$output" == *"expected: $OTHER_HASH"* ]]
}
