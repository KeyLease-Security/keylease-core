#!/usr/bin/env bats

load 'test_helper'

setup() {
  SCRIPT="$REPO_ROOT/scripts/check-env.sh"
  VALID_CONTRACT="CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4"
  VALID_TOKEN="CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAD2KM"
  VALID_ACCOUNT="GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"
  VALID_HASH="$(printf 'ab%.0s' $(seq 1 32))"
}

write_valid_env() {
  local path="$1"
  cat >"$path" <<EOF
KEYLEASE_NETWORK=testnet
KEYLEASE_RPC_URL=https://soroban-testnet.stellar.org
KEYLEASE_NETWORK_PASSPHRASE="Test SDF Network ; September 2015"
SOURCE_ACCOUNT=keylease-admin
KEYLEASE_CONTRACT_ID=$VALID_CONTRACT
KEYLEASE_SERVICE_ID=1
KEYLEASE_TOKEN_ADDRESS=$VALID_TOKEN
KEYLEASE_ADMIN=$VALID_ACCOUNT
KEYLEASE_PROVIDER=$VALID_ACCOUNT
KEYLEASE_ENDPOINT_HASH=$VALID_HASH
EOF
}

@test "--help and --dry-run exit 0 and unknown argument exits 2" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--env-file"* ]]
  [[ "$output" == *"Exit codes"* ]]

  run "$SCRIPT" --dry-run --env-file "$BATS_TEST_TMPDIR/nonexistent.env"
  [ "$status" -eq 0 ]
  [[ "$output" == *"dry run: no env file secrets will be read"* ]]

  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "valid env file passes with exit 0" {
  local env_file="$BATS_TEST_TMPDIR/valid.env"
  write_valid_env "$env_file"

  run "$SCRIPT" --env-file "$env_file"
  [ "$status" -eq 0 ]
  [[ "$output" == *"0 error(s), 0 warning(s)"* ]]
}

@test "missing env file and missing required keys fail with exit 1" {
  run "$SCRIPT" --env-file "$BATS_TEST_TMPDIR/missing.env"
  [ "$status" -eq 1 ]
  [[ "$output" == *"env file not found"* ]]

  local env_file="$BATS_TEST_TMPDIR/incomplete.env"
  cat >"$env_file" <<EOF
KEYLEASE_NETWORK=testnet
KEYLEASE_RPC_URL=https://soroban-testnet.stellar.org
EOF

  run "$SCRIPT" --env-file "$env_file"
  [ "$status" -eq 1 ]
  [[ "$output" == *"missing required key: KEYLEASE_CONTRACT_ID"* ]]
  [[ "$output" == *"missing required key: KEYLEASE_SERVICE_ID"* ]]
  [[ "$output" == *"missing required key: KEYLEASE_TOKEN_ADDRESS"* ]]
}

@test "unknown KEYLEASE_* key fails with exit 1 without printing secret values" {
  local env_file="$BATS_TEST_TMPDIR/typo.env"
  write_valid_env "$env_file"
  cat >>"$env_file" <<'EOF'
KEYLEASE_TYPO_SECRET=super-secret-should-never-appear
EOF

  run "$SCRIPT" --env-file "$env_file"
  [ "$status" -eq 1 ]
  [[ "$output" == *"unknown KEYLEASE_* key"* ]]
  [[ "$output" == *"KEYLEASE_TYPO_SECRET"* ]]
  [[ "$output" != *"super-secret-should-never-appear"* ]]
}

@test "malformed addresses, service id, and secret seeds fail with exit 1 without printing seeds" {
  local env_file="$BATS_TEST_TMPDIR/malformed.env"
  local fake_seed="SAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
  cat >"$env_file" <<EOF
KEYLEASE_NETWORK=testnet
KEYLEASE_RPC_URL=not-a-url
KEYLEASE_CONTRACT_ID=not-a-contract
KEYLEASE_SERVICE_ID=0
KEYLEASE_TOKEN_ADDRESS=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF
KEYLEASE_ADMIN=$fake_seed
KEYLEASE_ENDPOINT_HASH=deadbeef
EOF

  run "$SCRIPT" --env-file "$env_file"
  [ "$status" -eq 1 ]
  [[ "$output" == *"KEYLEASE_RPC_URL: malformed URL"* ]]
  [[ "$output" == *"KEYLEASE_CONTRACT_ID: malformed contract id"* ]]
  [[ "$output" == *"KEYLEASE_SERVICE_ID: malformed integer"* ]]
  [[ "$output" == *"KEYLEASE_TOKEN_ADDRESS: malformed contract id"* ]]
  [[ "$output" == *"KEYLEASE_ADMIN: contains a Stellar secret seed"* ]]
  [[ "$output" == *"KEYLEASE_ENDPOINT_HASH: malformed digest"* ]]
  [[ "$output" != *"$fake_seed"* ]]
}

@test "mainnet settings emit warnings and exit 3 when otherwise valid" {
  local env_file="$BATS_TEST_TMPDIR/mainnet.env"
  write_valid_env "$env_file"
  sed -i.bak 's/KEYLEASE_NETWORK=testnet/KEYLEASE_NETWORK=mainnet/' "$env_file"
  sed -i.bak 's|https://soroban-testnet.stellar.org|https://mainnet.sorobanrpc.com|' "$env_file"

  run "$SCRIPT" --env-file "$env_file"
  [ "$status" -eq 3 ]
  [[ "$output" == *"WARNING: KEYLEASE_NETWORK=mainnet"* ]]
  [[ "$output" == *"0 error(s), 1 warning(s)"* ]]
}
