#!/usr/bin/env bats

load 'test_helper'

setup() {
  COMMON="$REPO_ROOT/scripts/lib/common.sh"
}

@test "kl_load_env_file loads double-quoted and single-quoted values with spaces and semicolons" {
  local env_file="$BATS_TEST_TMPDIR/test.env"
  cat >"$env_file" <<'EOF'
# comment line
KEYLEASE_NETWORK=testnet
KEYLEASE_NETWORK_PASSPHRASE="Test SDF Network ; September 2015"
export KEYLEASE_RPC_URL='https://soroban-testnet.stellar.org'
UNLISTED_VAR=should_be_skipped
EOF

  run bash -c "
    source '$COMMON'
    kl_load_env_file '$env_file'
    printf '%s|%s|%s|%s\n' \"\$KEYLEASE_NETWORK\" \"\$KEYLEASE_NETWORK_PASSPHRASE\" \"\$KEYLEASE_RPC_URL\" \"\${UNLISTED_VAR:-unset}\"
  "
  [ "$status" -eq 0 ]
  [ "$output" = "testnet|Test SDF Network ; September 2015|https://soroban-testnet.stellar.org|unset" ]
}

@test "kl_load_env_file preserves already-exported variables" {
  local env_file="$BATS_TEST_TMPDIR/override.env"
  echo "KEYLEASE_NETWORK=testnet" >"$env_file"

  run env KEYLEASE_NETWORK=futurenet bash -c "
    source '$COMMON'
    kl_load_env_file '$env_file'
    printf '%s\n' \"\$KEYLEASE_NETWORK\"
  "
  [ "$status" -eq 0 ]
  [ "$output" = "futurenet" ]
}

@test "kl_load_env_file ignores missing optional file and rejects missing --required file" {
  local missing="$BATS_TEST_TMPDIR/does-not-exist.env"

  run bash -c "
    source '$COMMON'
    kl_load_env_file '$missing'
  "
  [ "$status" -eq 0 ]

  run bash -c "
    source '$COMMON'
    kl_load_env_file '$missing' --required
  "
  [ "$status" -eq 1 ]
  [[ "$output" == *"env file not found: $missing"* ]]
}

@test "kl_unknown_arg and kl_need_value reject bad arguments with exit 2" {
  run bash -c "
    source '$COMMON'
    kl_unknown_arg '--bogus'
  "
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --bogus"* ]]

  run bash -c "
    source '$COMMON'
    kl_need_value '--env-file' ''
  "
  [ "$status" -eq 2 ]
  [[ "$output" == *"--env-file requires a value"* ]]
}

@test "kl_print_kv redacts secrets and Stellar seeds while keeping public addresses" {
  local fake_seed="SAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
  local pub_addr="GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF"

  run bash -c "
    source '$COMMON'
    kl_print_kv KEYLEASE_ADMIN '$pub_addr'
    kl_print_kv KEYLEASE_TOKEN_ADDRESS 'CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4'
    kl_print_kv KEYLEASE_NETWORK_PASSPHRASE 'Test SDF Network ; September 2015'
    kl_print_kv WEBHOOK_SECRET 'super-secret-value'
    kl_print_kv KEYLEASE_ADMIN '$fake_seed'
  "
  [ "$status" -eq 0 ]
  [[ "$output" == *"KEYLEASE_ADMIN=$pub_addr"* ]]
  [[ "$output" == *"KEYLEASE_TOKEN_ADDRESS=CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4"* ]]
  [[ "$output" == *"KEYLEASE_NETWORK_PASSPHRASE=Test SDF Network ; September 2015"* ]]
  [[ "$output" == *"WEBHOOK_SECRET=[REDACTED]"* ]]
  [[ "$output" == *"KEYLEASE_ADMIN=[REDACTED]"* ]]
  [[ "$output" != *"super-secret-value"* ]]
  [[ "$output" != *"$fake_seed"* ]]
}

@test "kl_guard_mainnet blocks mainnet without opt-in and permits opt-in" {
  run bash -c "
    source '$COMMON'
    kl_guard_mainnet mainnet '' NETWORK test.sh
  "
  [ "$status" -eq 1 ]
  [[ "$output" == *"refusing NETWORK=mainnet"* ]]

  run bash -c "
    source '$COMMON'
    kl_guard_mainnet mainnet 1 NETWORK test.sh
  "
  [ "$status" -eq 0 ]
}

@test "kl_run_send and kl_run_capture print planned commands in dry-run without executing" {
  run bash -c "
    source '$COMMON'
    DRY_RUN=1
    kl_init_dry_run
    kl_run_send false should-not-run
    out=\$(kl_run_capture '<id>' false captured-placeholder)
    printf 'captured=%s\n' \"\$out\"
  "
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] false should-not-run"* ]]
  [[ "$output" == *"[dry-run] false captured-placeholder"* ]]
  [[ "$output" == *"captured=<id>"* ]]
}
