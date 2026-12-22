#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/sync-contract-reference.sh"
  SNAPSHOT="$REPO_ROOT/contracts/registry/abi_snapshot.json"
  DOC="$REPO_ROOT/docs/contract-reference.md"
}

@test "--help prints usage and exits 0" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--check"* ]]
  [[ "$output" == *"--update"* ]]
}

@test "unknown argument exits 2" {
  run "$SCRIPT" --bogus
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --bogus"* ]]
}

@test "--check passes on the repository contract reference" {
  # Derive expected counts independently from the checked-in ABI so adding
  # an export does not require changing this test's expected summary.
  local expected_counts
  expected_counts=$(jq -er '
    "\([.[] | select(has("function_v0"))] | length) functions, \([.[] | select(has("event_v0"))] | length) events, \([.[] | .udt_error_enum_v0? // empty | .cases[]] | length) errors"
  ' "$SNAPSHOT")
  run "$SCRIPT" --check
  [ "$status" -eq 0 ]
  [[ "$output" == *"$expected_counts"* ]]
}

@test "--check fails with missing list and diff when marked blocks drift" {
  TMP_DOC="$BATS_TEST_TMPDIR/contract-reference.md"
  cat >"$TMP_DOC" <<'MD'
# Intro

Keep this prose untouched.

<!-- BEGIN ABI_FUNCTIONS -->
stale functions
<!-- END ABI_FUNCTIONS -->

<!-- BEGIN ABI_EVENTS -->
stale events
<!-- END ABI_EVENTS -->

<!-- BEGIN ABI_ERRORS -->
stale errors
<!-- END ABI_ERRORS -->

Keep footer untouched.
MD

  run "$SCRIPT" --check --snapshot "$SNAPSHOT" --doc "$TMP_DOC"
  [ "$status" -eq 1 ]
  [[ "$output" == *"out of sync"* ]]
  [[ "$output" == *"Missing ABI entries:"* ]]
  [[ "$output" == *"function \`init\`"* ]]
  [[ "$output" == *"event \`registry_initialized\`"* ]]
  [[ "$output" == *"error 1 (\`AlreadyInitialized\`)"* ]]
}

@test "--update deterministically rewrites only marked blocks" {
  TMP_DOC="$BATS_TEST_TMPDIR/contract-reference.md"
  cat >"$TMP_DOC" <<'MD'
# Intro

Keep this prose untouched.

<!-- BEGIN ABI_FUNCTIONS -->
stale functions
<!-- END ABI_FUNCTIONS -->

Middle section stays identical.

<!-- BEGIN ABI_EVENTS -->
stale events
<!-- END ABI_EVENTS -->

<!-- BEGIN ABI_ERRORS -->
stale errors
<!-- END ABI_ERRORS -->

Keep footer untouched.
MD

  run "$SCRIPT" --update --snapshot "$SNAPSHOT" --doc "$TMP_DOC"
  [ "$status" -eq 0 ]
  [[ "$output" == *"updated:"* ]]

  run "$SCRIPT" --check --snapshot "$SNAPSHOT" --doc "$TMP_DOC"
  [ "$status" -eq 0 ]

  # Re-running --update is a deterministic no-op and preserves surrounding prose.
  run "$SCRIPT" --update --snapshot "$SNAPSHOT" --doc "$TMP_DOC"
  [ "$status" -eq 0 ]
  [[ "$output" == *"already matches"* ]]
  grep -Fq "Keep this prose untouched." "$TMP_DOC"
  grep -Fq "Middle section stays identical." "$TMP_DOC"
  grep -Fq "Keep footer untouched." "$TMP_DOC"
}
