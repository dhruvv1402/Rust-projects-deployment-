#!/usr/bin/env bash
# Rebuilds the WebAssembly module from the three Rust crates and regenerates
# the base64 fallback used when the page is opened from disk.
set -euo pipefail

cd "$(dirname "$0")"

# Cargo still builds proc-macro and build-script crates for the host, so a
# working host toolchain is needed even though the output targets wasm32. Set
# RUST_TOOLCHAIN to pick a different one, for example on a Windows box with no
# Visual Studio Build Tools:
#   RUST_TOOLCHAIN=stable-x86_64-pc-windows-gnu ./build.sh
TOOLCHAIN_ARG="${RUST_TOOLCHAIN:+"+$RUST_TOOLCHAIN"}"

echo "==> building wasm from the three crates"
cargo ${TOOLCHAIN_ARG} build --release --target wasm32-unknown-unknown --manifest-path wasm/Cargo.toml

echo "==> copying module"
cp wasm/target/wasm32-unknown-unknown/release/rust_demos_wasm.wasm assets/rust-demos.wasm

echo "==> regenerating the base64 fallback"
node -e "
const fs = require('fs');
const wasm = fs.readFileSync('assets/rust-demos.wasm');
const header = [
  '// Generated from assets/rust-demos.wasm — do not edit by hand.',
  '// Base64 fallback so the page also runs when opened directly from disk,',
  '// where fetch() is blocked by the file:// origin. Regenerate with build.sh.',
].join('\n');
fs.writeFileSync(
  'assets/wasm-inline.js',
  header + '\nwindow.RUST_DEMOS_WASM_BASE64 = \"' + wasm.toString('base64') + '\";\n'
);
"

printf '==> done: %s\n' "$(du -h assets/rust-demos.wasm | cut -f1) module"
