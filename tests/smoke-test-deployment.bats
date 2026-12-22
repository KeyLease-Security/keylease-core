#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/smoke-test-deployment.sh"
  CONTRACT_ID="C$(printf 'A%.0s' $(seq 1 55))"
  TOKEN_ADDR="C$(printf 'B%.0s' $(seq 1 55))"
  ENV_FILE="$BATS_TEST_TMPDIR/smoke.env"
  cat >"$ENV_FILE" <<EOF
KEYLEASE_SMOKE_TEST=1
KEYLEASE_CONTRACT_ID=$CONTRACT_ID
KEYLEASE_SERVICE_ID=1
KEYLEASE_TOKEN_ADDRESS=$TOKEN_ADDR
CONSUMER_IDENTITY=consumer
PROVIDER_IDENTITY=provider
KEYLEASE_NETWORK=testnet
EOF
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "--help documents the opt-in and dry-run flags" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"KEYLEASE_SMOKE_TEST=1"* ]]
  [[ "$output" == *"--dry-run"* ]]
  [[ "$output" == *"KEYLEASE_ALLOW_MAINNET=1"* ]]
}

@test "refuses to run without KEYLEASE_SMOKE_TEST=1" {
  run env \
    KEYLEASE_SMOKE_TEST="" \
    KEYLEASE_CONTRACT_ID="$CONTRACT_ID" \
    KEYLEASE_SERVICE_ID=1 \
    KEYLEASE_TOKEN_ADDRESS="$TOKEN_ADDR" \
    CONSUMER_IDENTITY=consumer \
    PROVIDER_IDENTITY=provider \
    "$SCRIPT" --env-file "$BATS_TEST_TMPDIR/missing.env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SMOKE_TEST=1 is required"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "refuses mainnet without KEYLEASE_ALLOW_MAINNET=1" {
  run env \
    KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_NETWORK=mainnet \
    KEYLEASE_ALLOW_MAINNET="" \
    "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"refusing KEYLEASE_NETWORK=mainnet"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "allows mainnet dry-run when KEYLEASE_ALLOW_MAINNET=1 is set" {
  run env \
    KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_NETWORK=mainnet \
    KEYLEASE_ALLOW_MAINNET=1 \
    "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"network: mainnet"* ]]
  [[ "$output" == *"[dry-run] stellar contract invoke"* ]]
  no_network_calls
  [ ! -s "$STUB_LOG" ]
}

@test "checks required environment variables" {
  local missing_env="$BATS_TEST_TMPDIR/missing.env"

  run env KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_CONTRACT_ID="" KEYLEASE_SERVICE_ID=1 KEYLEASE_TOKEN_ADDRESS="$TOKEN_ADDR" \
    CONSUMER_IDENTITY=consumer PROVIDER_IDENTITY=provider \
    "$SCRIPT" --env-file "$missing_env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_CONTRACT_ID is required"* ]]

  run env KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_CONTRACT_ID="$CONTRACT_ID" KEYLEASE_SERVICE_ID="" KEYLEASE_TOKEN_ADDRESS="$TOKEN_ADDR" \
    CONSUMER_IDENTITY=consumer PROVIDER_IDENTITY=provider \
    "$SCRIPT" --env-file "$missing_env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SERVICE_ID is required"* ]]

  run env KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_CONTRACT_ID="$CONTRACT_ID" KEYLEASE_SERVICE_ID=1 KEYLEASE_TOKEN_ADDRESS="" \
    CONSUMER_IDENTITY=consumer PROVIDER_IDENTITY=provider \
    "$SCRIPT" --env-file "$missing_env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_TOKEN_ADDRESS is required"* ]]

  run env KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_CONTRACT_ID="$CONTRACT_ID" KEYLEASE_SERVICE_ID=1 KEYLEASE_TOKEN_ADDRESS="$TOKEN_ADDR" \
    CONSUMER_IDENTITY="" PROVIDER_IDENTITY=provider \
    "$SCRIPT" --env-file "$missing_env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"CONSUMER_IDENTITY is required"* ]]

  run env KEYLEASE_SMOKE_TEST=1 \
    KEYLEASE_CONTRACT_ID="$CONTRACT_ID" KEYLEASE_SERVICE_ID=1 KEYLEASE_TOKEN_ADDRESS="$TOKEN_ADDR" \
    CONSUMER_IDENTITY=consumer PROVIDER_IDENTITY="" \
    "$SCRIPT" --env-file "$missing_env" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"PROVIDER_IDENTITY is required"* ]]

  [ ! -s "$STUB_LOG" ]
}

@test "validates contract id, service id, verified calls and duration formats" {
  run env KEYLEASE_CONTRACT_ID="not-a-contract" "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"invalid KEYLEASE_CONTRACT_ID"* ]]

  run env KEYLEASE_SERVICE_ID="abc" "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SERVICE_ID must be numeric"* ]]

  run env KEYLEASE_SMOKE_VERIFIED_CALLS="2" "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SMOKE_VERIFIED_CALLS must be 0 or 1"* ]]

  run env KEYLEASE_SMOKE_DURATION_SECS="10s" "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SMOKE_DURATION_SECS must be numeric"* ]]

  [ ! -s "$STUB_LOG" ]
}

@test "dry-run prints every planned command and makes no network call" {
  run "$SCRIPT" --env-file "$ENV_FILE" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] stellar keys address consumer"* ]]
  [[ "$output" == *"[dry-run] stellar keys address provider"* ]]
  [[ "$output" == *"[dry-run] stellar contract invoke --id $CONTRACT_ID --source-account consumer --network testnet --send=yes -- create_lease --consumer <consumer-address> --service_id 1 --requested_calls 1 --duration_secs 120"* ]]
  [[ "$output" == *"[dry-run] stellar contract invoke --id $CONTRACT_ID --source-account provider --network testnet --send=yes -- settle_lease --provider <provider-address> --lease_id <lease-id> --verified_calls 1"* ]]
  [[ "$output" == *"Smoke test complete"* ]]
  no_network_calls
  [ ! -s "$STUB_LOG" ]
}

@test "live mode invokes stellar keys address, create_lease and settle_lease" {
  run "$SCRIPT" --env-file "$ENV_FILE"
  [ "$status" -eq 0 ]
  [[ "$output" == *"lease id: 1"* ]]
  [[ "$output" == *"Smoke test complete"* ]]
  grep -q '^stellar keys address consumer$' "$STUB_LOG"
  grep -q '^stellar keys address provider$' "$STUB_LOG"
  grep -q 'stellar contract invoke .*-- create_lease .*--service_id 1' "$STUB_LOG"
  grep -q 'stellar contract invoke .*-- settle_lease .*--lease_id 1 --verified_calls 1' "$STUB_LOG"
}
