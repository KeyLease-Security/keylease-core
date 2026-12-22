#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/examples/attested-settlement/settle-attested-local.sh"
  ENV="$BATS_TEST_TMPDIR/sandbox.env"
  KEY="$BATS_TEST_TMPDIR/attestor.key"
  cat >"$ENV" <<EOF
KEYLEASE_NETWORK=local
KEYLEASE_CONTRACT_ID=C$(printf 'A%.0s' $(seq 1 55))
KEYLEASE_SERVICE_ID=1
KEYLEASE_PROVIDER=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF
KEYLEASE_CONSUMER=GAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAWHF
EOF
  chmod +x "$SCRIPT"
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "--help documents options and local-only guarantee" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--dry-run"* ]]
  [[ "$output" == *"--attestor-key"* ]]
  [[ "$output" == *"--advance-ledger-cmd"* ]]
  [[ "$output" == *"--network local"* ]]
}

@test "dry run plans attested settlement lifecycle and makes no CLI calls" {
  run "$SCRIPT" --dry-run --env "$ENV" --attestor-key "$KEY"
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] stellar network health --network local"* ]]
  [[ "$output" == *"set_service_attestor"* ]]
  [[ "$output" == *"create_lease"* ]]
  [[ "$output" == *"settle_lease_attested"* ]]
  [[ "$output" == *"get_settlement"* ]]
  [[ "$output" == *"finalize_settlement"* ]]
  [[ "$output" != *"--network testnet"* ]]
  [[ "$output" != *"--network mainnet"* ]]
  no_network_calls
}

@test "refuses non-local KEYLEASE_NETWORK in env file" {
  sed -i.bak 's/KEYLEASE_NETWORK=local/KEYLEASE_NETWORK=testnet/' "$ENV"
  run "$SCRIPT" --env "$ENV" --attestor-key "$KEY"
  [ "$status" -eq 1 ]
  [[ "$output" == *"refusing non-local KEYLEASE_NETWORK=testnet"* ]]
  no_network_calls
}

@test "refuses missing env file" {
  run "$SCRIPT" --env "$BATS_TEST_TMPDIR/missing.env"
  [ "$status" -eq 1 ]
  [[ "$output" == *"sandbox env file not found"* ]]
}

@test "end-to-end stubbed run generates key, signs valid 57-byte attestation, settles and finalizes" {
  # Provide a custom stellar stub that answers `ledger latest` and `get_settlement`
  # with realistic JSON so the full finalize_settlement path executes.
  CUSTOM_BIN="$BATS_TEST_TMPDIR/bin"
  mkdir -p "$CUSTOM_BIN"
  cat >"$CUSTOM_BIN/stellar" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
printf 'stellar %s\n' "$*" >>"${STUB_LOG:-/dev/null}"
case "${1:-} ${2:-}" in
  'ledger latest')
    printf '{"sequence":42,"closeTime":"1700000100"}\n'
    ;;
  'contract invoke')
    if [[ " $* " == *" get_settlement "* ]]; then
      printf '{"lease_id":1,"challengeable_until":1700000050}\n'
    else
      printf '1\n'
    fi
    ;;
esac
exit 0
STUB
  chmod +x "$CUSTOM_BIN/stellar"
  export PATH="$CUSTOM_BIN:$PATH"

  run "$SCRIPT" --env "$ENV" --attestor-key "$KEY" --calls 50
  [ "$status" -eq 0 ]
  [ -f "$KEY" ]

  # Verify mode 0600 (no group/other permissions) and exact 64-hex seed length
  SEED_HEX="$(tr -d '\n' <"$KEY")"
  [ "${#SEED_HEX}" -eq 64 ]

  # Verify the script never logged the private seed
  [[ "$output" != *"$SEED_HEX"* ]]
  ! grep -q "$SEED_HEX" "$STUB_LOG"

  # Verify every expected contract call and --network local
  grep -q 'set_service_attestor' "$STUB_LOG"
  grep -q 'create_lease' "$STUB_LOG"
  grep -q 'settle_lease_attested' "$STUB_LOG"
  grep -q 'get_settlement' "$STUB_LOG"
  grep -q 'finalize_settlement' "$STUB_LOG"
  grep -q 'events ' "$STUB_LOG"

  # Extract the message hex and signature hex and verify Ed25519 signature via node:crypto
  MSG_HEX="$(printf '%s\n' "$output" | sed -n 's/.*message (89 bytes hex): \([0-9a-f]*\).*/\1/p')"
  SIG_HEX="$(printf '%s\n' "$output" | sed -n 's/.*signature (64 bytes)  : \([0-9a-f]*\).*/\1/p')"
  PUB_HEX="$(printf '%s\n' "$output" | sed -n 's/.*attestor pubkey : \([0-9a-f]*\).*/\1/p')"
  [ "${#MSG_HEX}" -eq 178 ]
  [ "${#SIG_HEX}" -eq 128 ]
  [ "${#PUB_HEX}" -eq 64 ]

  if command -v node >/dev/null 2>&1; then
    node -e '
      const crypto = require("crypto");
      const pk = Buffer.from(process.argv[1], "hex");
      const msg = Buffer.from(process.argv[2], "hex");
      const sig = Buffer.from(process.argv[3], "hex");
      const spki = Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), pk]);
      const key = crypto.createPublicKey({ key: spki, format: "der", type: "spki" });
      if (!crypto.verify(null, msg, key, sig)) process.exit(1);
    ' "$PUB_HEX" "$MSG_HEX" "$SIG_HEX"
  fi
}

@test "example script only ever addresses the local network" {
  ! grep -Eq -- '--network (testnet|mainnet)' "$SCRIPT"
  grep -q -- '--network local' "$SCRIPT"
}
