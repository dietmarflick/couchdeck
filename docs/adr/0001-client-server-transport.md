# ADR 0001: Client-Server Transport and Wire Serialization Protocol

- **Status**: Accepted
- **Date**: 2027-01-01
- **Context**: CouchDeck connects guest smartphones (iOS Safari, Android Chrome) on a home LAN to a self-hosted Rust server running on a Raspberry Pi 3+ connected to a TV over HDMI. Guests scan a QR code on the TV and must start playing fast-paced touch games like Air Hockey immediately with zero app installs and minimal input latency.

---

## Decision

We adopt **Binary WebSockets (`ws://`) with `TCP_NODELAY`** as the client-server transport and **`bincode` compact binary serialization** over a shared Rust `protocol` crate, paired with **client-side input coalescing + send-buffer backpressure dropping** and a **server-side latest-input-wins mailbox**.

---

## Options Evaluated

### 1. Transport Protocol

| Criterion | Binary WebSocket (`ws://`) | WebRTC DataChannel (UDP) | WebTransport (HTTP/3 QUIC) | HTTP POST + SSE |
| :--- | :--- | :--- | :--- | :--- |
| **Plain LAN `http://` (zero-config QR scan)** | **Works everywhere** | Needs WS signaling + ICE/mDNS + iOS Local Network prompt | **Blocked** (requires valid CA-trusted TLS 1.3) | Works |
| **iOS Safari compatibility** | Universal | iOS 11+, but ICE/mDNS flaky on some guest Wi-Fi | iOS 17.4+ only, rejects self-signed certs | Universal |
| **LAN RTT / Input latency** | **~3–10 ms** (with `TCP_NODELAY`) | ~2–8 ms (after 300–800 ms ICE handshake) | ~2–8 ms (not usable over LAN HTTP) | ~15–40 ms (header overhead) |
| **Pi 3+ CPU & binary footprint** | **Tiny** (Axum + `tokio-tungstenite`) | Heavy (ICE/STUN/DTLS/SCTP stack) | Moderate–Heavy (QUIC/TLS stack) | Tiny |
| **Head-of-Line (HoL) blocking risk** | Low on local Wi-Fi (<0.1% loss); mitigated via `bufferedAmount` drop | None (unreliable/unordered mode) | None (datagrams) | High |

**Why WebTransport is rejected**: Browsers strictly reject self-signed TLS certificates for WebTransport (especially Mobile Safari, which refuses background API connections without a system-installed custom Root CA). Requiring every living-room guest to install a custom Root CA profile breaks CouchDeck's scan-and-play UX.

**Why WebRTC DataChannel is deferred**: WebRTC still needs an initial WebSocket/HTTP signaling server, adds hundreds of milliseconds of ICE/DTLS setup latency, introduces heavy Rust dependencies (`webrtc-rs` / `str0m`), and triggers mDNS/UDP edge cases on consumer Wi-Fi routers with client isolation. On a local home LAN, the latency delta between TCP `TCP_NODELAY` and UDP is <2 ms. Because transport is isolated behind `server/src/web.rs` and `protocol`, a WebRTC fast-path can be added later without modifying games or wire types.

### 2. Wire Serialization Format

| Criterion | `bincode` (Selected) | `postcard` | JSON (`serde_json`) | Protobuf / FlatBuffers |
| :--- | :--- | :--- | :--- | :--- |
| **Air Hockey input frame size** | **~21 bytes** | ~12–16 bytes | ~110 bytes | ~18–24 bytes |
| **Shared Rust types (`protocol` crate)** | **Native Serde** | Native Serde | Native Serde | External `.proto`/`.fbs` codegen |
| **Encode / Decode CPU on Pi 3+ & WASM** | **Sub-microsecond** (fixed little-endian) | Very fast (varint) | 5–10× slower + allocations | Fast |
| **WASM binary size overhead** | Very small | Very small | Moderate | Moderate–Large |

`bincode` shares exact Rust enums/structs between `server` and `client-wasm` via `serde` with zero schema-compilation step, tiny binary payloads, and sub-microsecond parsing on Raspberry Pi 3+ Cortex-A53 cores.

---

## Latency & Backpressure Engineering

CouchDeck has a key architectural advantage: **the server IS the TV renderer**. Players watch the TV (zero network hop from the 120 Hz simulation to the 60 Hz DRM/KMS display), not their phones. Therefore:
1. **Downstream traffic (Server -> Phone)** is tiny: low-rate HUD updates (~15 Hz score/timer) and event-driven lobby updates.
2. **Upstream traffic (Phone -> Server)** consists of 21-byte binary `AirHockeyInput` frames.
3. **Socket tuning**: Every accepted TCP stream enables `TCP_NODELAY` to eliminate Nagle buffering delays (up to 40–200 ms).
4. **Client coalescing & backpressure**: The WASM touch pad captures `PointerEvent`s (`touch-action: none`), keeps only the latest normalized `(x, y)` coordinate, and flushes on `requestAnimationFrame` (~60 Hz) **only when `ws.bufferedAmount() == 0`**. If Wi-Fi momentarily stalls, stale pointer positions are dropped client-side instead of queueing behind TCP retransmissions.
5. **Server latest-input-wins**: Incoming `AirHockeyInput` updates overwrite the player's latest target slot directly, consumed by the deterministic 120 Hz fixed-timestep simulation loop.

---

## Mobile Browser Caveats (LAN `http://`)

- **Screen Wake Lock API (`navigator.wakeLock`)**: Requires a Secure Context (`https://` or `localhost`). On plain LAN `http://192.168.x.x`, the WASM controller feature-detects `navigator.wakeLock`, activates it automatically when running behind HTTPS/localhost, and degrades silently on plain HTTP without failing.
- **Fullscreen API**: Supported on Android Chrome from a user gesture (invoked on the "Join Game" tap). iOS Safari does not support element fullscreen on iPhone, so CSS uses `100dvh`, `viewport-fit=cover`, and `touch-action: none` to keep the touch surface locked and edge-to-edge.
