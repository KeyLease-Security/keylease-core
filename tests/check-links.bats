#!/usr/bin/env bats

load 'test_helper'

setup() {
  SCRIPT="$REPO_ROOT/scripts/check-links.sh"
  chmod +x "$SCRIPT"
  FIXTURE="$BATS_TEST_TMPDIR/docs-repo"
  mkdir -p "$FIXTURE/docs" "$FIXTURE/scripts"
  cat >"$FIXTURE/scripts/hello.sh" <<'EOF'
#!/usr/bin/env bash
echo hi
EOF
  cat >"$FIXTURE/README.md" <<'EOF'
# Project

See [Guide](docs/guide.md#getting-started) and [Script](scripts/hello.sh) and [Local](#usage).
Also ignore `[broken](does-not-exist.md)` in inline code.

```markdown
[ignored-in-fence](also-missing.md#nope)
```

External: [Example](https://example.invalid/docs)

## Usage

Works.
EOF
  cat >"$FIXTURE/docs/guide.md" <<'EOF'
# Guide

Back to [Root](../README.md#usage).

## Getting started

Details here.
EOF
}

@test "--help documents flags including external URL handling" {
  run "$SCRIPT" --help
  [ "$status" -eq 0 ]
  [[ "$output" == *"--skip-external"* ]]
  [[ "$output" == *"--check-external"* ]]
  [[ "$output" == *"--root"* ]]
}

@test "rejects an unknown argument with exit 2" {
  run "$SCRIPT" --nope
  [ "$status" -eq 2 ]
  [[ "$output" == *"unknown argument: --nope"* ]]
}

@test "passes on valid relative links and anchors and skips external URLs deterministically" {
  run "$SCRIPT" --skip-external --root "$FIXTURE"
  [ "$status" -eq 0 ]
  [[ "$output" == *"1 unique external URL(s) skipped"* ]]
  [[ "$output" == *"0 broken links"* ]]
}

@test "fails with file and line info on broken relative file target" {
  cat >>"$FIXTURE/README.md" <<'EOF'

Broken [missing](docs/missing.md)
EOF
  run "$SCRIPT" --skip-external --root "$FIXTURE"
  [ "$status" -eq 1 ]
  [[ "$output" == *"README.md:16: broken link target 'docs/missing.md'"* ]]
}

@test "fails with file and line info on broken heading anchor" {
  cat >>"$FIXTURE/docs/guide.md" <<'EOF'

Broken [anchor](../README.md#no-such-heading)
EOF
  run "$SCRIPT" --skip-external --root "$FIXTURE"
  [ "$status" -eq 1 ]
  [[ "$output" == *"docs/guide.md:9: broken anchor '#no-such-heading' in '../README.md#no-such-heading'"* ]]
}

@test "checks external URLs when --check-external is passed" {
  STUB_BIN="$BATS_TEST_TMPDIR/bin"
  mkdir -p "$STUB_BIN"
  cat >"$STUB_BIN/curl" <<'EOF'
#!/usr/bin/env bash
for arg in "$@"; do
  last="$arg"
done
if [[ "$last" == *"broken.invalid"* ]]; then
  echo "curl: (22) The requested URL returned error: 404" >&2
  exit 22
fi
exit 0
EOF
  chmod +x "$STUB_BIN/curl"

  run env PATH="$STUB_BIN:$PATH" "$SCRIPT" --check-external --root "$FIXTURE"
  [ "$status" -eq 0 ]
  [[ "$output" == *"0 broken links"* ]]

  cat >>"$FIXTURE/README.md" <<'EOF'

Bad [ext](https://broken.invalid/page)
EOF
  run env PATH="$STUB_BIN:$PATH" "$SCRIPT" --check-external --root "$FIXTURE"
  [ "$status" -eq 1 ]
  [[ "$output" == *"README.md:16: broken external URL 'https://broken.invalid/page'"* ]]
}

@test "passes on the actual repository Markdown files offline" {
  run "$SCRIPT" --skip-external
  [ "$status" -eq 0 ]
  [[ "$output" == *"0 broken links"* ]]
}
