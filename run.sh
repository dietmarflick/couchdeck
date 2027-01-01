#!/bin/sh
set -eu

REPO="dietmarflick/couchdeck"
BIN_NAME="couchdeck"

info() {
    printf '[couchdeck] %s\n' "$*" >&2
}

err() {
    printf '[couchdeck] error: %s\n' "$*" >&2
    exit 1
}

detect_target() {
    os="$(uname -s)"
    arch="$(uname -m)"

    case "$os" in
        Linux) ;;
        *) err "Unsupported OS: $os (CouchDeck targets 64-bit Linux / Raspberry Pi OS)" ;;
    esac

    case "$arch" in
        aarch64|arm64) printf 'aarch64-unknown-linux-gnu' ;;
        *) err "Unsupported architecture: $arch (expected aarch64 / Raspberry Pi 3+ 64-bit)" ;;
    esac
}

resolve_tag() {
    if [ -n "${COUCHDECK_VERSION:-}" ]; then
        printf '%s' "$COUCHDECK_VERSION"
        return
    fi
    api_url="https://api.github.com/repos/${REPO}/releases/latest"
    tag="$(curl -fsSL "$api_url" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)"
    if [ -z "$tag" ]; then
        err "Failed to determine latest release tag from GitHub Releases (${api_url})"
    fi
    printf '%s' "$tag"
}

main() {
    command -v curl >/dev/null 2>&1 || err "curl is required"

    target="$(detect_target)"
    tag="$(resolve_tag)"
    asset="${BIN_NAME}-${target}"
    cache_root="${XDG_CACHE_HOME:-$HOME/.cache}/couchdeck"
    cached_bin="${cache_root}/${BIN_NAME}-${tag}"
    base_url="https://github.com/${REPO}/releases/download/${tag}"

    mkdir -p "$cache_root"

    if [ ! -x "$cached_bin" ]; then
        tmpdir="$(mktemp -d)"
        trap 'rm -rf "$tmpdir"' EXIT INT TERM

        info "Downloading ${asset} (${tag})..."
        curl -fsSL "${base_url}/${asset}" -o "${tmpdir}/${asset}"
        curl -fsSL "${base_url}/${asset}.sha256" -o "${tmpdir}/${asset}.sha256"

        if command -v sha256sum >/dev/null 2>&1; then
            info "Verifying SHA-256 checksum..."
            (cd "$tmpdir" && sha256sum -c "${asset}.sha256" >&2)
        fi

        chmod +x "${tmpdir}/${asset}"
        mv "${tmpdir}/${asset}" "$cached_bin"
        rm -rf "$tmpdir"
        trap - EXIT INT TERM
    else
        info "Using cached ${BIN_NAME} ${tag} (${cached_bin})"
    fi

    info "Launching ${BIN_NAME} ${tag}..."
    exec "$cached_bin" "$@"
}

main "$@"
