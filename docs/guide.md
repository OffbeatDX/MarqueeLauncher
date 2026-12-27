# User Guide

Detailed setup and reference for Marquee Launcher on Windows 10 and 11 (64-bit and 32-bit)
and [Linux](../README.md#linux). Elevation, the global force-stop hotkey, automatic
touchscreen routing and [Marquee ASIO](../asio/marquee-asio-tray/README.md)
are Windows-only.

## Controls

All bindings are remappable in the **Controls** panel. Plug in a controller, click **Add
controller** (or follow the quick-bind prompt), and set your buttons or turntable/knob axes.

- Drag tiles in the carousel to reorder games.
- Press **Up** from the carousel to reach filters and sorting. Move left or right, then
  press **Launch** to apply a filter or change the sort order. **Down** returns to the games.
  When more filters are available, use the arrows at the ends of the row to browse them.
- On the session recap, move between **Close** and **Play again** to pause the countdown.
  **Play again** returns to the game you just finished, even if a search on the second screen
  changed the selection. The launcher clears filters if needed to show that game.
- Everything in Settings (including Audio and the kiosk PIN) and in the editors can be reached with
  a controller: move with your nav/page binds (or `↑`/`↓` on a keyboard) and use Launch to select.
  On a volume slider, select to grab it, use left/right to adjust, and select or Back to release.
- A global **force-stop hotkey** is available only when **running the launcher elevated**.
  If Windows rejects a new shortcut, your previous binding stays active. If Controls shows
  **Unavailable** at startup, choose a different shortcut or free the saved one and select **Reload**.

## Updates

In **Settings → General**, select **Check now** to check GitHub for a stable Marquee Launcher
release once. **Check for launcher updates at startup** is off by default. Turn it on to check
automatically each time you start the launcher. **View release** opens the official release page
in your browser; the launcher never downloads or installs its own updates.

On Windows and Linux, **Settings → spice2x → Check for updates before launch** enables
automatic spice2x updates. Marquee verifies the upstream download against its published
checksum, then syncs `spice.exe`, `spice64.exe` and `spicecfg.exe` into the game folder.
To skip updates for one game, untick **Auto-update spice2x in this folder** in **Edit Game**.

Automatic spice2x checks reuse a successful result for six hours per release channel.
While checking or downloading, choose **Cancel** to stop the request or **Launch installed
version** to play without waiting. Once installation starts, let it finish before closing
the launcher. **Interface scale** changes the size of the main window’s text and controls.

## spice2x on Linux

Install [spice2tux](https://github.com/OffbeatDX/spice2tux) on `PATH` (the AUR package
`spice2tux-bin` installs `/usr/bin/spice2tux`). Marquee also checks `~/.local/bin/spice2tux`.
Choose **Import from spice2tux** on the **Welcome Hub** or the **Add to your library**
screen at the end of the carousel. Select games from the spice2tux library, normally
`~/.local/share/spice2tux/games.json`. Use **Settings → SPICE2X → Open spice2tux**
to manage profiles or **Edit Game → Open in spice2tux…** to open the current game.

For a game folder with just the upstream Windows build of spice2x, Marquee runs
`spice2tux --game <folder> --exe <spice64.exe|spice.exe>` followed by your launch
arguments. Each game gets an isolated Wine prefix. spice2tux manages DXVK, DirectX
June 2010 and PipeWire ASIO under `~/.local/share/spice2tux/`, keeping Linux files
out of the game folder. Without spice2tux, Marquee uses a matching legacy `spice64`
or `spice` host in the folder if present, otherwise `wine`.

spice2tux handles 120 Hz and display rotation across desktop environments and restores
your layout on exit. An angle in **Edit Game → Screen Rotation** overrides a manual
`-autoorientation` argument. **No change** preserves your arguments. If you pass
`--no-profile`, Marquee handles rotation and restoration itself on KDE using
`kscreen-doctor` (libkscreen on Arch and CachyOS).

## Preparing a game

The launcher checks the selected server before starting an update. A spice2x game
needs a spice2x profile with a service address and PCBID unless you choose local play
(`-ea`) on Linux. Choose **Use segatools.ini** to leave the server configured by a
segatools game untouched. Reassign games before changing the type of a server they use.

While **Preparing launch** is visible, use **Cancel launch**, Escape or Back to
cancel. A disk operation already in progress may need to finish before you can retry.
If a game exits immediately with an error, the launcher displays the exit code
even when the session was too short for a recap.

## Steam and script launches

For a script that starts a separate program, enter that program's executable name in
**Game process**. Steam launches check the installation and candidate programs first.

When the launcher is waiting for a game, **Cancel wait**, Escape or the controller’s Back
button stops tracking. Steam or the script may still start the game. Playtime begins when
the launcher detects the game. If detection fails, check that the correct Steam library is
configured and review the game’s process name in the editor.

**Stop** is available for a game the launcher started directly or can verify as its child.
For Steam and other handoffs where ownership is uncertain, exit from the game itself.
The launcher will return when the tracked process exits.

## Elevation

**For the smoothest experience you can run the launcher elevated, but the choice is yours.**

`MarqueeLauncher.exe` runs **without** forcing elevation. The trade-off: games that need admin
self-elevate on launch, so you will see a per-game UAC prompt and the launcher will not be able to
stop that game (with the bind or the Stop button). `Alt+F4` always remains an option.

## Touchscreen on a second monitor

In **Settings → Second Screen**, turn on **Enable second screen**. Choose **Monitor**
to override automatic selection. If you have a display without touch or Marquee
doesn't detect your touchscreen, turn on **Show without touchscreen**.

Tap a tile in **Quick Launch** to play, hold it to toggle a favorite, or pinch with
two fingers to resize the grid. **Search** filters the library on both screens.
During a game, the **Now Playing** strip shows the active title.

### Linux

The second screen works on KDE Wayland, Hyprland, wlroots compositors and X11.
Marquee looks for displays using `kscreen-doctor`, `hyprctl`, `wlr-randr` or `xrandr`,
respectively. It detects touchscreens through `/sys/class/input` and can read KDE's
display assignment. Use your desktop's display or input settings to change that assignment.

Tapping the second screen leaves keyboard focus with the game. On KDE Wayland, Hyprland
and wlroots compositors it is a layer-shell surface that never accepts the keyboard. On X11,
it asks the window manager not to focus it. Wayland desktops without layer-shell, such as
GNOME, show a regular window, which can take focus when tapped.

The on-screen **Numpad**, **Top Row** and **Keyboard** send keys using `/dev/uinput`
when your account has write access. Marquee can also use `ydotool` or, on X11,
`xdotool` from `PATH`. Without a keyboard backend, Marquee hides those three buttons.
**Search** still opens the on-screen keyboard and accepts input directly.

### Automatic touchscreen routing on Windows

Many Bemani games draw their subscreen on the **main** monitor and expect the touchscreen to land
there, while the launcher's quick-launch window lives on the touchscreen's own monitor. Turn on
**Settings → Second Screen → Manage touchscreen routing**, then tick **Route touch to main screen
while playing** in **Edit Game** for each game that needs it.

- In the launcher, touch is kept on the monitor the quick-launch window is on.
- While a game with that option runs, touch goes to the main monitor and comes back when the game
  exits, is stopped, or crashes. Games without the option leave touch on the second screen.
- If the touchscreen is replugged or the displays change, the launcher puts touch back where it
  belongs. When you quit the launcher (or turn the setting off), touch returns to the monitor it was
  on before the launcher first moved it.

The launcher changes Windows' own touchscreen-to-display assignment, as **Tablet PC Settings →
Setup** does; it does not intercept touches. It needs no administrator rights and writes nothing to
the registry, so the change lasts only until the touchscreen is replugged or Windows restarts. It
uses an undocumented Windows function (the one that Setup wizard uses): where it is missing,
Settings reports the feature unavailable, and **a Windows update could break or remove it**. If the
launcher is closed abruptly (killed or crashes) during such a game, touch stays on the main monitor
until the launcher next starts.

To put touch back by hand: open **Tablet PC Settings** (`Control Panel → Hardware and Sound →
Tablet PC Settings`), click **Setup…** under Display, choose **Touch input** and touch the screen
it should belong to—or simply unplug and replug the touchscreen (or restart Windows).

## Interface sounds

Turn on **Settings → Audio → Interface sounds** and set **Sound volume** for navigation
and menu cues. Windows uses WASAPI. Linux uses PipeWire or PulseAudio through
`libpulse-simple`, with ALSA as a fallback. Marquee releases the audio device on launch
so the spice2tux PipeWire ASIO bridge can use it. Cues resume when the game exits.

## Audio — Marquee ASIO

The launcher ships a virtual ASIO driver, **Marquee ASIO**, for spice2x games that use ASIO output
(IIDX, SDVX) or any other ASIO program. It passes audio through to a hardware ASIO driver of your
choice and can mirror a second copy to a virtual input for OBS.

Set it up in **Settings → Audio**:

1. **Install driver** (needs admin once, so Windows shows a UAC prompt).
2. Pick your **Audio interface** — your interface's own ASIO driver.
3. Optionally pick a **Loopback to** device to mirror to (for example `CABLE Input`, then capture
   `CABLE Output` in OBS).

Then select the driver in the game's launch arguments. For IIDX, use

```text
-iidxsounddevice asio -iidxasio "Marquee ASIO"
```

For SDVX, use `-sdvxasio "Marquee ASIO"`. The launcher uses these arguments to decide
whether to prepare Marquee ASIO before starting a game. Games without either selection
and spice2x configuration sessions skip that step.

**Volume:** separate sliders for output and loopback sit on the touchscreen next to the
quick-launch tiles and in Settings. They apply immediately to a running game. 100% is unity and
snaps cleanly; above 100% is boost, flagged in red because loud material will clip.

Marquee ASIO requires a hardware ASIO driver and runs it in a separate audio host process so
force-killing a game still stops and releases the hardware cleanly. Initialisation failures are
reported in `asio-driver.log`. See [asio/ARCHITECTURE.md](../asio/ARCHITECTURE.md) for the audio
architecture and validation steps. Once registered, the driver updates itself automatically when
either app updates, with no second UAC prompt (waiting until any running game exits if in use).

**Using both `MarqueeLauncher.exe` and `MarqueeAsio.exe`?** They stay in step automatically:
driver registration lives in the registry and settings live in `%APPDATA%\MarqueeASIO\asio-settings.json`,
which both apps read and write. Move a fader in one and the other follows.

## Data & Config Locations

- On Linux, settings, library, stats, log and `spice-cache` live in
  `$XDG_CONFIG_HOME/MarqueeLauncher` (normally `~/.config/MarqueeLauncher`). Artwork
  uses `$XDG_CACHE_HOME/MarqueeLauncher` (normally `~/.cache/MarqueeLauncher`).
- `%APPDATA%\MarqueeLauncher`: config (`settings.json`, `library.json`, `stats.json`), `launcher.log`, and `spice-cache`.
- `%APPDATA%\MarqueeASIO`: everything belonging to the driver — `asio-settings.json`, `asio.json`, `asio-status.json`, `asio-driver.log`, `asio-host-<pid>.log`, and `driver\` (registered driver DLLs, audio hosts, and `driver.json`).
- `%LOCALAPPDATA%\MarqueeLauncher`: downscaled covers/banners (`art-cache`) and fetched Steam art (`steam-art`).
- **Portable mode** uses launcher configuration beside the executable. Check the first lines of
  `launcher.log` to see which folder the launcher selected and why.

### Recovering settings

If a file is locked, close the program holding it. The launcher leaves unreadable files
untouched so defaults do not overwrite them. A damaged file may be moved aside under the name
shown in the warning. With the launcher closed, copy the folder somewhere safe before
restoring a repaired file or a `.bak` copy to its original name.

**Reload** flushes pending edits before reading the files from disk; if a save fails, reload
is cancelled and your edits remain in memory. Closing either window uses the same kiosk PIN
check as the power button.
