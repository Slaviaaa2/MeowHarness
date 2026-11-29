#!/usr/bin/env bash
set -euo pipefail

REPO="Slaviaaa2/MeowHarness"
VERSION=latest
NIGHTLY=0
INSTALL_DIR="${MEH_INSTALL_DIR:-$HOME/.local/bin}"
FROM_SOURCE=0
UNINSTALL=0
SKIP_RUSTXNG=0
UPDATE_RUSTXNG=0

usage() {
  cat <<'EOF'
Install or update meh (and its standard prerequisite search engine, RustXNG).

Usage: install.sh [--nightly] [--version <vX.Y.Z|nightly|latest>] [--prefix <DIR>] [--from-source] [--skip-rustxng] [--update-rustxng] [--uninstall] [--help]
  --nightly          Install or update to the rolling nightly build from main
  --version VERSION  Install a specific release tag (default: latest)
  --prefix DIR       Install directory (default: $HOME/.local/bin)
  --from-source      Build from the Git repository with cargo
  --skip-rustxng     Skip installing the default RustXNG search backend
  --update-rustxng   Force reinstall/update of RustXNG even if already installed
  --uninstall        Remove the installed meh binary
EOF
}
while (($#)); do
  case "$1" in
    --nightly) NIGHTLY=1; VERSION=nightly; shift ;;
    --version) [[ $# -ge 2 ]] || { echo "--version needs a value" >&2; exit 2; }; VERSION=$2; [[ $VERSION == nightly ]] && NIGHTLY=1 || NIGHTLY=0; shift 2 ;;
    --prefix) [[ $# -ge 2 ]] || { echo "--prefix needs a directory" >&2; exit 2; }; INSTALL_DIR=$2; shift 2 ;;
    --from-source) FROM_SOURCE=1; shift ;;
    --skip-rustxng) SKIP_RUSTXNG=1; shift ;;
    --update-rustxng) UPDATE_RUSTXNG=1; shift ;;
    --uninstall) UNINSTALL=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

if ((UNINSTALL)); then
  if [[ -e "$INSTALL_DIR/meh" ]]; then rm -f -- "$INSTALL_DIR/meh"; echo "Removed $INSTALL_DIR/meh"; else echo "meh is not installed in $INSTALL_DIR"; fi
  exit 0
fi

case "$(uname -s)" in Linux) OS=linux ;; Darwin) OS=apple-darwin ;; *) echo "Unsupported operating system" >&2; exit 1 ;; esac
case "$(uname -m)" in x86_64|amd64) ARCH=x86_64 ;; aarch64|arm64) ARCH=aarch64 ;; *) echo "Unsupported architecture" >&2; exit 1 ;; esac
if [[ $OS == linux ]]; then TARGET="$ARCH-unknown-linux-gnu"; else TARGET="$ARCH-apple-darwin"; fi

OLD=""
if [[ -x "$INSTALL_DIR/meh" ]]; then OLD=$("$INSTALL_DIR/meh" --version 2>/dev/null | head -n1 || true)
elif command -v meh >/dev/null 2>&1; then OLD=$(meh --version 2>/dev/null | head -n1 || true); fi
if [[ -n "$OLD" ]]; then echo "Updating meh ($OLD -> $VERSION)…"; else echo "Installing meh…"; fi

mkdir -p "$INSTALL_DIR"
TMP=$(mktemp -d)
DEST_TMP=""
trap 'rm -rf "$TMP"; [[ -z "$DEST_TMP" ]] || rm -f "$DEST_TMP"' EXIT
BIN="$TMP/meh"
download() {
  if command -v curl >/dev/null 2>&1; then curl -fsSL "$1" -o "$2"
  elif command -v wget >/dev/null 2>&1; then wget -q "$1" -O "$2"
  else echo "Install curl or wget to download meh." >&2; return 1; fi
}
asset_url() {
  sed -n 's/.*"browser_download_url"[[:space:]]*:[[:space:]]*"\([^"]*meh-'"$TARGET"'\.tar\.gz\)".*/\1/p' "$1" | head -n1
}

TAG=""
if ((NIGHTLY)); then
  TAG="nightly"
elif [[ $VERSION != latest ]]; then
  TAG="v${VERSION#v}"
fi
USE_SOURCE=$FROM_SOURCE
if ((!FROM_SOURCE)); then
  API="https://api.github.com/repos/$REPO/releases"
  if [[ $VERSION == latest ]]; then API="$API/latest"; else API="$API/tags/$TAG"; fi
  if download "$API" "$TMP/release.json" 2>/dev/null; then
    URL=$(asset_url "$TMP/release.json")
    if [[ -n "$URL" ]] && download "$URL" "$TMP/archive.tgz" 2>/dev/null; then
      if download "${URL%/*}/SHA256SUMS" "$TMP/SHA256SUMS" 2>/dev/null; then
        HASH_LINE=$(grep "  meh-$TARGET.tar.gz$" "$TMP/SHA256SUMS" || true)
        if [[ -n "$HASH_LINE" ]]; then
          EXPECTED=${HASH_LINE%% *}
          if command -v sha256sum >/dev/null 2>&1; then ACTUAL=$(sha256sum "$TMP/archive.tgz" | awk '{print $1}')
          elif command -v shasum >/dev/null 2>&1; then ACTUAL=$(shasum -a 256 "$TMP/archive.tgz" | awk '{print $1}')
          else echo "Cannot verify SHA256SUMS: install sha256sum or shasum." >&2; exit 1; fi
          [[ $EXPECTED == "$ACTUAL" ]] || { echo "SHA-256 verification failed" >&2; exit 1; }
        fi
      fi
      mkdir -p "$TMP/extract"
      tar -xzf "$TMP/archive.tgz" -C "$TMP/extract"
      [[ -f "$TMP/extract/meh" ]] && cp "$TMP/extract/meh" "$BIN" || USE_SOURCE=1
    else USE_SOURCE=1; fi
  else USE_SOURCE=1; fi
fi

if ((USE_SOURCE)); then
  command -v cargo >/dev/null 2>&1 || { echo "cargo is required for source installation. Install Rust from https://rustup.rs" >&2; exit 1; }
  args=(install --git "https://github.com/$REPO.git" meh-cli --locked --root "$TMP/cargo-root" --force)
  if ((NIGHTLY)); then
    args+=(--branch main)
  elif [[ -n $TAG ]]; then
    args+=(--tag "$TAG")
  fi
  cargo "${args[@]}"
  cp "$TMP/cargo-root/bin/meh" "$BIN"
fi

chmod +x "$BIN"
DEST_TMP=$(mktemp "$INSTALL_DIR/.meh.XXXXXX")
cp "$BIN" "$DEST_TMP"
chmod +x "$DEST_TMP"
mv -f "$DEST_TMP" "$INSTALL_DIR/meh"
DEST_TMP=""
"$INSTALL_DIR/meh" --version

if ((!SKIP_RUSTXNG)); then
  setup_args=(search setup --prefix "$INSTALL_DIR")
  if ((UPDATE_RUSTXNG)); then
    setup_args+=(--force)
  fi
  if ! "$INSTALL_DIR/meh" "${setup_args[@]}"; then
    echo "Warning: RustXNG prerequisite setup failed; retry anytime with 'meh search setup'." >&2
  fi
fi

case ":$PATH:" in *":$INSTALL_DIR:"*) ;; *) echo "Add $INSTALL_DIR to your PATH, for example: export PATH=\"$INSTALL_DIR:\$PATH\"" ;; esac
