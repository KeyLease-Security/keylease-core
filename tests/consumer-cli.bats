#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/examples/consumer/keylease-consumer.sh"
  ENV="$BATS_TEST_TMPDIR/consumer.env"
  cat >"$ENV" <<EOF
KEYLEASE_CONTRACT_ID=C$(printf 'A%.0s' $(seq 1 55))
KEYLEASE_SERVICE_ID=1
KEYLEASE_NETWORK=testnet
KEYLEASE_CONSUMER_IDENTITY=consumer
KEYLEASE_REQUESTED_CALLS=500
KEYLEASE_DURATION_SECS=3600
EOF
  chmod +x "$SCRIPT"
}

@test "create validates service and prints lease id" {
  run "$SCRIPT" create --env "$ENV"
  [ "$status" -eq 0 ]
  [[ "$output" == *"lease_id="* ]]
  grep -q 'contract invoke.*get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'contract invoke.*create_lease' "$STUB_LOG"
  ! grep -q 'secret' "$STUB_LOG"
}

@test "quote validates calls and duration and prints deposit and expiry" {
  run "$SCRIPT" quote --calls 250 --duration 7200 --env "$ENV"
  [ "$status" -eq 0 ]
  [[ "$output" == *"locked_deposit=500000000"* ]]
  [[ "$output" == *"expires_at=1700003600"* ]]
  grep -q 'contract invoke.*get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'contract invoke.*quote_lease --service_id 1 --requested_calls 250 --duration_secs 7200' "$STUB_LOG"
}

@test "quote falls back to env defaults and rejects non-positive inputs before invoking" {
  run "$SCRIPT" quote --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'quote_lease --service_id 1 --requested_calls 500 --duration_secs 3600' "$STUB_LOG"

  : >"$STUB_LOG"
  run "$SCRIPT" quote --calls 0 --duration 3600 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"requested calls must be a positive integer"* ]]
  no_network_calls

  run "$SCRIPT" quote --calls 10 --duration abc --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"duration must be a positive integer"* ]]
  no_network_calls
}

@test "remaining validates lease id and prints remaining calls and status" {
  run env STUB_REMAINING_CALLS_OUTPUT=380 STUB_LEASE_STATUS_OUTPUT=0 "$SCRIPT" remaining --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  [[ "$output" == *"remaining_calls=380"* ]]
  [[ "$output" == *"lease_status=Active"* ]]
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'remaining_calls --lease_id 7' "$STUB_LOG"
  grep -q 'lease_status --lease_id 7' "$STUB_LOG"
}

@test "remaining rejects missing or malformed lease id without invoking stellar" {
  run "$SCRIPT" remaining --env "$ENV"
  [ "$status" -eq 2 ]
  [[ "$output" == *"--lease-id is required"* ]]
  no_network_calls

  run "$SCRIPT" remaining --lease-id 0 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]
  no_network_calls
}

@test "status validates lease id and service" {
  run "$SCRIPT" status --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'get_lease.*--lease_id 7' "$STUB_LOG"
}

@test "revoke uses the consumer keystore identity and grace-aware contract entry point" {
  run "$SCRIPT" revoke --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'revoke_expired_lease.*--lease_id 7' "$STUB_LOG"
  grep -q 'keys address consumer' "$STUB_LOG"
}

@test "rejects missing env and malformed service id" {
  run "$SCRIPT" create --env "$BATS_TEST_TMPDIR/missing.env"
  [ "$status" -eq 1 ]
  [[ "$output" == *"env file not found"* ]]
  sed -i.bak 's/KEYLEASE_SERVICE_ID=1/KEYLEASE_SERVICE_ID=0/' "$ENV"
  run "$SCRIPT" create --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_SERVICE_ID must be a positive integer"* ]]
}

@test "request-cancel calls request_early_cancel with consumer identity" {
  run "$SCRIPT" request-cancel --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'keys address consumer' "$STUB_LOG"
  grep -q 'request_early_cancel.*--consumer G.*--lease_id 7' "$STUB_LOG"
  ! grep -q 'secret' "$STUB_LOG"
}

@test "withdraw-cancel calls withdraw_early_cancel with consumer identity" {
  run "$SCRIPT" withdraw-cancel --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'keys address consumer' "$STUB_LOG"
  grep -q 'withdraw_early_cancel.*--consumer G.*--lease_id 7' "$STUB_LOG"
  ! grep -q 'secret' "$STUB_LOG"
}

@test "request-cancel rejects missing and malformed lease id" {
  run "$SCRIPT" request-cancel --env "$ENV"
  [ "$status" -eq 2 ]
  [[ "$output" == *"--lease-id is required"* ]]

  run "$SCRIPT" request-cancel --lease-id 0 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]

  run "$SCRIPT" request-cancel --lease-id abc --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]
}

@test "withdraw-cancel rejects missing and malformed lease id" {
  run "$SCRIPT" withdraw-cancel --env "$ENV"
  [ "$status" -eq 2 ]
  [[ "$output" == *"--lease-id is required"* ]]

  run "$SCRIPT" withdraw-cancel --lease-id 0 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]

  run "$SCRIPT" withdraw-cancel --lease-id abc --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]
}
