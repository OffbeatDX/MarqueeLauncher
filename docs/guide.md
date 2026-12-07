# User Guide

Detailed setup and reference for Marquee Launcher. For the standalone virtual ASIO driver and tray
app on its own, see [Marquee ASIO](../asio/marquee-asio-tray/README.md).

## Platforms

**Windows** is the full launcher: spice2x and segatools runners (with server profiles, reachability
checks, and folder scan), Steam import and launch, generic programs, Marquee ASIO, the subscreen
window and touch routing, per-game screen rotation, and interface sounds.

**Linux** runs the launcher core: native executables and shell scripts, Steam import and launch
(via `xdg-open` / `steam`), controllers (via Linux `joydev` `/dev/input/js*` — ensure your user
belongs to the `input` group if needed), attract mode, the kiosk PIN, and play stats. Settings live
in `$XDG_CONFIG_HOME/MarqueeLauncher` (`~/.config`), the art cache in
`$XDG_CACHE_HOME/MarqueeLauncher` (`~/.cache`), and **Start at login** writes an XDG autostart
entry.

Windows-only features are hidden on Linux for now; running Windows arcade games through
Proton/Wine is planned. A library brought over from Windows still opens its spice2x/segatools
entries for editing.

macOS is next in line; the code is shaped for it, but it is not built yet.

## Controls

All bindings are remappable in the **Controls** panel. Plug in a controller, click **Add
controller** (or follow the quick-bind prompt), and set your buttons or turntable/knob axes.

- Drag tiles in the carousel to reorder games.
- Everything in Settings (including Audio and the kiosk PIN) and in the editors can be reached with
  a controller: move with your nav/page binds (or `↑`/`↓` on a keyboard) and use Launch to select.
  On a volume slider, select to grab it, use left/right to adjust, and select or Back to release.
- A global **force-stop hotkey** is available only when **running the launcher elevated**.

## Elevation

**For the smoothest experience you can run the launcher elevated, but the choice is yours.**

`MarqueeLauncher.exe` runs **without** forcing elevation. The trade-off: games that need admin
self-elevate on launch, so you will see a per-game UAC prompt and the launcher will not be able to
stop that game (with the bind or the Stop button). `Alt+F4` always remains an option.

## Touchscreen on a second monitor

Many Bemani games draw their subscreen on the **main** monitor and expect the touchscreen to land
there, while the launcher's quick-launch window lives on the touchscreen's own monitor. Turn on
**Settings → Second screen → Manage touchscreen routing**, then tick **Touch on the main screen
while playing** in the editor of each game that wants it:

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

## Audio — Marquee ASIO

The launcher ships a virtual ASIO driver, **Marquee ASIO**, for spice2x games that use ASIO output
(IIDX, SDVX) or any other ASIO program. It passes audio through to a hardware ASIO driver of your
choice and can mirror a second copy to a virtual input for OBS.

Set it up in **Settings → Audio**:

1. **Install driver** (needs admin once, so Windows shows a UAC prompt).
2. Pick your **Audio interface** — your interface's own ASIO driver.
3. Optionally pick a **Loopback to** device to mirror to (for example `CABLE Input`, then capture
   `CABLE Output` in OBS).

Then point the game at it in that game's launch arguments:

```text
-iidxsounddevice asio -iidxasio "Marquee ASIO"
```

(`-sdvxasio "Marquee ASIO"` for SDVX.) Installing alone changes nothing — the game has to select
the driver.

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

- **Windows**
  - `%APPDATA%\MarqueeLauncher`: config (`settings.json`, `library.json`, `stats.json`), `launcher.log`, and `spice-cache`.
  - `%APPDATA%\MarqueeASIO`: everything belonging to the driver — `asio-settings.json`, `asio.json`, `asio-status.json`, `asio-driver.log`, `asio-host-<pid>.log`, and `driver\` (registered driver DLLs, audio hosts, and `driver.json`).
  - `%LOCALAPPDATA%\MarqueeLauncher`: downscaled covers/banners (`art-cache`) and fetched Steam art (`steam-art`).
- **Linux**
  - `$XDG_CONFIG_HOME/MarqueeLauncher` (`~/.config/MarqueeLauncher`): `settings.json`, `library.json`, `stats.json`, and `launcher.log`.
  - `$XDG_CACHE_HOME/MarqueeLauncher` (`~/.cache/MarqueeLauncher`): `art-cache` and `steam-art`.
- **Portable mode:** if `settings.json`, `library.json`, or `stats.json` already exists beside the
  executable, that folder is used instead of the roaming/XDG config directory.
