#!/bin/sh
# AllSource portable-memory demo installer
#
#   curl -fsSL https://www.all-source.xyz/portable-memory.sh | sh
#
# Installs two binaries into ~/.local/bin (override with ALLSOURCE_INSTALL_BIN):
#   allsource-prime        the memory, from the latest AllSource release
#                          (skipped when one is already on PATH)
#   portable-memory-demo   runs Prime, a gate and a tunnel, and verifies the run
#
# Prebuilt for macOS on Apple silicon and Linux x86_64, the platforms Prime ships.
# Writes nothing outside the install directory and needs no API key.

set -eu

REPO="all-source-os/all-source"
DEMO_TAG="${PORTABLE_MEMORY_DEMO_TAG:-portable-memory-demo-v0.1.0}"
BIN_DIR="${ALLSOURCE_INSTALL_BIN:-$HOME/.local/bin}"

info() { printf '→ %s\n' "$*"; }
die() { printf '✗ %s\n' "$*" >&2; exit 1; }

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) platform="macos-aarch64" ;;
  Linux-x86_64|Linux-amd64) platform="linux-x86_64" ;;
  *) die "No prebuilt binaries for $(uname -s) $(uname -m). Build from source: https://github.com/$REPO/tree/main/tooling/portable-memory-demo" ;;
esac

command -v curl >/dev/null 2>&1 || die "curl is required"
command -v tar >/dev/null 2>&1 || die "tar is required"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM
mkdir -p "$BIN_DIR"

# fetch <release tag> <artifact> <installed name>
fetch() {
  url="https://github.com/$REPO/releases/download/$1/$2.tar.gz"
  info "Downloading $2 ($1)"
  curl -fsSL --retry 2 -o "$tmp/$2.tar.gz" "$url" || die "Download failed: $url"
  tar -xzf "$tmp/$2.tar.gz" -C "$tmp" || die "Could not extract $2.tar.gz"
  install -m 0755 "$tmp/$2" "$BIN_DIR/$3"
  # curl sets no quarantine flag, but a copy fetched through a browser would.
  if [ "$platform" = "macos-aarch64" ] && command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$BIN_DIR/$3" 2>/dev/null || true
  fi
  info "Installed $BIN_DIR/$3"
}

if command -v allsource-prime >/dev/null 2>&1; then
  prime_bin="$(command -v allsource-prime)"
  info "Using allsource-prime at $prime_bin"
else
  prime_tag="$(curl -fsSL -H 'Accept: application/vnd.github+json' \
    "https://api.github.com/repos/$REPO/releases/latest" |
    grep -o '"tag_name": *"[^"]*"' | head -n 1 | sed 's/.*"\([^"]*\)"$/\1/')"
  [ -n "$prime_tag" ] || die "Could not find the latest AllSource release"
  fetch "$prime_tag" "allsource-prime-$platform" allsource-prime
  prime_bin="$BIN_DIR/allsource-prime"
fi

fetch "$DEMO_TAG" "portable-memory-demo-$platform" portable-memory-demo

case ":$PATH:" in
  *":$BIN_DIR:"*) demo="portable-memory-demo" ;;
  *) demo="$BIN_DIR/portable-memory-demo" ;;
esac

if ! command -v ngrok >/dev/null 2>&1; then
  printf '\n! ngrok is not installed. The demo uses it to give the chat apps a public URL:\n'
  printf '  https://ngrok.com/download (3.31 or later, then: ngrok config add-authtoken <token>)\n'
fi

cat <<EOF

Installed. Start the memory:

  $demo up --prime-bin $prime_bin

Paste the public URL it prints into each app's connector settings, then run the
four prompts from https://www.all-source.xyz/blog/four-ai-vendors-one-memory.
Save each answer to my-run/act<N>-<app>.md and check the run:

  $demo verify --transcripts my-run --out my-run/RESULTS.md
EOF
