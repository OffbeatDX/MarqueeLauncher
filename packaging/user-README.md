# Marquee Launcher

A game launcher for arcade cabinets and desktops, driven by a controller, a keyboard or a
touchscreen. Pick a game from the carousel and press **Launch**. It starts spice2x games,
segatools games, Steam games and any other program.

It contains no game: it starts the ones you already have.

## What you need

- Windows 10 or 11 (64-bit or 32-bit). Nothing to install.
- On Linux, use the separate x86-64 [AppImage](https://github.com/OffbeatDX/MarqueeLauncher/releases/latest).

## Getting started

On Windows, extract the whole zip where you like and run `MarqueeLauncher.exe`.

The Welcome Hub offers these ways to add games.

| Choice | Adds |
| --- | --- |
| **Scan arcade folder** | The spice2x and segatools games found in a folder |
| **Import from Steam** | The installed Steam games you tick |
| **Import from spice2tux** (Linux with spice2tux installed) | Games saved in spice2tux |
| **Add manually** | Any program or script |

Then plug in a controller, open **Controls**, choose **Add controller** and set your buttons.
Every binding can be changed there.

For menu and navigation sounds, turn on **Settings > Audio > Interface sounds**.
The launcher releases the audio device automatically when a game starts.

## Linux AppImage

Make the AppImage executable and run it. For spice2x, install
[spice2tux](https://github.com/OffbeatDX/spice2tux) on `PATH` or in `~/.local/bin`.
Choose **Import from spice2tux** on the **Welcome Hub** or **Add to your library**
screen, or select your usual Windows game folder. Use **Settings > SPICE2X > Open
spice2tux** to manage profiles or **Edit Game > Open in spice2tux…** for one game.
spice2tux keeps each game's Wine prefix outside the game folder. Linux supports
the same checksum-verified spice2x updates and interface sounds as Windows.

On KDE Wayland, Hyprland, wlroots compositors and X11, turn on **Settings > Second
Screen > Enable second screen** for the Quick Launch grid, Search and the Now Playing
strip. Pinch with two fingers to zoom the grid. The on-screen **Numpad**, **Top Row**
and **Keyboard** use `/dev/uinput` or fall back to `ydotool` or `xdotool` (X11) when
available. Search works even without these tools.

Marquee ASIO, automatic touchscreen routing and the global force-stop hotkey
are Windows-only.

## "Windows protected your PC"

Marquee Launcher has no code-signing certificate, so SmartScreen may stop it the first time.
Choose **More info**, then **Run anyway**, only for a file from the project's own releases
page. If your browser asks, choose **Keep**.

## Administrator rights

The launcher never asks for them. A game that needs them asks by itself when it starts, and
the launcher then cannot stop that game for you (`Alt+F4` still can). Run the launcher as
administrator if you want the **Stop** button and the force-stop hotkey to work for such games.

## Marquee ASIO

`MarqueeAsio.exe` is a virtual ASIO driver with volume faders, for games that output through
ASIO. It is optional. Set it up in **Settings > Audio** (the first install asks for
administrator rights), then name it in the game's launch arguments:

    -iidxsounddevice asio -iidxasio "Marquee ASIO"

Use `-sdvxasio "Marquee ASIO"` for SDVX. `MarqueeAsio.exe` also runs on its own, from the
notification area, for any other ASIO program.

## What goes online

Only these:

| Feature | Contacts |
| --- | --- |
| **Import from Steam** | Steam's servers, for the cover art of the games you import |
| **spice2x updates** (on by default) | GitHub, before a spice2x game starts, for the latest spice2x release. A download is checked against its published checksum before it is used. Turn it off for all games with **Settings > spice2x > Check for updates before launch**, or for one game in its editor |
| **Server status** | TCP reachability checks against the spice2x / segatools server URLs you configured |
| **Launcher update notices** (off by default) | GitHub, on an explicit check or at startup if enabled. Opening a release uses your browser |

## Where your data is kept

| What | Location |
| --- | --- |
| Settings, library, play stats, the log | `%APPDATA%\MarqueeLauncher` |
| Cover art cache (safe to delete) | `%LOCALAPPDATA%\MarqueeLauncher` |
| Marquee ASIO's settings, logs and driver | `%APPDATA%\MarqueeASIO` |

**Portable.** Copy the launcher's `settings.json`, `library.json` and `stats.json` beside
the program. Check `launcher.log` to confirm which folder it uses.

**Recovery.** Unreadable files stay in place. Close any program holding the file open
and choose **Settings > Reload**. To restore a backup, quit, copy the folder somewhere safe,
then copy the `.bak` file back to the original filename.

**Moving to another PC.** Quit the launcher and copy the settings folder to the same place
there. Games are known by their paths, so keep them where they were.

## Updating and removing

In **Settings → General**, use **Check now** for a one-time GitHub release check or opt
into startup checks. The launcher only notifies you; you choose when to download a release.

**To update**, quit the launcher and replace the files with the new ones. Your settings are
kept. A registered Marquee ASIO driver updates itself the next time either program starts.

**To remove**, uninstall the driver first if you installed it (**Settings > Audio**), then
delete the program's folder and the folders above.

## If something goes wrong

- **A message says a file couldn't be loaded.** The launcher started with defaults and kept
  your file beside the original under the name the message gives (`library.json.corrupt.json`,
  for example). Quit, repair or replace `library.json` with it, and start again. Your play
  stats are kept meanwhile.
- **A game doesn't start, or stops at once.** `launcher.log` in the settings folder says what
  was run and how it ended.
- **No sound through Marquee ASIO.** Check that the game's arguments name the driver, then
  read `asio-driver.log` in `%APPDATA%\MarqueeASIO`.
- **Forgot the kiosk PIN.** Quit, and delete the `kiosk_pin` line from `settings.json`.

To report a problem, open an issue on the project's page (**Settings > About** gives the
address) with the version shown there and the end of the log.

## The fine print

Copyright © 2026 Offbeat. Marquee Launcher is free software under the GNU General Public
License, with no warranty: its source code under version 3 or later, the program as built
here under version 3. `LICENSE.txt` has the licence, and `THIRD-PARTY-NOTICES.txt` lists every
open-source component with its own. The source code is published with each release at
<https://github.com/OffbeatDX/MarqueeLauncher>.

Marquee Launcher is not affiliated with or endorsed by any game publisher, spice2x, segatools
or Valve. ASIO is a trademark and software of Steinberg Media Technologies GmbH.
