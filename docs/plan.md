# Hopper: personal remote desktop spec and build plan

Dec 8, 2026

## Summary

Hopper is a low-latency remote desktop for one person's own machines: a background host on each computer and a desktop client that streams video and audio and sends input and clipboard back. Because every machine belongs to the same person, about two thirds of the original spec (accounts, cloud coordination, relays, RDP/VNC, enterprise, support sessions, billing) can be dropped outright.

The core recommendation is to let **Tailscale** be the network and identity layer. It already provides encrypted peer-to-peer links, NAT traversal, relay fallback, device discovery and "who is allowed to connect", which are the hardest non-video parts of the original spec. Hopper then only has to do the part that makes it a remote desktop: capture, encode, stream, decode, and inject input.

Recommended build: a Rust host and client sharing one protocol crate, a custom QUIC transport over the tailnet, platform-native capture (DXGI / Windows.Graphics.Capture on Windows, ScreenCaptureKit on macOS), and hardware H.264/HEVC encoding. The MVP is a Windows and macOS host plus a desktop client with video, input, audio and clipboard. Mobile, virtual displays and multi-monitor come after the MVP feels good.

Before writing code, spend an evening running Sunshine + Moonlight over Tailscale (last section). It sets a latency bar to beat, and if it already does everything needed, Hopper becomes a learning project rather than a necessity.

## Tailscale integration

Tailscale replaces the original spec's Cloud Infrastructure and Relay Infrastructure (sections 2C, 2D, 19) almost entirely, so Hopper should require it rather than reimplement it.

| Original requirement | Covered by Tailscale? | How |
| --- | --- | --- |
| Accounts, sign-in, 2FA, SSO | Yes | Your tailnet login (Google, GitHub, Microsoft, etc.) is the account |
| Device registration and discovery | Yes | Every machine on the tailnet has a stable name and 100.x IP; Hopper lists peers from the local Tailscale API |
| Online/offline status | Mostly | Tailscale reports peer `Online` and last-seen; Hopper adds a "host service running" check on its own port |
| Connection authorization | Yes | Tailscale ACLs decide who can reach the host port; the host calls `WhoIs` on each incoming connection to confirm it is your user |
| NAT traversal, P2P, relay fallback | Yes | WireGuard direct path, falling back to DERP relays |
| End-to-end encryption | Yes | WireGuard encrypts everything; an extra TLS layer is optional |
| Wake a sleeping machine | No | Needs Wake-on-LAN from another always-on device on the same LAN |
| Video quality, latency, input, audio | No | This is the part Hopper builds |

How Hopper uses it:

- The host listens only on its Tailscale interface (100.x address), never on 0.0.0.0, so nothing is exposed to the LAN or internet.
- On each new connection the host calls the LocalAPI `WhoIs` endpoint and rejects anyone who is not your Tailscale user. This is the whole auth story; no passwords in Hopper.
- The client reads the peer list from the LocalAPI (the Rust crate [tslocal](https://docs.rs/crate/tslocal/0.3.1) wraps it) and shows each peer with its OS, online state, and whether a Hopper host answers.
- The stats overlay shows whether the path is direct or via DERP, because a relayed path is the most common cause of bad latency.

What to watch for:

- **DERP relay latency.** When a direct path fails (strict corporate or hotel networks, some CGNAT), traffic goes through a Tailscale relay and adds tens of milliseconds. Fine for office work, poor for games. Peer Relays or a self-hosted DERP near you can help.
- **MTU.** Tailscale's MTU is 1280 bytes. Size QUIC packets for that, or video will fragment and stutter.
- **Dependency.** If Tailscale is down or logged out, Hopper can't connect. A LAN-only fallback (direct IP plus a pre-shared key) is a cheap later addition.
- **Embedding vs. requiring the app.** Requiring the normal Tailscale app on every machine is simplest. Embedding Tailscale inside Hopper (Go's [tsnet](https://pkg.go.dev/tailscale.com/tsnet@v1.98.2)) is possible later but adds a Go component to a Rust codebase and isn't worth it for personal use.

## Trimmed spec

The MVP is one person controlling one of their own computers from another desktop, with it feeling close to local on a home network. Everything below is grouped by when it lands; section numbers refer to the original spec.

| Feature | Original § | When | Notes |
| --- | --- | --- | --- |
| Host as background service, starts at boot | 2B, 15 | MVP | Windows service + per-session helper; macOS LaunchAgent |
| Device list from tailnet, online status, favorites | 3 | MVP | No search, tags or groups; you have a handful of machines |
| Single-monitor video, hardware encode/decode | 5A, 6 | MVP | H.264 first, HEVC once stable |
| Adaptive bitrate and a quality slider | 6 | MVP | Two presets: Sharp text and Smooth motion |
| Keyboard, mouse, scroll, special-key menu | 8, 9 | MVP | Ctrl+Alt+Del via the service on Windows |
| Mac ↔ Windows shortcut mapping | 8 | MVP | One toggle: map Cmd to Ctrl |
| System audio, host to client | 13 | MVP | Opus, stereo |
| Text clipboard sync, both ways | 11 | MVP | Toggle in toolbar |
| Stats overlay (latency, fps, bitrate, encoder, direct/relay) | 20 | MVP | Needed to tune anything |
| Fullscreen, windowed, fit-to-window | 3, 7 | MVP | |
| Multi-monitor: pick or switch monitor | 7 | Phase 2 | Separate windows per monitor later |
| Cursor lock / relative mouse for games | 9 | Phase 2 | |
| Image and file clipboard, drag-and-drop file copy | 11, 12 | Phase 2 | Replaces RDP folder redirection |
| Privacy mode (blank host screen) | 18 | Phase 2 | Windows only at first |
| Multiple simultaneous sessions | 21 | Phase 2 | One window per host |
| Wake-on-LAN | 15 | Phase 2 | Needs an always-on wake relay on the same LAN; see Remote wake |
| Linux host | 2B | Phase 3 | Wayland capture via PipeWire portal |
| Virtual displays at client resolution and refresh | 7 | Phase 3 | Needs a driver; see risks |
| iPad/iOS and Android clients | 10 | Phase 3 | Touch and trackpad modes |
| Game controller forwarding | 14 | Phase 3 | ViGEm-style virtual pad on Windows |
| Microphone to host, 10-bit/HDR, pen pressure | 13, 14 | Later | Only if you need them |
| REST API, CLI, AI agent access | 23, 24 | Later | A small local CLI (`hopper connect <host>`) is cheap; agent access is a separate project |
| Accounts, cloud, relays, NAT traversal | 2C, 2D, 19 | Dropped | Tailscale |
| RDP and VNC | 5B, 5C | Dropped | Use existing clients if ever needed |
| Attended support, links, collaboration, observers | 16, 17 | Dropped | Single user |
| Admin, SCIM, audit logs, billing, licensing | 22, 26 | Dropped | Single user |
| Browser client | 2A | Dropped | Revisit only if a locked-down machine needs it |
| USB redirection | 12 | Dropped | Hard, rarely needed at home |

## Architecture and tech stack

Hopper is two Rust binaries, a host and a client, that share one protocol crate and talk over a single QUIC connection on the tailnet. The video pipeline on the host is the hard part and where most of the time goes.

```
Client (Windows / macOS)                QUIC over Tailscale          Host service (Windows / macOS)
+------------------------------+                                    +-----------------------------------+
| Video: decode + render       | <------- video frames ------------ | Video: capture + encode           |
|  D3D11VA or VideoToolbox     |                                    |  WGC or DXGI, ScreenCaptureKit    |
|  wgpu, no frame queue        |                                    |  NVENC, QSV, AMF, VideoToolbox    |
| Audio playback               | <------- audio ------------------- | Audio: capture + encode           |
|  Opus decode, cpal           |                                    |  WASAPI loopback / SCK, Opus      |
| Input capture                | -------- keyboard + mouse -------> | Input injection                   |
|  raw input, key mapping      |                                    |  SendInput via helper / CGEvent   |
| Device list + clipboard      | <------- clipboard, control -----> | Auth + clipboard                  |
|  peers from LocalAPI, stats  |      (direct, or DERP relay)       |  WhoIs on every connection        |
+------------------------------+                                    +-----------------------------------+
```

Video and audio flow host to client on unreliable QUIC datagrams so a lost packet never stalls newer frames; input and clipboard go on reliable QUIC streams.

| Layer | Choice | Why |
| --- | --- | --- |
| Language | Rust | One codebase for host and client, good native API bindings (`windows-rs`, `objc2`), no GC pauses in the video path |
| Transport | QUIC via [quinn](https://github.com/quinn-rs/quinn), datagrams for media, streams for input | Tailscale already handles NAT and encryption, so WebRTC's ICE/STUN/DTLS stack is dead weight. WebRTC is the choice only if a browser client is ever needed |
| Windows capture | Windows.Graphics.Capture, DXGI Desktop Duplication as fallback | GPU textures with no CPU copy; DXGI is needed for the secure desktop from a SYSTEM service |
| macOS capture | ScreenCaptureKit | The current supported API; gives IOSurface frames and system audio |
| Encode | NVENC, Intel QSV, AMD AMF on Windows; VideoToolbox on macOS. Software x264 as fallback | Hardware encode keeps latency and CPU low. Start with one vendor path you own, add others after |
| Codec | H.264 at MVP, HEVC next, AV1 later where hardware supports it | H.264 decodes everywhere; HEVC gives sharper text per bit |
| Decode + render | D3D11VA / VideoToolbox decode, rendered with wgpu | Render the newest frame immediately, never queue |
| Audio | WASAPI loopback / ScreenCaptureKit audio, Opus via `opus` crate, playback via `cpal` | Low latency, small bitrate |
| Input injection | `SendInput` on Windows, `CGEvent` on macOS | Native APIs; macOS needs Accessibility permission |
| Client UI | Small native shell: device list in egui or Tauri, the session window in winit + wgpu | Keep the hot path out of any webview |
| Service | Windows service (SYSTEM) that launches a helper in the user's session; macOS LaunchAgent | The Windows service can survive logout, lock screen and UAC |
| Tailscale | Local API for peers and `WhoIs` | No extra auth system |

Target numbers to tune against: under 30 ms glass-to-glass on the LAN at 1080p60, about 20 Mbit/s for desktop work. These are goals, not measured figures; Moonlight on the same network is the reference to compare with.

## Build plan

Build the MVP in four milestones, each ending in something you can use, and only start Phase 2 once Hopper has replaced your current tool for a full workday.

| Milestone | Builds | Gate |
| --- | --- | --- |
| M0 Spike | Sunshine + Moonlight benchmark; Rust capture and encode to a file on each host OS | Real-time encode on your GPU |
| M1 Video stream | QUIC over the tailnet, hardware decode + render, stats overlay | Smooth 1080p60 on your LAN |
| M2 Control | Keyboard, mouse, Cmd/Ctrl map, audio, text clipboard, device list, WhoIs auth | Usable for real work |
| M3 Always on (MVP done) | Windows service + session helper; lock screen, UAC, reboot; adaptive bitrate, reconnect | A full workday, unattended |
| Phase 2 Comfort | Multi-monitor, cursor lock, file copy, privacy mode, multiple sessions, remote wake | Order by what you miss most |
| Phase 3 Reach | iPad and Android clients, virtual displays, Linux host, game controllers | Each item is its own project |

1. **M0 Spike.** Run Sunshine + Moonlight over Tailscale between two of your machines and note the latency and quality you get. Then write the smallest Rust program that captures the screen and hardware-encodes it to an .h264 file on each host OS you care about. This proves the capture and encoder bindings before anything else depends on them.
2. **M1 Video stream.** Send those frames over QUIC datagrams on the tailnet; the client decodes and draws them. Add a frame-pacing loop, keyframe-on-request when packets drop, and the stats overlay (latency, fps, bitrate, encoder, direct vs DERP).
3. **M2 Control.** Input events on a reliable stream, injected on the host. Add a special-keys menu, Cmd/Ctrl mapping, Opus audio, text clipboard, the tailnet device list, and the `WhoIs` check. After this milestone Hopper is usable day to day while you sit at your desk.
4. **M3 Always on.** On Windows, a SYSTEM service that starts a capture/input helper in the active console session and follows it across login, lock screen and UAC prompts. On macOS, a LaunchAgent plus a first-run screen that walks through Screen Recording and Accessibility permissions. Add adaptive bitrate from packet-loss and RTT feedback, and automatic reconnect.
5. **Phase 2 and Phase 3.** Pick items from the trimmed spec as you miss them. Mobile clients and virtual displays are each a project of similar size to the MVP.

Rough effort for one person working part-time is a few weeks per milestone, so a usable MVP in about three to four months. This is a guess; M0 will tell you far more than any estimate.

Suggested repo layout: one Cargo workspace with `hopper-proto` (messages, framing), `hopper-host` (capture, encode, inject, service), `hopper-client` (UI, decode, render), and per-OS modules behind `cfg(target_os)` inside host and client.

## Remote wake

A sleeping or powered-off host is not on the tailnet, so the wake has to come from an always-on device on the same LAN that relays the request. Hopper adds a small **wake relay** role for that device.

1. The client sees the host is offline in the device list and shows a Wake button.
2. The client asks the wake relay on the host's LAN (over Tailscale) to wake that host.
3. The relay checks `WhoIs`, then broadcasts a Wake-on-LAN magic packet for the host's MAC address on the LAN.
4. The client polls Tailscale until the host shows online, then connects.

Design details:

- **Relay device.** Anything always on and on the same LAN: a Raspberry Pi, a NAS, a home server, or a router that runs Tailscale (OpenWrt, some UniFi devices). The relay is the same `hopper-host` binary in a `--wake-relay` mode, or a tiny separate binary for a Pi.
- **MAC discovery.** The host records its own wired MAC address and LAN broadcast address while awake and sends them to the client, which stores them per device. No manual entry needed.
- **Picking the relay.** Hosts report their LAN subnet; the client picks a relay that is online and reports the same subnet.
- **Host setup.** Wake-on-LAN must be enabled in BIOS/UEFI and on the network adapter (Windows: "Wake on Magic Packet"; macOS: "Wake for network access"). Ethernet is far more reliable than Wi-Fi; most Wi-Fi adapters can't wake from sleep, and almost none from full shutdown.
- **Windows Fast Startup** often blocks WoL from shutdown; the setup screen should detect it and suggest turning it off.
- **macOS** wakes from sleep via a Bonjour sleep proxy (an Apple TV or HomePod on the LAN) or WoL, but not from full shutdown. Treat Mac hosts as "sleep only".
- **Phase.** Remote wake lands in Phase 2. It is cheap (a few hundred lines) once a relay device exists, but it doesn't help until the MVP is always-on.

## Risks

| Risk | Impact | Mitigation |
| --- | --- | --- |
| macOS permissions (Screen Recording, Accessibility) | Host shows a black screen or ignores input; permissions reset after unsigned rebuilds | Sign with a stable Developer ID from day one; a first-run checklist that detects missing permissions; note that macOS periodically re-prompts for screen recording |
| macOS login window and FileVault | Nothing to capture before a user logs in; after a reboot with FileVault, the Mac is offline until unlocked at the keyboard | Accept for MVP; document that Macs need a logged-in session |
| Windows secure desktop (UAC, Ctrl+Alt+Del, lock screen) | A normal user-mode app can't see or click UAC prompts or the lock screen | SYSTEM service that launches a helper on the active desktop (the approach Sunshine and Parsec use); DXGI capture for the secure desktop; `SendSAS` for Ctrl+Alt+Del |
| Virtual display drivers | Windows needs an Indirect Display Driver (IddCx), which must be signed; macOS has no public API for virtual displays | Reuse an existing open-source IDD (the one in Apollo, or Virtual Display Driver) rather than writing one; on macOS, use a dummy HDMI plug or accept the physical resolution |
| Encoder fragmentation | Different code per GPU vendor, driver bugs | Start with the GPU you own; consider FFmpeg (`ffmpeg-next`) as a single wrapper around NVENC/QSV/AMF/VideoToolbox |
| Latency via DERP relay | Laggy sessions on restrictive networks | Show the path in stats; Peer Relays or a nearby self-hosted DERP |
| Keyboard edge cases | Stuck modifiers, wrong layouts, OS shortcuts captured locally | Send scancodes not characters; release all keys on focus loss; low-level keyboard hook in fullscreen |
| Scope creep | Project stalls before it's usable | Hold the M2 gate: no Phase 2 work until you use Hopper daily |
| Wake-on-LAN reliability | Wake works from sleep but not shutdown, or not over Wi-Fi | Wired hosts; disable Fast Startup; test each machine in M0 |

## Build vs. Sunshine/Moonlight

[Sunshine](https://github.com/LizardByte/Sunshine) (host) with Moonlight (client), running over Tailscale, already delivers low-latency video, input, audio and hardware encoding on Windows, and its fork [Apollo](https://github.com/ClassicOldSong/Apollo) adds virtual displays at the client's resolution. It's free and takes an evening to set up.

Where Hopper still earns its keep:

- **macOS hosts.** Sunshine's macOS support is experimental and hard to install on current Apple Silicon releases ([discussion](https://github.com/LizardByte/Sunshine/discussions/777)).
- **Desktop-first design.** Moonlight is built around game streaming: clipboard, a Mac-style shortcut map, a device list from your tailnet and remote wake are missing or awkward.
- **One tool you own**, shaped around your machines, and a strong learning project.

Recommendation: do M0 with Sunshine/Apollo + Moonlight first. If your hosts are all Windows and it feels good, use it and build only the parts it lacks. If you have a Mac host or want the desktop experience, build Hopper.

## Machines

| Machine | Role | Notes |
| --- | --- | --- |
| PC: Ryzen 7 5800X3D, RTX 3080 12 GB, Windows 10 | Host, M0 starts here | NVENC H.264/HEVC; no AV1 encode on RTX 30. Windows 10 is out of mainstream support, so plan on Windows 11 or ESU |
| Mac mini (Apple Silicon) | Host | VideoToolbox H.264/HEVC; needs Screen Recording + Accessibility; sleep-only for remote wake |
| MacBook Air M2 | Main client | Hardware HEVC decode |
| iPhone 17 | Client, Phase 3 | Touch/trackpad modes |

Every machine encodes or decodes HEVC in hardware, so HEVC can become the default soon after M1.

## Open questions

- [ ] Is there an always-on device on the home LAN for remote wake (Pi, NAS, router)?
- [ ] Is the main use office work, or also gaming and media? This sets the 60 fps vs 120 fps and codec priorities.

## Sources

- [Tailscale LocalAPI client (Go)](https://pkg.go.dev/tailscale.com@v1.90.6/client/local) and [tsnet](https://pkg.go.dev/tailscale.com/tsnet@v1.98.2)
- [tslocal Rust crate](https://docs.rs/crate/tslocal/0.3.1)
- [Sunshine](https://github.com/LizardByte/Sunshine), [Apollo](https://github.com/ClassicOldSong/Apollo), [Sunshine on modern macOS discussion](https://github.com/LizardByte/Sunshine/discussions/777)
