#!/usr/bin/env bash
#
# upgrade.sh — upgrade a deployed KeyLeaseRegistry through the two-step flow.
#
# The contract id, storage and balances survive an upgrade, so the sequence
# matters: build exactly what is in the workspace, upload it, queue it with
# admin auth, wait for the contract's 24-hour delay, then execute the proposal
# and run migrate. The script never installs a Wasm during the propose step.
#
# Propose (default mode):
#   1. cargo build --target wasm32v1-none --release --package keylease-registry
#   2. stellar contract upload                 -> Wasm hash (checked against sha256 of the file)
#   3. stellar contract invoke -- propose_upgrade --admin <ADMIN> --new_wasm_hash <HASH>
#   4. stellar contract invoke -- get_pending_upgrade -> hash and execute_after timestamp
#   It then stops and prints the execution timestamp and the wait requirement.
#
# Execute (--execute):
#   1. get_admin, get_pending_upgrade -> confirm the signer is admin and a proposal is pending
#   2. stellar contract invoke -- execute_upgrade --admin <ADMIN>
#   3. stellar contract invoke -- migrate --admin <ADMIN> (no-op when the schema is unchanged)
#   4. stellar contract invoke -- version / schema_version -> verify the installed release
#
# Cancel (--cancel):
#   stellar contract invoke -- cancel_upgrade --admin <ADMIN>
#   Drops the pending proposal without installing code.
#
# Usage
#   ./scripts/upgrade.sh --contract-id C... --admin <identity> [options]
#   ./scripts/upgrade.sh --contract-id C... --admin <identity> --execute [options]
#   ./scripts/upgrade.sh --contract-id C... --admin <identity> --cancel [options]
#
# Required (no defaults, on purpose)
#   --contract-id <C...>   Registry contract id to upgrade.        Env: CONTRACT_ID
#   --admin <identity>     stellar CLI identity of the registry     Env: ADMIN_IDENTITY
#                          admin. It signs the transaction and its
#                          address is passed as --admin.
#
# Options
#   --execute              Execute the pending proposal instead of proposing a new one.
#   --cancel               Cancel the pending proposal instead of proposing a new one.
#   --dry-run              Validate inputs and print the planned build, upload,
#                          propose, execute or cancel and migration commands
#                          without touching the network.
#   --network <name>       stellar CLI network name.  Default: testnet  Env: NETWORK
#   --allow-same-version   Propose even if the live contract already reports the
#                          workspace version (re-installing the same release).
#   --yes                  Do not ask for confirmation before sending a transaction.
#   -h, --help             Show this help.
#
# Read docs/deployment.md#upgrading-safety-checklist before running this
# against a contract that holds escrow.

set -euo pipefail

CONTRACT_ID="${CONTRACT_ID:-}"
ADMIN_IDENTITY="${ADMIN_IDENTITY:-}"
NETWORK="${NETWORK:-testnet}"
MODE="propose"
ALLOW_SAME_VERSION=0
ASSUME_YES=0
DRY_RUN=0

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# Sourced at runtime; standalone shellcheck without -x does not follow external files.
# shellcheck source=scripts/lib/common.sh disable=SC1091
. "$REPO_ROOT/scripts/lib/common.sh"

usage() { kl_usage_from_header "${BASH_SOURCE[0]}"; }
step()  { kl_step "$@"; }
info()  { kl_info "$@"; }
die()   { kl_die "$@"; }
need_value() { kl_need_value "$@"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --contract-id) need_value "$@"; CONTRACT_ID="$2"; shift ;;
    --contract-id=*) CONTRACT_ID="${1#*=}" ;;
    --admin) need_value "$@"; ADMIN_IDENTITY="$2"; shift ;;
    --admin=*) ADMIN_IDENTITY="${1#*=}" ;;
    --network) need_value "$@"; NETWORK="$2"; shift ;;
    --network=*) NETWORK="${1#*=}" ;;
    --execute) MODE="execute" ;;
    --cancel) MODE="cancel" ;;
    --dry-run) DRY_RUN=1 ;;
    --allow-same-version) ALLOW_SAME_VERSION=1 ;;
    --yes|-y) ASSUME_YES=1 ;;
    -h|--help) usage; exit 0 ;;
    *) kl_unknown_arg "$1" usage ;;
  esac
  shift
done

kl_init_dry_run
plan() { kl_plan "$@"; }

# ---------------------------------------------------------------------------
# Validate inputs before touching the network
# ---------------------------------------------------------------------------

[ -n "$CONTRACT_ID" ] || die "--contract-id <C...> is required (no default: name the contract you mean to upgrade)"
[ -n "$ADMIN_IDENTITY" ] || die "--admin <identity> is required (no default: name the admin key that signs the upgrade)"
printf '%s' "$CONTRACT_ID" | grep -Eq '^C[A-Z2-7]{55}$' \
  || die "--contract-id must be a 56-character contract id starting with C, got: $CONTRACT_ID"

if [ "$ASSUME_YES" != "1" ] && [ ! -t 0 ] && [ "$DRY_RUN" != "1" ]; then
  die "stdin is not a terminal, so the action cannot be confirmed interactively; pass --yes"
fi

if [ "$MODE" = "propose" ]; then
  command -v cargo >/dev/null 2>&1 || die "cargo not found. Install Rust: https://rustup.rs"
fi
command -v stellar >/dev/null 2>&1 || die "stellar CLI not found. See https://developers.stellar.org/docs/tools/cli/stellar-cli"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"
REGISTRY_WASM="$REPO_ROOT/target/wasm32v1-none/release/keylease_registry.wasm"

# The registry inherits `version.workspace = true`, and contractmeta!/version()
# embed CARGO_PKG_VERSION, so this is the value version() must return after.
WORKSPACE_VERSION="$(awk '
  /^\[/ { in_pkg = ($0 == "[workspace.package]"); next }
  in_pkg && $1 == "version" { gsub(/[" ]/, "", $0); sub(/^version=/, "", $0); print; exit }
' Cargo.toml)"
[ -n "$WORKSPACE_VERSION" ] || die "could not read [workspace.package] version from Cargo.toml"

ADMIN_ADDRESS="$(stellar keys address "$ADMIN_IDENTITY" 2>/dev/null)" \
  || die "identity '$ADMIN_IDENTITY' not found in the stellar CLI. List identities with: stellar keys ls"

# Strip the JSON quotes the CLI puts around a returned String.
unquote() { tail -n1 | tr -d '"[:space:]'; }

invoke_read() {
  stellar contract invoke \
    --id "$CONTRACT_ID" \
    --source-account "$ADMIN_IDENTITY" \
    --network "$NETWORK" \
    -- "$@"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

# Extract a numeric field from the CLI's rendered struct output, whether
# it is JSON-like (`"execute_after": "123"`) or tuple-like (`execute_after: 123`).
field_u64() {
  printf '%s\n' "$2" | tr ',' '\n' \
    | grep -Eo "$1[^0-9]*[0-9]+" | grep -Eo '[0-9]+$' | head -n1 || true
}

# Read the pending upgrade and fail unless the contract actually has one.
read_pending_upgrade() {
  local pending
  pending="$(invoke_read get_pending_upgrade)" \
    || die "could not read get_pending_upgrade from $CONTRACT_ID on $NETWORK"
  if [ -z "$pending" ] || printf '%s' "$pending" | grep -Eqi '^(null|none|void)$' \
    || ! printf '%s' "$pending" | grep -q 'new_wasm_hash'; then
    die "no pending upgrade on $CONTRACT_ID ($NETWORK). Propose one first without --execute/--cancel."
  fi
  printf '%s\n' "$pending"
}

# ---------------------------------------------------------------------------
# Dry run: validate inputs, then print the planned commands and stop
# ---------------------------------------------------------------------------

if [ "$DRY_RUN" = "1" ]; then
  info "dry run: no network or state-changing calls will be made"
  info "network           : $NETWORK"
  info "mode              : $MODE"
  info "contract id       : $CONTRACT_ID"
  info "admin identity    : $ADMIN_IDENTITY"
  info "admin address     : $ADMIN_ADDRESS"
  info "workspace version : $WORKSPACE_VERSION"

  case "$MODE" in
    propose)
      step "Building Soroban Wasm (wasm32v1-none, release)"
      plan cargo build --target wasm32v1-none --release --package keylease-registry
      step "Uploading registry Wasm"
      plan stellar contract upload \
        --wasm "$REGISTRY_WASM" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK"
      step "Proposing upgrade on $CONTRACT_ID (admin = $ADMIN_ADDRESS)"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        --send=yes \
        -- propose_upgrade --admin "$ADMIN_ADDRESS" --new_wasm_hash "<wasm-hash>"
      step "Reading the pending upgrade"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        -- get_pending_upgrade
      ;;
    execute)
      step "Reading the pending upgrade"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        -- get_pending_upgrade
      step "Executing pending upgrade on $CONTRACT_ID (admin = $ADMIN_ADDRESS)"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        --send=yes \
        -- execute_upgrade --admin "$ADMIN_ADDRESS"
      step "Migrating storage schema"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        --send=yes \
        -- migrate --admin "$ADMIN_ADDRESS"
      step "Verifying on-chain version"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        -- version
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        -- schema_version
      ;;
    cancel)
      step "Reading the pending upgrade"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        -- get_pending_upgrade
      step "Cancelling pending upgrade on $CONTRACT_ID"
      plan stellar contract invoke \
        --id "$CONTRACT_ID" \
        --source-account "$ADMIN_IDENTITY" \
        --network "$NETWORK" \
        --send=yes \
        -- cancel_upgrade --admin "$ADMIN_ADDRESS"
      ;;
  esac

  exit 0
fi

info "network           : $NETWORK"
info "mode              : $MODE"
info "contract id       : $CONTRACT_ID"
info "admin identity    : $ADMIN_IDENTITY"
info "admin address     : $ADMIN_ADDRESS"
info "workspace version : $WORKSPACE_VERSION"

# ---------------------------------------------------------------------------
# 0. Record what is live now
# ---------------------------------------------------------------------------

step "Reading the live contract"
LIVE_ADMIN="$(invoke_read get_admin | unquote)" \
  || die "could not read get_admin from $CONTRACT_ID on $NETWORK (wrong id or network?)"
[ "$LIVE_ADMIN" = "$ADMIN_ADDRESS" ] \
  || die "identity '$ADMIN_IDENTITY' ($ADMIN_ADDRESS) is not the registry admin ($LIVE_ADMIN)"
BEFORE_VERSION="$(invoke_read version | unquote)" \
  || die "could not read version() from $CONTRACT_ID"
info "live version      : $BEFORE_VERSION"
info "live admin        : $LIVE_ADMIN"

# Best effort: the ledger before the upgrade is the --start-ledger for the event replay.
START_LEDGER="$(stellar ledger latest --network "$NETWORK" --output json 2>/dev/null \
  | grep -Eo '"sequence"[[:space:]]*:[[:space:]]*[0-9]+' | grep -Eo '[0-9]+$' || true)"
START_LEDGER="${START_LEDGER:-<ledger>}"

# ---------------------------------------------------------------------------
# Propose: build, upload, queue behind the 24h delay, then stop
# ---------------------------------------------------------------------------

if [ "$MODE" = "propose" ]; then
  if [ "$BEFORE_VERSION" = "$WORKSPACE_VERSION" ] && [ "$ALLOW_SAME_VERSION" != "1" ]; then
    die "the live contract already reports $WORKSPACE_VERSION.
       Bump [workspace.package] version in Cargo.toml so version() proves the new
       code is live, or pass --allow-same-version to re-install this release."
  fi

  step "Building Soroban Wasm (wasm32v1-none, release)"
  rustup target list --installed 2>/dev/null | grep -qx 'wasm32v1-none' \
    || rustup target add wasm32v1-none
  cargo build --target wasm32v1-none --release --package keylease-registry
  [ -f "$REGISTRY_WASM" ] || die "expected Wasm not found: $REGISTRY_WASM"
  LOCAL_HASH="$(sha256_of "$REGISTRY_WASM")"
  info "wasm              : $REGISTRY_WASM"
  info "sha256            : $LOCAL_HASH"

  step "Uploading registry Wasm"
  WASM_HASH="$(stellar contract upload \
    --wasm "$REGISTRY_WASM" \
    --source-account "$ADMIN_IDENTITY" \
    --network "$NETWORK" | tail -n1 | tr -d '[:space:]' | tr 'A-F' 'a-f')"
  printf '%s' "$WASM_HASH" | grep -Eq '^[0-9a-f]{64}$' \
    || die "unexpected upload output, expected a 64-char Wasm hash: $WASM_HASH"
  [ "$WASM_HASH" = "$LOCAL_HASH" ] \
    || die "uploaded hash $WASM_HASH does not match the local build $LOCAL_HASH"
  info "wasm hash         : $WASM_HASH"

  if [ "$ASSUME_YES" != "1" ]; then
    printf '\n    Propose %s (%s -> %s) on %s? [y/N] ' \
      "$WASM_HASH" "$BEFORE_VERSION" "$WORKSPACE_VERSION" "$CONTRACT_ID"
    read -r reply || reply=""
    case "$reply" in y|Y|yes|YES) ;; *) die "aborted before the proposal transaction; nothing was queued" ;; esac
  fi

  step "Proposing upgrade on $CONTRACT_ID (admin = $ADMIN_ADDRESS)"
  stellar contract invoke \
    --id "$CONTRACT_ID" \
    --source-account "$ADMIN_IDENTITY" \
    --network "$NETWORK" \
    --send=yes \
    -- propose_upgrade --admin "$ADMIN_ADDRESS" --new_wasm_hash "$WASM_HASH"

  step "Reading the pending upgrade"
  PENDING_UPGRADE="$(invoke_read get_pending_upgrade)" \
    || die "propose_upgrade was sent but get_pending_upgrade could not be read back"
  EXECUTE_AFTER="$(field_u64 'execute_after' "$PENDING_UPGRADE")"
  info "pending upgrade   : $PENDING_UPGRADE"
  info "execute_after     : ${EXECUTE_AFTER:-<see pending upgrade output above>}"

  cat <<EOF

============================================================================
 KeyLeaseRegistry upgrade proposed on $NETWORK
============================================================================
 KEYLEASE_CONTRACT_ID=$CONTRACT_ID
 KEYLEASE_NETWORK=$NETWORK
 wasm hash            = $WASM_HASH
 execute_after        = ${EXECUTE_AFTER:-<see pending upgrade output above>}
============================================================================
 The Wasm is NOT installed yet. Wait at least 24 hours (86400 seconds, the
 contract's UPGRADE_DELAY_SECS) until the ledger timestamp reaches
 execute_after. Consumers can watch upgrade_proposed / get_pending_upgrade and
 settle or revoke in-flight leases during that window.
 Next steps
   - Execute after the delay (runs execute_upgrade, then migrate):
       ./scripts/upgrade.sh --contract-id $CONTRACT_ID --admin $ADMIN_IDENTITY \\
         --network $NETWORK --execute
   - Or cancel the pending proposal:
       ./scripts/upgrade.sh --contract-id $CONTRACT_ID --admin $ADMIN_IDENTITY \\
         --network $NETWORK --cancel
   - Watch the proposal event (upgrade_proposed):
       stellar events --id $CONTRACT_ID --network $NETWORK \\
         --start-ledger $START_LEDGER
============================================================================
EOF
  exit 0
fi

# ---------------------------------------------------------------------------
# Execute or cancel an existing proposal
# ---------------------------------------------------------------------------

step "Reading the pending upgrade"
PENDING_UPGRADE="$(read_pending_upgrade)"
EXECUTE_AFTER="$(field_u64 'execute_after' "$PENDING_UPGRADE")"
PENDING_HASH="$(printf '%s\n' "$PENDING_UPGRADE" | grep -Eo '[0-9a-fA-F]{64}' | head -n1 || true)"
info "pending upgrade   : $PENDING_UPGRADE"
info "pending wasm hash : ${PENDING_HASH:-<see pending upgrade output above>}"
info "execute_after     : ${EXECUTE_AFTER:-<see pending upgrade output above>}"

if [ "$MODE" = "cancel" ]; then
  if [ "$ASSUME_YES" != "1" ]; then
    printf '\n    Cancel the pending upgrade on %s? [y/N] ' "$CONTRACT_ID"
    read -r reply || reply=""
    case "$reply" in y|Y|yes|YES) ;; *) die "aborted before the cancel transaction; the proposal is still pending" ;; esac
  fi

  step "Cancelling pending upgrade on $CONTRACT_ID"
  stellar contract invoke \
    --id "$CONTRACT_ID" \
    --source-account "$ADMIN_IDENTITY" \
    --network "$NETWORK" \
    --send=yes \
    -- cancel_upgrade --admin "$ADMIN_ADDRESS"

  cat <<EOF

============================================================================
 KeyLeaseRegistry upgrade cancelled on $NETWORK
============================================================================
 KEYLEASE_CONTRACT_ID=$CONTRACT_ID
 KEYLEASE_NETWORK=$NETWORK
 pending wasm hash    = ${PENDING_HASH:-<see pending upgrade output above>}
 live version         = $BEFORE_VERSION
============================================================================
 The pending proposal is removed. The running Wasm was not changed.
============================================================================
EOF
  exit 0
fi

# Execute mode: the contract enforces the 24h delay itself; executing early
# returns UpgradeDelayNotElapsed and leaves the proposal pending.
if [ "$ASSUME_YES" != "1" ]; then
  printf '\n    Execute pending upgrade %s on %s? [y/N] ' \
    "${PENDING_HASH:-<pending hash>}" "$CONTRACT_ID"
  read -r reply || reply=""
  case "$reply" in y|Y|yes|YES) ;; *) die "aborted before the execute transaction; the proposal is still pending" ;; esac
fi

step "Executing pending upgrade on $CONTRACT_ID (admin = $ADMIN_ADDRESS)"
stellar contract invoke \
  --id "$CONTRACT_ID" \
  --source-account "$ADMIN_IDENTITY" \
  --network "$NETWORK" \
  --send=yes \
  -- execute_upgrade --admin "$ADMIN_ADDRESS" \
  || die "execute_upgrade failed: the 24h delay may not have elapsed yet (execute_after ${EXECUTE_AFTER:-unknown}), or the proposal is no longer valid"

# State-changing calls stay stopped until the stored data matches the new
# Wasm's storage schema. `migrate` is a silent no-op when nothing changed and
# fails with SchemaVersionUnsupported after a downgrade, in which case the
# previous Wasm must be reinstalled instead.
step "Migrating storage schema"
stellar contract invoke \
  --id "$CONTRACT_ID" \
  --source-account "$ADMIN_IDENTITY" \
  --network "$NETWORK" \
  --send=yes \
  -- migrate --admin "$ADMIN_ADDRESS" \
  || die "migrate failed: the installed Wasm cannot read this registry's storage schema; propose the previous Wasm hash"

# ---------------------------------------------------------------------------
# Verify version() and schema_version()
# ---------------------------------------------------------------------------

step "Verifying on-chain version"
AFTER_VERSION="$(invoke_read version | unquote)" \
  || die "upgrade was executed but version() could not be read back; check the contract manually"
AFTER_SCHEMA="$(invoke_read schema_version | unquote)" \
  || die "upgrade was executed but schema_version() could not be read back; check the contract manually"
info "version() before  : $BEFORE_VERSION"
info "version() after   : $AFTER_VERSION"
info "workspace version : $WORKSPACE_VERSION"
info "schema_version()  : $AFTER_SCHEMA"

STATUS="OK"
if [ "$AFTER_VERSION" != "$WORKSPACE_VERSION" ]; then
  STATUS="MISMATCH"
fi

cat <<EOF

============================================================================
 KeyLeaseRegistry upgrade on $NETWORK: $STATUS
============================================================================
 KEYLEASE_CONTRACT_ID=$CONTRACT_ID
 KEYLEASE_NETWORK=$NETWORK
 wasm hash            = ${PENDING_HASH:-${WASM_HASH:-unknown}}
 execute_after        = ${EXECUTE_AFTER:-unknown}
 version() before     = $BEFORE_VERSION
 version() after      = $AFTER_VERSION
 workspace version    = $WORKSPACE_VERSION
 schema_version()     = $AFTER_SCHEMA
============================================================================
 Upgrade event
   Expect exactly one contract_upgraded with new_wasm_hash = ${PENDING_HASH:-${WASM_HASH:-unknown}}:
     stellar events --id $CONTRACT_ID --network $NETWORK \\
       --start-ledger $START_LEDGER \\
       --topic "AAAADwAAABFjb250cmFjdF91cGdyYWRlZAAAAA=="
 Next steps (docs/deployment.md#upgrading-safety-checklist)
   - Re-read a pre-upgrade lease and service and diff against your notes.
   - Record version, wasm hash and upgrade ledger in docs/deployments.md.
   - Explorer: https://stellar.expert/explorer/$NETWORK/contract/$CONTRACT_ID
============================================================================
EOF

[ "$STATUS" = "OK" ] || die "version() reports '$AFTER_VERSION', expected '$WORKSPACE_VERSION'.
       The Wasm (${PENDING_HASH:-${WASM_HASH:-unknown}}) is installed but does not report the workspace version."
