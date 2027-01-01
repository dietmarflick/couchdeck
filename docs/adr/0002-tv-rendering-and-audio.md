# ADR 0002: TV Rendering Stack (No X11/Wayland) and Real-Time Audio DSP Architecture

- **Status**: Accepted
- **Date**: 2027-01-01
- **Context**: CouchDeck targets a Raspberry Pi 3+ (`aarch64-unknown-linux-gnu`, 4× Cortex-A53, VideoCore IV GPU, >= 1 GB RAM) connected to a TV over HDMI and launched over SSH without a desktop environment (no X11 or Wayland). Audio must support continuous velocity-mapped real-time synthesis (e.g., lightsaber mallet whoosh and velocity-scaled metallic puck impacts).

---

## Decision

1. **TV Rendering**: Direct Linux **DRM/KMS dumb buffers** via kernel UAPI `ioctl`s (`/dev/dri/card*`) with double-buffered VSync scanout + a **pure-Rust XRGB8888 2D SDF software rasterizer** (`1280×720` logical canvas, hardware-scaled or centered onto the HDMI mode).
2. **Fallbacks**: Automatic fallback to `HeadlessBackend` when no DRM display is attached or DRM master is held by a desktop compositor, plus an embedded **`/tv` browser spectator route** for desktop/WSL2 development and `DISPLAY=:0` kiosk fallback.
3. **Audio**: Dedicated **real-time DSP synthesizer thread** fed by a lock-free bounded queue (`crossbeam-queue::ArrayQueue`), outputting 48 kHz stereo PCM through **ALSA (`libasound.so.2` loaded dynamically at runtime via `dlopen`)** with automatic fallback to `NullAudioSink`.

---

## TV Rendering Options Evaluated

| Option | Pi 3B+ Compatibility | X11/Wayland Required? | Build / Runtime C Deps | Binary Size & RAM | Verdict |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **DRM/KMS Dumb Buffers + Pure-Rust 2D Rasterizer (Selected)** | **100% (VC4, V3D, Pi 3/4/5)** | **No** | **Zero** (direct Linux ioctls) | **Small (<8 MB), ~15 MB RAM** | **Selected** |
| DRM + GBM + EGL + OpenGL ES 2.0 | Works on VC4, diverges on Pi 4/5 | No | `libgbm`, `libEGL`, `libGLESv2` | Moderate; fragile cross-compile | Rejected (maintenance & linking complexity) |
| `wgpu` / Vulkan / Bevy | **No Vulkan or GLES 3.0 on Pi 3B+ VC4** (falls back to slow llvmpipe) | Usually via `winit` | Mesa / Vulkan | Large (>40 MB), heavy RAM | Rejected (incompatible with Pi 3B+ GPU) |
| Linux `fbdev` (`/dev/fb0`) | Deprecated under `vc4-kms-v3d` | No | Zero | Small | Rejected (tearing, deprecated on Pi OS 64-bit) |

### Why Direct Software Rasterization at 720p Wins on Pi 3+
- 2D minigames (Air Hockey, Connect Four, Battleship, Lobby QR UI) consist of clean geometric primitives, signed-distance glow effects, QR modules, and vector/bitmap HUD text.
- Writing directly into a `1280×720` `XRGB8888` (`Vec<u32>`) buffer avoids RGBA-to-XRGB format conversion copies and fits comfortably within the 16.6 ms frame budget (60 FPS) on Pi 3B+'s 64-bit ARM cores.
- Zero external GPU/X11/Wayland `.so` dependencies keeps the single-binary deployment truly self-contained.

### Fallback When X11 / Wayland Is Active (`DISPLAY=:0`)
Linux DRM allows only one process at a time to hold **DRM Master** on a `/dev/dri/card*` device. If Raspberry Pi OS Desktop (X11/LightDM or Wayland/labwc/Wayfire) is already running:
1. **Recommended (SSH / Console KMS)**: Stop the display manager (`sudo systemctl stop lightdm`) or boot Raspberry Pi OS Lite / console target (`sudo raspi-config` -> System Options -> Boot / Auto Login -> Console), and ensure the SSH user is in the `video` and `render` groups (`sudo usermod -aG video,render,audio $USER`).
2. **Desktop / WSL2 Fallback**: If DRM master acquisition fails with `EACCES`/`EBUSY` (or `--headless` is passed), CouchDeck automatically switches to `HeadlessBackend` without crashing. You can immediately view the TV screen in a local browser (e.g. `DISPLAY=:0 chromium-browser --kiosk http://localhost:8080/tv`, or Windows Edge/Chrome on WSL2) using the built-in `/tv` spectator view.

---

## Real-Time Audio DSP Architecture

- **Thread Isolation**: The 120 Hz simulation loop never blocks on audio hardware. Each tick pushes small `Copy` `AudioCommand` messages (discrete collision impacts + continuous mallet speeds) into a pre-allocated lock-free `ArrayQueue` (`rtrb`/ringbuffer pattern).
- **Zero-Allocation Synthesis Loop**: The dedicated audio thread drains pending commands and renders 256-frame (~5.3 ms at 48 kHz) stereo blocks:
  - **Metallic Puck Impacts**: 5-partial inharmonic modal resonator (`1.0, 2.756, 5.404, 8.933, 13.34` frequency ratios) + filtered noise transient; amplitude, decay brightness, and slight pitch randomization scale with impact velocity.
  - **Rail Clacks**: Shorter, lower-pitched damped metallic-acrylic resonance scaled by normal velocity.
  - **Lightsaber Mallet Whoosh**: Continuous dual-detuned oscillator + white-noise exciter routed through a resonant 2-pole State Variable Filter (SVF) whose cutoff frequency (`180–2400 Hz`), resonance, and gain track mallet speed via a one-pole slew limiter (preventing zipper noise) and stereo-pan by player side.
- **ALSA Integration via `dlopen("libasound.so.2")`**:
  - Uses Raspberry Pi OS's standard ALSA runtime library (preserving `default`, HDMI `plughw`, `dmix`, and PipeWire ALSA plugins).
  - Eliminates compile-time `libasound2-dev` header requirements and prevents startup linker crashes in headless containers where `libasound.so.2` is absent (falling back gracefully to `NullAudioSink`).
