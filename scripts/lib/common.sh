# shellcheck shell=bash
#
# common.sh — shared helpers for KeyLease shell scripts.
#
# Provides:
#   - Output helpers:       kl_step, kl_info, kl_warn, kl_die
#   - Argument helpers:     kl_usage_from_header, kl_need_value, kl_unknown_arg
#   - Env loading:          kl_load_env_file
#   - Secret-safe printing: kl_is_secret_key, kl_redact_value, kl_print_kv
#   - Network guard:        kl_guard_mainnet
#   - Dry-run planning:     kl_init_dry_run, kl_format_cmd, kl_plan,
#                           kl_run_send, kl_run_capture
#
# Source from a script under scripts/ or examples/:
#   REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
#   # shellcheck source=scripts/lib/common.sh
#   . "$REPO_ROOT/scripts/lib/common.sh"

# ---------------------------------------------------------------------------
# Output helpers
# ---------------------------------------------------------------------------

# kl_step <message...> — print a section header.
kl_step() {
  printf '\n\033[1;36m==> %s\033[0m\n' "$*"
}

# kl_info <message...> — print an indented informational line.
kl_info() {
  printf '    %s\n' "$*"
}

# kl_warn <message...> — print a highlighted warning line.
kl_warn() {
  printf '\n\033[1;33mwarning:\033[0m %s\n' "$*"
}

# kl_die <message...> — print an error message to stderr and exit 1.
kl_die() {
  printf '\n\033[1;31merror:\033[0m %s\n' "$*" >&2
  exit 1
}

# ---------------------------------------------------------------------------
# Argument helpers
# ---------------------------------------------------------------------------

# kl_usage_from_header <script_path> [stop_regex]
# Print the leading comment block of <script_path> starting at line 2 until
# <stop_regex> matches (default: `^set -`).
kl_usage_from_header() {
  local script_path="$1"
  local stop_regex="${2:-^set -}"
  awk -v stop="$stop_regex" '
    NR > 1 {
      if ($0 ~ stop) exit
      sub(/^# ?/, "")
      print
    }
  ' "$script_path"
}

# kl_need_value <flag> [value]
# Fail with exit 2 if <flag> was passed without a non-empty value.
kl_need_value() {
  if [ "$#" -lt 2 ] || [ -z "${2:-}" ]; then
    printf 'error: %s requires a value\n' "$1" >&2
    exit 2
  fi
}

# kl_unknown_arg <arg> [usage_fn]
# Report an unrecognized CLI flag, optionally print usage to stderr, and exit 2.
kl_unknown_arg() {
  local arg="$1"
  local usage_fn="${2:-}"
  if [ -n "$usage_fn" ]; then
    printf 'error: unknown argument: %s\n\n' "$arg" >&2
    "$usage_fn" >&2
  else
    printf 'error: unknown argument: %s\n' "$arg" >&2
  fi
  exit 2
}

# ---------------------------------------------------------------------------
# Secret-safe printing
# ---------------------------------------------------------------------------

# kl_is_secret_key <key>
# Return 0 when <key> looks like a secret, seed, token, or credential name.
# Public addresses and non-secret flags (e.g. KEYLEASE_TOKEN_ADDRESS,
# KEYLEASE_GENERATE_KEY) return 1.
kl_is_secret_key() {
  local key="$1"
  case "$key" in
    KEYLEASE_TOKEN_ADDRESS|KEYLEASE_GENERATE_KEY|KEYLEASE_NETWORK_PASSPHRASE|KEYLEASE_PUBLIC_*|*_PUBLIC_KEY)
      return 1
      ;;
  esac
  if [[ "$key" =~ (SECRET|SEED|PRIVATE|PASSWORD|MNEMONIC|API_KEY|AUTH_KEY|SIGNING_KEY|WEBHOOK_SECRET|GH_TOKEN|GITHUB_TOKEN) ]] || [[ "$key" =~ _(TOKEN|KEY)$ ]]; then
    return 0
  fi
  return 1
}

# kl_redact_value <key> <value>
# Print [REDACTED] when <key> looks sensitive or <value> looks like a Stellar
# secret seed (S...) or GitHub PAT; otherwise print <value>.
kl_redact_value() {
  local key="$1"
  local value="$2"
  if [ -z "$value" ]; then
    printf ''
    return 0
  fi
  if kl_is_secret_key "$key" || [[ "$value" =~ ^S[A-Z2-7]{55}$ ]] || [[ "$value" =~ ^gh[pousr]_ ]]; then
    printf '[REDACTED]'
  else
    printf '%s' "$value"
  fi
}

# kl_print_kv <key> <value>
# Print an indented KEY=VALUE pair with secret redaction applied.
kl_print_kv() {
  local key="$1"
  local value="$2"
  printf '  %s=%s\n' "$key" "$(kl_redact_value "$key" "$value")"
}

# ---------------------------------------------------------------------------
# Env loading
# ---------------------------------------------------------------------------

# kl_load_env_file <file> [--required] [allowed_key_regex]
# Parse KEY=VALUE lines from <file> without executing shell code:
#   - skips blank lines and `#` comments
#   - supports optional leading `export `
#   - strips matching single or double outer quotes (preserving spaces/`;`)
#   - preserves already-exported environment variables (does not overwrite)
#   - restricts loaded keys to <allowed_key_regex> (default: KeyLease keys;
#     pass `.*` to allow any valid shell identifier)
#   - with `--required`, exits 1 if <file> does not exist; without it, missing
#     files are a no-op
kl_load_env_file() {
  local file="${1:-}"
  local required=0
  local allowed_regex='^(KEYLEASE_.*|SOURCE_ACCOUNT|NETWORK|CONSUMER_IDENTITY|PROVIDER_IDENTITY)$'
  shift || true

  if [ "${1:-}" = "--required" ]; then
    required=1
    shift
  fi
  if [ -n "${1:-}" ]; then
    allowed_regex="$1"
  fi

  if [ ! -f "$file" ]; then
    if [ "$required" -eq 1 ]; then
      kl_die "env file not found: $file"
    fi
    return 0
  fi

  local line key value
  while IFS= read -r line || [ -n "$line" ]; do
    line="${line#"${line%%[![:space:]]*}"}"
    [ -z "$line" ] && continue
    case "$line" in
      \#*) continue ;;
      export[[:space:]]*)
        line="${line#export}"
        line="${line#"${line%%[![:space:]]*}"}"
        ;;
    esac
    case "$line" in
      *=*) ;;
      *) continue ;;
    esac

    key="${line%%=*}"
    value="${line#*=}"
    key="${key%"${key##*[![:space:]]}"}"
    value="${value#"${value%%[![:space:]]*}"}"

    [[ "$key" =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || continue
    [[ "$key" =~ $allowed_regex ]] || continue

    if [[ "$value" =~ ^\".*\"$ ]]; then
      value="${value:1:${#value}-2}"
    elif [[ "$value" =~ ^\'.*\'$ ]]; then
      value="${value:1:${#value}-2}"
    else
      value="${value%"${value##*[![:space:]]}"}"
    fi

    if [ -z "${!key:-}" ]; then
      export "$key=$value"
    fi
  done < "$file"
}

# ---------------------------------------------------------------------------
# Network guard
# ---------------------------------------------------------------------------

# kl_guard_mainnet <network> [allow_mainnet] [var_name] [script_path]
# Refuse mainnet invocations unless <allow_mainnet> equals "1".
kl_guard_mainnet() {
  local network="${1:-}"
  local allow_mainnet="${2:-}"
  local var_name="${3:-NETWORK}"
  local script_path="${4:-$0}"
  if [ "$network" = "mainnet" ] && [ "$allow_mainnet" != "1" ]; then
    kl_die "refusing ${var_name}=mainnet: mainnet deployment is deferred until the contract is audited.
     Set KEYLEASE_ALLOW_MAINNET=1 for this invocation to override, for example:
       KEYLEASE_ALLOW_MAINNET=1 ${var_name}=mainnet ${script_path} --dry-run"
  fi
}

# ---------------------------------------------------------------------------
# Dry-run planning
# ---------------------------------------------------------------------------

# kl_init_dry_run — open fd 3 for dry-run plan output so $(...) captures do
# not swallow `[dry-run]` lines.
kl_init_dry_run() {
  DRY_RUN="${DRY_RUN:-0}"
  exec 3>&1
}

# kl_format_cmd <args...> — shell-quote each argument for display.
kl_format_cmd() {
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

# kl_plan <args...> — print a dry-run command line to fd 3.
kl_plan() {
  printf '    [dry-run] %s\n' "$(kl_format_cmd "$@")" >&3
}

# kl_run_send <args...> — run a command, or print it when DRY_RUN=1.
kl_run_send() {
  if [ "${DRY_RUN:-0}" = "1" ]; then
    kl_plan "$@"
  else
    "$@"
  fi
}

# kl_run_capture <placeholder> <args...> — run a command whose stdout is
# captured, or print it to fd 3 and emit <placeholder> when DRY_RUN=1.
kl_run_capture() {
  local placeholder="$1"
  shift
  if [ "${DRY_RUN:-0}" = "1" ]; then
    kl_plan "$@"
    printf '%s' "$placeholder"
  else
    "$@"
  fi
}
