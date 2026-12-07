# Security

## Reporting a vulnerability

Please do not open a public issue for a security problem. Report it privately through GitHub:
the repository's **Security** tab, **Report a vulnerability** (GitHub's private vulnerability
reporting). Say what is affected (Marquee Launcher, the Marquee ASIO tray app, or the driver
and its audio host, and the version the app shows), how to reproduce it, and what it lets
someone do.

You get an answer once the report has been read. A fix goes into the next release, and the
advisory is published with it, crediting you unless you would rather not be named.

## What counts

The apps start other programs, download and unpack an update, and install a driver that other
programs load. A vulnerability is a way to make any of that do something its user did not ask
for:

- a file the apps read (`settings.json`, `library.json`, `stats.json`, `asio-settings.json`, a
  cover or banner, a Steam library file, a downloaded spice2x archive) that makes them run
  code, or write outside their own folders and the game folders being updated;
- a download that is installed although it fails its integrity check, or that comes from
  somewhere other than the release it was asked from;
- the elevated step (`--register-asio` / `--unregister-asio`, the only code that asks for
  administrator rights) writing or deleting anything but the Marquee ASIO registry keys and
  the driver's own files;
- another process on the machine, running as a different or less privileged user, using the
  driver's named pipe or shared memory to crash, stall or run code in the program that loaded
  the driver, or in the audio host;
- a network request the user did not cause. The launcher reaches the network only to check
  for and download spice2x (when asked to), to fetch Steam artwork for imported games, and to
  perform TCP reachability probes against the user-configured spice2x/segatools server URLs.

## What does not

- **The kiosk PIN.** It keeps a passer-by out of Settings on a cabinet. It is a salted hash in
  a file the user can edit, and it does not protect against someone with a keyboard and
  access to the OS user account.
- **The driver folder is writable by its user.** Registration (in `HKLM`, so it needs
  administrator rights once) points at `%APPDATA%\MarqueeASIO\driver\`, which is what lets
  the driver update itself without another prompt. Anything already running as that user can
  replace those files, as it could replace the apps themselves. Do not run an ASIO program
  elevated, or as another user, against a driver registered from an account you do not trust.
- **What a launched game or program does.** The launcher runs the commands in the user's own
  library with the arguments they set.

Only the latest release is supported.
