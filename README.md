# arctis-rs

A lightweight, pure-Rust rewrite of **Arctis Sound Manager** for Linux — combining SteelSeries Arctis Nova 5 USB HID control, PipeWire virtual mixer channels, Sonar parametric EQ & ClearCast mic processing, event-driven app routing, a native Waybar/SNI system tray icon, a fast CLI, and a native Wayland GPU desktop UI.

## Upstream Authorship & Attribution

`arctis-rs` is a Rust rewrite implementing the device protocol, PipeWire topology, config schema, and D-Bus API authored by:

- **[@loteran](https://github.com/loteran)** — author of [Arctis-Sound-Manager](https://github.com/loteran/Arctis-Sound-Manager) (`GPL-3.0-or-later`), who authored the Sonar PipeWire filter-chain architecture, HeSuVi 7.1 spatial layout, SteelSeries Arctis Nova 5 `/dev/hidraw` push-event & parametric hardware EQ reverse-engineering, and `~/.config/arctis_manager/` configuration formats.
- **Giacomo Furlan ([@elegos](https://github.com/elegos))** — author of [Linux-Arctis-Manager](https://github.com/elegos/Linux-Arctis-Manager) (`GPL-3.0-or-later`), who authored the original Linux SteelSeries Arctis daemon, device protocol definitions, and D-Bus service architecture (`name.giacomofurlan.ArctisManager.Next`).

This project is released under the same **GPL-3.0-or-later** license.

---

## Why a Rust Rewrite?

| Component | Python / PySide6 ASM | `arctis-rs` (Rust) |
|---|---|---|
| Background processes | 4 (`asm-daemon`, `asm-router`, `asm-stream-guard`, `asm-gui --systray`) | **1 (`arctis-rs-daemon`)** |
| Idle background RAM | ~200–470 MB RSS (incl. Qt6 tray) | **~8 MB RSS** (~24 MB CGroup incl. 4× `pw-loopback`) |
| Idle background CPU | Polling loops | **~0.0% CPU** (event-driven `poll(2)` + `pactl subscribe`) |
| Desktop UI | PySide6 / Qt6 (~300 MB) | Native GPU Wayland/X11 `egui` (`0 MB` when closed to tray) |
| Drop-in compatibility | Native | 100% compatible with `~/.config/arctis_manager/` and D-Bus API |

---

## Screenshots

### Mixer & Active App Streams
![Mixer and Apps](docs/screenshots/mixer.png)

### Nova 5 Headset Hardware Controls & Firmware EQ
![Nova 5 Headset](docs/screenshots/headset.png)

### Sonar 10-Band Parametric EQ, Macros & HeSuVi 7.1 Spatial
![Sonar EQ](docs/screenshots/eq.png)

### Sonar Micro (ClearCast AI RNNoise, Noise Gate, Compressor & Voice EQ)
![Mic Processing](docs/screenshots/mic.png)

### PipeWire Graph Health & Pinned App Routing
![Routing and Health](docs/screenshots/routing.png)

---

## Features

- **Direct `/dev/hidraw*` SteelSeries Nova 5 (`1038:2232` / `2253` / `2255` / `2264`) transport:**
  - Keeps the kernel HID driver bound (no `libusb` detaching).
  - Zero periodic 2-second polling (avoids firmware audio crackles); uses passive `poll(2)` on interface 3 & 5 for live push updates (`0xB7` battery %, `0xB9` power on/off, `0xBB` charging state, `0x45` ChatMix).
  - Full hardware settings: Sidetone (`0–10`), Mic Hardware Gain (`0–15`), Mic Mute LED Brightness (`Off`/`Low`/`Medium`/`High`), 2.4 GHz Wireless Mode (`Speed`/`Range`), Auto-Off timer (`Never`–`90m`), EU Volume Limiter, and 10-band on-headset parametric EQ (`0xA5` / `0x33`).
  - Automatically replays your saved YAML settings whenever the headset powers on or reconnects.
- **PipeWire Virtual Mixer & Instant Output Switching:**
  - Supervises `pw-loopback` virtual sinks (`Arctis_Game` 8ch, `Arctis_Chat` 2ch, `Arctis_Media` 8ch, optional `Arctis_Aux` 8ch).
  - Applies default profile volumes from `~/.config/arctis_manager/profiles/default.json` on startup (defaults to Game `75%`, Media `75%`, Chat `100%`, Aux `100%`).
  - Instant per-channel or global switching between headset and external speakers via `pw-link` without restarting PipeWire or dropping streams.
- **Sonar EQ & Mic DSP (`libpipewire-module-filter-chain`):**
  - Generates ASM-compatible `sonar-{game,chat,media,aux,micro}-eq.conf` and updates HeSuVi 7.1 spatial immersion gain.
  - Mic chain supports ClearCast AI Noise Cancellation (`librnnoise_ladspa.so`), Noise Gate (`gate_1410.so`), Voice Compressor (`sc4m_1916.so`), and 10-band parametric EQ.
- **Event-Driven App Router & Stream Guard:**
  - Subscribes to `pactl subscribe` to route games (`Arctis_Game`), Discord/voice (`Arctis_Chat`), and browsers/video (`Arctis_Media`) automatically while respecting and saving `~/.config/arctis_manager/routing_overrides.json`.
  - Stream Guard unlinks non-allowed channels from Discord screen-share captures.
- **Native Waybar / SNI System Tray (`ksni`):**
  - Runs inside `arctis-rs-daemon` with zero Qt/GTK overhead.
  - Shows live Nova 5 status & battery % tooltip, left-click opens/focuses `arctis-rs-ui`, right-click switches output or repairs audio links.
- **100% D-Bus Compatible (`zbus`):**
  - Owns `name.giacomofurlan.ArctisManager.Next` exporting `/Status`, `/Config`, and `/Settings`, so external controllers, widgets, and scripts continue working unchanged.

---

## Prerequisites

- **Rust toolchain** (`cargo`, `rustc` 1.85+ / edition 2024)
- **PipeWire** (`pipewire`, `pipewire-pulse`, `wireplumber`, `filter-chain.service`, `pw-loopback`, `pw-link`, `pactl`)
- **LADSPA plugins (optional, for Sonar Micro & Smart Volume):**
  - `noise-suppression-for-voice` (`/usr/lib64/ladspa/librnnoise_ladspa.so`)
  - `swh-plugins` (`/usr/lib64/ladspa/gate_1410.so`, `/usr/lib64/ladspa/sc4m_1916.so`)
- **udev permissions** for SteelSeries HID (`1038:2232` etc. with `TAG+="uaccess"` on `/dev/hidraw*`). Example `/etc/udev/rules.d/70-steelseries-arctis-uaccess.rules`:
  ```udev
  KERNEL=="hidraw*", ATTRS{idVendor}=="1038", MODE="0660", TAG+="uaccess"
  ```

---

## Install & Quick Start

```bash
git clone https://github.com/aronlabs/arctis-rs.git
cd arctis-rs
./install.sh
```

`install.sh` builds optimized release binaries, installs `arctis-rs-daemon`, `arctis-rs-cli`, and `arctis-rs-ui` into `~/.local/bin/`, installs and enables `~/.config/systemd/user/arctis-rs-daemon.service`, and adds the desktop launcher.

### Migrating from Python Arctis Sound Manager

If you already have Python `arctis-sound-manager` installed and want an instant toggle between Rust and Python (preserving all `~/.config/arctis_manager/` configs and filter chains):

```bash
./switch-arctis.sh rust     # disable Python ASM units & start arctis-rs-daemon
./switch-arctis.sh python   # revert back to Python ASM anytime
./switch-arctis.sh status
```

### CLI Usage

```bash
arctis-rs-cli status                  # live Nova 5 battery, power, and PipeWire graph health
arctis-rs-cli settings                # dump current hardware & general settings
arctis-rs-cli set sidetone 7          # set Nova 5 sidetone (0..10)
arctis-rs-cli set mic-vol 15          # set Nova 5 mic hardware gain (0..15)
arctis-rs-cli set mic-led high        # off | low | med | high
arctis-rs-cli set auto-off 15         # never | 1 | 5 | 10 | 15 | 30 | 45 | 60 | 90
arctis-rs-cli set wireless speed      # speed | range
arctis-rs-cli output headset          # switch all channels to Nova 5
arctis-rs-cli output speakers         # switch all channels to speakers
arctis-rs-cli route "Firefox" media   # pin app to game | chat | media | aux
arctis-rs-cli repair                  # restart filter-chain & re-link PipeWire graph
```

### Launch Desktop UI

Click the tray icon in Waybar/your panel, launch **Arctis Sound Manager** from your app launcher, or run:

```bash
arctis-rs-ui
```

Closing the window leaves only `arctis-rs-daemon` + the tray icon running (~8 MB RSS).

---

## Workspace Structure

```text
arctis-rs/
├── crates/
│   ├── core/    # Config I/O, Nova 5 hidraw protocol & EQ codec, PipeWire graph/router, filter-chain generator, libpulse FFI peak meter
│   ├── daemon/  # Unified daemon (HID + PipeWire + Router + Stream Guard + D-Bus + Waybar SNI tray)
│   ├── cli/     # Fast D-Bus CLI client
│   └── ui/      # Native Wayland/X11 GPU desktop UI (eframe/egui)
├── docs/screenshots/
├── install.sh
└── switch-arctis.sh
```

---

## Credits & License

- **[@loteran](https://github.com/loteran)** — author of [Arctis-Sound-Manager](https://github.com/loteran/Arctis-Sound-Manager)
- **Giacomo Furlan ([@elegos](https://github.com/elegos))** — author of [Linux-Arctis-Manager](https://github.com/elegos/Linux-Arctis-Manager)

Licensed under **GPL-3.0-or-later**. See [LICENSE](LICENSE).
