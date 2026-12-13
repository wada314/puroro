#!/usr/bin/env bash
set -euo pipefail

# Persist ~/.local/bin on PATH for non-interactive shells that source ~/.bashrc.
sed -i '/case \$- in/,/esac/d' "$HOME/.bashrc" 2>/dev/null || true
grep -qxF 'export PATH="$HOME/.local/bin:$PATH"' "$HOME/.bashrc" \
  || echo 'export PATH="$HOME/.local/bin:$PATH"' >> "$HOME/.bashrc"
export PATH="$HOME/.local/bin:$PATH"

# Ensure nightly Rust toolchain has rustfmt and clippy (pinned by rust-toolchain.toml).
if rustup toolchain list | grep -q '^nightly'; then
  rustup component add --toolchain nightly rustfmt clippy \
    || rustup toolchain install nightly --no-self-update --component rustfmt,clippy
else
  rustup toolchain install nightly --no-self-update --component rustfmt,clippy
fi

# Install protoc (>= 32.1 for Edition 2024 fixtures) and well-known includes into ~/.local.
PROTOC_VER="37.0"
if ! command -v protoc >/dev/null 2>&1 || [ "$(protoc --version)" != "libprotoc ${PROTOC_VER}" ]; then
  if ! command -v unzip >/dev/null 2>&1; then
    sudo DEBIAN_FRONTEND=noninteractive apt-get update -qq
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq unzip
  fi
  ARCH="$(uname -m)"
  case "$ARCH" in
    x86_64) PROTOC_ARCH="linux-x86_64" ;;
    aarch64) PROTOC_ARCH="linux-aarch_64" ;;
    *) echo "Unsupported architecture: $ARCH" >&2; exit 1 ;;
  esac
  PROTOC_ZIP="protoc-${PROTOC_VER}-${PROTOC_ARCH}.zip"
  TMPDIR="$(mktemp -d)"
  trap 'rm -rf "$TMPDIR"' EXIT
  curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 \
    -o "$TMPDIR/$PROTOC_ZIP" \
    "https://github.com/protocolbuffers/protobuf/releases/download/v${PROTOC_VER}/${PROTOC_ZIP}"
  mkdir -p "$HOME/.local"
  unzip -o -q "$TMPDIR/$PROTOC_ZIP" -d "$HOME/.local" bin/protoc 'include/*'
  chmod +x "$HOME/.local/bin/protoc"
fi

# Initialize git submodules (protobuf-core, unmanaged) via HTTPS.
git config --global url."https://github.com/".insteadOf "git@github.com:"
git submodule update --init --recursive
