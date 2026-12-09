# M2: keyboard, mouse, clipboard and sound

The client's keyboard and mouse now control the host while a session is open, copied text moves between the two machines, and the host's sound plays on the client.

## How it works

- **Keys travel by position** as USB HID usages (`hopper_proto::hid`), not as characters. The host's own keyboard layout turns them into characters, exactly as if the keyboard were plugged into it. Auto-repeat comes from the client.
- **Command and Ctrl swap** between a Mac and a PC (Settings → Keyboard and mouse, on by default), so ⌘C on the MacBook is Ctrl+C on the PC. The host OS comes from Tailscale; with `--connect` nothing is swapped.
- **The mouse is absolute**: the position inside the picture, 0..1, is mapped onto the streamed display. Clicks on the client's toolbar or the black bars stay local. Scrolling is in "lines" (one PC wheel notch); trackpad scrolling is smooth on both hosts.
- **Nothing stays stuck**: the host tracks what the session holds down and releases it when the client loses focus, turns Control off, disconnects, or the connection drops.
- Input rides the reliable control stream, so it arrives complete and in order.

Host side:

| Host | API | Notes |
| --- | --- | --- |
| Windows | `SendInput`, scan codes, absolute mouse on the primary monitor | Can't reach windows of programs running as administrator (unless `hopper-host` is), UAC prompts or the lock screen. Ctrl+Alt+Del can't be injected at all. |
| macOS | `CGEvent` posted at the HID level | Needs **Accessibility** permission for the app running `hopper-host` (e.g. Terminal). Without it the session is view-only and the host log says so. |

## Clipboard

Text only, both ways, up to 1 MB (Settings → Keyboard and mouse → Share the clipboard, on by default).

- **Mac → PC**: what you copied on the Mac is sent when the session starts, whenever the Hopper window comes back to the front, and right before ⌘V into the PC.
- **PC → Mac**: the host checks its clipboard twice a second; new text lands on the Mac's clipboard straight away.
- Nothing echoes back, and the PC's old clipboard isn't pushed onto the Mac when you connect.
- Line endings are converted (`\r\n` on Windows, `\n` on macOS).

## Sound

The host's system sound (what its speakers would play) plays on the client. Settings → Streaming → "Play the host's sound" turns it off.

- **Capture**: WASAPI loopback of the PC's default output device; ScreenCaptureKit on a Mac host (same Screen Recording permission as video, the Hopper app's own sound excluded).
- **Codec**: Opus, 48 kHz stereo, 10 ms packets at 128 kbit/s, using [opus-rs](https://crates.io/crates/opus-rs), a pure-Rust port of libopus, so nothing extra (CMake, C libraries) is needed to build.
- **Transport**: QUIC datagrams like video, numbered so the client can tell loss (concealed by Opus) from silence. Protocol version 3: both machines need this build.
- **Playback**: about 40 ms buffered. If it runs dry it goes quiet and refills; if it builds past 120 ms the oldest sound is dropped so the delay never grows. The stats overlay's **Audio** row shows the buffer, concealed packets, underruns and the output device.
- `--test-pattern` beeps at 440 Hz at the start of every second, for checking sound without capture.

## In the session window

- **Control** (toolbar) turns input on and off. Off = view only.
- **Keys** sends shortcuts your own computer keeps for itself: Windows key, Alt+Tab, Alt+F4, Task Manager on a PC; ⌘Tab, Spotlight, Mission Control, Force Quit on a Mac.
- **Ctrl+Alt+Shift+S** toggles the stats overlay and **Ctrl+Alt+Shift+F** full screen (Ctrl+Option+Shift on a Mac). F1 and F11 go to the host while Control is on, and work locally when it's off.

Known limits: ⌘Tab, ⌘Space and Cmd+Q on the Mac client are taken by macOS (use the Keys menu); Caps Lock and Num Lock state isn't synced; relative mouse for games (pointer lock) comes later.

## Test it: PC → MacBook Air

1. **PC**: `git pull`, then run the host as before (`cargo run --release -p hopper-host`) from a normal, non-administrator terminal.
2. **MacBook Air**: `git pull`, `cargo run --release -p hopper-client`, then **Connect** to the PC.
3. Check:
   - The PC cursor follows the Mac's pointer inside the picture; click, double-click, right-click and drag a window.
   - Scroll a long page with the trackpad, both directions, and sideways.
   - Open Notepad and type; try Shift, Backspace, arrows, Home/End.
   - ⌘A, ⌘C, ⌘V in Notepad act as Ctrl+A/C/V.
   - Copy a sentence in a Mac app, click back into Hopper, ⌘V in Notepad: it pastes. Copy text in Notepad, then ⌘V in a Mac app: it pastes there too.
   - **Keys → Start menu** opens the Start menu; **Keys → Switch window** switches.
   - Hold a key, then ⌘Tab away on the Mac: the key stops repeating on the PC.
   - Turn **Control** off: the PC ignores the Mac's keyboard and mouse.
   - Play a video on the PC: the sound comes out of the Mac. The overlay's Audio row should show about 40 ms buffered and underruns staying near 0.
4. If something misbehaves, run the host with `RUST_LOG=debug` and note what you pressed.

A Mac host works the same; the first session asks for Accessibility permission. Allow it in System Settings → Privacy & Security → Accessibility, then reconnect (restart `hopper-host` if it still says view-only).
