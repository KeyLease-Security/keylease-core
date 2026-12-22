#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  unset CARGO_TARGET_DIR
  SCRIPT="$REPO_ROOT/scripts/check-release.sh"
  WORK_REPO="$BATS_TEST_TMPDIR/repo"
  mkdir -p "$WORK_REPO/docs/releases" "$WORK_REPO/contracts/registry" "$WORK_REPO/target/wasm32v1-none/release"

  cat >"$WORK_REPO/Cargo.toml" <<'TOML'
[workspace]
members = ["contracts/registry"]

[workspace.package]
version = "0.3.0"
TOML

  cat >"$WORK_REPO/contracts/registry/Cargo.toml" <<'TOML'
[package]
name = "keylease-registry"
version.workspace = true

[dev-dependencies]
keylease-mock-token = { path = "../mock_token", version = "0.3.0" }
TOML

  cat >"$WORK_REPO/docs/releases/v0.3.0.md" <<'MD'
# keylease-core v0.3.0
MD

  cat >"$WORK_REPO/CHANGELOG.md" <<'MD'
# Changelog

## [0.3.0] - 2026-12-18

### Added

- Release check script.
MD

  git -C "$WORK_REPO" init -q
  git -C "$WORK_REPO" -c user.name="Test" -c user.email="test@example.com" add .
  git -C "$WORK_REPO" -c user.name="Test" -c user.email="test@example.com" commit -q -m "init"
}

@test "--help prints usage and exits 0" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--verify-wasm"* ]]
  [[ "$output" == *"--checksums"* ]]
}

@test "missing version argument exits 2" {
  run "$SCRIPT"
  [ "$status" -eq 2 ]
  [[ "$output" == *"missing required <version-or-tag>"* ]]
}

@test "malformed version exits 2" {
  run "$SCRIPT" not-a-version
  [ "$status" -eq 2 ]
  [[ "$output" == *"invalid version or tag"* ]]
}

@test "passes for clean repo with matching version, release notes, and changelog" {
  run "$SCRIPT" v0.3.0 --root "$WORK_REPO"
  [ "$status" -eq 0 ]
  [[ "$output" == *"release check passed for v0.3.0"* ]]

  run "$SCRIPT" 0.3.0 --root "$WORK_REPO"
  [ "$status" -eq 0 ]
  [[ "$output" == *"release check passed for v0.3.0"* ]]
}

@test "fails when requested version mismatches Cargo.toml" {
  run "$SCRIPT" v0.4.0 --root "$WORK_REPO"
  [ "$status" -eq 1 ]
  [[ "$output" == *"does not match Cargo.toml workspace version 0.3.0"* ]]
}

@test "fails when release notes file is missing" {
  rm -f "$WORK_REPO/docs/releases/v0.3.0.md"
  run "$SCRIPT" v0.3.0 --root "$WORK_REPO" --allow-dirty
  [ "$status" -eq 1 ]
  [[ "$output" == *"Missing"* || "$output" == *"missing release notes: docs/releases/v0.3.0.md"* ]]
}

@test "fails when CHANGELOG.md lacks version section" {
  cat >"$WORK_REPO/CHANGELOG.md" <<'MD'
# Changelog

## [Unreleased]
MD
  run "$SCRIPT" v0.3.0 --root "$WORK_REPO" --allow-dirty
  [ "$status" -eq 1 ]
  [[ "$output" == *"CHANGELOG.md has no section for [0.3.0]"* ]]
}

@test "fails when working tree is dirty unless --allow-dirty is given" {
  echo "dirty" >"$WORK_REPO/untracked.txt"
  run "$SCRIPT" v0.3.0 --root "$WORK_REPO"
  [ "$status" -eq 1 ]
  [[ "$output" == *"git working tree is not clean"* ]]

  run "$SCRIPT" v0.3.0 --root "$WORK_REPO" --allow-dirty
  [ "$status" -eq 0 ]
}

@test "verifies built Wasm checksums and fails on mismatch" {
  printf 'dummy-registry-wasm' >"$WORK_REPO/target/wasm32v1-none/release/keylease_registry.wasm"
  printf 'dummy-mock-wasm' >"$WORK_REPO/target/wasm32v1-none/release/keylease_mock_token.wasm"

  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$WORK_REPO/target/wasm32v1-none/release" && sha256sum ./*.wasm) >"$WORK_REPO/wasm-sha256.txt"
  else
    (cd "$WORK_REPO/target/wasm32v1-none/release" && shasum -a 256 ./*.wasm) >"$WORK_REPO/wasm-sha256.txt"
  fi

  run "$SCRIPT" v0.3.0 --root "$WORK_REPO" --allow-dirty --checksums "$WORK_REPO/wasm-sha256.txt"
  [ "$status" -eq 0 ]
  [[ "$output" == *"checksum verified for keylease_registry.wasm"* ]]

  echo "0000000000000000000000000000000000000000000000000000000000000000  ./keylease_registry.wasm" >"$WORK_REPO/bad-sums.txt"
  run "$SCRIPT" v0.3.0 --root "$WORK_REPO" --allow-dirty --checksums "$WORK_REPO/bad-sums.txt"
  [ "$status" -eq 1 ]
  [[ "$output" == *"checksum mismatch for keylease_registry.wasm"* ]]
}
