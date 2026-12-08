# Marquee ASIO

**A virtual ASIO driver with a mixer in your notification area.** Point any ASIO app at
Marquee ASIO and it plays through your own audio interface, with live volume you can change
while it runs and an optional copy of the audio on a second output.

It works with anything that speaks ASIO: DAWs, music players, virtual instruments, games.

## Why you might like it

- **Volume where ASIO has none.** Most ASIO hosts have no master level. Marquee ASIO gives
  you one, live, from the tray, without touching the app or your interface's control panel.
- **Sound left alone at 100%.** At unity the audio passes through unchanged. Above it is a
  boost, there when a quiet source needs it.
- **A second output, on its own level.** Loopback sends a copy of the audio to another
  device, such as a virtual cable for capture or streaming, with its own fader.
- **No added latency.** Each buffer your app renders goes straight to the hardware callback
  that asked for it, with no extra period of buffering.
- **Crash-safe.** Your interface's driver runs in a separate audio host process, so if an app
  crashes or is force-closed, the hardware is still released cleanly.
- **Small and quiet.** A native Windows app that sits in the tray and keeps out of the way.

## Requirements

- Windows 10 or 11.
- An audio interface with its own **ASIO driver** (the one that came with it). Marquee ASIO
  routes audio *to* that driver; it doesn't replace it.

If the interface's driver can't be loaded, the app using Marquee ASIO reports that the driver
failed to start, and the reason is written to the driver log.

## Set up

1. Run `MarqueeAsio.exe`. Its icon appears in the notification area.
2. Right-click the icon and choose **Install driver**, or open **Settings** and click
   **Install**. This registers the driver with Windows, so you'll be asked to approve it.
3. In **Settings**, choose your **Audio interface**: the hardware ASIO driver the sound
   should go to.
4. In your app's audio settings, select **Marquee ASIO** as the ASIO device. Settings has a
   **Copy** button for the exact name.

Installing on its own changes nothing: step 4 is what sends an app's audio through it.

## Volume

Click the tray icon for the two faders.

| Fader | What it sets |
| --- | --- |
| **Output** | What you hear through your audio interface. |
| **Loopback** | The copy sent to the loopback device. Shown as off until one is chosen. |

Drag a fader, scroll over it, or use the arrow keys. `Page Up` and `Page Down` move in larger
steps, `Home` and `End` jump to the ends, `Tab` switches fader, and a double-click returns it
to 100%.

At **100%** the audio is unchanged, and a drag near it snaps to it. Above 100% is a
**boost**: louder than the source, and loud material *will* clip. Treat the top half as
headroom for quiet sources, not free volume.

Changes are heard immediately, including in an app that's already playing.

## Loopback

Loopback plays a copy of everything sent to Marquee ASIO on a second Windows output, at its
own level. A common use is capturing audio in a streaming or recording app without the rest
of your system sound:

1. Install a virtual audio cable, such as [VB-CABLE](https://vb-audio.com/Cable/).
2. In **Settings**, set **Loopback to** the cable's *input* (for example `CABLE Input`).
   To Windows that's an output device: it's what you play *into*.
3. In your capture app (OBS, for example), add an audio input on the cable's *output* (for
   example `CABLE Output`).

Any other output device works too, if you'd rather hear the copy on a second set of speakers
or headphones.

## Updates

Updating is automatic. Once the driver is installed, a new version of the app brings its
matching driver with it the next time it starts, with no approval prompt. If an app is using
the driver at that moment, the update waits until it's free and then installs itself.

Only if the status reads **Update needed** is there anything to do: right-click the tray icon
and choose **Update driver**, or click **Update** in Settings.

## Files

Everything lives in `%APPDATA%\MarqueeASIO`:

| File | What it holds |
| --- | --- |
| `asio-settings.json` | Your settings. |
| `asio.json` | What the driver reads when an app opens it. |
| `asio-status.json` | What the driver reported about its last session. |
| `asio-driver.log` | The driver's log (**Open driver log** in the tray menu). |
| `asio-host-<pid>.log` | Per-session logs from the separate audio host process. |
| `driver\` | The registered driver DLLs, matching audio host programs, and `driver.json` (recording the installed build). |

To remove Marquee ASIO: right-click the icon and choose **Uninstall driver**, exit the app,
then delete that folder and `MarqueeAsio.exe`.

## Troubleshooting

**No sound, and the app plays normally.**
The app is probably not using the driver. Check that its ASIO device is set to
**Marquee ASIO**.

**No sound, and Marquee ASIO is selected.**
Open the driver log. If it says the downstream ASIO driver couldn't be loaded, choose a
different **Audio interface** in Settings. Some interfaces allow only one program at a time,
so close anything else using yours.

**Crackling or dropouts.**
Raise **Buffer size** in Settings. **Auto** follows the size set in your interface's own
control panel.

**The status says "Update waiting".**
A new driver is ready and waiting for the app using the current one to close. It installs
itself right after; nothing to do.

**The tray icon disappeared.**
It comes back by itself after Explorer restarts. Otherwise run `MarqueeAsio.exe` again: a
second copy just brings up the one already running.

## About

Copyright © 2026 Offbeat. Marquee ASIO is part of the Marquee family of apps.
It is free software: you may use, share and change it under the GNU General Public License,
version 3 or later, and it comes with no warranty. `LICENSE.txt` beside this file has the
licence in full, and its source code is at <https://github.com/OffbeatDX/MarqueeLauncher>.
It is built on open-source software; `THIRD-PARTY-NOTICES.txt` lists every component with its
licence.

ASIO is a trademark and software of Steinberg Media Technologies GmbH. Marquee ASIO does not
include or derive from the Steinberg ASIO SDK.
