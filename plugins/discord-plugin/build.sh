#!/usr/bin/env bash
# Build the Discord plugin and package it as a .ulanziplugin file.
#
# Requirements:
#   rustup target add wasm32-wasip2
#   cargo build --release --target wasm32-wasip2
#
# The resulting discord.ulanziplugin can be installed with:
#   ulanzictl plugin install discord.ulanziplugin
# or via Plugins → Install Plugin… in the Ulanzi Deck app.

set -euo pipefail

CRATE_NAME="discord_plugin"
TARGET="wasm32-wasip2"
WASM_OUT="target/${TARGET}/release/${CRATE_NAME}.wasm"
BUNDLE="discord.ulanziplugin"

echo "▸ Checking WASM target…"
rustup target add "${TARGET}" 2>/dev/null || true

echo "▸ Building (release)…"
cargo build --release --target "${TARGET}"

echo "▸ Copying WASM…"
cp "${WASM_OUT}" plugin.wasm

echo "▸ Packaging ${BUNDLE}…"
rm -f "${BUNDLE}"
zip -r "${BUNDLE}" plugin.toml plugin.wasm assets

echo "✓ Done: ${BUNDLE}"
echo ""
echo "Install with:"
echo "  ulanzictl plugin install ${BUNDLE}"
