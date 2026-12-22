#!/usr/bin/env bash
#
# check-links.sh — verify relative links and heading anchors across Markdown files.
#
# Checks tracked Markdown files (README, CONTRIBUTING, CHANGELOG, release notes,
# docs/, etc.) for broken relative file/directory targets and broken #anchors.
# External HTTP/HTTPS URLs are skipped by default so offline and CI runs stay
# deterministic; pass --check-external to verify them with curl.
#
# Usage
#   ./scripts/check-links.sh [--skip-external | --check-external] [--root <dir>] [files...]
#
# Options
#   --skip-external   Skip external HTTP/HTTPS URL checks (default).
#   --check-external  Verify external HTTP/HTTPS URLs using curl.
#   --root <dir>      Root directory for resolving root-relative links and
#                     discovering Markdown files when none are passed.
#   -h, --help        Show this help.
#
# Requires: python3 (and curl when --check-external is passed).

set -euo pipefail

CHECK_EXTERNAL=0
ROOT_DIR=""
FILES=()

usage() { sed -n '2,20p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }
need_value() { if [ $# -lt 2 ] || [ -z "${2:-}" ]; then die "$1 requires a value"; fi; }

while [ $# -gt 0 ]; do
  case "$1" in
    --skip-external) CHECK_EXTERNAL=0 ;;
    --check-external) CHECK_EXTERNAL=1 ;;
    --root) need_value "$@"; ROOT_DIR="$2"; shift ;;
    --root=*) ROOT_DIR="${1#*=}" ;;
    -h|--help) usage; exit 0 ;;
    --) shift; while [ $# -gt 0 ]; do FILES+=("$1"); shift; done; break ;;
    -*) printf 'error: unknown argument: %s\n\n' "$1" >&2; usage >&2; exit 2 ;;
    *) FILES+=("$1") ;;
  esac
  shift
done

command -v python3 >/dev/null 2>&1 || die "python3 is required"
if [ "$CHECK_EXTERNAL" = "1" ]; then
  command -v curl >/dev/null 2>&1 || die "curl is required when --check-external is set"
fi

if [ -z "$ROOT_DIR" ]; then
  ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
else
  [ -d "$ROOT_DIR" ] || die "root directory not found: $ROOT_DIR"
  ROOT_DIR="$(cd "$ROOT_DIR" && pwd)"
fi

cd "$ROOT_DIR"

if [ "${#FILES[@]}" -eq 0 ]; then
  if git -C "$ROOT_DIR" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    while IFS= read -r -d '' file; do
      FILES+=("$file")
    done < <(git -C "$ROOT_DIR" ls-files -z '*.md')
  else
    while IFS= read -r -d '' file; do
      FILES+=("${file#./}")
    done < <(find . \( -name .git -o -name target -o -name site -o -name node_modules \) -prune -o -type f -name '*.md' -print0)
  fi
fi

[ "${#FILES[@]}" -gt 0 ] || die "no Markdown files found under $ROOT_DIR"

python3 -I - "$ROOT_DIR" "$CHECK_EXTERNAL" "${FILES[@]}" <<'PY'
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote

root_dir = Path(sys.argv[1]).resolve()
check_external = sys.argv[2] == "1"
input_files = sys.argv[3:]

FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})")
HEADING_RE = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
ATTR_ID_RE = re.compile(r"\{#([A-Za-z0-9_-]+)\}\s*$")
HTML_ID_RE = re.compile(r"""<a\s+[^>]*(?:id|name)=["']([^"']+)["']""")
INLINE_LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
AUTOLINK_RE = re.compile(r"<(https?://[^>]+)>")
REF_DEF_RE = re.compile(r"^\s*\[([^\]]+)\]:\s*(\S+)")
INLINE_CODE_RE = re.compile(r"(`+)(.+?)\1")


def strip_inline_code(line: str) -> str:
    return INLINE_CODE_RE.sub("", line)


def strip_html_comments_preserving_lines(text: str) -> str:
    def repl(match: re.Match[str]) -> str:
        return "\n" * match.group(0).count("\n")

    return re.sub(r"<!--.*?-->", repl, text, flags=re.DOTALL)


def slugify_github(heading: str) -> str:
    # Strip trailing {#custom-id} if present before computing heading text.
    text = ATTR_ID_RE.sub("", heading)
    text = re.sub(r"!\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\[([^\]]+)\]\([^)]*\)", r"\1", text)
    text = text.replace("`", "")
    text = re.sub(r"<[^>]+>", "", text)
    text = text.strip().lower()
    out = []
    for ch in text:
        if ch.isalnum() or ch in ("_", "-", " "):
            out.append("-" if ch == " " else ch)
    return "".join(out)


anchors_cache: dict[Path, set[str]] = {}


def get_anchors(md_path: Path) -> set[str]:
    if md_path in anchors_cache:
        return anchors_cache[md_path]

    slugs: set[str] = set()
    counts: dict[str, int] = {}
    text = strip_html_comments_preserving_lines(md_path.read_text(encoding="utf-8"))
    fence_char = ""
    fence_len = 0

    for line in text.splitlines():
        fm = FENCE_RE.match(line)
        if fm:
            marker = fm.group(1)
            if not fence_char:
                fence_char = marker[0]
                fence_len = len(marker)
                continue
            elif marker[0] == fence_char and len(marker) >= fence_len:
                fence_char = ""
                fence_len = 0
                continue
        if fence_char:
            continue

        for html_match in HTML_ID_RE.finditer(line):
            slugs.add(html_match.group(1).lower())

        hm = HEADING_RE.match(line)
        if hm:
            raw_heading = hm.group(2)
            custom = ATTR_ID_RE.search(raw_heading)
            if custom:
                slugs.add(custom.group(1).lower())
            base = slugify_github(raw_heading)
            if base:
                n = counts.get(base, 0)
                counts[base] = n + 1
                slug = base if n == 0 else f"{base}-{n}"
                slugs.add(slug)
                collapsed = re.sub(r"-+", "-", base).strip("-")
                if collapsed and collapsed != base:
                    collapsed_slug = collapsed if n == 0 else f"{collapsed}-{n}"
                    slugs.add(collapsed_slug)

    anchors_cache[md_path] = slugs
    return slugs


def parse_target(raw: str) -> str:
    s = raw.strip()
    if s.startswith("<") and ">" in s:
        return s[1 : s.index(">")].strip()
    if not s:
        return ""
    return s.split()[0]


def check_url(url: str) -> tuple[bool, str]:
    res = subprocess.run(
        ["curl", "-sSfIL", "--max-time", "15", "-o", os.devnull, url],
        capture_output=True,
        text=True,
    )
    if res.returncode == 0:
        return True, ""
    # Some servers reject HEAD (405/403); retry with a ranged GET.
    res_get = subprocess.run(
        ["curl", "-sSfL", "--max-time", "15", "-r", "0-0", "-o", os.devnull, url],
        capture_output=True,
        text=True,
    )
    if res_get.returncode == 0:
        return True, ""
    err = (res_get.stderr or res.stderr).strip().splitlines()
    return False, (err[-1] if err else f"curl exited with {res_get.returncode}")


errors: list[str] = []
external_refs: dict[str, list[tuple[str, int]]] = {}
checked_files = 0
checked_links = 0

for raw_file in input_files:
    file_path = (root_dir / raw_file).resolve() if not Path(raw_file).is_absolute() else Path(raw_file).resolve()
    try:
        rel_display = file_path.relative_to(root_dir).as_posix()
    except ValueError:
        rel_display = raw_file

    if not file_path.is_file():
        errors.append(f"{rel_display}:1: Markdown file does not exist")
        continue

    checked_files += 1
    raw_text = file_path.read_text(encoding="utf-8")
    text = strip_html_comments_preserving_lines(raw_text)
    fence_char = ""
    fence_len = 0

    for lineno, line in enumerate(text.splitlines(), 1):
        fm = FENCE_RE.match(line)
        if fm:
            marker = fm.group(1)
            if not fence_char:
                fence_char = marker[0]
                fence_len = len(marker)
                continue
            elif marker[0] == fence_char and len(marker) >= fence_len:
                fence_char = ""
                fence_len = 0
                continue
        if fence_char:
            continue

        cleaned = strip_inline_code(line)
        targets: list[str] = []

        for m in INLINE_LINK_RE.finditer(cleaned):
            t = parse_target(m.group(1))
            if t:
                targets.append(t)

        for m in AUTOLINK_RE.finditer(cleaned):
            targets.append(m.group(1).strip())

        ref_m = REF_DEF_RE.match(cleaned)
        if ref_m:
            t = parse_target(ref_m.group(2))
            if t:
                targets.append(t)

        for target in targets:
            checked_links += 1
            if target.startswith(("http://", "https://")):
                external_refs.setdefault(target, []).append((rel_display, lineno))
                continue
            if target.startswith(("mailto:", "tel:", "javascript:", "data:")):
                continue

            if "#" in target:
                path_part, anchor = target.split("#", 1)
            else:
                path_part, anchor = target, None

            path_part = path_part.split("?", 1)[0]
            path_part = unquote(path_part)

            if path_part == "":
                target_path = file_path
            elif path_part.startswith("/"):
                target_path = (root_dir / path_part.lstrip("/")).resolve()
            else:
                target_path = (file_path.parent / path_part).resolve()

            try:
                target_path.relative_to(root_dir)
            except ValueError:
                errors.append(
                    f"{rel_display}:{lineno}: link target escapes repository root: {target}"
                )
                continue

            if not target_path.exists():
                errors.append(
                    f"{rel_display}:{lineno}: broken link target '{target}' (not found)"
                )
                continue

            if anchor is not None and anchor != "":
                anchor_norm = unquote(anchor).lower()
                doc_path = target_path
                if doc_path.is_dir():
                    if (doc_path / "README.md").is_file():
                        doc_path = doc_path / "README.md"
                    elif (doc_path / "index.md").is_file():
                        doc_path = doc_path / "index.md"
                    else:
                        errors.append(
                            f"{rel_display}:{lineno}: broken anchor '#{anchor}' on directory '{target}'"
                        )
                        continue
                if doc_path.suffix.lower() == ".md":
                    anchors = get_anchors(doc_path)
                    if anchor_norm not in anchors:
                        errors.append(
                            f"{rel_display}:{lineno}: broken anchor '#{anchor}' in '{target}'"
                        )

if external_refs:
    if check_external:
        for url, refs in sorted(external_refs.items()):
            ok, reason = check_url(url)
            if not ok:
                for ref_file, ref_line in refs:
                    errors.append(
                        f"{ref_file}:{ref_line}: broken external URL '{url}' ({reason})"
                    )
    else:
        print(
            f"skip: {len(external_refs)} unique external URL(s) skipped (pass --check-external to verify)"
        )

if errors:
    for err in errors:
        print(err, file=sys.stderr)
    print(
        f"FAIL: {len(errors)} broken link(s) across {checked_files} file(s) ({checked_links} link(s) checked)",
        file=sys.stderr,
    )
    sys.exit(1)

print(
    f"ok: {checked_links} link(s) checked across {checked_files} file(s); 0 broken links"
)
PY
