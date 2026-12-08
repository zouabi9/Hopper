# hopper-wake

Remote wake for Hopper. A sleeping or powered-off machine is not on the tailnet, so something
that *is* awake on the same home LAN has to send the Wake-on-LAN packet for it. This crate is
that something:

- **`hopper-wake-relay`** runs on an always-on device on the home LAN (a Raspberry Pi, NAS,
  home server, or a router that runs Tailscale). It listens **only on its Tailscale address**,
  checks every caller with `tailscale whois`, and broadcasts a magic packet for the host asked for.
- **`hopper-wake`** is the CLI you run from anywhere on your tailnet to trigger it.

```
laptop (anywhere)  --tailnet-->  relay (home LAN, always on)  --LAN broadcast-->  PC / Mac (asleep)
hopper-wake wake pc               whois check, then magic packet                  wakes, rejoins tailnet
```

It is a standalone crate for now. When the Hopper workspace lands it can join as a member
unchanged, and the client's Wake button will speak the same protocol.

## Use

```sh
export HOPPER_WAKE_RELAY=pi          # the relay's MagicDNS name or 100.x address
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

Needs Tailscale installed and logged in on the relay device, and that device wired (or Wi-Fi)
on the **same LAN** as the machines to wake.

### Build

On the device itself (simplest; a Pi 4/5 takes a few minutes):

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
git clone https://github.com/zouabi9/hopper && cd hopper/crates/hopper-wake
cargo build --release
sudo install target/release/hopper-wake-relay /usr/local/bin/
```

Or cross-compile from another machine with [cross](https://github.com/cross-rs/cross):

```sh
cross build --release --target aarch64-unknown-linux-gnu     # 64-bit Raspberry Pi OS, most NAS/routers on ARM64
cross build --release --target armv7-unknown-linux-gnueabihf # 32-bit Raspberry Pi OS
```

### Configure and start (Linux with systemd)

```sh
sudo mkdir -p /etc/hopper
sudo cp contrib/relay.example.toml /etc/hopper/wake-relay.toml
sudo nano /etc/hopper/wake-relay.toml           # add each machine's wired MAC address
hopper-wake-relay --config /etc/hopper/wake-relay.toml --check   # prints listen address, users, hosts

sudo cp contrib/hopper-wake-relay.service /etc/systemd/system/
sudo systemctl enable --now hopper-wake-relay
journalctl -u hopper-wake-relay -f              # every request is logged with caller and result
```

If `255.255.255.255` doesn't reach your machines (some routers or multi-interface devices),
set `broadcast` to the subnet broadcast, e.g. `192.168.1.255`, and `source` to the relay's LAN IP.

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

### Macs (Mac mini, MacBook Air)

Macs wake from **sleep only**, never from shutdown. Leave them asleep rather than shut down.

1. **Mac mini:** System Settings > Energy > turn on **Wake for network access**. Use Ethernet.
2. **MacBook Air:** System Settings > Battery > Options > **Wake for network access** (only
   applies on the power adapter). The Air has no Ethernet port, so waking over Wi-Fi relies on a
   Bonjour sleep proxy (an Apple TV or HomePod on the LAN) and is not guaranteed. A USB-C Ethernet
   adapter left plugged in on the charger is more reliable.
3. **Find the MAC:** `ifconfig en0 | grep ether` (on a Mac mini `en0` is Ethernet; check
   System Settings > Network > Ethernet > Details > Hardware if unsure).
4. While asleep a Mac may still briefly show online in Tailscale; `tailscale ping` tells you if it
   is really answering.
