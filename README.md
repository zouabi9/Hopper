# Hopper

A personal, low-latency remote desktop for moving between my own machines.

Hopper is a background **host** on each computer plus a desktop **client** that streams the host's screen and audio and sends keyboard, mouse and clipboard back. It is built for one person and their own devices, so it leans on [Tailscale](https://tailscale.com) for networking, identity and encryption instead of running its own accounts, cloud or relay servers.

## Status

M1 (video stream). `hopper-host` streams a Windows or Mac screen, and the `hopper` client shows it with a stats overlay. See [docs/m1-streaming.md](docs/m1-streaming.md) to try it. M2 adds keyboard, mouse, clipboard and sound ([docs/m2-input.md](docs/m2-input.md)). The spec and build plan are in [docs/plan.md](docs/plan.md).

The client app (machine list, remote wake, settings, sessions) runs with `cargo run --release -p hopper-client` (add `-- --demo` for sample data). See [docs/client-gui.md](docs/client-gui.md).

## How it works

```
Client (Windows/macOS)  ── QUIC over Tailscale (WireGuard, direct or DERP) ──  Host service (Windows/macOS)
  decode + render   <── video frames ──   capture + hardware encode
  audio playback    <── audio ─────────   system audio capture (Opus)
  input capture     ── keyboard/mouse ──> input injection
  device list, UI   <── clipboard ─────>  auth (Tailscale WhoIs), clipboard
```

- **Network and auth:** every machine is on the same tailnet. The host listens only on its Tailscale address and checks each connection with Tailscale's `WhoIs`.
- **Discovery:** the client lists machines from the local Tailscale API.
- **Remote wake:** an always-on device on the home LAN (Pi, NAS, router) runs a small wake relay that sends Wake-on-LAN packets on request. See [crates/hopper-wake](crates/hopper-wake/README.md).

## Planned stack

| Layer | Choice |
| --- | --- |
| Language | Rust (Cargo workspace) |
| Transport | QUIC (`quinn`): datagrams for media, streams for input |
| Capture | Windows.Graphics.Capture / DXGI; ScreenCaptureKit on macOS |
| Encode / decode | NVENC, QSV, AMF, VideoToolbox; H.264 first, then HEVC |
| Render | wgpu |
| Audio | WASAPI loopback / ScreenCaptureKit, Opus, `cpal` |
| Input | `SendInput` (Windows), `CGEvent` (macOS) |

## Roadmap

1. **M0 Spike:** benchmark Sunshine + Moonlight over Tailscale; capture and hardware-encode to a file in Rust.
2. **M1 Video stream:** QUIC on the tailnet, decode and render, stats overlay.
3. **M2 Control:** keyboard, mouse, Cmd/Ctrl mapping, audio, text clipboard, device list, WhoIs auth.
4. **M3 Always on (MVP):** Windows service + session helper (lock screen, UAC, reboot), macOS LaunchAgent and permissions, adaptive bitrate, reconnect.
5. **Phase 2:** multi-monitor, cursor lock, file copy, privacy mode, multiple sessions, remote wake.
6. **Phase 3:** iPad/Android clients, virtual displays, Linux host, game controllers.

## Layout

```
hopper/
  crates/
    hopper-proto/    # wire messages shared by host and client, Annex B helpers
    hopper-stream/   # QUIC session transport: control stream, video datagrams, loss recovery
    hopper-audio/    # Opus (pure Rust) encode/decode, resampling, playout buffer
    hopper-host/     # capture, encode, input injection, service, wake relay
      examples/m0_capture.rs   # M0 spike
    hopper-client/   # `hopper` app: egui UI (machines, wake, settings), decode, render, stats
  docs/
    plan.md          # spec and build plan
    m0-spike.md      # how to run M0 and where to record results
    m1-streaming.md  # M1 streaming and how to test it
    m2-input.md      # M2 keyboard, mouse, clipboard and sound
    client-gui.md    # the client app and why egui
```

## Build

```
cargo build --workspace
cargo test --workspace
cargo run --release -p hopper-client                  # the app: connect out, and host via Settings › This machine
cargo run --release -p hopper-client -- --host        # host with no window (always-on machines)
cargo run --release -p hopper-host                    # same as --host, as its own binary
```

macOS builds need Xcode (ScreenCaptureKit bindings compile a Swift bridge).
