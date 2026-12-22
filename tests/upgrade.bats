#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/upgrade.sh"
  CONTRACT_ID="C$(printf 'A%.0s' $(seq 1 55))"
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "--help documents --dry-run" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--dry-run"* ]]
}

@test "rejects a missing contract id" {
  run "$SCRIPT" --admin keylease-admin --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"--contract-id <C...> is required"* ]]
}

@test "rejects a malformed contract id" {
  run "$SCRIPT" --contract-id not-a-contract --admin keylease-admin --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"must be a 56-character contract id"* ]]
}

@test "rejects a missing admin identity" {
  run "$SCRIPT" --contract-id "$CONTRACT_ID" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"--admin <identity> is required"* ]]
}

@test "dry run prints planned commands and calls no network" {
  run "$SCRIPT" --contract-id "$CONTRACT_ID" --admin keylease-admin --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] cargo build"* ]]
  [[ "$output" == *"[dry-run] stellar contract upload"* ]]
  [[ "$output" == *"[dry-run] stellar contract invoke"* ]]
  [[ "$output" == *"propose_upgrade"* ]]
  no_network_calls
}

@test "dry run execute mode plans execute_upgrade" {
  run "$SCRIPT" --contract-id "$CONTRACT_ID" --admin keylease-admin --execute --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"execute_upgrade"* ]]
  no_network_calls
}

@test "non-interactive run without --yes fails" {
  run "$SCRIPT" --contract-id "$CONTRACT_ID" --admin keylease-admin
  [ "$status" -eq 1 ]
  [[ "$output" == *"stdin is not a terminal"* ]]
}
