# Client app

`hopper` (crate `crates/hopper-client`) is the desktop app you run on the MacBook Air (or any Mac or Windows PC) to see your machines and, from M1, connect to them.

![Machines](img/client-machines.png)

## What it does today

- **Machines.** Your own Windows and macOS machines from the local Tailscale API (`hopper-tailscale`), with online status, OS, Tailscale address and path: *Direct* (green), *Relay* or *Peer relay* (amber, adds latency) or *Idle* (no traffic yet). Offline machines show when they were last seen. Refreshes every 5 s by default.
- **Wake.** Offline machines the wake relay knows get a Wake button. It asks the `hopper-wake` relay to send the magic packet, then shows "Waking…" until the machine comes online (or 2 minutes pass).
- **Connect.** Enabled for online machines that can host. Opens a session view of that machine's screen with a stats overlay (see [m1-streaming.md](m1-streaming.md)). `--connect 100.x.y.z` connects straight away.
- **Settings.** Stream size and frame rate, stats overlay on/off, wake relay address (with a Check button), which relay entry wakes which machine (matched by name automatically), refresh interval, show every tailnet device, and light/dark/system theme. Saved to `client.json` in the OS config folder.

The app uses the Hopper icon from `assets/icon` for its window, and `build.rs` embeds `hopper.ico` into the Windows exe.

Run `cargo run -p hopper-client -- --demo` (or set `HOPPER_DEMO=1`) to try the UI with sample machines and no Tailscale or relay.

![Settings](img/client-settings.png)

## Why egui

The plan already called for "a small native shell: device list in egui or Tauri, the session window in winit + wgpu". The client uses **egui via eframe, on its wgpu renderer**:

- **One GPU stack for UI and video.** eframe already draws with wgpu on winit. The M1 session window can upload decoded frames (or import the VideoToolbox / D3D11 surfaces) as a wgpu texture and draw them through an `egui_wgpu` paint callback in the same device and swapchain, with egui overlays (stats, toolbar) on top. No second renderer, no copy across a process or webview boundary.
- **Tauri** would put the UI in a webview. The device list would be fine, but the video surface would need either a native child window composited next to the webview or frames pushed into the page, which adds latency and a JS/Rust split for a one-person app.
- **Slint** is a good native toolkit, but importing external GPU textures is less mature there, and its declarative `.slint` language is another thing to maintain. egui keeps everything in Rust in one crate.
- egui's trade-off is a less "native" look and immediate-mode redraws. Neither matters much for a small dashboard, and egui only repaints on input or when the worker thread has news.

Tailscale and wake-relay calls run on a Tokio worker thread (`backend.rs`); the UI never blocks on the network.

## Not yet

- iPhone: egui on iOS is not worth it; a phone client would be a separate SwiftUI app later (Phase 3).
- Host status / tray UI on the host machines.
- macOS app bundle (using `assets/icon/hopper.icns`) and signing, and a Windows installer.
