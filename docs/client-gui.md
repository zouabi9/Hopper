# Client app

`hopper` (crate `crates/hopper-client`) is the desktop app you run on the MacBook Air (or any Mac or Windows PC) to see your machines and connect to them. It is also the host: one app per machine both connects out and lets your other machines in.

![Machines](img/client-machines.png)

## What it does today

- **Machines.** Your own Windows and macOS machines from the local Tailscale API (`hopper-tailscale`), with online status, OS, Tailscale address and path: *Direct* (green), *Relay* or *Peer relay* (amber, adds latency) or *Idle* (no traffic yet). Offline machines show when they were last seen. Refreshes every 5 s by default.
- **Wake.** Your offline Windows and macOS machines get a Wake button. It asks the `hopper-wake` relay to send the magic packet, then shows "Waking…" until the machine comes online. After 2 minutes without it, the card says *Didn't wake up*, with what to check (mostly: Wake-on-LAN needs Ethernet; a PC on Wi-Fi usually can't be woken). When the button can't work it stays visible but disabled, and its tooltip says why: no relay, relay not answering, or no relay entry for that machine.
- **Finding the relay.** With no relay set, the app asks each of your other online machines (Macs first) for its host list on TCP 9009 and uses the first that answers. Settings › *Wake relay* › *Find* does it again.
- **Connect.** Enabled for online machines that can host. Opens a session view of that machine's screen with a stats overlay (see [m1-streaming.md](m1-streaming.md)). `--connect 100.x.y.z` connects straight away.
- **Hosting.** Settings › *This machine* › "Let my other machines control this one" runs the host (`hopper_host::service`) inside the app on its own thread, the same code as `hopper-host`. Only devices signed in to your Tailscale account get in (WhoIs). The status bar shows the host state (*Hosting as pc*, *Host not running* with the reason, or the Screen Recording hint on macOS); if Tailscale isn't up yet it retries every 10 s. While hosting, the window's close button hides the window instead of quitting so the machine stays reachable (*Keep hosting when the window is closed*, on by default). *Quit Hopper* in the tray menu or the status bar quits.
- **Menu bar / tray icon** (macOS and Windows, `tray.rs`). The icon stays while Hopper runs, and is the way back to a hidden window. Its menu shows the host state and who is connected, with *Disconnect*, a hosting on/off toggle, *Open Hopper* and *Quit Hopper*. On macOS it's a template icon that fills its screen while someone is connected, and the Dock icon goes away while the window is hidden. On Windows a left click opens the window, the right button opens the menu, and a green dot marks a connected client.
- **Who's connected.** While hosting, the status bar and Settings › *This machine* show which machine is controlling this one and for how long, with a *Disconnect* button (the client sees "the host ended the session"). It comes from `hopper_stream::host::Viewers`, which `HostHandle::viewers()` exposes.
- **Colours.** Hosts send BT.709 limited range: the Windows host converts with BT.709 and the Mac host asks ScreenCaptureKit for sRGB with the BT.709 matrix and tags the stream. The Windows/Linux software decoder converts with BT.709 too (OpenH264's own `write_rgba8` assumes BT.601, which shifted reds and greens).
- **Start at login** (Settings › *This machine*). Writes a LaunchAgent (`~/Library/LaunchAgents/dev.hopper.Hopper.plist`) on macOS or the `Hopper` value under `HKCU\…\CurrentVersion\Run` on Windows, starting `hopper --background`: no window, only the tray icon, hosting if hosting is on. If you move or rebuild Hopper, the next launch repoints it.
- **One copy at a time.** Opening Hopper while it already runs brings the running window forward (the first copy listens on loopback TCP 47309). `--demo` and `--connect` skip this.
- **Headless host.** `hopper --host [options]` hosts with no window, for an always-on machine like the Mac mini or a Windows service. On a Mac, run it from the LaunchAgent in `crates/hopper-client/contrib/dev.hopper.host.plist` (install steps inside): macOS then checks Screen Recording and Accessibility for the `hopper` binary itself. Started from a terminal, it inherits that terminal app's permissions instead (Terminal, or the Claude app for a remote shell), and without Accessibility every session is view-only. It takes the same options as `hopper-host`, which stays as a separate binary for scripts.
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
- macOS app bundle (using `assets/icon/hopper.icns`) and signing, and a Windows installer.
