#!/usr/bin/env bats

load 'test_helper'

setup() {
  setup_stubs
  SCRIPT="$REPO_ROOT/scripts/setup-repo.sh"
  CI_YML="$REPO_ROOT/.github/workflows/ci.yml"
}

# Compare the required status check names in setup-repo.sh against the job
# `name:` values in ci.yml. Fails with a clear diff listing missing or extra
# check names when they drift.
check_protection_sync() {
  local setup_script="$1"
  local ci_workflow="$2"
  python3 - "$setup_script" "$ci_workflow" <<'PY'
import json
import re
import sys
from pathlib import Path

setup_text = Path(sys.argv[1]).read_text(encoding="utf-8")
ci_text = Path(sys.argv[2]).read_text(encoding="utf-8")

match = re.search(r"PROTECTION='(\{.*?\})'", setup_text, re.DOTALL)
if not match:
    sys.stderr.write(f"could not find PROTECTION JSON block in {sys.argv[1]}\n")
    sys.exit(1)

protection = json.loads(match.group(1))
configured = protection["required_status_checks"]["contexts"]

ci_names = []
in_jobs = False
for line in ci_text.splitlines():
    if re.match(r"^jobs:\s*$", line):
        in_jobs = True
        continue
    if in_jobs and re.match(r"^\S", line):
        break
    if in_jobs:
        m = re.match(r"^    name:\s*(.+?)\s*$", line)
        if m:
            val = m.group(1)
            if (val.startswith('"') and val.endswith('"')) or (
                val.startswith("'") and val.endswith("'")
            ):
                val = val[1:-1]
            ci_names.append(val)

configured_set = set(configured)
ci_set = set(ci_names)
missing = sorted(ci_set - configured_set)
extra = sorted(configured_set - ci_set)

if len(configured) != len(configured_set):
    sys.stderr.write("duplicate check names found in setup-repo.sh\n")
    sys.exit(1)
if len(ci_names) != len(ci_set):
    sys.stderr.write("duplicate job names found in ci.yml\n")
    sys.exit(1)

if missing or extra:
    if missing:
        sys.stderr.write(f"missing check name(s) in setup-repo.sh: {', '.join(missing)}\n")
    if extra:
        sys.stderr.write(f"extra check name(s) in setup-repo.sh not in ci.yml: {', '.join(extra)}\n")
    sys.exit(1)
PY
}

@test "fails clearly when the GitHub CLI is missing" {
  run_without_gh "$SCRIPT" --dry-run
  [ "$status" -eq 1 ]
  [[ "$output" == *"gh CLI not found"* ]]
}

@test "dry run prints topics, labels and branch protection without changing anything" {
  run "$SCRIPT" --dry-run
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run] PUT /repos/"* ]]
  [[ "$output" == *"wave-medium"* ]]
  [[ "$output" == *"Shell Tests"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "an unrecognized argument is ignored rather than applied" {
  # setup-repo only reads $1 (--dry-run), so anything else must stay a dry run.
  run "$SCRIPT" --dry-run --unexpected
  [ "$status" -eq 0 ]
  [[ "$output" == *"[dry-run]"* ]]
  [ ! -s "$STUB_LOG" ]
}

@test "branch protection check names match ci.yml job names" {
  run check_protection_sync "$SCRIPT" "$CI_YML"
  [ "$status" -eq 0 ]
}

@test "drift test fails clearly on missing or extra check names" {
  local tmp_setup="$BATS_TEST_TMPDIR/setup-repo.sh"
  local tmp_ci="$BATS_TEST_TMPDIR/ci.yml"

  # Missing check name: drop "Rustdoc" from setup-repo.sh
  grep -v '"Rustdoc",' "$SCRIPT" >"$tmp_setup"
  run check_protection_sync "$tmp_setup" "$CI_YML"
  [ "$status" -ne 0 ]
  [[ "$output" == *"missing check name(s) in setup-repo.sh: Rustdoc"* ]]

  # Extra check name: add a non-existent check to setup-repo.sh
  python3 -c '
from pathlib import Path
import sys
p = Path(sys.argv[1]).read_text()
Path(sys.argv[2]).write_text(p.replace("\"Malware Scan\"", "\"Malware Scan\",\n      \"Stale Check\""))
' "$SCRIPT" "$tmp_setup"
  run check_protection_sync "$tmp_setup" "$CI_YML"
  [ "$status" -ne 0 ]
  [[ "$output" == *"extra check name(s) in setup-repo.sh not in ci.yml: Stale Check"* ]]

  # Renamed job in ci.yml: rename "Format" -> "Rust Format"
  sed 's/^    name: Format$/    name: Rust Format/' "$CI_YML" >"$tmp_ci"
  run check_protection_sync "$SCRIPT" "$tmp_ci"
  [ "$status" -ne 0 ]
  [[ "$output" == *"missing check name(s) in setup-repo.sh: Rust Format"* ]]
  [[ "$output" == *"extra check name(s) in setup-repo.sh not in ci.yml: Format"* ]]
}
