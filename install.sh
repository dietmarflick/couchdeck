#!/bin/sh
set -eu

REPO="dietmarflick/couchdeck"
BIN_NAME="couchdeck"

info() {
    printf '[couchdeck] %s\n' "$*"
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

resolve_install_dir() {
    if [ -n "${INSTALL_DIR:-}" ]; then
        printf '%s' "$INSTALL_DIR"
        return
    fi
    if [ "$(id -u)" -eq 0 ] || [ -w "/usr/local/bin" ]; then
        printf '/usr/local/bin'
    else
        printf '%s/.local/bin' "$HOME"
    fi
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
    install_dir="$(resolve_install_dir)"
    asset="${BIN_NAME}-${target}"
    base_url="https://github.com/${REPO}/releases/download/${tag}"

    tmpdir="$(mktemp -d)"
    trap 'rm -rf "$tmpdir"' EXIT INT TERM

    info "Downloading ${asset} (${tag})..."
    curl -fsSL "${base_url}/${asset}" -o "${tmpdir}/${asset}"
    curl -fsSL "${base_url}/${asset}.sha256" -o "${tmpdir}/${asset}.sha256"

    if command -v sha256sum >/dev/null 2>&1; then
        info "Verifying SHA-256 checksum..."
        (cd "$tmpdir" && sha256sum -c "${asset}.sha256")
    else
        info "sha256sum not found; skipping checksum verification"
    fi

    mkdir -p "$install_dir"
    chmod +x "${tmpdir}/${asset}"
    mv "${tmpdir}/${asset}" "${install_dir}/${BIN_NAME}"

    info "Installed ${BIN_NAME} ${tag} to ${install_dir}/${BIN_NAME}"
    case ":${PATH}:" in
        *":${install_dir}:"*) ;;
        *) info "Add ${install_dir} to your PATH: export PATH=\"${install_dir}:\$PATH\"" ;;
    esac
    info "Raspberry Pi SSH tip: ensure your user belongs to the 'video', 'render', and 'audio' groups:"
    info "  sudo usermod -aG video,render,audio \$USER"
    info "Run '${BIN_NAME}' to start."
}

main "$@"
