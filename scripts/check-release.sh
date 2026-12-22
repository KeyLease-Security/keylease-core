#!/usr/bin/env bash
#
# check-release.sh — local mirror of .github/workflows/release.yml preconditions.
#
# Validates everything a tagged release is gated on before cutting a git tag:
#   1. Tag/version syntax and match against Cargo.toml [workspace.package].version
#      (and the keylease-mock-token version pin in contracts/registry/Cargo.toml).
#   2. Presence of non-empty release notes at docs/releases/vX.Y.Z.md.
#   3. Presence of a ## [X.Y.Z] section in CHANGELOG.md.
#   4. Clean git working tree (unless --allow-dirty is passed).
#   5. Optional (--verify-wasm / --checksums FILE): built Wasm artifacts exist
#      and match expected SHA-256 digests.
#
# Usage
#   ./scripts/check-release.sh <version-or-tag> [OPTIONS]
#   ./scripts/check-release.sh 0.3.0
#   ./scripts/check-release.sh v0.3.0 --verify-wasm
#   ./scripts/check-release.sh v0.3.0 --checksums wasm-sha256.txt
#
# Options
#   --allow-dirty        Skip the clean git working tree check
#   --verify-wasm        Verify built release Wasm artifacts exist and print SHA-256
#   --checksums <FILE>   Verify built Wasm artifacts against a sha256sum file
#   --target-dir <DIR>   Cargo target directory (default: $CARGO_TARGET_DIR or target)
#   --root <DIR>         Repository root (default: parent of scripts/)
#   -h, --help           Show this help message
#
# Exit codes: 0 all checks pass, 1 check failed, 2 invalid arguments.

set -euo pipefail

REPO_ROOT="${KEYLEASE_REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"
ALLOW_DIRTY=0
VERIFY_WASM=0
CHECKSUMS_FILE=""
TARGET_DIR="${CARGO_TARGET_DIR:-}"
VERSION_ARG=""

usage() {
  sed -n '2,29p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
  case "$1" in
    --allow-dirty)
      ALLOW_DIRTY=1
      shift
      ;;
    --verify-wasm)
      VERIFY_WASM=1
      shift
      ;;
    --checksums)
      if [ $# -lt 2 ]; then
        echo "error: --checksums requires a file path" >&2
        exit 2
      fi
      VERIFY_WASM=1
      CHECKSUMS_FILE="$2"
      shift 2
      ;;
    --target-dir)
      if [ $# -lt 2 ]; then
        echo "error: --target-dir requires a directory path" >&2
        exit 2
      fi
      TARGET_DIR="$2"
      shift 2
      ;;
    --root)
      if [ $# -lt 2 ]; then
        echo "error: --root requires a directory path" >&2
        exit 2
      fi
      REPO_ROOT="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    -*)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
    *)
      if [ -n "$VERSION_ARG" ]; then
        echo "error: unexpected extra argument: $1" >&2
        exit 2
      fi
      VERSION_ARG="$1"
      shift
      ;;
  esac
done

if [ -z "$VERSION_ARG" ]; then
  echo "error: missing required <version-or-tag> argument (e.g. 0.3.0 or v0.3.0)" >&2
  usage >&2
  exit 2
fi

if [[ ! "$VERSION_ARG" =~ ^v?([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)$ ]]; then
  echo "error: invalid version or tag '$VERSION_ARG' (expected X.Y.Z or vX.Y.Z)" >&2
  exit 2
fi

VERSION="${BASH_REMATCH[1]}"
TAG="v${VERSION}"

if [ -z "$TARGET_DIR" ]; then
  TARGET_DIR="$REPO_ROOT/target"
fi

if [ ! -d "$REPO_ROOT" ]; then
  echo "error: repository root does not exist: $REPO_ROOT" >&2
  exit 1
fi

cd "$REPO_ROOT"

FAILED=0
ok()   { printf 'ok:   %s\n' "$*"; }
fail() { printf 'FAIL: %s\n' "$*" >&2; FAILED=1; }

sha256_of() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print $1}'
  else
    echo "error: neither sha256sum nor shasum is installed" >&2
    return 1
  fi
}

# 1. Workspace version match
if [ ! -f "$REPO_ROOT/Cargo.toml" ]; then
  fail "missing Cargo.toml at $REPO_ROOT/Cargo.toml"
else
  WORKSPACE_VERSION="$(python3 - "$REPO_ROOT/Cargo.toml" <<'PY' 2>/dev/null || true
import re
import sys

path = sys.argv[1]
try:
    import tomllib  # Python 3.11+
    with open(path, "rb") as f:
        print(tomllib.load(f)["workspace"]["package"]["version"])
except ImportError:
    in_section = False
    with open(path, encoding="utf-8") as f:
        for raw in f:
            line = raw.split("#", 1)[0].strip()
            if line.startswith("[") and line.endswith("]"):
                in_section = line == "[workspace.package]"
                continue
            if in_section:
                m = re.match(r'^version\s*=\s*"([^"]+)"', line)
                if m:
                    print(m.group(1))
                    break
PY
)"
  if [ -z "$WORKSPACE_VERSION" ]; then
    fail "could not read [workspace.package].version from Cargo.toml"
  elif [ "$WORKSPACE_VERSION" != "$VERSION" ]; then
    fail "requested ${TAG} does not match Cargo.toml workspace version ${WORKSPACE_VERSION} (expected v${WORKSPACE_VERSION})"
  else
    ok "Cargo.toml workspace version matches ${TAG} (${WORKSPACE_VERSION})"
  fi
fi

# Check registry dev-dependency version pin when present
REGISTRY_TOML="$REPO_ROOT/contracts/registry/Cargo.toml"
if [ -f "$REGISTRY_TOML" ]; then
  MOCK_PIN="$(python3 - "$REGISTRY_TOML" <<'PY' 2>/dev/null || true
import re
import sys

path = sys.argv[1]
try:
    import tomllib  # Python 3.11+
    with open(path, "rb") as f:
        data = tomllib.load(f)
    dep = data.get("dev-dependencies", {}).get("keylease-mock-token")
    if isinstance(dep, dict) and "version" in dep:
        print(dep["version"])
except ImportError:
    in_section = False
    with open(path, encoding="utf-8") as f:
        for raw in f:
            line = raw.split("#", 1)[0].strip()
            if line.startswith("[") and line.endswith("]"):
                in_section = line == "[dev-dependencies]"
                continue
            if in_section and line.startswith("keylease-mock-token"):
                m = re.search(r'version\s*=\s*"([^"]+)"', line)
                if m:
                    print(m.group(1))
                    break
PY
)"
  if [ -n "$MOCK_PIN" ]; then
    if [ "$MOCK_PIN" != "$VERSION" ]; then
      fail "contracts/registry/Cargo.toml pins keylease-mock-token = \"${MOCK_PIN}\" (expected \"${VERSION}\")"
    else
      ok "contracts/registry/Cargo.toml keylease-mock-token pin matches ${VERSION}"
    fi
  fi
fi

# 2. Release notes file
NOTES_REL="docs/releases/${TAG}.md"
NOTES_PATH="$REPO_ROOT/$NOTES_REL"
if [ ! -f "$NOTES_PATH" ]; then
  fail "missing release notes: ${NOTES_REL}"
elif [ ! -s "$NOTES_PATH" ]; then
  fail "release notes file is empty: ${NOTES_REL}"
else
  ok "release notes present: ${NOTES_REL}"
fi

# 3. CHANGELOG section
CHANGELOG_PATH="$REPO_ROOT/CHANGELOG.md"
if [ ! -f "$CHANGELOG_PATH" ]; then
  fail "missing CHANGELOG.md"
elif ! grep -Fq "## [${VERSION}]" "$CHANGELOG_PATH"; then
  fail "CHANGELOG.md has no section for [${VERSION}] (expected '## [${VERSION}]')"
else
  ok "CHANGELOG.md contains section ## [${VERSION}]"
fi

# 4. Clean working tree
if [ "$ALLOW_DIRTY" -eq 0 ]; then
  if ! command -v git >/dev/null 2>&1; then
    fail "git is required to verify a clean working tree (pass --allow-dirty to skip)"
  elif ! git -C "$REPO_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    fail "$REPO_ROOT is not a git repository (pass --allow-dirty to skip)"
  else
    DIRTY_FILES="$(git -C "$REPO_ROOT" status --porcelain)"
    if [ -n "$DIRTY_FILES" ]; then
      fail "git working tree is not clean; commit or stash changes before tagging (or pass --allow-dirty):"
      printf '%s\n' "$DIRTY_FILES" >&2
    else
      ok "git working tree is clean"
    fi
  fi
else
  ok "skipping clean working tree check (--allow-dirty)"
fi

# 5. Optional Wasm artifact and checksum verification
if [ "$VERIFY_WASM" -eq 1 ]; then
  WASM_DIR="$TARGET_DIR/wasm32v1-none/release"
  if [ ! -d "$WASM_DIR" ]; then
    fail "Wasm release directory not found: $WASM_DIR (run 'cargo build --target wasm32v1-none --release --all' first)"
  else
    shopt -s nullglob
    wasm_files=("$WASM_DIR"/*.wasm)
    shopt -u nullglob
    if [ "${#wasm_files[@]}" -eq 0 ]; then
      fail "no .wasm artifacts found in $WASM_DIR (run 'cargo build --target wasm32v1-none --release --all' first)"
    else
      for wasm in "${wasm_files[@]}"; do
        if [ ! -s "$wasm" ]; then
          fail "Wasm artifact is empty: $wasm"
        else
          digest="$(sha256_of "$wasm")" || { FAILED=1; continue; }
          ok "wasm $(basename "$wasm"): $digest"
        fi
      done
    fi
  fi

  if [ -n "$CHECKSUMS_FILE" ]; then
    if [ ! -f "$CHECKSUMS_FILE" ]; then
      fail "checksums file not found: $CHECKSUMS_FILE"
    else
      line_count=0
      while IFS= read -r line || [ -n "$line" ]; do
        [ -z "$line" ] && continue
        line_count=$((line_count + 1))
        if [[ ! "$line" =~ ^([0-9a-fA-F]{64})[[:space:]]+(\./)?(.+)$ ]]; then
          fail "malformed checksum line in $CHECKSUMS_FILE: $line"
          continue
        fi
        expected_hash="$(printf '%s' "${BASH_REMATCH[1]}" | tr '[:upper:]' '[:lower:]')"
        filename="$(basename "${BASH_REMATCH[3]}")"
        artifact="$WASM_DIR/$filename"
        if [ ! -f "$artifact" ]; then
          fail "checksum entry '$filename' missing from $WASM_DIR"
          continue
        fi
        actual_hash="$(sha256_of "$artifact")" || { FAILED=1; continue; }
        if [ "$actual_hash" != "$expected_hash" ]; then
          fail "checksum mismatch for $filename: expected $expected_hash, got $actual_hash"
        else
          ok "checksum verified for $filename ($actual_hash)"
        fi
      done < "$CHECKSUMS_FILE"
      if [ "$line_count" -eq 0 ]; then
        fail "checksums file is empty: $CHECKSUMS_FILE"
      fi
    fi
  fi
fi

if [ "$FAILED" -ne 0 ]; then
  echo "release check failed for ${TAG}." >&2
  exit 1
fi

echo "release check passed for ${TAG}."
