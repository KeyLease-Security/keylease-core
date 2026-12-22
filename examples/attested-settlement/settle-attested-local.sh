#!/usr/bin/env bash
#
# settle-attested-local.sh — end-to-end attested settlement demo on the local sandbox.
#
# Demonstrates the full attested lease lifecycle against the disposable local
# Stellar sandbox created by scripts/sandbox-local.sh:
#   1. Generates or loads a test Ed25519 attestor keypair (seed stays on disk, mode 0600)
#   2. Registers the attestor public key on the demo service (set_service_attestor)
#   3. Creates a lease as the sandbox consumer (create_lease)
#   4. Builds the canonical 89-byte usage_attestation_message and signs it with Ed25519
#   5. Submits settle_lease_attested as the sandbox provider
#   6. Finalizes the settlement after the 24-hour challenge window (or via --advance-ledger-cmd)
#   7. Reads the emitted contract events from the local ledger
#
# Usage
#   ./examples/attested-settlement/settle-attested-local.sh [OPTIONS]
#
# Options
#   --env FILE                Sandbox env file (default: .env.sandbox)
#   --attestor-key FILE       64-hex Ed25519 seed file (default: .stellar/sandbox-attestor.key)
#   --calls N                 Verified/requested call count (default: 100)
#   --duration SECS           Lease duration in seconds (default: 120)
#   --valid-for SECS          Attestation validity window in seconds (default: 300)
#   --advance-ledger-cmd CMD  Optional local command to step ledger time past challengeable_until
#   --wait                    Poll local ledger time until challengeable_until is reached
#   --dry-run                 Print every command without sending transactions
#   -h, --help                Show this help and exit
#
# Safety
#   Works exclusively against `--network local`. Every stellar invocation
#   hardcodes `--network local` and refuses any env file whose KEYLEASE_NETWORK
#   is not `local`. Never use a test attestor key on a real network.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ENV_FILE="$REPO_ROOT/.env.sandbox"
ATTESTOR_KEY_FILE="$REPO_ROOT/.stellar/sandbox-attestor.key"

PROVIDER_ID="kl-sandbox-provider"
CONSUMER_ID="kl-sandbox-consumer"

CALLS=100
DURATION_SECS=120
VALID_FOR_SECS=300
ADVANCE_LEDGER_CMD=""
WAIT_FOR_WINDOW=0
DRY_RUN=0

usage() {
  awk 'NR > 1 { if ($0 ~ /^set -euo pipefail/) exit; sub(/^# ?/, ""); print }' "${BASH_SOURCE[0]}"
}

while [ $# -gt 0 ]; do
  case "$1" in
    --env)
      [ $# -ge 2 ] || { echo "error: --env requires a value" >&2; exit 2; }
      ENV_FILE="$2"
      shift 2
      ;;
    --attestor-key)
      [ $# -ge 2 ] || { echo "error: --attestor-key requires a value" >&2; exit 2; }
      ATTESTOR_KEY_FILE="$2"
      shift 2
      ;;
    --calls)
      [ $# -ge 2 ] || { echo "error: --calls requires a value" >&2; exit 2; }
      CALLS="$2"
      shift 2
      ;;
    --duration)
      [ $# -ge 2 ] || { echo "error: --duration requires a value" >&2; exit 2; }
      DURATION_SECS="$2"
      shift 2
      ;;
    --valid-for)
      [ $# -ge 2 ] || { echo "error: --valid-for requires a value" >&2; exit 2; }
      VALID_FOR_SECS="$2"
      shift 2
      ;;
    --advance-ledger-cmd)
      [ $# -ge 2 ] || { echo "error: --advance-ledger-cmd requires a value" >&2; exit 2; }
      ADVANCE_LEDGER_CMD="$2"
      shift 2
      ;;
    --wait)
      WAIT_FOR_WINDOW=1
      shift
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

step() { printf '\n\033[1;36m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
die()  { printf '\n\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[[ "$CALLS" =~ ^[1-9][0-9]*$ ]] || die "--calls must be a positive integer"
[[ "$DURATION_SECS" =~ ^[1-9][0-9]*$ ]] || die "--duration must be a positive integer"
[[ "$VALID_FOR_SECS" =~ ^[1-9][0-9]*$ ]] || die "--valid-for must be a positive integer"

exec 3>&1

format_cmd() {
  local out="" arg
  for arg in "$@"; do
    if [ -z "$out" ]; then
      out="$(printf '%q' "$arg")"
    else
      out="$out $(printf '%q' "$arg")"
    fi
  done
  printf '%s' "$out"
}

plan() {
  printf '    [dry-run] %s\n' "$(format_cmd "$@")" >&3
}

run() {
  if [ "$DRY_RUN" = "1" ]; then
    plan "$@"
  else
    "$@"
  fi
}

run_capture() {
  local placeholder="$1"
  shift
  if [ "$DRY_RUN" = "1" ]; then
    plan "$@"
    printf '%s' "$placeholder"
  else
    "$@"
  fi
}

# Pure-Python stdlib RFC 8032 Ed25519 helper + usage_attestation_message builder.
# Keeps the example dependency-free on macOS and Linux and never prints the seed.
ed25519_python() {
  python3 - "$@" <<'PY'
import base64
import hashlib
import os
import secrets
import sys
from pathlib import Path

Q = 2**255 - 19
L = 2**252 + 27742317777372353535851937790883648493
D = (-121665 * pow(121666, Q - 2, Q)) % Q
I_CONST = pow(2, (Q - 1) // 4, Q)


def xrecover(y):
    xx = (y * y - 1) * pow(D * y * y + 1, Q - 2, Q)
    x = pow(xx, (Q + 3) // 8, Q)
    if (x * x - xx) % Q != 0:
        x = (x * I_CONST) % Q
    if x % 2 != 0:
        x = Q - x
    return x


BY = (4 * pow(5, Q - 2, Q)) % Q
BX = xrecover(BY)
BASE = (BX, BY, 1, (BX * BY) % Q)


def ed_add(p, q_pt):
    x1, y1, z1, t1 = p
    x2, y2, z2, t2 = q_pt
    a = ((y1 - x1) * (y2 - x2)) % Q
    b = ((y1 + x1) * (y2 + x2)) % Q
    c = (2 * D * t1 * t2) % Q
    d = (2 * z1 * z2) % Q
    e = (b - a) % Q
    f = (d - c) % Q
    g = (d + c) % Q
    h = (b + a) % Q
    return ((e * f) % Q, (g * h) % Q, (f * g) % Q, (e * h) % Q)


def scalarmult(p, e):
    r = (0, 1, 1, 0)
    q_pt = p
    while e > 0:
        if e & 1:
            r = ed_add(r, q_pt)
        q_pt = ed_add(q_pt, q_pt)
        e >>= 1
    return r


def encodepoint(p):
    x, y, z, _ = p
    zi = pow(z, Q - 2, Q)
    x = (x * zi) % Q
    y = (y * zi) % Q
    bits = y | ((x & 1) << 255)
    return bits.to_bytes(32, "little")


def hint(m):
    return int.from_bytes(hashlib.sha512(m).digest(), "little")


def ed25519_pubkey(sk):
    h = hashlib.sha512(sk).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    return encodepoint(scalarmult(BASE, a))


def ed25519_sign(m, sk, pk):
    h = hashlib.sha512(sk).digest()
    a = int.from_bytes(h[:32], "little")
    a &= (1 << 254) - 8
    a |= 1 << 254
    r = hint(h[32:] + m)
    r_pt = encodepoint(scalarmult(BASE, r))
    s = (r + hint(r_pt + pk + m) * a) % L
    return r_pt + s.to_bytes(32, "little")


def load_or_create_seed(path_str):
    path = Path(path_str)
    if path.exists():
        raw = path.read_text().strip()
        try:
            seed = bytes.fromhex(raw)
        except ValueError as exc:
            raise SystemExit(f"attestor key file is not valid hex: {path}") from exc
        if len(seed) != 32:
            raise SystemExit(f"attestor key file must hold 32 bytes (64 hex chars): {path}")
        return seed, False
    path.parent.mkdir(parents=True, exist_ok=True)
    seed = secrets.token_bytes(32)
    fd = os.open(str(path), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as handle:
        handle.write(seed.hex() + "\n")
    return seed, True


mode = sys.argv[1]
if mode == "pubkey":
    seed, created = load_or_create_seed(sys.argv[2])
    pk = ed25519_pubkey(seed)
    print(f"{pk.hex()} {'created' if created else 'loaded'}")
elif mode == "sign":
    seed_hex = Path(sys.argv[2]).read_text().strip()
    seed = bytes.fromhex(seed_hex)
    pk = ed25519_pubkey(seed)
    lease_id = int(sys.argv[3])
    service_id = int(sys.argv[4])
    verified_calls = int(sys.argv[5])
    valid_until = int(sys.argv[6])
    # 32-byte registry contract id: strkey payload without version and checksum.
    contract_id = base64.b32decode(sys.argv[7])[1:33]
    msg = (
        b"keylease/usage-attestation/v2"
        + contract_id
        + lease_id.to_bytes(8, "big")
        + service_id.to_bytes(8, "big")
        + verified_calls.to_bytes(4, "big")
        + valid_until.to_bytes(8, "big")
    )
    sig = ed25519_sign(msg, seed, pk)
    print(f"{msg.hex()} {sig.hex()}")
else:
    raise SystemExit(f"unknown mode: {mode}")
PY
}

ledger_latest_fields() {
  python3 - "$1" <<'PY'
import json
import sys
import time

raw = sys.argv[1].strip()
seq = "0"
close_time = str(int(time.time()))
if raw:
    try:
        data = json.loads(raw)
        if isinstance(data, dict):
            if "sequence" in data:
                seq = str(int(data["sequence"]))
            for key in ("closeTime", "close_time", "ledgerCloseTime"):
                if key in data and str(data[key]).isdigit():
                    close_time = str(int(data[key]))
                    break
    except Exception:
        pass
print(f"{seq} {close_time}")
PY
}

extract_challengeable_until() {
  python3 - "$1" <<'PY'
import json
import re
import sys

raw = sys.argv[1].strip()
if not raw:
    print("")
    raise SystemExit(0)
try:
    data = json.loads(raw)
    if isinstance(data, dict) and "challengeable_until" in data:
        print(str(int(data["challengeable_until"])))
        raise SystemExit(0)
except Exception:
    pass
m = re.search(r'"?challengeable_until"?\s*[:=]\s*"?([0-9]+)"?', raw)
print(m.group(1) if m else "")
PY
}

# ---------------------------------------------------------------------------
# Preflight & env validation
# ---------------------------------------------------------------------------

command -v python3 >/dev/null 2>&1 || die "python3 not found"

if [ "$DRY_RUN" != "1" ]; then
  command -v stellar >/dev/null 2>&1 \
    || die "stellar CLI not found. See https://developers.stellar.org/docs/tools/cli/stellar-cli"
  [ -f "$ENV_FILE" ] \
    || die "sandbox env file not found: $ENV_FILE (run ./scripts/sandbox-local.sh first)"
fi

if [ -f "$ENV_FILE" ]; then
  set -a
  # shellcheck disable=SC1090
  . "$ENV_FILE"
  set +a
fi

if [ -n "${KEYLEASE_NETWORK:-}" ] && [ "$KEYLEASE_NETWORK" != "local" ]; then
  die "refusing non-local KEYLEASE_NETWORK=$KEYLEASE_NETWORK (this example only targets the local sandbox)"
fi

if [ "$DRY_RUN" = "1" ]; then
  KEYLEASE_CONTRACT_ID="${KEYLEASE_CONTRACT_ID:-<registry-contract-id>}"
  KEYLEASE_SERVICE_ID="${KEYLEASE_SERVICE_ID:-1}"
  KEYLEASE_PROVIDER="${KEYLEASE_PROVIDER:-<provider-address>}"
  KEYLEASE_CONSUMER="${KEYLEASE_CONSUMER:-<consumer-address>}"
else
  [ -n "${KEYLEASE_CONTRACT_ID:-}" ] || die "KEYLEASE_CONTRACT_ID is required in $ENV_FILE"
  [ -n "${KEYLEASE_SERVICE_ID:-}" ] || die "KEYLEASE_SERVICE_ID is required in $ENV_FILE"
  [ -n "${KEYLEASE_PROVIDER:-}" ] || die "KEYLEASE_PROVIDER is required in $ENV_FILE"
  [ -n "${KEYLEASE_CONSUMER:-}" ] || die "KEYLEASE_CONSUMER is required in $ENV_FILE"
  [[ "$KEYLEASE_CONTRACT_ID" =~ ^C[A-Z2-7]{55}$ ]] \
    || die "KEYLEASE_CONTRACT_ID must be a 56-character contract id starting with C"
  [[ "$KEYLEASE_SERVICE_ID" =~ ^[1-9][0-9]*$ ]] \
    || die "KEYLEASE_SERVICE_ID must be a positive integer"
fi

printf '\n============================================================================\n'
printf ' KeyLease attested settlement example\n'
printf ' network : local (hardcoded — only the local sandbox is ever targeted)\n'
printf ' contract: %s\n' "$KEYLEASE_CONTRACT_ID"
printf ' service : %s\n' "$KEYLEASE_SERVICE_ID"
printf ' calls   : %s\n' "$CALLS"
printf '============================================================================\n'

step "Checking local network health"
if [ "$DRY_RUN" = "1" ]; then
  plan stellar network health --network local
  START_LEDGER="<start-ledger>"
  LEDGER_TIME="<ledger-timestamp>"
else
  stellar network health --network local >/dev/null 2>&1 \
    || die "local network is not reachable; start it with ./scripts/sandbox-local.sh"
  LEDGER_JSON="$(stellar ledger latest --network local --output json 2>/dev/null || true)"
  read -r START_LEDGER LEDGER_TIME <<<"$(ledger_latest_fields "$LEDGER_JSON")"
  info "local network healthy (ledger $START_LEDGER, timestamp $LEDGER_TIME)"
fi

# ---------------------------------------------------------------------------
# 1. Generate or load test attestor keypair
# ---------------------------------------------------------------------------

step "Preparing test Ed25519 attestor key"
if [ "$DRY_RUN" = "1" ]; then
  plan "ed25519-keygen-or-load" "$ATTESTOR_KEY_FILE"
  ATTESTOR_PUB_HEX="0000000000000000000000000000000000000000000000000000000000000000"
  info "attestor key file : $ATTESTOR_KEY_FILE"
  info "attestor pubkey   : $ATTESTOR_PUB_HEX (placeholder in dry-run)"
else
  read -r ATTESTOR_PUB_HEX KEY_STATE <<<"$(ed25519_python pubkey "$ATTESTOR_KEY_FILE")"
  info "attestor key $KEY_STATE: $ATTESTOR_KEY_FILE (mode 0600)"
  info "attestor pubkey : $ATTESTOR_PUB_HEX"
fi

# ---------------------------------------------------------------------------
# 2. Register the attestor on the demo service
# ---------------------------------------------------------------------------

step "Registering attestor on service $KEYLEASE_SERVICE_ID (set_service_attestor)"
run stellar contract invoke \
  --id "$KEYLEASE_CONTRACT_ID" \
  --source-account "$PROVIDER_ID" \
  --network local \
  --send=yes \
  -- set_service_attestor \
     --provider "$KEYLEASE_PROVIDER" \
     --service_id "$KEYLEASE_SERVICE_ID" \
     --attestor "$ATTESTOR_PUB_HEX" >/dev/null

# ---------------------------------------------------------------------------
# 3. Create a lease as the consumer
# ---------------------------------------------------------------------------

step "Creating lease ($CALLS calls, ${DURATION_SECS}s) as consumer"
LEASE_ID="$(run_capture '<lease-id>' stellar contract invoke \
  --id "$KEYLEASE_CONTRACT_ID" \
  --source-account "$CONSUMER_ID" \
  --network local \
  --send=yes \
  -- create_lease \
     --consumer "$KEYLEASE_CONSUMER" \
     --service_id "$KEYLEASE_SERVICE_ID" \
     --requested_calls "$CALLS" \
     --duration_secs "$DURATION_SECS" | tail -n1 | tr -d '"[:space:]')"

if [ "$DRY_RUN" != "1" ]; then
  [[ "$LEASE_ID" =~ ^[1-9][0-9]*$ ]] \
    || die "unexpected create_lease output, expected positive u64 lease_id: $LEASE_ID"
fi
info "lease_id: $LEASE_ID"

# ---------------------------------------------------------------------------
# 4. Build and sign usage_attestation_message
# ---------------------------------------------------------------------------

step "Building and signing usage_attestation_message"
if [ "$DRY_RUN" = "1" ]; then
  VALID_UNTIL="<ledger_time + $VALID_FOR_SECS>"
  SIGNATURE_HEX="<128-hex-ed25519-signature>"
  plan "sign usage_attestation_message" "lease_id=$LEASE_ID" "service_id=$KEYLEASE_SERVICE_ID" "verified_calls=$CALLS" "valid_until=$VALID_UNTIL"
else
  VALID_UNTIL=$((LEDGER_TIME + VALID_FOR_SECS))
  read -r MSG_HEX SIGNATURE_HEX <<<"$(ed25519_python sign "$ATTESTOR_KEY_FILE" "$LEASE_ID" "$KEYLEASE_SERVICE_ID" "$CALLS" "$VALID_UNTIL" "$KEYLEASE_CONTRACT_ID")"
  info "message (89 bytes hex): $MSG_HEX"
  info "valid_until           : $VALID_UNTIL"
  info "signature (64 bytes)  : $SIGNATURE_HEX"
fi

ATTESTATION_JSON="{\"lease_id\":$LEASE_ID,\"service_id\":$KEYLEASE_SERVICE_ID,\"verified_calls\":$CALLS,\"valid_until\":$VALID_UNTIL,\"signature\":\"$SIGNATURE_HEX\"}"

# ---------------------------------------------------------------------------
# 5. Propose attested settlement (opens the 24-hour challenge window)
# ---------------------------------------------------------------------------

step "Submitting attested settlement (settle_lease_attested)"
run stellar contract invoke \
  --id "$KEYLEASE_CONTRACT_ID" \
  --source-account "$PROVIDER_ID" \
  --network local \
  --send=yes \
  -- settle_lease_attested \
     --provider "$KEYLEASE_PROVIDER" \
     --lease_id "$LEASE_ID" \
     --verified_calls "$CALLS" \
     --attestation "$ATTESTATION_JSON" >/dev/null

# ---------------------------------------------------------------------------
# 6. Check the challenge window and finalize_settlement
# ---------------------------------------------------------------------------

step "Checking settlement state and challenge window (get_settlement)"
SETTLEMENT_RAW="$(run_capture '{}' stellar contract invoke \
  --id "$KEYLEASE_CONTRACT_ID" \
  --source-account "$PROVIDER_ID" \
  --network local \
  -- get_settlement \
     --lease_id "$LEASE_ID")"

if [ "$DRY_RUN" = "1" ]; then
  if [ -n "$ADVANCE_LEDGER_CMD" ]; then
    plan bash -c "$ADVANCE_LEDGER_CMD"
  fi
  step "Finalizing settlement after challenge window (finalize_settlement)"
  plan stellar contract invoke \
    --id "$KEYLEASE_CONTRACT_ID" \
    --source-account "$PROVIDER_ID" \
    --network local \
    --send=yes \
    -- finalize_settlement \
       --lease_id "$LEASE_ID"
  step "Reading emitted contract events"
  plan stellar events \
    --id "$KEYLEASE_CONTRACT_ID" \
    --network local \
    --start-ledger "$START_LEDGER" \
    -c 50
  exit 0
fi

CHALLENGEABLE_UNTIL="$(extract_challengeable_until "$SETTLEMENT_RAW")"
info "settlement: $SETTLEMENT_RAW"

if [ -n "$ADVANCE_LEDGER_CMD" ]; then
  step "Advancing local ledger time via --advance-ledger-cmd"
  bash -c "$ADVANCE_LEDGER_CMD"
fi

LEDGER_JSON="$(stellar ledger latest --network local --output json 2>/dev/null || true)"
read -r _ NOW_TIME <<<"$(ledger_latest_fields "$LEDGER_JSON")"

if [ "$WAIT_FOR_WINDOW" = "1" ] && [ -n "$CHALLENGEABLE_UNTIL" ] && [ "$NOW_TIME" -lt "$CHALLENGEABLE_UNTIL" ]; then
  step "Waiting for local ledger timestamp >= $CHALLENGEABLE_UNTIL"
  while [ "$NOW_TIME" -lt "$CHALLENGEABLE_UNTIL" ]; do
    sleep 5
    LEDGER_JSON="$(stellar ledger latest --network local --output json 2>/dev/null || true)"
    read -r _ NOW_TIME <<<"$(ledger_latest_fields "$LEDGER_JSON")"
  done
fi

if [ -z "$CHALLENGEABLE_UNTIL" ] || [ "$NOW_TIME" -ge "$CHALLENGEABLE_UNTIL" ]; then
  step "Finalizing settlement (finalize_settlement)"
  stellar contract invoke \
    --id "$KEYLEASE_CONTRACT_ID" \
    --source-account "$PROVIDER_ID" \
    --network local \
    --send=yes \
    -- finalize_settlement \
       --lease_id "$LEASE_ID" >/dev/null
  info "settlement finalized for lease $LEASE_ID"
else
  info "challenge window is open until ledger timestamp $CHALLENGEABLE_UNTIL (now: $NOW_TIME)"
  info "once the 24h challenge window has closed (or local ledger time steps past it), finalize with:"
  info "  stellar contract invoke --id $KEYLEASE_CONTRACT_ID --source-account $PROVIDER_ID --network local --send=yes -- finalize_settlement --lease_id $LEASE_ID"
fi

# ---------------------------------------------------------------------------
# 7. Read emitted contract events
# ---------------------------------------------------------------------------

step "Reading emitted contract events"
stellar events \
  --id "$KEYLEASE_CONTRACT_ID" \
  --network local \
  --start-ledger "$START_LEDGER" \
  -c 50
