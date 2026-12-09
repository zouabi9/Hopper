# M1: streaming the screen

M1 streams a host's screen to the client over QUIC on the tailnet. It has hardware encode, decode on the client, and a stats overlay. There is no input, audio or clipboard yet; those come in M2.

![Client showing the test pattern with the stats overlay](img/m1-test-pattern.png)

## Pieces

| Crate | Role |
| --- | --- |
| `hopper-stream` | QUIC endpoints (quinn), control stream, video datagrams, loss → keyframe, stats |
| `hopper-host` | `hopper-host` binary: Tailscale `WhoIs` gate, capture + hardware encode, `--test-pattern` |
| `hopper-client` | `hopper` app: Connect opens the session view; decode, render, stats overlay |

- **Host, Windows:** Windows.Graphics.Capture of the primary monitor, BGRA → NV12 on the CPU (multi-threaded, scaled to the client's limit), then a Media Foundation hardware encoder (NVENC on the RTX 3080). Low-latency mode, CBR, no B-frames.
- **Host, macOS:** ScreenCaptureKit scales on the GPU, then VideoToolbox encodes in hardware with low-latency rate control.
- **Client, macOS:** VideoToolbox hardware decode to BGRA, uploaded to a wgpu texture that egui draws.
- **Client, Windows/Linux:** OpenH264 software decode (H.264 only) for now.
- **Loss:** a missing fragment loses its frame. The client drops frames until the next keyframe and asks for one (re-asking every 300 ms). If the screen is idle, the host re-encodes its last frame as that keyframe.
- **Frame pacing:** the newest decoded frame is drawn at each vsync. If a frame arrives before the previous one was shown, it replaces it, so the picture never lags behind the stream.

## Test it: PC → MacBook Air

You need both machines signed in to the same Tailscale account, the repo on `main` on both, and Rust installed (as for M0). Use `--release` builds. Debug builds are too slow to decode 60 fps.

### 1. On the PC (host)

```powershell
cd hopper
git pull
cargo run --release -p hopper-host
```

It should print `listening on 100.x.y.z:9010 (UDP) as <pc-name>`. If Windows Firewall asks, allow it on **Private networks**. If the Mac later says the host didn't respond, add the rule yourself in an admin PowerShell:

```powershell
New-NetFirewallRule -DisplayName "Hopper host (UDP 9010)" -Direction Inbound -Protocol UDP -LocalPort 9010 -Action Allow
```

Leave the window open; it logs each session and why one was refused.

### 2. On the MacBook Air (client)

```sh
cd hopper
git pull
cargo run --release -p hopper-client
```

The PC appears under **Machines**. Press **Connect**. The window grows to fit the stream, and the stats overlay is on (Ctrl+Alt+Shift+S toggles it, Ctrl+Alt+Shift+F is full screen; see [m2-input.md](m2-input.md)). **Disconnect** returns to the list.

Without the list (e.g. if the Tailscale lookup fails): `cargo run --release -p hopper-client -- --connect 100.x.y.z` with the PC's Tailscale IP.

### 3. What to check in the overlay

- **Encoder** should name the NVIDIA encoder with "(hardware)". "(software)" means Media Foundation couldn't open NVENC; the host log says why.
- **Path** should be *Direct* on the LAN. *Relay (DERP)* adds a lot of latency.
- **FPS**: drag a window or play a video on the PC. "shown" should sit near 60. An idle desktop sends almost nothing, which is expected.
- **Latency** is capture → shown, measured with synced clocks. On a LAN it should be well under 50 ms.
- **Loss** should stay at 0 on wired Ethernet. A few lost frames on Wi-Fi are recovered by keyframes.

Settings → Streaming chooses the largest stream size (1080p default, 1440p, Native) and the frame rate.

### If something's off

| Symptom | Likely cause |
| --- | --- |
| "not allowed: node … belongs to …" | The Mac and PC are signed in to different Tailscale users |
| "the host did not respond" | `hopper-host` not running, or the firewall blocks UDP 9010 |
| "protocol version mismatch" | One side is on an older build; `git pull` both |
| Black screen with "Waiting for the first frame" | Move something on the PC screen; report it if that doesn't help |
| Low fps with the CPU busy on the PC | Try Settings → Largest stream → 1080p; the CPU conversion is the next thing to move to the GPU |

To check the network and client without capture, run the host with `--test-pattern` (moving colour bars, software-encoded).

A Mac host works the same way (`cargo run --release -p hopper-host` on the Mac mini). The first run asks for Screen Recording permission for your terminal app; allow it, then restart the host.

## Not yet

- Audio and clipboard (M2). Keyboard and mouse: [m2-input.md](m2-input.md).
- Zero-copy GPU paths: D3D11 video processor into NVENC on Windows, IOSurface → Metal texture on the Mac client.
- Adaptive bitrate and reconnect (M3). The bitrate is fixed per session for now (`--bitrate` overrides it).
- Hardware decode on Windows clients.
