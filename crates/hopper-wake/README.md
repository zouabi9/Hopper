# hopper-wake

Remote wake for Hopper. A sleeping or powered-off machine is not on the tailnet, so something
that *is* awake on the same home LAN has to send the Wake-on-LAN packet for it. This crate is
that something:

- **`hopper-wake-relay`** runs on an always-on device on the home LAN (the Mac mini for now;
  a Raspberry Pi, NAS or home server also works). It listens **only on its Tailscale address**,
  checks every caller with `tailscale whois`, and broadcasts a magic packet for the host asked for.
- **`hopper-wake`** is the CLI you run from anywhere on your tailnet to trigger it.

```
laptop (anywhere)  --tailnet-->  relay (home LAN, always on)  --LAN broadcast-->  PC / Mac (asleep)
hopper-wake wake pc               whois check, then magic packet                  wakes, rejoins tailnet
```

It is a member of the Hopper workspace, and the client's Wake button will speak the same
protocol. To build only this crate: `cargo build --release -p hopper-wake` from the repo root
(binaries land in `target/release/`).

## Use

```sh
export HOPPER_WAKE_RELAY=mac-mini    # the relay's MagicDNS name or 100.x address
hopper-wake list                     # hosts the relay knows
hopper-wake wake pc                  # send the packet
tailscale ping pc                    # wait for it to come back (10-40 s from sleep, longer from off)

hopper-wake send AA:BB:CC:DD:EE:FF   # no relay: send directly, when you're on the LAN yourself
```

## Security model

- The relay binds to its Tailscale IP only (it refuses to start on any other address), so the
  LAN and internet can't reach it.
- Every connection is identified with `tailscale whois` before anything it sends is read. Only
  the logins in `allowed_users` get in; by default that's the Tailscale user the relay device
  itself is logged in as. Tagged devices have no user, so set `allowed_users` explicitly for a
  tagged relay.
- The worst an allowed caller can do is wake one of the configured machines. Requests are one
  short JSON line, capped at 1 KB, with 5 s timeouts and at most 16 connections at once.
- If you use Tailscale ACLs, allow your devices to reach the relay on TCP 9009.

## Install the relay

The relay device needs Tailscale installed and logged in, and must be on the **same LAN** as
the machines to wake, ideally on Ethernet. The current plan is the **Mac mini**; Linux steps
(Raspberry Pi, NAS) are below for later.

### macOS (Mac mini)

1. **Keep it awake.** System Settings > Energy: turn on **Prevent automatic sleeping when the
   display is off** and **Start up automatically after a power failure**. A sleeping relay can't
   wake anything.
2. **Keep Tailscale running.** In the Tailscale menu bar app, turn on **Launch at login**. The
   Tailscale app only runs while you're logged in, so after a power cut the relay is down until
   someone logs in. Turning on automatic login (Users & Groups, not available with FileVault) or
   running Homebrew's `tailscaled` as a system daemon avoids that.
3. **Build and install** (needs Rust from [rustup.rs](https://rustup.rs)):

   ```sh
   git clone https://github.com/zouabi9/hopper && cd hopper
   cargo build --release -p hopper-wake
   sudo mkdir -p /usr/local/bin && sudo cp target/release/hopper-wake-relay target/release/hopper-wake /usr/local/bin/
   ```

4. **Configure.** Find the Mac mini's LAN IP with `ipconfig getifaddr en0`, then:

   ```sh
   mkdir -p ~/.config/hopper
   cp crates/hopper-wake/contrib/relay.example.toml ~/.config/hopper/wake-relay.toml
   open -e ~/.config/hopper/wake-relay.toml   # set broadcast, source, and the PC's MAC
   hopper-wake-relay --config ~/.config/hopper/wake-relay.toml --check
   ```

   On a Mac, set `broadcast` to your subnet broadcast (e.g. `192.168.1.255`) and `source` to
   the Mac mini's LAN IP, so the packet goes out on the LAN and not over the tailnet. `--check`
   prints the Tailscale CLI it found; if it finds none, set `tailscale` in the config (or use
   **Install CLI** in the Tailscale app's settings).

5. **Start at login:**

   ```sh
   sed "s|__HOME__|$HOME|g" crates/hopper-wake/contrib/com.hopper.wake-relay.plist > ~/Library/LaunchAgents/com.hopper.wake-relay.plist
   launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.hopper.wake-relay.plist
   tail -f ~/Library/Logs/hopper-wake-relay.log   # every request is logged with caller and result
   ```

   To restart after a config change: `launchctl kickstart -k gui/$(id -u)/com.hopper.wake-relay`.

6. **Firewall.** If the macOS firewall is on, allow the relay in:
   `sudo /usr/libexec/ApplicationFirewall/socketfilterfw --add /usr/local/bin/hopper-wake-relay --unblockapp /usr/local/bin/hopper-wake-relay`.

### Linux (Raspberry Pi, NAS, home server)

Build on the device (a Pi 4/5 takes a few minutes) or cross-compile with
[cross](https://github.com/cross-rs/cross) (`--target aarch64-unknown-linux-gnu` for 64-bit Pi
OS, `armv7-unknown-linux-gnueabihf` for 32-bit):

```sh
cargo build --release -p hopper-wake    # from the repo root
sudo install target/release/hopper-wake-relay /usr/local/bin/
sudo mkdir -p /etc/hopper
sudo cp crates/hopper-wake/contrib/relay.example.toml /etc/hopper/wake-relay.toml   # then add each machine's MAC
hopper-wake-relay --config /etc/hopper/wake-relay.toml --check

sudo cp crates/hopper-wake/contrib/hopper-wake-relay.service /etc/systemd/system/
sudo systemctl enable --now hopper-wake-relay
journalctl -u hopper-wake-relay -f
```

If `255.255.255.255` doesn't reach your machines, set `broadcast` to the subnet broadcast and
`source` to the relay's LAN IP.

## Set up the machines to wake

Wake-on-LAN must be on in three places: firmware, network adapter, and OS. **Use Ethernet.** Most
Wi-Fi adapters can't wake from sleep and almost none from shutdown. Note each machine's **wired**
adapter MAC for the config.

### Windows 10 PC

1. **Turn off Fast Startup.** With it on, "Shut down" is really a hibernate that often leaves the
   NIC unable to wake. Control Panel > Hardware and Sound > Power Options > *Choose what the power
   buttons do* > *Change settings that are currently unavailable* > untick **Turn on fast startup**.
   (Or, from an admin prompt, `powercfg /h off`, which also disables hibernation.)
2. **Network adapter.** Device Manager > Network adapters > your Ethernet adapter > Properties:
   - *Power Management*: tick **Allow this device to wake the computer** and
     **Only allow a magic packet to wake the computer**.
   - *Advanced*: set **Wake on Magic Packet** to Enabled. If listed, also enable
     **Shutdown Wake-On-Lan** / **Wake from shutdown**, and disable **Energy Efficient Ethernet**
     and **Green Ethernet**, which can drop the link while off.
3. **BIOS/UEFI.** Enable the setting your board uses for waking from the NIC; names vary:
   *Wake on LAN*, *Power On By PCI-E*, *Resume by PCI-E Device*, *PME Event Wake Up*. Turn
   **ErP / EuP Ready** off, because it cuts standby power to the NIC.
4. **Find the MAC:** `getmac /v` (the *Physical Address* of the Ethernet connection).
5. **Test** from the LAN first: put the PC to sleep, then `hopper-wake send <MAC>` from another
   machine. Then try from full shutdown.

### Macs

Macs wake from **sleep only**, never from shutdown. Leave them asleep rather than shut down.
While the Mac mini is the relay it stays awake, so this only matters for the MacBook Air, or for
the Mac mini if the relay later moves to another device.

1. **Mac mini:** System Settings > Energy > turn on **Wake for network access**. Use Ethernet.
2. **MacBook Air:** System Settings > Battery > Options > **Wake for network access** (only
   applies on the power adapter). The Air has no Ethernet port, so waking over Wi-Fi relies on a
   Bonjour sleep proxy (an Apple TV or HomePod on the LAN) and is not guaranteed. A USB-C Ethernet
   adapter left plugged in on the charger is more reliable.
3. **Find the MAC:** `ifconfig en0 | grep ether` (on a Mac mini `en0` is Ethernet; check
   System Settings > Network > Ethernet > Details > Hardware if unsure).
4. While asleep a Mac may still briefly show online in Tailscale; `tailscale ping` tells you if it
   is really answering.
