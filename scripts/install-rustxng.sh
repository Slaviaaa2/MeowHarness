#!/usr/bin/env bash
set -euo pipefail

# Install or update RustXNG (default prerequisite search backend for Meow Harness)
# Source mirror: https://gitlab.com/sahenjp/rustxng-mirror

GITLAB_PROJECT="sahenjp%2Frustxng-mirror"
GITLAB_REPO_URL="https://gitlab.com/sahenjp/rustxng-mirror.git"
INSTALL_DIR="${MEH_INSTALL_DIR:-$HOME/.local/bin}"
LICENSE_DIR="${MEH_HOME:-$HOME/.meh}/licenses/rustxng"
FORCE=0
FROM_SOURCE=0

usage() {
  cat <<'EOF'
Install or update RustXNG (standard prerequisite search backend for meh).

Usage: scripts/install-rustxng.sh [OPTIONS]
  --prefix DIR     Install directory (default: $HOME/.local/bin, or MEH_INSTALL_DIR)
  --force          Reinstall/update even if rustxng is already installed
  --from-source    Build from https://gitlab.com/sahenjp/rustxng-mirror.git via cargo
  -h, --help       Print this help message
EOF
}

while (($#)); do
  case "$1" in
    --prefix)
      [[ $# -ge 2 ]] || { echo "--prefix needs a directory" >&2; exit 2; }
      INSTALL_DIR=$2
      shift 2
      ;;
    --force|--update) FORCE=1; shift ;;
    --from-source) FROM_SOURCE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

EXISTING=""
if [[ -x "$INSTALL_DIR/rustxng" ]]; then
  EXISTING="$INSTALL_DIR/rustxng"
elif command -v rustxng >/dev/null 2>&1; then
  EXISTING="$(command -v rustxng)"
fi

if [[ -n "$EXISTING" && $FORCE -eq 0 ]]; then
  VER=$("$EXISTING" --version 2>/dev/null | head -n1 || echo "rustxng")
  echo "RustXNG already installed: $EXISTING ($VER)"
  exit 0
fi

case "$(uname -s)" in
  Linux) OS=linux ;;
  Darwin) OS=apple-darwin ;;
  *) echo "Unsupported operating system for prebuilt RustXNG binary" >&2; OS=other ;;
esac
case "$(uname -m)" in
  x86_64|amd64) ARCH=x86_64 ;;
  aarch64|arm64) ARCH=aarch64 ;;
  *) ARCH=other ;;
esac

TARGETS=()
if [[ $OS == linux && $ARCH == x86_64 ]]; then
  TARGETS=("x86_64-unknown-linux-gnu" "x86_64-unknown-linux-musl")
elif [[ $OS == linux && $ARCH == aarch64 ]]; then
  TARGETS=("aarch64-unknown-linux-gnu")
elif [[ $OS == apple-darwin && $ARCH != other ]]; then
  TARGETS=("${ARCH}-apple-darwin")
fi

download() {
  if command -v curl >/dev/null 2>&1; then
    curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then
    wget -q "$1" -O "$2"
  else
    echo "Install curl or wget to download RustXNG." >&2
    return 1
  fi
}

verify_sha256() {
  local file="$1"
  local sidecar="$2"
  local expected actual
  expected=$(awk '{print $1; exit}' "$sidecar" | tr '[:upper:]' '[:lower:]')
  [[ -n "$expected" ]] || { echo "Empty SHA-256 sidecar for RustXNG" >&2; return 1; }
  if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum "$file" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')
  elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 "$file" | awk '{print $1}' | tr '[:upper:]' '[:lower:]')
  else
    echo "Cannot verify SHA-256: install sha256sum or shasum." >&2
    return 1
  fi
  [[ "$expected" == "$actual" ]] || {
    echo "RustXNG SHA-256 mismatch (expected $expected, got $actual)" >&2
    return 1
  }
}

mkdir -p "$INSTALL_DIR" "$LICENSE_DIR"
TMP=$(mktemp -d)
DEST_TMP=""
trap 'rm -rf "$TMP"; [[ -z "$DEST_TMP" ]] || rm -f "$DEST_TMP"' EXIT
BIN="$TMP/rustxng"

INSTALLED_FROM_RELEASE=0
if (( !FROM_SOURCE && ${#TARGETS[@]} > 0 )); then
  API="https://gitlab.com/api/v4/projects/${GITLAB_PROJECT}/releases?per_page=1"
  if download "$API" "$TMP/releases.json" 2>/dev/null; then
    for TARGET in "${TARGETS[@]}"; do
      ASSET_URL=$(grep -oE "https://gitlab\.com/sahenjp/rustxng-mirror/-/releases/[^\" ]+/downloads/rustxng-[^\" ]*-${TARGET}\"" "$TMP/releases.json" | tr -d '"' | head -n1 || true)
      if [[ -z "$ASSET_URL" ]]; then
        ASSET_URL=$(grep -oE "https://gitlab\.com/sahenjp/rustxng-mirror/-/releases/[^\" ]+/downloads/rustxng-[^\" ]*-${TARGET}" "$TMP/releases.json" | grep -v '\.sha256$' | head -n1 || true)
      fi
      [[ -n "$ASSET_URL" ]] || continue
      SHA_URL="${ASSET_URL}.sha256"
      BASE_DL="${ASSET_URL%/*}"
      echo "Downloading RustXNG (${TARGET}) from gitlab.com/sahenjp/rustxng-mirror…"
      if download "$ASSET_URL" "$BIN" 2>/dev/null && download "$SHA_URL" "$TMP/rustxng.sha256" 2>/dev/null; then
        verify_sha256 "$BIN" "$TMP/rustxng.sha256"
        download "${BASE_DL}/LICENSE" "$LICENSE_DIR/LICENSE" 2>/dev/null || true
        download "${BASE_DL}/NOTICE" "$LICENSE_DIR/NOTICE" 2>/dev/null || true
        INSTALLED_FROM_RELEASE=1
        break
      fi
    done
  fi
fi

if (( !INSTALLED_FROM_RELEASE )); then
  command -v cargo >/dev/null 2>&1 || {
    echo "No prebuilt RustXNG binary matched this platform and cargo is not installed." >&2
    exit 1
  }
  echo "Building RustXNG from ${GITLAB_REPO_URL} via cargo…"
  cargo install --git "$GITLAB_REPO_URL" --locked --root "$TMP/cargo-root" --force
  cp "$TMP/cargo-root/bin/rustxng" "$BIN"
fi

chmod +x "$BIN"
DEST_TMP=$(mktemp "$INSTALL_DIR/.rustxng.XXXXXX")
cp "$BIN" "$DEST_TMP"
chmod +x "$DEST_TMP"
mv -f "$DEST_TMP" "$INSTALL_DIR/rustxng"
DEST_TMP=""

echo "Installed $INSTALL_DIR/rustxng ($("$INSTALL_DIR/rustxng" --version 2>/dev/null | head -n1 || echo rustxng))"
