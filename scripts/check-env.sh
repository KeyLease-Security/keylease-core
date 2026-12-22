#!/usr/bin/env bash
#
# check-env.sh — validate a KeyLease .env file against .env.example.
#
# Compares the keys in --env-file against .env.example, verifies required keys,
# flags unknown KEYLEASE_* keys (typos), checks Stellar contract/account/service
# formats, rejects secret seeds, and warns on mainnet settings — all without
# printing secret values.
#
# Usage
#   ./scripts/check-env.sh [--env-file .env] [--example .env.example] [--dry-run]
#
# Options
#   --env-file <path>   Env file to validate.      Default: .env
#   --example <path>    Template file with keys.   Default: .env.example
#   --dry-run           Print planned checks without reading --env-file.
#   -h, --help          Show this help.
#
# Exit codes
#   0   Valid configuration, no warnings
#   1   Validation error(s) found (missing/unknown keys, malformed values, missing file)
#   2   Invalid CLI arguments
#   3   Valid configuration, but warning(s) emitted (e.g. mainnet settings)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# Sourced at runtime; standalone shellcheck without -x does not follow external files.
# shellcheck source=scripts/lib/common.sh disable=SC1091
. "$REPO_ROOT/scripts/lib/common.sh"

ENV_FILE=".env"
EXAMPLE_FILE=".env.example"
DRY_RUN=0

usage() { kl_usage_from_header "${BASH_SOURCE[0]}"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --env-file) kl_need_value "$@"; ENV_FILE="$2"; shift ;;
    --env-file=*) ENV_FILE="${1#*=}" ;;
    --example) kl_need_value "$@"; EXAMPLE_FILE="$2"; shift ;;
    --example=*) EXAMPLE_FILE="${1#*=}" ;;
    --dry-run) DRY_RUN=1 ;;
    -h|--help) usage; exit 0 ;;
    *) kl_unknown_arg "$1" usage ;;
  esac
  shift
done

if [ "$DRY_RUN" = "1" ]; then
  cat <<EOF
dry run: no env file secrets will be read
  env file     : $ENV_FILE
  example file : $EXAMPLE_FILE
  checks:
    - verify --env-file and --example exist
    - compare keys against $EXAMPLE_FILE (reject unknown KEYLEASE_* keys)
    - require KEYLEASE_NETWORK, KEYLEASE_RPC_URL, KEYLEASE_CONTRACT_ID, KEYLEASE_SERVICE_ID, KEYLEASE_TOKEN_ADDRESS
    - validate Stellar C.../G... addresses, u64 service id, numeric parameters, and 64-hex endpoint hash
    - reject Stellar secret seeds (S...) and never print secret values
    - warn on mainnet network or persisted KEYLEASE_ALLOW_MAINNET
EOF
  exit 0
fi

[ -f "$EXAMPLE_FILE" ] || kl_die "example env file not found: $EXAMPLE_FILE"
[ -f "$ENV_FILE" ] || kl_die "env file not found: $ENV_FILE (copy $EXAMPLE_FILE to $ENV_FILE first)"

ERRORS=0
WARNINGS=0

report_error() {
  printf 'ERROR: %s\n' "$*" >&2
  ERRORS=$((ERRORS + 1))
}

report_warning() {
  printf 'WARNING: %s\n' "$*" >&2
  WARNINGS=$((WARNINGS + 1))
}

# Parse KEY=VALUE keys from EXAMPLE_FILE without executing shell code.
parse_example_keys() {
  local file="$1" line key
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line#"${line%%[![:space:]]*}"}"
    [ -z "$line" ] && continue
    case "$line" in \#*) continue ;; esac
    case "$line" in *=*) ;; *) continue ;; esac
    key="${line%%=*}"
    key="${key%"${key##*[![:space:]]}"}"
    [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
    printf '%s\n' "$key"
  done < "$file"
}

EXAMPLE_KEYS_LIST="$(parse_example_keys "$EXAMPLE_FILE")"

key_in_example() {
  local target="$1"
  printf '%s\n' "$EXAMPLE_KEYS_LIST" | grep -Fxq "$target"
}

# Read all KEY=VALUE entries from ENV_FILE into parallel indexed arrays so
# duplicate/unknown keys and raw values are checked safely without polluting or
# echoing secrets.
declare -a ENV_KEYS=()
declare -a ENV_VALS=()

set_env_entry() {
  local k="$1" v="$2" i
  for i in "${!ENV_KEYS[@]}"; do
    if [ "${ENV_KEYS[$i]}" = "$k" ]; then
      ENV_VALS[i]="$v"
      return 0
    fi
  done
  ENV_KEYS+=("$k")
  ENV_VALS+=("$v")
}

get_env_val() {
  local target="$1" i
  for i in "${!ENV_KEYS[@]}"; do
    if [ "${ENV_KEYS[$i]}" = "$target" ]; then
      printf '%s' "${ENV_VALS[$i]}"
      return 0
    fi
  done
  return 1
}

line_no=0
while IFS= read -r line || [ -n "$line" ]; do
  line_no=$((line_no + 1))
  trimmed="${line#"${line%%[![:space:]]*}"}"
  [ -z "$trimmed" ] && continue
  case "$trimmed" in
    \#*) continue ;;
    export[[:space:]]*)
      trimmed="${trimmed#export}"
      trimmed="${trimmed#"${trimmed%%[![:space:]]*}"}"
      ;;
  esac
  case "$trimmed" in
    *=*) ;;
    *)
      report_error "line ${line_no}: expected KEY=VALUE assignment"
      continue
      ;;
  esac

  key="${trimmed%%=*}"
  value="${trimmed#*=}"
  key="${key%"${key##*[![:space:]]}"}"
  value="${value#"${value%%[![:space:]]*}"}"

  if ! [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]]; then
    report_error "line ${line_no}: invalid variable name"
    continue
  fi

  if [[ "$value" =~ ^\".*\"$ ]]; then
    value="${value:1:${#value}-2}"
  elif [[ "$value" =~ ^\'.*\'$ ]]; then
    value="${value:1:${#value}-2}"
  else
    value="${value%"${value##*[![:space:]]}"}"
  fi

  set_env_entry "$key" "$value"
done < "$ENV_FILE"

# 1. Check unknown KEYLEASE_* keys and secret material (never print values).
for i in "${!ENV_KEYS[@]}"; do
  k="${ENV_KEYS[$i]}"
  v="${ENV_VALS[$i]}"

  if [[ "$v" =~ ^S[A-Z2-7]{55}$ ]]; then
    report_error "$k: contains a Stellar secret seed (S...); remove it and use the stellar CLI keystore"
  elif [ -n "$v" ] && kl_is_secret_key "$k"; then
    report_warning "$k: secret-named key is populated in $ENV_FILE; store secrets in an OS secret manager instead"
  fi

  case "$k" in
    KEYLEASE_ALLOW_MAINNET)
      if [ -n "$v" ]; then
        report_warning "KEYLEASE_ALLOW_MAINNET should be exported for a single invocation, not persisted in $ENV_FILE"
      fi
      ;;
    KEYLEASE_*)
      if ! key_in_example "$k"; then
        report_error "unknown KEYLEASE_* key not in $EXAMPLE_FILE: $k"
      fi
      ;;
  esac
done

# 2. Check required keys.
REQUIRED_KEYS=(
  KEYLEASE_NETWORK
  KEYLEASE_RPC_URL
  KEYLEASE_CONTRACT_ID
  KEYLEASE_SERVICE_ID
  KEYLEASE_TOKEN_ADDRESS
)

for k in "${REQUIRED_KEYS[@]}"; do
  val="$(get_env_val "$k" || true)"
  if [ -z "$val" ]; then
    report_error "missing required key: $k"
  fi
done

# 3. Validate formats (report key + expected format, never print raw values).
validate_contract_id() {
  local k="$1" v="$2"
  [ -z "$v" ] && return 0
  if ! [[ "$v" =~ ^C[A-Z2-7]{55}$ ]]; then
    report_error "$k: malformed contract id (expected 56-character C... Stellar strkey)"
  fi
}

validate_stellar_address() {
  local k="$1" v="$2"
  [ -z "$v" ] && return 0
  if ! [[ "$v" =~ ^[GC][A-Z2-7]{55}$ ]]; then
    report_error "$k: malformed Stellar address (expected 56-character G... or C... strkey)"
  fi
}

validate_pos_int() {
  local k="$1" v="$2"
  [ -z "$v" ] && return 0
  if ! [[ "$v" =~ ^[1-9][0-9]*$ ]]; then
    report_error "$k: malformed integer (expected positive whole number)"
  fi
}

NET_VAL="$(get_env_val KEYLEASE_NETWORK || true)"
if [ -n "$NET_VAL" ]; then
  case "$NET_VAL" in
    testnet|futurenet|mainnet|local) ;;
    *) report_error "KEYLEASE_NETWORK: unsupported value (expected one of: testnet, futurenet, mainnet, local)" ;;
  esac
fi

RPC_VAL="$(get_env_val KEYLEASE_RPC_URL || true)"
if [ -n "$RPC_VAL" ] && ! [[ "$RPC_VAL" =~ ^https?://.+ ]]; then
  report_error "KEYLEASE_RPC_URL: malformed URL (expected http:// or https://)"
fi

validate_contract_id KEYLEASE_CONTRACT_ID "$(get_env_val KEYLEASE_CONTRACT_ID || true)"
validate_contract_id KEYLEASE_TOKEN_ADDRESS "$(get_env_val KEYLEASE_TOKEN_ADDRESS || true)"
validate_pos_int KEYLEASE_SERVICE_ID "$(get_env_val KEYLEASE_SERVICE_ID || true)"
validate_stellar_address KEYLEASE_ADMIN "$(get_env_val KEYLEASE_ADMIN || true)"
validate_stellar_address KEYLEASE_PROVIDER "$(get_env_val KEYLEASE_PROVIDER || true)"
validate_stellar_address KEYLEASE_CONSUMER "$(get_env_val KEYLEASE_CONSUMER || true)"
validate_pos_int KEYLEASE_REQUESTED_CALLS "$(get_env_val KEYLEASE_REQUESTED_CALLS || true)"
validate_pos_int KEYLEASE_DURATION_SECS "$(get_env_val KEYLEASE_DURATION_SECS || true)"
validate_pos_int KEYLEASE_RATE_PER_CALL "$(get_env_val KEYLEASE_RATE_PER_CALL || true)"

GEN_VAL="$(get_env_val KEYLEASE_GENERATE_KEY || true)"
if [ -n "$GEN_VAL" ] && [ "$GEN_VAL" != "0" ] && [ "$GEN_VAL" != "1" ]; then
  report_error "KEYLEASE_GENERATE_KEY: expected 0, 1, or empty"
fi

HASH_VAL="$(get_env_val KEYLEASE_ENDPOINT_HASH || true)"
if [ -n "$HASH_VAL" ]; then
  if ! [[ "$HASH_VAL" =~ ^[0-9a-fA-F]{64}$ ]]; then
    report_error "KEYLEASE_ENDPOINT_HASH: malformed digest (expected 64 hex characters)"
  elif [[ "$HASH_VAL" =~ ^0{64}$ ]]; then
    report_error "KEYLEASE_ENDPOINT_HASH: all-zero placeholder is rejected on-chain"
  fi
fi

# 4. Mainnet and cross-field checks.
if [ "$NET_VAL" = "mainnet" ]; then
  report_warning "KEYLEASE_NETWORK=mainnet targets public Stellar Mainnet (real funds at risk)"
  if [ "$GEN_VAL" = "1" ]; then
    report_error "KEYLEASE_GENERATE_KEY=1 is Testnet-only and cannot be used on mainnet"
  fi
  if [ -n "$RPC_VAL" ] && [[ "$RPC_VAL" =~ (testnet|futurenet|localhost|127\.0\.0\.1) ]]; then
    report_warning "KEYLEASE_RPC_URL looks like a non-mainnet endpoint while KEYLEASE_NETWORK=mainnet"
  fi
fi

printf 'check-env (%s): %d error(s), %d warning(s)\n' "$ENV_FILE" "$ERRORS" "$WARNINGS"

if [ "$ERRORS" -gt 0 ]; then
  exit 1
fi
if [ "$WARNINGS" -gt 0 ]; then
  exit 3
fi
exit 0
