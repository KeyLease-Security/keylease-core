#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/check-missing-docs.sh"
  JSON_FILE="$BATS_TEST_TMPDIR/rustc.json"
}

@test "--help prints usage and exits 0" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"check-missing-docs.sh"* ]]
  [[ "$output" == *"Usage"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "rejects unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "clean cargo output exits 0 and checks both contract crates" {
  cat >"$JSON_FILE" <<'EOF'
{"reason":"compiler-artifact","package_id":"keylease-registry"}
{"reason":"compiler-message","message":{"code":{"code":"dead_code"},"level":"warning","message":"unused item","spans":[{"file_name":"contracts/registry/src/lib.rs","line_start":10,"is_primary":true,"expansion":null}]}}
{"reason":"build-finished","success":true}
EOF
  run env STUB_CARGO_JSON_FILE="$JSON_FILE" "$SCRIPT"
  [ "$status" -eq 0 ]
  [[ "$output" == *"ok: every hand-written public item in the contract crates is documented"* ]]
  grep -q 'cargo rustc --quiet --lib -p keylease-registry --message-format=json -- --cfg keylease_doc_lint' "$STUB_LOG"
  grep -q 'cargo rustc --quiet --lib -p keylease-mock-token --message-format=json -- --cfg keylease_doc_lint' "$STUB_LOG"
}

@test "missing-doc finding on hand-written item exits 1 and lists the item" {
  cat >"$JSON_FILE" <<'EOF'
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a function","spans":[{"file_name":"contracts/registry/src/lib.rs","line_start":42,"is_primary":true,"expansion":null}]}}
EOF
  run env STUB_CARGO_JSON_FILE="$JSON_FILE" "$SCRIPT"
  [ "$status" -eq 1 ]
  [[ "$output" == *"contracts/registry/src/lib.rs:42: missing documentation for a function"* ]]
  [[ "$output" == *"1 undocumented public item(s)"* ]]
}

@test "findings from Soroban contract macro expansions are filtered out" {
  cat >"$JSON_FILE" <<'EOF'
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a method","spans":[{"file_name":"contracts/registry/src/lib.rs","line_start":10,"is_primary":true,"expansion":{"macro_decl_name":"#[contract]"}}]}}
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a method","spans":[{"file_name":"contracts/registry/src/lib.rs","line_start":20,"is_primary":true,"expansion":{"macro_decl_name":"#[contractimpl]"}}]}}
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a struct","spans":[{"file_name":"contracts/registry/src/types.rs","line_start":30,"is_primary":true,"expansion":{"macro_decl_name":"#[contracttype]"}}]}}
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a method","spans":[{"file_name":"contracts/registry/src/events.rs","line_start":40,"is_primary":true,"expansion":{"macro_decl_name":"#[contractevent]"}}]}}
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for an enum","spans":[{"file_name":"contracts/registry/src/errors.rs","line_start":50,"is_primary":true,"expansion":{"macro_decl_name":"#[contracterror]"}}]}}
EOF
  run env STUB_CARGO_JSON_FILE="$JSON_FILE" "$SCRIPT"
  [ "$status" -eq 0 ]
  [[ "$output" == *"ok: every hand-written public item in the contract crates is documented"* ]]
}

@test "non-contract macro expansion finding is not filtered out" {
  cat >"$JSON_FILE" <<'EOF'
{"reason":"compiler-message","message":{"code":{"code":"missing_docs"},"level":"warning","message":"missing documentation for a function","spans":[{"file_name":"contracts/registry/src/lib.rs","line_start":99,"is_primary":true,"expansion":{"macro_decl_name":"custom_macro!"}}]}}
EOF
  run env STUB_CARGO_JSON_FILE="$JSON_FILE" "$SCRIPT"
  [ "$status" -eq 1 ]
  [[ "$output" == *"contracts/registry/src/lib.rs:99: missing documentation for a function"* ]]
}

@test "missing jq produces a clear non-zero error" {
  mkdir -p "$BATS_TEST_TMPDIR/no-jq"
  ln -sf "$STUBS/cargo" "$BATS_TEST_TMPDIR/no-jq/cargo"
  run env PATH="$BATS_TEST_TMPDIR/no-jq" /bin/bash "$SCRIPT"
  [ "$status" -eq 1 ]
  [[ "$output" == *"error: jq is required"* ]]
}

@test "cargo build failure exits 1 with crate error message" {
  run env STUB_CARGO_FAIL_CRATE="keylease-mock-token" STUB_CARGO_EXIT=2 "$SCRIPT"
  [ "$status" -eq 1 ]
  [[ "$output" == *"error: keylease-mock-token failed to build with --cfg keylease_doc_lint"* ]]
}
