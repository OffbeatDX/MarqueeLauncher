# Marquee Launcher

**An arcade-focused game launcher for Windows and Linux.** [spice2x](https://github.com/spice2x/spice2x),
[segatools](https://github.com/djhackersdev/segatools), Steam games, and generic programs in one
carousel.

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
  binary for portable mode). Network features include Steam art, spice2x updates, server
  reachability checks and an optional launcher release check. The launcher never installs
  its own updates.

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

## Linux

The launcher runs natively on Wayland and X11. It needs working OpenGL, a file picker
portal and `xdg-open`. To run the x86-64 AppImage, open a terminal in the folder
containing the download and substitute its filename below.

```sh
chmod +x MarqueeLauncher-2026.12.20.2-x86_64.AppImage
./MarqueeLauncher-2026.12.20.2-x86_64.AppImage
```

If FUSE is unavailable, add `--appimage-extract-and-run` to the launch command.
The AppImage uses the same library as the native executable. For portable mode,
put `library.json` or `settings.json` next to the AppImage. If you move or rename it,
toggle **Start at login** off and on to update the saved path.

See [Building the AppImage](docs/releases.md#linux-appimage) for packaging instructions.
To build the executable alone, install Rust, a C/C++ toolchain, pkg-config and the
OpenSSL development files, then run

```sh
cargo build --release --locked
./target/release/marquee-slint
```

For development use `cargo run --locked`. The default workspace targets are the launcher
and its core. Run `cargo test --locked` for their unit and end-to-end tests.

- **spice2x** — Choose the game folder, select `spice64` or `spice`, and enter launch
  parameters such as `-scard`. Marquee runs the Linux host in that folder when present.
  Keep its matching Windows payload beside it. With only a Windows executable, Marquee
  launches it via Wine. The Windows spice2x updater is disabled on Linux.
- **Server** — Local play supplies `-ea`. To go online, add a profile in Settings → Servers
  and select it in Edit → Server. Marquee supplies `-url` and `-p` from the profile.
  Press **C** on the carousel to open the spice2x configurator.
- **Programs** — Choose an executable or executable script, set an optional working folder,
  and quote arguments containing spaces. Windows executables require `wine` on PATH.
  A Linux spice2x host can manage its own Wine prefix and audio settings.
- **Controllers** — Linux gamepads use `/dev/input/js*` (joydev). Check the device in
  Controls to customize its bindings.
- **KDE display rotation** — Install `kscreen-doctor` (libkscreen on Arch and CachyOS).
  In **Edit Game → Screen Rotation**, select **90°** for KDE Left or **270°** for KDE
  Right. Keep the second display in landscape. The launcher restores your layout
  on exit. Native Spice hosts handle their own rotation via `-autoorientation`,
  so use a build with that option. An explicit editor angle takes precedence
  over a rotation argument. **No change** leaves existing arguments in effect.
- **Data** — The library, settings, stats and log live in `$XDG_CONFIG_HOME/MarqueeLauncher`
  (normally `~/.config/MarqueeLauncher`). Artwork uses `$XDG_CACHE_HOME/MarqueeLauncher`.
  Portable files beside the binary and `MARQUEE_CONFIG_DIR` still take precedence.

Marquee ASIO, the launcher’s separate touchscreen grid, global hotkeys and UI sounds
are Windows features. A game can still use its own second display.
Linux process tracking for Steam and detached scripts observes native executables under
the game directory. Proton handoffs and games that spawn separate Wine processes may
need a game-specific launch script that waits for the game to exit.

## Windows install

Requires Windows 10 or 11 (64-bit or 32-bit). Nothing to install—extract anywhere and run.

| Package | Contents |
| --- | --- |
| `MarqueeLauncher-<version>-windows-x64.zip` | 64-bit `MarqueeLauncher.exe`, `MarqueeAsio.exe`, and embedded 32-bit / 64-bit Marquee ASIO drivers |
| `MarqueeAsio-<version>-windows-x64.zip` | Standalone 64-bit `MarqueeAsio.exe` tray mixer + embedded virtual ASIO drivers |
| `MarqueeLauncher-<version>-windows-x86.zip` | 32-bit `MarqueeLauncher.exe`, `MarqueeAsio.exe`, and embedded Marquee ASIO drivers |
| `MarqueeAsio-<version>-windows-x86.zip` | Standalone 32-bit `MarqueeAsio.exe` tray mixer + embedded virtual ASIO drivers |

Prebuilt packages and `SHA256SUMS.txt` are published on the
[GitHub Releases](https://github.com/OffbeatDX/MarqueeLauncher/releases/latest) page.

## Windows build

The Rust toolchain is pinned in [rust-toolchain.toml](rust-toolchain.toml) (`rustup` installs it on
the first build).

Run `create-release.bat` to run checks, build and embed the 32-bit and 64-bit Marquee ASIO drivers
into both `MarqueeLauncher.exe` and `MarqueeAsio.exe`, and package release zips into `dist/`. A
plain `cargo build --release -p marquee-slint -p marquee-asio-tray` builds both apps without embedded ASIO drivers (see
[CONTRIBUTING.md](CONTRIBUTING.md) and [docs/releases.md](docs/releases.md)).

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
