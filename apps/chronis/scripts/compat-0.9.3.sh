#!/usr/bin/env bash
# Cross-version check (ADR-024 Decision, sections 2 and 3): cn 0.9.3 must keep
# listing, readying and showing a store written by this build, and must agree
# with it on status, holder and parent for every record.
#
# Usage:
#   compat-0.9.3.sh [--install-only] [path/to/new/cn]
#
# Environment:
#   CN_COMPAT_CACHE  directory that keeps the 0.9.3 install between runs (CI
#                    caches it). Default: a temp dir removed on exit.
#   CN_OLD           an already-installed 0.9.3 `cn`; skips the install.
#
# The install goes to "$CN_COMPAT_CACHE/chronis-0.9.3" with its own
# CARGO_TARGET_DIR, so ~/.cargo/bin and the crate's target dir are untouched.
# Every long command runs under `timeout 300` (gtimeout on macOS).
set -euo pipefail

OLD_VERSION=0.9.3
CRATE_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)

if command -v gtimeout >/dev/null 2>&1; then
  TIMEOUT=gtimeout
elif command -v timeout >/dev/null 2>&1; then
  TIMEOUT=timeout
else
  echo "error: need timeout or gtimeout on PATH" >&2
  exit 2
fi
bounded() { "$TIMEOUT" -k 15 300 "$@"; }

INSTALL_ONLY=false
NEW_CN=""
for arg in "$@"; do
  case "$arg" in
    --install-only) INSTALL_ONLY=true ;;
    -h | --help)
      sed -n '2,16p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *) NEW_CN="$arg" ;;
  esac
done

SCRATCH=$(mktemp -d "${TMPDIR:-/tmp}/cn-compat.XXXXXX")
cleanup() { rm -rf "$SCRATCH"; }
trap cleanup EXIT

CACHE="${CN_COMPAT_CACHE:-$SCRATCH/cache}"
mkdir -p "$CACHE"
CACHE=$(cd "$CACHE" && pwd)

# --- 1. cn 0.9.3 ------------------------------------------------------------
OLD_CN="${CN_OLD:-$CACHE/chronis-$OLD_VERSION/bin/cn}"
if [ -x "$OLD_CN" ]; then
  echo "== cn $OLD_VERSION: reusing $OLD_CN"
else
  echo "== cn $OLD_VERSION: cargo install into $CACHE/chronis-$OLD_VERSION"
  # --debug: an unoptimised build installs several times faster and the
  # check only folds a handful of events.
  (cd "$CACHE" && CARGO_TARGET_DIR="$CACHE/target" bounded cargo install chronis \
    --version "$OLD_VERSION" --locked --debug --root "$CACHE/chronis-$OLD_VERSION")
  rm -rf "$CACHE/target"
fi
"$OLD_CN" --version
if [ "$INSTALL_ONLY" = true ]; then
  exit 0
fi

# --- 2. this build's cn -----------------------------------------------------
if [ -z "$NEW_CN" ]; then
  echo "== building cn from $CRATE_DIR"
  (cd "$CRATE_DIR" && bounded cargo build --locked --bin cn)
  NEW_CN="${CARGO_TARGET_DIR:-$CRATE_DIR/target}/debug/cn"
fi
NEW_CN=$(cd "$(dirname "$NEW_CN")" && pwd)/$(basename "$NEW_CN")
"$NEW_CN" --version

# --- helpers ----------------------------------------------------------------
FAILED=0
pass() { echo "PASS $*"; }
fail() {
  echo "FAIL $*"
  FAILED=1
}

new() { CN_AGENT_ID=compat-new bounded "$NEW_CN" "$@"; }
old() { CN_AGENT_ID=compat-old bounded "$OLD_CN" "$@"; }

# `task create --toon` prints `created:<type>:<id>:<title>`.
created_id() { sed -n 's/^created:[^:]*:\([^:]*\):.*$/\1/p' | tail -n 1; }

# Read one `key:value` field from `cn show --toon` output (header block only).
show_field() {
  local key="$1"
  sed -n "/^---/q; s/^${key}://p" | head -n 1
}

# status|claimed_by|parent for every id, from the new cn.
new_fields() {
  local id="$1"
  if command -v jq >/dev/null 2>&1; then
    jq -r --arg id "$id" \
      '.[] | select(.id == $id) | [.status, (.claimed_by // ""), (.parent // "")] | join("|")' \
      "$SCRATCH/new-list.json"
  else
    local out
    out=$(new show "$id" --toon)
    printf '%s|%s|%s\n' \
      "$(printf '%s\n' "$out" | show_field status)" \
      "$(printf '%s\n' "$out" | show_field claimed_by)" \
      "$(printf '%s\n' "$out" | show_field parent)"
  fi
}

# Column value for <id> from a TOON table, located by header name.
toon_column() {
  local file="$1" id="$2" column="$3"
  awk -F'|' -v id="$id" -v col="$column" '
    /^\[/ && !hdr {
      line = $0; gsub(/^\[|\].*$/, "", line)
      n = split(line, names, "|")
      for (i = 1; i <= n; i++) { if (names[i] == "id") idc = i; if (names[i] == col) cc = i }
      hdr = 1; next
    }
    hdr && idc && $idc == id { print $cc; exit }
  ' "$file"
}

# Compare old and new readers on one id; $2 labels the check.
compare_id() {
  local id="$1" label="$2"
  local want got show_out
  want=$(new_fields "$id")
  if ! show_out=$(old show "$id" --toon); then
    fail "$label: old show $id exited non-zero"
    return
  fi
  got="$(printf '%s\n' "$show_out" | show_field status)|$(printf '%s\n' "$show_out" | show_field claimed_by)|$(printf '%s\n' "$show_out" | show_field parent)"
  if [ "$want" = "$got" ]; then
    pass "$label: show $id status|claimed_by|parent = $got"
  else
    fail "$label: show $id new=[$want] old=[$got]"
  fi
  local list_row="$SCRATCH/old-list.toon"
  got="$(toon_column "$list_row" "$id" status)|$(toon_column "$list_row" "$id" claimed)|$(toon_column "$list_row" "$id" parent)"
  if [ "$want" = "$got" ]; then
    pass "$label: list $id status|claimed|parent = $got"
  else
    fail "$label: list $id new=[$want] old=[$got]"
  fi
}

# Run every old-cn read over the store and compare each id.
check_store() {
  local label="$1"
  shift
  if new list --all --format json >"$SCRATCH/new-list.json"; then
    pass "$label: new list --all --format json"
  else
    fail "$label: new list --all --format json exited non-zero"
  fi
  if old list --all --toon >"$SCRATCH/old-list.toon"; then
    pass "$label: old list --all --toon"
  else
    fail "$label: old list --all --toon exited non-zero"
  fi
  if old ready --toon >"$SCRATCH/old-ready.toon"; then
    pass "$label: old ready --toon"
  else
    fail "$label: old ready --toon exited non-zero"
  fi
  new ready --toon >"$SCRATCH/new-ready.toon"
  local old_ready new_ready
  old_ready=$(awk -F'|' 'NR > 1 && /^t-/ { print $1 }' "$SCRATCH/old-ready.toon" | sort | tr '\n' ' ')
  new_ready=$(awk -F'|' 'NR > 1 && /^t-/ { print $1 }' "$SCRATCH/new-ready.toon" | sort | tr '\n' ' ')
  if [ -n "$old_ready" ] && [ "$old_ready" = "$new_ready" ]; then
    pass "$label: ready ids agree: $old_ready"
  else
    fail "$label: ready ids new=[$new_ready] old=[$old_ready]"
  fi
  local id
  for id in "$@"; do
    compare_id "$id" "$label"
  done
}

# --- 3. a store written by this build ---------------------------------------
WS="$SCRATCH/ws"
mkdir -p "$WS/docs/adr" "$WS/docs/reports"
echo "# adr" >"$WS/docs/adr/001-compat.md"
echo "# report" >"$WS/docs/reports/compat.md"
cd "$WS"
git init -q
new init --toon >/dev/null

GOAL=$(new task create "compat goal" --level goal --toon | created_id)
BET=$(new task create "compat bet" --level bet --confidence rock --parent "$GOAL" --toon | created_id)
EPIC=$(new task create "compat epic" -t epic --parent "$BET" --toon | created_id)
TASK=$(new task create "compat task" --parent "$EPIC" --toon | created_id)
OTHER=$(new task create "compat other" --parent "$EPIC" --blocked-by "$TASK" --toon | created_id)
for v in GOAL BET EPIC TASK OTHER; do
  if [ -z "${!v}" ]; then
    echo "error: could not create $v" >&2
    exit 1
  fi
done
echo "== ids goal=$GOAL bet=$BET epic=$EPIC task=$TASK other=$OTHER"

new link add "$BET" docs/adr/001-compat.md --toon >/dev/null
new link add "$BET" docs/reports/compat.md --toon >/dev/null
new link add "$EPIC" https://example.com/compat --toon >/dev/null
new claim "$TASK" --lease 600 --toon >/dev/null
new renew "$TASK" --toon >/dev/null
new task edit "$EPIC" --confidence sand --toon >/dev/null
new link remove "$BET" docs/reports/compat.md --toon >/dev/null

check_store "new-written" "$GOAL" "$BET" "$EPIC" "$TASK" "$OTHER"

# --- 4. version-mixed: an old create after a new update -----------------------
new task edit "$OTHER" --confidence water --toon >/dev/null
MIXED=$(old task create "compat mixed" --parent "$EPIC" --toon | created_id)
if [ -n "$MIXED" ]; then
  pass "mixed: old task create -> $MIXED"
else
  fail "mixed: old task create printed no id"
fi
new task edit "$MIXED" --confidence rock --toon >/dev/null
old claim "$MIXED" --toon >/dev/null

check_store "mixed" "$GOAL" "$BET" "$EPIC" "$TASK" "$OTHER" "$MIXED"
for bin in new old; do
  if "$bin" list --all --toon | grep -q "^$MIXED|"; then
    pass "mixed: $bin list --all shows $MIXED"
  else
    fail "mixed: $bin list --all does not show $MIXED"
  fi
done

if [ "$FAILED" -ne 0 ]; then
  echo "== compat $OLD_VERSION: FAILED"
  exit 1
fi
echo "== compat $OLD_VERSION: all checks passed"
