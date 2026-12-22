#!/usr/bin/env bash
#
# sync-contract-reference.sh — check or regenerate ABI-derived tables in docs/contract-reference.md.
#
# Reads contracts/registry/abi_snapshot.json and manages three marked blocks in
# docs/contract-reference.md:
#   <!-- BEGIN ABI_FUNCTIONS --> ... <!-- END ABI_FUNCTIONS -->
#   <!-- BEGIN ABI_EVENTS -->    ... <!-- END ABI_EVENTS -->
#   <!-- BEGIN ABI_ERRORS -->    ... <!-- END ABI_ERRORS -->
#
# Usage
#   ./scripts/sync-contract-reference.sh --check   # verify tables match snapshot (CI mode; default)
#   ./scripts/sync-contract-reference.sh --update  # rewrite marked blocks deterministically
#
# Options
#   --check              Verify marked blocks match abi_snapshot.json (exit 1 on drift)
#   --update, --write    Regenerate marked blocks in place
#   --snapshot <PATH>    Path to abi_snapshot.json (default: contracts/registry/abi_snapshot.json)
#   --doc <PATH>         Path to contract-reference.md (default: docs/contract-reference.md)
#   -h, --help           Show this help message
#
# Exit codes: 0 in sync / updated, 1 drift or verification failure, 2 invalid arguments.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MODE="check"
SNAPSHOT="$REPO_ROOT/contracts/registry/abi_snapshot.json"
DOC="$REPO_ROOT/docs/contract-reference.md"

usage() {
  sed -n '2,23p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --check)
      MODE="check"
      shift
      ;;
    --update|--write)
      MODE="update"
      shift
      ;;
    --snapshot)
      if [ $# -lt 2 ]; then
        echo "error: --snapshot requires a path" >&2
        exit 2
      fi
      SNAPSHOT="$2"
      shift 2
      ;;
    --doc)
      if [ $# -lt 2 ]; then
        echo "error: --doc requires a path" >&2
        exit 2
      fi
      DOC="$2"
      shift 2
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

command -v python3 >/dev/null 2>&1 || { echo "error: python3 is required" >&2; exit 1; }

python3 -I - "$MODE" "$SNAPSHOT" "$DOC" <<'PY'
import difflib
import json
import re
import sys
from pathlib import Path

mode, snapshot_arg, doc_arg = sys.argv[1:4]
snapshot_path = Path(snapshot_arg)
doc_path = Path(doc_arg)

if not snapshot_path.is_file():
    print(f"error: ABI snapshot not found: {snapshot_path}", file=sys.stderr)
    sys.exit(1)
if not doc_path.is_file():
    print(f"error: contract reference not found: {doc_path}", file=sys.stderr)
    sys.exit(1)

entries = json.loads(snapshot_path.read_text(encoding="utf-8"))


def fmt_type(t):
    if isinstance(t, str):
        return {
            "void": "()",
            "address": "Address",
            "string": "String",
            "error": "Error",
        }.get(t, t)
    if "bytes_n" in t:
        return f"BytesN<{t['bytes_n']['n']}>"
    if "option" in t:
        return f"Option<{fmt_type(t['option']['value_type'])}>"
    if "vec" in t:
        return f"Vec<{fmt_type(t['vec']['element_type'])}>"
    if "udt" in t:
        return t["udt"]["name"]
    if "result" in t:
        ok = fmt_type(t["result"]["ok_type"])
        err = fmt_type(t["result"]["error_type"])
        return f"Result<{ok}, {err}>"
    if "tuple" in t:
        inner = ", ".join(fmt_type(x) for x in t["tuple"]["value_types"])
        return f"({inner})"
    raise ValueError(f"Unsupported ABI type shape: {t!r}")


def decode_xdr_escapes(text):
    text = text.replace("\\n", "\n")

    def _decode_hex_run(m):
        raw = bytes.fromhex(m.group(0).replace("\\x", ""))
        return raw.decode("utf-8", errors="replace")

    return re.sub(r"(?:\\x[0-9a-fA-F]{2})+", _decode_hex_run, text)


def summarize_doc(raw_doc):
    normalized = decode_xdr_escapes(raw_doc)
    first_para = normalized.split("\n\n", 1)[0]
    lines = []
    for line in first_para.splitlines():
        stripped = line.strip()
        if stripped and (not lines or lines[-1] != stripped):
            lines.append(stripped)
    text = " ".join(lines)
    # Strip Rust intra-doc link brackets [`Foo`] -> `Foo`
    text = re.sub(r"\[(`[^`]+`)\]", r"\1", text)
    # Extract the first sentence when multiple sentences fit in the first paragraph
    m = re.match(r"^(.*?\.)(?:\s+[A-Z`]|$)", text)
    if m:
        text = m.group(1)
    return text.replace("|", "\\|")


functions = [e["function_v0"] for e in entries if "function_v0" in e]
events = [e["event_v0"] for e in entries if "event_v0" in e]
error_enums = [e["udt_error_enum_v0"] for e in entries if "udt_error_enum_v0" in e]

if not functions or not events or not error_enums:
    print("error: ABI snapshot is missing function_v0, event_v0, or udt_error_enum_v0 entries", file=sys.stderr)
    sys.exit(1)


def render_functions():
    rows = [
        "| Entry point | Signature | Summary |",
        "| --- | --- | --- |",
    ]
    for fn in functions:
        args = ", ".join(f"{p['name']}: {fmt_type(p['type_'])}" for p in fn["inputs"])
        ret = fmt_type(fn["outputs"][0]) if fn["outputs"] else "()"
        sig = f"({args}) -> {ret}"
        summary = summarize_doc(fn.get("doc", ""))
        rows.append(f"| `{fn['name']}` | `{sig}` | {summary} |")
    return "\n".join(rows)


def render_events():
    rows = [
        "| Event | Topics | Payload fields |",
        "| --- | --- | --- |",
    ]
    for ev in events:
        topic_name = ev["prefix_topics"][0]
        topics = [f"`{p['name']}`" for p in ev["params"] if p["location"] == "topic_list"]
        payload = [f"`{p['name']}`" for p in ev["params"] if p["location"] == "data"]
        topics_col = ", ".join(topics) if topics else "—"
        payload_col = ", ".join(payload) if payload else "—"
        rows.append(f"| `{topic_name}` | {topics_col} | {payload_col} |")
    return "\n".join(rows)


def render_errors():
    rows = [
        "| Code | Variant | Meaning |",
        "| --- | --- | --- |",
    ]
    cases = [c for enum in error_enums for c in enum["cases"]]
    for c in cases:
        meaning = summarize_doc(c.get("doc", ""))
        rows.append(f"| {c['value']} | `{c['name']}` | {meaning} |")
    return "\n".join(rows)


blocks = {
    "ABI_FUNCTIONS": render_functions(),
    "ABI_EVENTS": render_events(),
    "ABI_ERRORS": render_errors(),
}

original_text = doc_path.read_text(encoding="utf-8")
updated_text = original_text

for marker, body in blocks.items():
    begin = f"<!-- BEGIN {marker} -->"
    end = f"<!-- END {marker} -->"
    pattern = re.compile(
        rf"({re.escape(begin)}\n)(.*?)({re.escape(end)})",
        re.DOTALL,
    )
    matches = list(pattern.finditer(updated_text))
    if len(matches) != 1:
        print(
            f"error: expected exactly 1 '{begin} ... {end}' block in {doc_path}, found {len(matches)}",
            file=sys.stderr,
        )
        sys.exit(1)
    updated_text = pattern.sub(lambda m: f"{m.group(1)}{body}\n{m.group(3)}", updated_text, count=1)

if mode == "update":
    if updated_text != original_text:
        doc_path.write_text(updated_text, encoding="utf-8")
        print(f"updated: {doc_path} from {snapshot_path}")
    else:
        print(f"ok: {doc_path} already matches {snapshot_path}")
    sys.exit(0)

# Check mode: verify every ABI item appears in its rendered block and no drift exists.
missing = []
for marker in ("ABI_FUNCTIONS", "ABI_EVENTS", "ABI_ERRORS"):
    begin = f"<!-- BEGIN {marker} -->"
    end = f"<!-- END {marker} -->"
    m = re.search(rf"{re.escape(begin)}\n(.*?)\n{re.escape(end)}", original_text, re.DOTALL)
    section_text = m.group(1) if m else ""
    if marker == "ABI_FUNCTIONS":
        for fn in functions:
            if f"| `{fn['name']}` |" not in section_text:
                missing.append(f"function `{fn['name']}`")
    elif marker == "ABI_EVENTS":
        for ev in events:
            topic_name = ev["prefix_topics"][0]
            if f"| `{topic_name}` |" not in section_text:
                missing.append(f"event `{topic_name}`")
    elif marker == "ABI_ERRORS":
        for enum in error_enums:
            for c in enum["cases"]:
                if f"| {c['value']} | `{c['name']}` |" not in section_text:
                    missing.append(f"error {c['value']} (`{c['name']}`)")

if original_text != updated_text or missing:
    print(f"error: {doc_path} is out of sync with {snapshot_path}", file=sys.stderr)
    if missing:
        print("Missing ABI entries:", file=sys.stderr)
        for item in missing:
            print(f"  - {item}", file=sys.stderr)
    diff = difflib.unified_diff(
        original_text.splitlines(keepends=True),
        updated_text.splitlines(keepends=True),
        fromfile=str(doc_path),
        tofile=f"{doc_path} (expected from {snapshot_path.name})",
    )
    sys.stderr.writelines(diff)
    print(
        "\nRun './scripts/sync-contract-reference.sh --update' to refresh the marked tables.",
        file=sys.stderr,
    )
    sys.exit(1)

print(
    f"ok: {doc_path} matches {snapshot_path} "
    f"({len(functions)} functions, {len(events)} events, "
    f"{sum(len(e['cases']) for e in error_enums)} errors)"
)
PY
