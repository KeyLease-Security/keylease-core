#!/usr/bin/env bash
#
# check-contract-reference.sh — verify docs/contract-reference.md covers every
# exported function in contracts/registry/abi_snapshot.json (and has no stale
# entries for removed functions).
#
# Usage
#   ./scripts/check-contract-reference.sh [--abi <path>] [--doc <path>]
#
# Options
#   --abi <path>   ABI snapshot JSON file. Default: contracts/registry/abi_snapshot.json
#   --doc <path>   Contract reference Markdown. Default: docs/contract-reference.md
#   -h, --help     Show this help.
#
# Requires: jq, awk, comm, sort. Runs in CI in the "Contract Reference" job.

set -euo pipefail

ABI_FILE="contracts/registry/abi_snapshot.json"
DOC_FILE="docs/contract-reference.md"

usage() { sed -n '2,15p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need_value() { if [ $# -lt 2 ] || [ -z "${2:-}" ]; then die "$1 requires a value"; fi; }

while [ $# -gt 0 ]; do
  case "$1" in
    --abi) need_value "$@"; ABI_FILE="$2"; shift ;;
    --abi=*) ABI_FILE="${1#*=}" ;;
    --doc) need_value "$@"; DOC_FILE="$2"; shift ;;
    --doc=*) DOC_FILE="${1#*=}" ;;
    -h|--help) usage; exit 0 ;;
    *) printf 'error: unknown argument: %s\n\n' "$1" >&2; usage >&2; exit 2 ;;
  esac
  shift
done

command -v jq >/dev/null 2>&1 || die "jq is required"
[ -f "$ABI_FILE" ] || die "ABI snapshot not found: $ABI_FILE"
[ -f "$DOC_FILE" ] || die "contract reference not found: $DOC_FILE"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

abi_list="$tmp_dir/abi_fns.txt"
doc_list="$tmp_dir/doc_fns.txt"

jq -er '.[] | select(has("function_v0")) | .function_v0.name' "$ABI_FILE" \
  | sort -u >"$abi_list" || die "no function_v0 entries found in $ABI_FILE"

if [ ! -s "$abi_list" ]; then
  die "no function_v0 entries found in $ABI_FILE"
fi

awk '
  BEGIN { in_views = 0 }
  /^## Read-only views[[:space:]]*$/ { in_views = 1; next }
  /^## / { in_views = 0 }
  /^### `[a-z][a-z0-9_]*`[[:space:]]*$/ {
    line = $0
    sub(/^### `/, "", line)
    sub(/`[[:space:]]*$/, "", line)
    print line
    next
  }
  in_views && /^\|[[:space:]]*`[a-z][a-z0-9_]*`[[:space:]]*\|/ {
    line = $0
    sub(/^\|[[:space:]]*`/, "", line)
    sub(/`[[:space:]]*\|.*$/, "", line)
    print line
  }
' "$DOC_FILE" | sort -u >"$doc_list"

missing="$(comm -23 "$abi_list" "$doc_list")"
stale="$(comm -13 "$abi_list" "$doc_list")"

failed=0
if [ -n "$missing" ]; then
  printf 'Undocumented ABI functions (in %s, missing from %s):\n' "$ABI_FILE" "$DOC_FILE" >&2
  printf '%s\n' "$missing" | sed 's/^/  - /' >&2
  failed=1
fi

if [ -n "$stale" ]; then
  printf 'Stale or removed functions (in %s, missing from %s):\n' "$DOC_FILE" "$ABI_FILE" >&2
  printf '%s\n' "$stale" | sed 's/^/  - /' >&2
  failed=1
fi

if [ "$failed" -ne 0 ]; then
  exit 1
fi

count="$(wc -l <"$abi_list" | tr -d '[:space:]')"
printf 'ok: %s covers all %s exported ABI functions\n' "$DOC_FILE" "$count"
