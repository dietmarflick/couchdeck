#!/bin/sh
set -eu

ROOT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
WEB_DIST="${ROOT_DIR}/server/web-dist"
PKG_DIR="${WEB_DIST}/pkg"

echo "[build] Stage 1/3: Compiling client-wasm (wasm32-unknown-unknown)..."
cargo build \
    --manifest-path "${ROOT_DIR}/Cargo.toml" \
    -p couchdeck-client-wasm \
    --target wasm32-unknown-unknown \
    --release

echo "[build] Stage 2/3: Running wasm-bindgen & staging embedded web assets..."
rm -rf "${PKG_DIR}"
mkdir -p "${PKG_DIR}"
cp "${ROOT_DIR}/client-wasm/static/"* "${WEB_DIST}/"

wasm-bindgen \
    --target web \
    --no-typescript \
    --out-dir "${PKG_DIR}" \
    --out-name couchdeck_client \
    "${ROOT_DIR}/target/wasm32-unknown-unknown/release/couchdeck_client_wasm.wasm"

if command -v wasm-opt >/dev/null 2>&1; then
    echo "[build] Optimizing WASM with wasm-opt -Os..."
    wasm-opt -Os "${PKG_DIR}/couchdeck_client_bg.wasm" -o "${PKG_DIR}/couchdeck_client_bg.wasm"
fi

echo "[build] Stage 3/3: Compiling single-binary server (embedding web-dist)..."
cargo build \
    --manifest-path "${ROOT_DIR}/Cargo.toml" \
    -p couchdeck-server \
    --release

echo "[build] Done! Binary at: ${ROOT_DIR}/target/release/couchdeck"
