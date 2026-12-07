# Marquee Launcher

**An arcade-focused game launcher for cabinets and desktops.** [spice2x](https://github.com/spice2x/spice2x),
[segatools](https://github.com/djhackersdev/segatools), Steam games, and generic programs in one
carousel, on Windows and Linux.

[![CI](https://github.com/OffbeatDX/MarqueeLauncher/actions/workflows/ci.yml/badge.svg)](https://github.com/OffbeatDX/MarqueeLauncher/actions/workflows/ci.yml)
[![License: GPL-3.0](https://img.shields.io/badge/license-GPL--3.0-blue.svg)](LICENSE)

[**Download**](https://github.com/OffbeatDX/MarqueeLauncher/releases/latest) ·
[Guide](docs/guide.md) · [Marquee ASIO](asio/marquee-asio-tray/README.md) · [Releases](docs/releases.md)

![Marquee Launcher: the game carousel](docs/images/carousel.webp)

## Features

- **Arcade and desktop together.** Launches spice2x games (with optional checksum-verified spice2x
  updates), segatools games, Steam games (with one-click library import and cover art), and any
  other program or script.
- **Built for controllers.** Every menu, setting, and editor works from a gamepad, arcade
  controller (including relative turntable/knob axes), or keyboard. Everything is remappable in
  **Controls**.
- **Touchscreen second screen.** Quick-launch tile grid with live output/loopback volume faders,
  on-screen numpad/top-row keypads, a virtual keyboard, and optional automatic touchscreen routing
  for games whose subscreen draws on the main monitor ([details](docs/guide.md#touchscreen-on-a-second-monitor)).
- **Virtual ASIO audio.** Ships **Marquee ASIO**, an out-of-process virtual ASIO driver with live
  output and OBS loopback faders that releases your audio interface cleanly even if a game crashes
  or is force-killed ([architecture](asio/ARCHITECTURE.md)).
- **Artwork first.** Full-bleed hero backdrops with dynamic accent colours pulled from each game's
  art, dark and light themes, landscape and vertical (tate) layouts, and an idle attract mode.
- **Play stats and session recaps.** Tracks playtime, launches, streaks, and a 20-week activity
  heatmap, with a post-game recap card for personal records and milestones.
- **Cabinet-friendly.** Optional kiosk PIN to guard settings and edits, per-game screen rotation,
  auto-relaunch on crash, server reachability indicators, and non-elevated default execution
  ([details](docs/guide.md#elevation)).
- **Portable and quiet.** Runs from any folder (place `settings.json` / `library.json` beside the
  binary for portable mode) and only touches the network for Steam art, opt-in spice2x updates, and
  reachability checks against servers you configure.

Full setup and configuration reference in the [user guide](docs/guide.md).

## A look around

<table>
<tr>
<td width="50%"><img src="docs/images/subscreen.webp" alt="Second-screen touchscreen Quick Launch with ASIO volume faders"><br><sub>Second-screen Quick Launch, volume faders &amp; touch keypads</sub></td>
<td width="50%"><img src="docs/images/stats.webp" alt="Play stats and 20-week activity heatmap"><br><sub>Play stats &amp; 20-week activity heatmap</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/controls.webp" alt="Controls panel with live controller preview and bindings"><br><sub>Controls, live device preview &amp; turntable support</sub></td>
<td width="50%"><img src="docs/images/settings.webp" alt="Settings panel showing touch routing and Marquee ASIO"><br><sub>Settings: touch routing &amp; Marquee ASIO</sub></td>
</tr>
<tr>
<td width="50%"><img src="docs/images/recap.webp" alt="Post-game session recap overlay"><br><sub>Post-game session recap &amp; milestones</sub></td>
<td width="50%"><img src="docs/images/carousel-light.webp" alt="Main carousel in the light theme"><br><sub>Light theme</sub></td>
</tr>
</table>

<sub>All games shown are made up ([how](docs/images/README.md)).</sub>

## Marquee ASIO (standalone)

**Marquee ASIO** (`MarqueeAsio.exe`) is also packaged on its own as a lightweight Windows
notification-area mixer and virtual ASIO driver for DAWs, music players, or games without the
launcher. Point any ASIO app at **Marquee ASIO** for live output volume, optional boost, and a
second loopback output for capture or streaming.

When used alongside Marquee Launcher, both apps share registration and `asio-settings.json`
automatically. See [asio/marquee-asio-tray/README.md](asio/marquee-asio-tray/README.md) and
[asio/ARCHITECTURE.md](asio/ARCHITECTURE.md).

## Install

| Package | Contents |
| --- | --- |
| `MarqueeLauncher-<version>-windows-x64.zip` | `MarqueeLauncher.exe`, `MarqueeAsio.exe`, and embedded 32-bit / 64-bit Marquee ASIO drivers |
| `MarqueeAsio-<version>-windows-x64.zip` | Standalone `MarqueeAsio.exe` tray mixer + embedded virtual ASIO drivers |
| `MarqueeLauncher-<version>-linux-x86_64.tar.gz` | Portable Linux launcher binary (`./MarqueeLauncher`, glibc 2.35+) |

Prebuilt packages and `SHA256SUMS.txt` are published on the
[GitHub Releases](https://github.com/OffbeatDX/MarqueeLauncher/releases/latest) page. Extract
anywhere and run.

> **Linux:** runs the launcher core (native apps, Steam import/launch, `joydev` controllers, stats,
> attract mode, kiosk PIN). Windows-only features (spice2x/segatools runners, Marquee ASIO,
> subscreen touch routing, rotation) are hidden on Linux; Proton/Wine support is planned and macOS
> is next in line. See [Platforms](docs/guide.md#platforms).

## Build

The Rust toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml) (`rustup` installs it on
the first build).

On **Windows**, run `create-release.bat` to run checks, build and embed the 32-bit and 64-bit
Marquee ASIO drivers into both `MarqueeLauncher.exe` and `MarqueeAsio.exe`, and package release
zips into `dist/`. A plain `cargo build --release` builds the apps without embedded ASIO drivers
(see [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/releases.md](docs/releases.md)).

On **Linux**, install the windowing and font headers (Debian/Ubuntu names, as CI installs them) and
build the launcher crate directly:

```sh
sudo apt install pkg-config libfontconfig1-dev libxkbcommon-dev libwayland-dev \
  libx11-dev libxcursor-dev libxi-dev libxrandr-dev libegl1-mesa-dev libgl1-mesa-dev
cargo build --release -p marquee-slint
```

Core logic lives in `marquee-core/`, the [Slint](https://slint.dev) UI in `slint-app/`, and the
ASIO driver and tray app in `asio/`.

## Contributing

Bug reports and pull requests are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). To report a
security problem, see [SECURITY.md](SECURITY.md).

## Licence

Copyright © 2026 Offbeat. Marquee Launcher and Marquee ASIO source code is free software under the
[GNU General Public License, version 3 or later](LICENSE), with no warranty. Combined
`MarqueeLauncher` binaries link Slint under `GPL-3.0-only` and are therefore distributed under
`GPL-3.0-only`; standalone `MarqueeAsio` binaries do not link Slint and remain `GPL-3.0-or-later`.
Third-party components keep their own licences, listed in `THIRD-PARTY-NOTICES.txt` in each
release.

Marquee Launcher starts programs you already have. It contains no game, and no part of one, and is
not affiliated with or endorsed by any game publisher, spice2x, segatools, or Valve. ASIO is a
trademark and software of Steinberg Media Technologies GmbH; Marquee ASIO does not include or
derive from the Steinberg ASIO SDK.
