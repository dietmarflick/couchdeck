# CouchDeck

**CouchDeck** is a modular, self-hosted local multiplayer minigame platform written in Rust for a **Raspberry Pi 3+ (`aarch64-unknown-linux-gnu`, >= 1 GB RAM)** connected to a TV over HDMI, using smartphones on the local Wi-Fi network as zero-install touch controllers.

All static assets — including the Rust-compiled WebAssembly mobile controller, HTML/CSS, and `/tv` spectator view — are embedded directly into a **single executable binary**.

---

## Quick Start on Raspberry Pi 3+ (64-bit)

### Run latest release directly (cached)
```sh
curl -fsSL https://raw.githubusercontent.com/dietmarflick/couchdeck/main/run.sh | sh
```

### Install latest release binary
```sh
curl -fsSL https://raw.githubusercontent.com/dietmarflick/couchdeck/main/install.sh | sh
couchdeck
```

### Raspberry Pi SSH / Permissions Notes
To render directly to HDMI via DRM/KMS and play ALSA audio from an SSH session without X11 or Wayland:
```sh
sudo usermod -aG video,render,audio "$USER"
# Log out and back in for group changes to apply
```
If Raspberry Pi OS Desktop (X11/Wayland) is running, it holds DRM master on `/dev/dri/card*`. Either:
1. Run on Raspberry Pi OS Lite / console mode (or `sudo systemctl stop lightdm`), **or**
2. Run `couchdeck --headless` and open `http://localhost:8080/tv` in a browser (e.g. `DISPLAY=:0 chromium --kiosk http://localhost:8080/tv`).

---

## Architecture

- **`protocol`**: Shared binary wire protocol (`bincode` over binary WebSockets with `TCP_NODELAY`), lobby/pairing messages, generic pre-game option schemas, and Air Hockey input/HUD/render snapshots.
- **`server`**:
  - Axum HTTP + binary WebSocket server with compile-time embedded web assets (`server/build.rs` -> `include_bytes!`).
  - Lobby + QR Pairing + Host/Player state machine (Host QR on startup -> Host configures game/options & shows Invite QR -> players join & enter display names).
  - Extensible `Minigame` trait (`AirHockey` in v1; designed for turn-based/party games like Connect Four and Battleship).
  - Authoritative 120 Hz Air Hockey simulation with strict centerline mallet clamping, Host-configurable match duration and moving obstacle count (`0..=8`, triangles/circles/squares), and sub-stepped swept anti-tunneling collisions.
  - Pure-Rust 60 Hz interpolated TV renderer (`DRM/KMS` dumb-buffer page flipping + `HeadlessBackend` + `/tv` browser spectator view).
  - Dedicated real-time DSP synthesis audio thread (metallic puck impact resonator + velocity-modulated lightsaber mallet whoosh) outputting via ALSA (`libasound.so.2`) or null sink.
- **`client-wasm`**: Rust -> WebAssembly mobile touch controller (name entry, dynamic Host settings UI, full-bleed Air Hockey touch pad with `PointerEvent` coalescing + `bufferedAmount` backpressure, fullscreen & Wake Lock where supported).

See the Architecture Decision Records for detailed rationale:
- [ADR 0001 — Client-Server Transport & Serialization](docs/adr/0001-client-server-transport.md)
- [ADR 0002 — TV Rendering Stack & Real-Time Audio DSP](docs/adr/0002-tv-rendering-and-audio.md)

---

## Testing & Development Setup on Surface Pro (Snapdragon X Elite) + WSL2 Ubuntu

A Surface Pro with Snapdragon X Elite runs **ARM64 (`aarch64`)**, so WSL2 Ubuntu can both run the prebuilt `aarch64` release binary directly and compile native Rust/WASM builds at full speed!

### Option A — Quick Test Without Installing Rust (Prebuilt `aarch64` Release)
To test immediately in WSL2 without setting up Rust or WASM toolchains, download the latest GitHub Release binary (after enabling WSL2 mirrored networking + firewall rule in Step 2 below):
```bash
gh release download -R dietmarflick/couchdeck -p 'couchdeck-aarch64-unknown-linux-gnu*'
sha256sum -c couchdeck-aarch64-unknown-linux-gnu.sha256
chmod +x couchdeck-aarch64-unknown-linux-gnu
./couchdeck-aarch64-unknown-linux-gnu --headless --port 8080 --host-ip <YOUR_WIFI_LAN_IP>
```
Then open `http://localhost:8080/tv` in your Surface Pro browser and scan the **Host QR code** with your phone!
*(You can also pin a specific version, e.g. `gh release download v0.1.0 -R dietmarflick/couchdeck -p 'couchdeck-aarch64-unknown-linux-gnu*'`.)*

### Option B — Full Development & Build Setup

#### 1. Install build tools in WSL2 Ubuntu
```bash
sudo apt update && sudo apt install -y build-essential pkg-config curl git

# Install Rust via rustup (if not already installed)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"

# Add WebAssembly target for client-wasm
rustup target add wasm32-unknown-unknown

# Clone repo
git clone https://github.com/dietmarflick/couchdeck.git
cd couchdeck

# Install wasm-bindgen-cli matching the workspace version
WBG_VER="$(cargo tree -p couchdeck-client-wasm -e normal -i wasm-bindgen --depth 0 | awk '{print $2}' | sed 's/^v//')"
cargo install --locked wasm-bindgen-cli --version "$WBG_VER"
```

#### 2. Enable WSL2 Mirrored Networking (so your phone on Wi-Fi can scan the QR code!)
On Windows, create or edit `C:\Users\<YourUser>\.wslconfig`:
```ini
[wsl2]
networkingMode=mirrored
```
Then restart WSL from PowerShell:
```powershell
wsl --shutdown
```
Also allow inbound TCP port `8080` through Windows Firewall (PowerShell as Administrator):
```powershell
New-NetFirewallRule -DisplayName "CouchDeck 8080" -Direction Inbound -LocalPort 8080 -Protocol TCP -Action Allow
```
*(Alternatively, pass `--host-ip <your-windows-wifi-ip>` if auto-detection picks a virtual adapter.)*

#### 3. Build the full single binary (WASM + Server) and run tests
```bash
# Run all unit & simulation tests
cargo test -p protocol -p couchdeck-server

# Build WASM controller and embed into the single server binary
./scripts/build-release.sh
```

#### 4. Run locally on WSL2 and play with your phone!
Because WSL2 does not expose HDMI DRM/KMS directly, run in `--headless` mode and open the built-in `/tv` spectator view in Windows Edge/Chrome:
```bash
./target/release/couchdeck --headless --port 8080 --host-ip <YOUR_WIFI_LAN_IP>
```
1. Open `http://localhost:8080/tv` in your Surface Pro browser — this displays the live TV screen with the **Host QR code**.
2. Scan the Host QR code with your Pixel phone, enter your name, configure Air Hockey duration & obstacle count, and toggle the **Invite QR**.
3. Scan the Invite QR on a second phone (or open the printed Invite URL in another browser tab), enter Player 2's name, and tap **Start Match** on the Host phone!

---

## CLI Options

```text
couchdeck [OPTIONS]
  --bind <IP>           Bind address (default: 0.0.0.0)
  --port <PORT>         HTTP/WebSocket port (default: 8080)
  --host-ip <IP>        Override LAN IP embedded in QR codes
  --headless            Skip DRM/KMS and use headless framebuffer backend
  --drm-device <PATH>   Explicit DRM device path (e.g. /dev/dri/card0)
  --no-audio            Disable ALSA audio output (use silent null sink)
```
