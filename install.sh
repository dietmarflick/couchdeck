#!/bin/sh
set -eu

REPO="dietmarflick/couchdeck"
BIN_NAME="couchdeck"
SERVICE_NAME="couchdeck"
SERVICE_USER="couchdeck"
CONFIG_DIR="/etc/couchdeck"
ENV_FILE="${CONFIG_DIR}/couchdeck.env"
SERVICE_FILE="/etc/systemd/system/${SERVICE_NAME}.service"

NO_SERVICE="${COUCHDECK_NO_SERVICE:-0}"
for arg in "$@"; do
    case "$arg" in
        --no-service) NO_SERVICE=1 ;;
    esac
done

info() {
    printf '[couchdeck] %s\n' "$*"
}

err() {
    printf '[couchdeck] error: %s\n' "$*" >&2
    exit 1
}

run_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    elif command -v sudo >/dev/null 2>&1; then
        sudo "$@"
    else
        err "Root privileges or sudo are required for: $*"
    fi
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
    if [ "$NO_SERVICE" -eq 0 ] && command -v systemctl >/dev/null 2>&1; then
        printf '/usr/local/bin'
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

hash_password() {
    pw="$1"
    salt="$(od -An -tx1 -N8 /dev/urandom | tr -d ' \n')"
    if command -v sha256sum >/dev/null 2>&1; then
        digest="$(printf '%s:%s' "$salt" "$pw" | sha256sum | awk '{print $1}')"
        printf 'sha256:%s:%s' "$salt" "$digest"
    else
        # Fallback if sha256sum is unavailable
        printf ''
    fi
}

prompt_master_password() {
    if [ -n "${COUCHDECK_ADMIN_PASSWORD:-}" ]; then
        printf '%s' "$COUCHDECK_ADMIN_PASSWORD"
        return
    fi

    if [ -r /dev/tty ] && [ -w /dev/tty ]; then
        while :; do
            printf '[couchdeck] Set master password for browser control (http://<pi-ip>:8811): ' >/dev/tty
            stty -echo </dev/tty 2>/dev/null || true
            IFS= read -r pw1 </dev/tty || pw1=""
            stty echo </dev/tty 2>/dev/null || true
            printf '\n' >/dev/tty

            if [ -z "$pw1" ]; then
                printf '[couchdeck] Password cannot be empty. Please try again.\n' >/dev/tty
                continue
            fi

            printf '[couchdeck] Confirm master password: ' >/dev/tty
            stty -echo </dev/tty 2>/dev/null || true
            IFS= read -r pw2 </dev/tty || pw2=""
            stty echo </dev/tty 2>/dev/null || true
            printf '\n' >/dev/tty

            if [ "$pw1" = "$pw2" ]; then
                printf '%s' "$pw1"
                return
            fi
            printf '[couchdeck] Passwords did not match. Please try again.\n' >/dev/tty
        done
    fi

    # Non-interactive fallback: generate a strong random password and inform caller
    gen="$(od -An -tx1 -N9 /dev/urandom | tr -d ' \n')"
    info "Generated random master password (save this!): ${gen}" >&2
    printf '%s' "$gen"
}

setup_systemd_service() {
    bin_path="$1"

    # Create dedicated system user if missing
    if ! id -u "$SERVICE_USER" >/dev/null 2>&1; then
        info "Creating system user '${SERVICE_USER}'..."
        run_root useradd --system --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
    fi

    # Add service user to hardware groups that exist on this Pi
    supp_groups=""
    for grp in video render audio; do
        if getent group "$grp" >/dev/null 2>&1; then
            run_root usermod -aG "$grp" "$SERVICE_USER" || true
            if [ -z "$supp_groups" ]; then
                supp_groups="$grp"
            else
                supp_groups="${supp_groups} ${grp}"
            fi
        fi
    done

    # Create /etc/couchdeck/couchdeck.env only on first install (preserve on updates!)
    if run_root test -f "$ENV_FILE"; then
        info "Preserving existing configuration and master password in ${ENV_FILE}"
    else
        info "Configuring initial service environment in ${ENV_FILE}..."
        pw="$(prompt_master_password)"
        pw_hash="$(hash_password "$pw")"
        port="${COUCHDECK_PORT:-8811}"

        env_tmp="$(mktemp)"
        {
            printf '# CouchDeck systemd service configuration\n'
            printf '# Edit this file and run: sudo systemctl restart %s\n' "$SERVICE_NAME"
            printf 'COUCHDECK_PORT=%s\n' "$port"
            printf 'COUCHDECK_STANDBY=true\n'
            if [ -n "$pw_hash" ]; then
                printf 'COUCHDECK_ADMIN_PASSWORD_HASH=%s\n' "$pw_hash"
            else
                printf 'COUCHDECK_ADMIN_PASSWORD=%s\n' "$pw"
            fi
        } > "$env_tmp"

        run_root mkdir -p "$CONFIG_DIR"
        run_root install -m 0640 -o root -g "$SERVICE_USER" "$env_tmp" "$ENV_FILE"
        rm -f "$env_tmp"
    fi

    # Write/update systemd unit file
    unit_tmp="$(mktemp)"
    {
        printf '[Unit]\n'
        printf 'Description=CouchDeck Local Multiplayer Minigame Platform\n'
        printf 'After=network-online.target sound.target\n'
        printf 'Wants=network-online.target\n\n'
        printf '[Service]\n'
        printf 'Type=simple\n'
        printf 'User=%s\n' "$SERVICE_USER"
        printf 'Group=%s\n' "$SERVICE_USER"
        if [ -n "$supp_groups" ]; then
            printf 'SupplementaryGroups=%s\n' "$supp_groups"
        fi
        printf 'EnvironmentFile=%s\n' "$ENV_FILE"
        printf 'StateDirectory=%s\n' "$SERVICE_NAME"
        printf 'ExecStart=%s\n' "$bin_path"
        printf 'Restart=on-failure\n'
        printf 'RestartSec=3\n\n'
        printf '[Install]\n'
        printf 'WantedBy=multi-user.target\n'
    } > "$unit_tmp"

    run_root install -m 0644 -o root -g root "$unit_tmp" "$SERVICE_FILE"
    rm -f "$unit_tmp"

    info "Enabling and restarting ${SERVICE_NAME}.service..."
    run_root systemctl daemon-reload
    run_root systemctl enable "${SERVICE_NAME}.service" >/dev/null
    run_root systemctl restart "${SERVICE_NAME}.service"

    port_display="$(run_root grep -E '^COUCHDECK_PORT=' "$ENV_FILE" 2>/dev/null | tail -n 1 | cut -d= -f2 || true)"
    [ -n "$port_display" ] || port_display="8811"
    lan_ip="$(hostname -I 2>/dev/null | awk '{print $1}' || true)"
    [ -n "$lan_ip" ] || lan_ip="<raspberry-pi-ip>"

    info "Service '${SERVICE_NAME}' is active and running in 0% CPU standby!"
    info "  Open in browser : http://${lan_ip}:${port_display}/"
    info "  Service status  : sudo systemctl status ${SERVICE_NAME}"
    info "  Service logs    : journalctl -u ${SERVICE_NAME} -f"
    info "  Config file     : ${ENV_FILE}"
    info "  To update later : re-run this same install.sh script (keeps your password & settings)"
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

    has_systemd=0
    if [ "$NO_SERVICE" -eq 0 ] && command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
        has_systemd=1
    fi

    # Stop existing service briefly before swapping the binary (avoids ETXTBSY)
    if [ "$has_systemd" -eq 1 ] && systemctl is-active --quiet "${SERVICE_NAME}.service" 2>/dev/null; then
        info "Stopping running ${SERVICE_NAME}.service for update..."
        run_root systemctl stop "${SERVICE_NAME}.service"
    fi

    bin_path="${install_dir}/${BIN_NAME}"
    chmod +x "${tmpdir}/${asset}"
    if [ -w "$install_dir" ] 2>/dev/null || [ "$install_dir" != "/usr/local/bin" ]; then
        mkdir -p "$install_dir"
        mv "${tmpdir}/${asset}" "$bin_path"
    else
        run_root mkdir -p "$install_dir"
        run_root install -m 0755 "${tmpdir}/${asset}" "$bin_path"
    fi

    info "Installed ${BIN_NAME} ${tag} to ${bin_path}"

    if [ "$has_systemd" -eq 1 ]; then
        setup_systemd_service "$bin_path"
    else
        case ":${PATH}:" in
            *":${install_dir}:"*) ;;
            *) info "Add ${install_dir} to your PATH: export PATH=\"${install_dir}:\$PATH\"" ;;
        esac
        info "Systemd not active (or --no-service passed); installed binary only."
        info "Run '${BIN_NAME}' (or '${BIN_NAME} --headless') to start."
    fi
}

main "$@"
