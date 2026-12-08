# M0 spike: capture and encode

Goal: prove that Rust can capture the screen and hardware-encode it fast enough on each host, and get a latency bar to beat.

## Machines

| Machine | Role | Capture | Encoder |
| --- | --- | --- | --- |
| PC: Ryzen 7 5800X3D, RTX 3080 12 GB, Windows 10 | Host | Windows.Graphics.Capture (DXGI fallback) | NVENC: H.264, HEVC (no AV1 encode on RTX 30) |
| Mac mini M6 | Host | ScreenCaptureKit | VideoToolbox: H.264, HEVC |
| MacBook Air M2 | Client | | VideoToolbox decode: H.264, HEVC |
| iPhone 17 | Client (Phase 3) | | VideoToolbox decode |

Start on the PC: NVENC is the most mature path and Sunshine gives a direct comparison. The Mac mini host is where Hopper adds the most over existing tools, so it is the second M0 target.

## Step 1: baseline with Sunshine + Moonlight

1. Install Tailscale on the PC and the MacBook Air, signed into the same account.
2. Install [Sunshine](https://github.com/LizardByte/Sunshine) (or [Apollo](https://github.com/ClassicOldSong/Apollo)) on the PC and Moonlight on the MacBook Air.
3. In Moonlight, add the PC by its Tailscale name or 100.x address.
4. Stream the desktop at 1080p60, open Moonlight's stats overlay, and note the network latency, decode time and frame drops. Do it on home Wi-Fi, and once from outside (phone hotspot).
5. Run `tailscale status` and `tailscale ping <pc-name>` from the Mac to see if the path is direct or via DERP.

## Step 2: run the Rust spike

On each host, with [Rust](https://rustup.rs) installed:

```
git clone https://github.com/zouabi9/Hopper && cd Hopper
cargo run --release -p hopper-host --example m0_capture -- 10 h264
cargo run --release -p hopper-host --example m0_capture -- 10 hevc
```

Play a 60 fps video or drag a window around while it runs: capture only produces frames when the screen changes.

- **Windows** prints average fps, frame interval and encoder-submit time percentiles, and writes `m0_capture.mp4`. Open it to check quality.
- **macOS** prints average fps, frame interval, encoder-submit time and full encode latency (submit until the encoded frame comes back), and writes `m0_capture.h264` or `m0_capture.hevc`. See "Running on the Mac" below.

Pass: about 60 fps average, p95 frame interval under ~20 ms, encoder submit p95 well under 16 ms.

## Running on the Mac

Needs macOS 14 or newer (both the Mac mini and the MacBook Air qualify) and Apple Silicon for the hardware encoder.

1. Install the Xcode command line tools if you haven't: `xcode-select --install`.
2. Install Rust: `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh`, then open a new terminal.
3. Get the code and run it:
   ```
   git clone https://github.com/zouabi9/Hopper && cd Hopper
   cargo run --release -p hopper-host --example m0_capture -- 10 h264
   ```
   Until the spike is merged to `main`, run `git checkout <branch>` right after cloning, with the branch named in the pull request.
4. The first run stops with "Screen Recording permission is missing" and macOS shows a prompt. Open System Settings > Privacy & Security > Screen & System Audio Recording, turn on your terminal app (Terminal, iTerm, Ghostty...), then **quit and reopen the terminal** and run the command again. macOS only applies the permission to a fresh process.
5. While it runs, play a 60 fps video full screen or drag a window around. Capture only delivers frames when something changes.
6. Run it once more with `hevc` in place of `h264`.
7. Check the output: `ffplay m0_capture.h264` (from `brew install ffmpeg`), or open it in VLC or IINA. QuickTime does not open raw `.h264` files; to get an `.mp4` it can play, run `ffmpeg -framerate 60 -i m0_capture.h264 -c copy m0_capture.mp4`.

What to look for:
- `encoder: VideoToolbox hardware, low-latency rate control on`. If it says off, or prints warnings, paste them into the results table.
- An error mentioning `-12908` means VideoToolbox found no hardware encoder for the settings. Paste the full output.
- `encode latency` p95 is the number that matters most for remote desktop; a few milliseconds is what Apple Silicon should manage at 1440p60.

Troubleshooting: if it prints the permission error even after you allowed it, remove the terminal from the list with the minus button, add it back, and restart the terminal.

## Optional: FFmpeg cross-check

If the Rust numbers look off, FFmpeg shows what the hardware can do on its own:

```
# Windows (PC)
ffmpeg -f lavfi -i ddagrab=framerate=60 -c:v h264_nvenc -preset p1 -tune ull -t 10 nvenc.mp4

# macOS
ffmpeg -f avfoundation -framerate 60 -i "1" -c:v hevc_videotoolbox -realtime 1 -t 10 vt.mp4
```

## Paste results here

| Machine | Codec | Avg fps | Interval p95 | Encode p95 (submit / latency on Mac) | Notes |
| --- | --- | --- | --- | --- | --- |
| PC | H.264 | | | | |
| PC | HEVC | | | | |
| Mac mini M6 | H.264 | | | | |
| Mac mini M6 | HEVC | | | | |
| MacBook Air M2 | H.264 | | | | |
