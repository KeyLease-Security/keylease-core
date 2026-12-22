#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage:
  examples/provider/keylease-provider.sh status [--lease-id ID] [--env FILE] [--dry-run]
  examples/provider/keylease-provider.sh settle --lease-id ID --verified-calls N [--env FILE] [--dry-run]
  examples/provider/keylease-provider.sh finalize --lease-id ID [--env FILE] [--dry-run]
  examples/provider/keylease-provider.sh approve-cancel --lease-id ID --verified-calls N [--env FILE] [--dry-run]
  examples/provider/keylease-provider.sh reject-cancel --lease-id ID [--env FILE] [--dry-run]
EOF
}

ENV_FILE=".env"
DRY_RUN=0
COMMAND="${1:-}"
if [ -z "$COMMAND" ]; then
  usage >&2
  exit 2
fi
case "$COMMAND" in
  -h|--help) usage; exit 0 ;;
esac
shift

while [ $# -gt 0 ]; do
  case "$1" in
    --env) [ $# -ge 2 ] || { echo "error: --env requires a value" >&2; exit 2; }; ENV_FILE="$2"; shift 2 ;;
    --lease-id) [ $# -ge 2 ] || { echo "error: --lease-id requires a value" >&2; exit 2; }; LEASE_ID="$2"; shift 2 ;;
    --verified-calls) [ $# -ge 2 ] || { echo "error: --verified-calls requires a value" >&2; exit 2; }; VERIFIED_CALLS="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "error: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$COMMAND" in status|settle|finalize|approve-cancel|reject-cancel) ;; *) usage >&2; exit 2 ;; esac
[ -f "$ENV_FILE" ] || { echo "error: env file not found: $ENV_FILE" >&2; exit 1; }
set -a
# shellcheck disable=SC1090
. "$ENV_FILE"
set +a

required() {
  local name="$1"
  local value
  value="$(printenv "$name" || true)"
  [ -n "$value" ] || { echo "error: $name is required in $ENV_FILE" >&2; exit 1; }
}

required KEYLEASE_CONTRACT_ID
required KEYLEASE_SERVICE_ID
required KEYLEASE_NETWORK
required KEYLEASE_PROVIDER_IDENTITY

[[ "$KEYLEASE_CONTRACT_ID" =~ ^C[A-Z2-7]{55}$ ]] || { echo "error: KEYLEASE_CONTRACT_ID must be a 56-character contract id starting with C" >&2; exit 1; }
[[ "$KEYLEASE_SERVICE_ID" =~ ^[1-9][0-9]*$ ]] || { echo "error: KEYLEASE_SERVICE_ID must be a positive integer" >&2; exit 1; }
[[ "$KEYLEASE_PROVIDER_IDENTITY" =~ ^S[A-Z2-7]{55}$ ]] && { echo "error: KEYLEASE_PROVIDER_IDENTITY must be a Stellar CLI keystore identity, not a secret seed" >&2; exit 1; }

case "$COMMAND" in
  status)
    if [ "${LEASE_ID+set}" = "set" ]; then
      [ -n "$LEASE_ID" ] || { echo "error: --lease-id must not be empty" >&2; exit 1; }
      [[ "$LEASE_ID" =~ ^[1-9][0-9]*$ ]] || { echo "error: lease id must be a positive integer" >&2; exit 1; }
    fi
    ;;
  settle|approve-cancel)
    [ -n "${LEASE_ID:-}" ] || { echo "error: --lease-id is required" >&2; exit 2; }
    [[ "$LEASE_ID" =~ ^[1-9][0-9]*$ ]] || { echo "error: lease id must be a positive integer" >&2; exit 1; }
    [ -n "${VERIFIED_CALLS:-}" ] || { echo "error: --verified-calls is required" >&2; exit 2; }
    [[ "$VERIFIED_CALLS" =~ ^(0|[1-9][0-9]*)$ ]] || { echo "error: verified calls must be a non-negative integer" >&2; exit 1; }
    ;;
  finalize|reject-cancel)
    [ -n "${LEASE_ID:-}" ] || { echo "error: --lease-id is required" >&2; exit 2; }
    [[ "$LEASE_ID" =~ ^[1-9][0-9]*$ ]] || { echo "error: lease id must be a positive integer" >&2; exit 1; }
    ;;
esac

command -v stellar >/dev/null 2>&1 || { echo "error: stellar CLI not found" >&2; exit 1; }
[[ "$KEYLEASE_NETWORK" != "mainnet" ]] || echo "warning: this command targets mainnet" >&2

invoke() {
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] stellar %s\n' "$*"
    return 0
  fi
  stellar "$@"
}

invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
  --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" -- \
  get_service --service_id "$KEYLEASE_SERVICE_ID" >/dev/null

case "$COMMAND" in
  status)
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" -- \
      get_service --service_id "$KEYLEASE_SERVICE_ID"
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" -- \
      service_stats --service_id "$KEYLEASE_SERVICE_ID"
    if [ -n "${LEASE_ID:-}" ]; then
      invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
        --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" -- \
        get_lease --lease_id "$LEASE_ID"
      invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
        --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" -- \
        lease_status --lease_id "$LEASE_ID"
    fi
    ;;
  settle)
    PROVIDER="$(stellar keys address "$KEYLEASE_PROVIDER_IDENTITY")"
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" --send=yes -- \
      settle_lease --provider "$PROVIDER" --lease_id "$LEASE_ID" --verified_calls "$VERIFIED_CALLS"
    ;;
  finalize)
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" --send=yes -- \
      finalize_settlement --lease_id "$LEASE_ID"
    ;;
  approve-cancel)
    PROVIDER="$(stellar keys address "$KEYLEASE_PROVIDER_IDENTITY")"
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" --send=yes -- \
      approve_early_cancel --provider "$PROVIDER" --lease_id "$LEASE_ID" --verified_calls "$VERIFIED_CALLS"
    ;;
  reject-cancel)
    PROVIDER="$(stellar keys address "$KEYLEASE_PROVIDER_IDENTITY")"
    invoke contract invoke --id "$KEYLEASE_CONTRACT_ID" \
      --source-account "$KEYLEASE_PROVIDER_IDENTITY" --network "$KEYLEASE_NETWORK" --send=yes -- \
      reject_early_cancel --provider "$PROVIDER" --lease_id "$LEASE_ID"
    ;;
esac
