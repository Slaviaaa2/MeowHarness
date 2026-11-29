#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
INSTALL_DIR="${MEH_INSTALL_DIR:-$HOME/.local/bin}"
PROFILE="release"
PULL=0
SYMLINK=0
SKIP_RUSTXNG=0
UPDATE_RUSTXNG=0

usage() {
  cat <<'EOF'
Build meh directly from this checkout and deploy the binary locally (also installs RustXNG by default).

Usage: scripts/install-local.sh [OPTIONS]
  --pull            Run `git pull --ff-only` before building
  --symlink         Symlink the installed binary to target/<profile>/meh instead of copying
  --debug           Build with the debug profile (faster compile) instead of --release
  --prefix DIR      Install directory (default: $HOME/.local/bin, or MEH_INSTALL_DIR)
  --skip-rustxng    Skip installing the default RustXNG search backend
  --update-rustxng  Force reinstall/update of RustXNG even if already installed
  -h, --help        Print this help message
EOF
}

while (($#)); do
  case "$1" in
    --pull) PULL=1; shift ;;
    --symlink) SYMLINK=1; shift ;;
    --debug) PROFILE="debug"; shift ;;
    --release) PROFILE="release"; shift ;;
    --skip-rustxng) SKIP_RUSTXNG=1; shift ;;
    --update-rustxng) UPDATE_RUSTXNG=1; shift ;;
    --prefix)
      [[ $# -ge 2 ]] || { echo "--prefix needs a directory" >&2; exit 2; }
      INSTALL_DIR=$2
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

command -v cargo >/dev/null 2>&1 || {
  echo "cargo is required. Install Rust from https://rustup.rs" >&2
  exit 1
}

cd "$REPO_ROOT"

if ((PULL)); then
  git pull --ff-only
fi

REV=$(git rev-parse --short HEAD 2>/dev/null || echo "unknown")
DIRTY=""
if [[ -n "$(git status --porcelain 2>/dev/null || true)" ]]; then
  DIRTY="-dirty"
fi

echo "Building meh (${PROFILE}, commit ${REV}${DIRTY})…"
build_args=(build -p meh-cli --locked)
if [[ $PROFILE == release ]]; then
  build_args+=(--release)
fi
cargo "${build_args[@]}"

SRC="$REPO_ROOT/target/$PROFILE/meh"
[[ -x "$SRC" ]] || { echo "Built binary not found at $SRC" >&2; exit 1; }

mkdir -p "$INSTALL_DIR"
DEST="$INSTALL_DIR/meh"

if ((SYMLINK)); then
  ln -sfn "$SRC" "$DEST"
  echo "Linked $DEST -> $SRC"
else
  DEST_TMP=""
  trap '[[ -z "$DEST_TMP" ]] || rm -f "$DEST_TMP"' EXIT
  DEST_TMP=$(mktemp "$INSTALL_DIR/.meh.XXXXXX")
  cp "$SRC" "$DEST_TMP"
  chmod +x "$DEST_TMP"
  mv -f "$DEST_TMP" "$DEST"
  DEST_TMP=""
  echo "Installed $DEST (from $SRC)"
fi

"$DEST" --version

if ((!SKIP_RUSTXNG)); then
  rustxng_args=(--prefix "$INSTALL_DIR")
  if ((UPDATE_RUSTXNG)); then
    rustxng_args+=(--force)
  fi
  if [[ -x "$REPO_ROOT/scripts/install-rustxng.sh" ]]; then
    "$REPO_ROOT/scripts/install-rustxng.sh" "${rustxng_args[@]}"
  else
    "$DEST" search setup "${rustxng_args[@]}"
  fi
fi

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "Add $INSTALL_DIR to your PATH, e.g.: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
