#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/examples/provider/keylease-provider.sh"
  ENV="$BATS_TEST_TMPDIR/provider.env"
  cat >"$ENV" <<EOF
KEYLEASE_CONTRACT_ID=C$(printf 'A%.0s' $(seq 1 55))
KEYLEASE_SERVICE_ID=1
KEYLEASE_NETWORK=testnet
KEYLEASE_PROVIDER_IDENTITY=provider
EOF
  chmod +x "$SCRIPT"
}

@test "--help prints usage and exits 0 without calling stellar" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"examples/provider/keylease-provider.sh"* ]]
  no_network_calls
}

@test "status inspects service, stats, and optional lease" {
  run "$SCRIPT" status --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'contract invoke.*get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'contract invoke.*service_stats.*--service_id 1' "$STUB_LOG"
  grep -q 'contract invoke.*get_lease.*--lease_id 7' "$STUB_LOG"
  grep -q 'contract invoke.*lease_status.*--lease_id 7' "$STUB_LOG"
}

@test "settle proposes a settlement using the provider keystore identity" {
  run "$SCRIPT" settle --lease-id 7 --verified-calls 320 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'keys address provider' "$STUB_LOG"
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'settle_lease --provider G.* --lease_id 7 --verified_calls 320' "$STUB_LOG"
  ! grep -q 'secret' "$STUB_LOG"
}

@test "finalize invokes finalize_settlement for the validated lease id" {
  run "$SCRIPT" finalize --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'get_service.*--service_id 1' "$STUB_LOG"
  grep -q 'finalize_settlement --lease_id 7' "$STUB_LOG"
}

@test "approve-cancel and reject-cancel invoke early-cancel entry points" {
  run "$SCRIPT" approve-cancel --lease-id 7 --verified-calls 0 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'approve_early_cancel --provider G.* --lease_id 7 --verified_calls 0' "$STUB_LOG"

  : >"$STUB_LOG"
  run "$SCRIPT" reject-cancel --lease-id 7 --env "$ENV"
  [ "$status" -eq 0 ]
  grep -q 'reject_early_cancel --provider G.* --lease_id 7' "$STUB_LOG"
}

@test "dry-run prints planned commands and makes no network calls" {
  run "$SCRIPT" settle --lease-id 7 --verified-calls 10 --env "$ENV" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] stellar contract invoke"* ]]
  [[ "$output" == *"settle_lease"* ]]
  no_network_calls
}

@test "rejects missing env, invalid contract id, secret seed, and bad lease id with no network calls" {
  run "$SCRIPT" status --env "$BATS_TEST_TMPDIR/missing.env"
  [ "$status" -eq 1 ]
  [[ "$output" == *"env file not found"* ]]
  no_network_calls

  sed -i.bak 's/KEYLEASE_CONTRACT_ID=.*/KEYLEASE_CONTRACT_ID=bad/' "$ENV"
  run "$SCRIPT" status --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_CONTRACT_ID must be a 56-character contract id starting with C"* ]]
  no_network_calls

  sed -i.bak "s/KEYLEASE_CONTRACT_ID=.*/KEYLEASE_CONTRACT_ID=C$(printf 'A%.0s' $(seq 1 55))/" "$ENV"
  sed -i.bak "s/KEYLEASE_PROVIDER_IDENTITY=.*/KEYLEASE_PROVIDER_IDENTITY=S$(printf 'A%.0s' $(seq 1 55))/" "$ENV"
  run "$SCRIPT" status --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"must be a Stellar CLI keystore identity, not a secret seed"* ]]
  no_network_calls

  sed -i.bak 's/KEYLEASE_PROVIDER_IDENTITY=.*/KEYLEASE_PROVIDER_IDENTITY=provider/' "$ENV"
  run "$SCRIPT" finalize --lease-id 0 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"lease id must be a positive integer"* ]]
  no_network_calls

  run "$SCRIPT" settle --lease-id 7 --verified-calls -1 --env "$ENV"
  [ "$status" -eq 1 ]
  [[ "$output" == *"verified calls must be a non-negative integer"* ]]
  no_network_calls
}
