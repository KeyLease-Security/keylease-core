#!/usr/bin/env bats

load 'test_helper'

setup() {
  SCRIPT="$REPO_ROOT/scripts/check-contract-reference.sh"
  FIXTURE_DIR="$BATS_TEST_TMPDIR/ref"
  mkdir -p "$FIXTURE_DIR"
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "--help documents --abi and --doc flags" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--abi"* ]]
  [[ "$output" == *"--doc"* ]]
}

@test "passes on the repository ABI snapshot and contract reference" {
  cd "$REPO_ROOT"
  run "$SCRIPT"
  [ "$status" -eq 0 ]
  [[ "$output" == *"ok: docs/contract-reference.md covers all "* ]]
}

@test "passes when sample ABI functions match headings and Read-only views table" {
  cat >"$FIXTURE_DIR/abi.json" <<'EOF'
[
  { "function_v0": { "name": "init" } },
  { "function_v0": { "name": "create_lease" } },
  { "function_v0": { "name": "get_lease" } },
  { "event_v0": { "name": "lease_created" } }
]
EOF

  cat >"$FIXTURE_DIR/ref.md" <<'EOF'
# Contract reference

## Administration

### `init`

## Leases

### `create_lease`

## Read-only views

| View | Signature | Returns |
| --- | --- | --- |
| `get_lease` | `(env, lease_id: u64)` | the lease |

## Events

| Event | Topics | Payload fields |
| --- | --- | --- |
| `lease_created` | `lease_id` | `schema_version` |
EOF

  run "$SCRIPT" --abi "$FIXTURE_DIR/abi.json" --doc "$FIXTURE_DIR/ref.md"
  [ "$status" -eq 0 ]
  [[ "$output" == *"covers all 3 exported ABI functions"* ]]
}

@test "fails and reports undocumented ABI functions" {
  cat >"$FIXTURE_DIR/abi.json" <<'EOF'
[
  { "function_v0": { "name": "init" } },
  { "function_v0": { "name": "new_entry_point" } }
]
EOF

  cat >"$FIXTURE_DIR/ref.md" <<'EOF'
# Contract reference

### `init`
EOF

  run "$SCRIPT" --abi "$FIXTURE_DIR/abi.json" --doc "$FIXTURE_DIR/ref.md"
  [ "$status" -eq 1 ]
  [[ "$output" == *"Undocumented ABI functions"* ]]
  [[ "$output" == *"- new_entry_point"* ]]
}

@test "fails and reports stale or removed functions in docs" {
  cat >"$FIXTURE_DIR/abi.json" <<'EOF'
[
  { "function_v0": { "name": "init" } }
]
EOF

  cat >"$FIXTURE_DIR/ref.md" <<'EOF'
# Contract reference

### `init`

### `removed_fn`

## Read-only views

| View | Signature | Returns |
| --- | --- | --- |
| `removed_view` | `(env)` | gone |
EOF

  run "$SCRIPT" --abi "$FIXTURE_DIR/abi.json" --doc "$FIXTURE_DIR/ref.md"
  [ "$status" -eq 1 ]
  [[ "$output" == *"Stale or removed functions"* ]]
  [[ "$output" == *"- removed_fn"* ]]
  [[ "$output" == *"- removed_view"* ]]
}

@test "does not count event names in the Events table as documented functions" {
  cat >"$FIXTURE_DIR/abi.json" <<'EOF'
[
  { "function_v0": { "name": "init" } },
  { "function_v0": { "name": "lease_created" } }
]
EOF

  cat >"$FIXTURE_DIR/ref.md" <<'EOF'
# Contract reference

### `init`

## Events

| Event | Topics | Payload fields |
| --- | --- | --- |
| `lease_created` | `lease_id` | `schema_version` |
EOF

  run "$SCRIPT" --abi "$FIXTURE_DIR/abi.json" --doc "$FIXTURE_DIR/ref.md"
  [ "$status" -eq 1 ]
  [[ "$output" == *"Undocumented ABI functions"* ]]
  [[ "$output" == *"- lease_created"* ]]
}

@test "fails when ABI snapshot file is missing or has no functions" {
  run "$SCRIPT" --abi "$FIXTURE_DIR/missing.json" --doc "$REPO_ROOT/docs/contract-reference.md"
  [ "$status" -eq 1 ]
  [[ "$output" == *"ABI snapshot not found"* ]]

  echo '[]' >"$FIXTURE_DIR/empty.json"
  run "$SCRIPT" --abi "$FIXTURE_DIR/empty.json" --doc "$REPO_ROOT/docs/contract-reference.md"
  [ "$status" -eq 1 ]
  [[ "$output" == *"no function_v0 entries found"* ]]
}
