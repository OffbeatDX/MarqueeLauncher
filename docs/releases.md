# Releases

## The version

A release is numbered `YYYY.M.D.count`: the date it was cut (local time, no leading zeros) and
that day's release count (`2026.12.3.1`, `.2`, ...). Both apps of a release carry the same
number. It is the only release scheme: the tag is the number with a `v` in front
(`v2026.12.3.1`), and nothing else is accepted as a release number anywhere.

The `marquee-build-version` crate (`build-version/`) works it out for both apps' build scripts
(`APP_VERSION`):

- **Only a release build takes a number.** That is a build with `MARQUEE_RELEASE_BUILD=1` (set
  by `create-release.bat` or `packaging/linux/build-appimage.py`) in a profile that inherits
  from `release`, or one given its number in
  `MARQUEE_APP_VERSION` (what the release workflow does).
- **Every other build is `YYYY.M.D-dev`**: `cargo build`, `cargo test`, clippy, a plain
  `cargo build --release`. It counts nothing and writes nothing, so tests and quick builds
  don't use up release numbers.
- `slint-app/.build-version` keeps the date, the count and a fingerprint of everything that
  goes into the binaries (sources, manifests, the lock file, the compiler's version);
  `slint-app/.app-version` keeps the last release's number. Both are git-ignored. While the
  fingerprint is unchanged the number is kept, so the launcher and the tray app agree whichever
  is built first, and running the release again without a change keeps its number.
- `MARQUEE_APP_VERSION` must be a release number in exactly that form. Anything else (`1.2.0`,
  `v2026.12.3.1`, `2026.12.03.1`, `ci`) fails the build.

The version shows in About (both apps), the exe's Properties > Details, the first line of
`launcher.log`, and the stamp written beside a registered driver.

### Why one scheme

The driver's auto-update only goes forward: a build replaces the registered driver's files only
when it can show it is newer than the build that installed them
(`marquee_asio_admin::reg::BuildOrder`). That compares the four numbers. A release numbered some
other way cannot be placed in that order: `1.2.0` read as numbers is older than every date, so
such a build would never update a driver installed by a dated one.

A dev build has a date and no number. A plain one has no driver inside it, so none of this
concerns it. One built with the `MARQUEE_ASIO_*` variables set does, and is dated by the day
that driver went in: it ranks after the releases of earlier days and before those of its own
day, and dev builds of the same day replace each other's driver files freely, which is what lets
driver work iterate without re-registering. To test a dev build's driver over a release cut the
same day, register it by hand (Settings, or the tray app).

## Cutting a release on Windows

`create-release.bat` (double-click, or `create-release.bat --yes` to skip the pauses) does it
all and stops on the first failure, before packaging:

1. **Checks**: `cargo fmt --all --check`, `cargo test --workspace` (x64 and x86), and
   `cargo clippy --workspace --all-targets -- -D warnings` (x64 and x86).
2. **Builds the driver** DLL and audio host for x64 and x86 (`--profile driver`), with
   `--remap-path-prefix` flags so no user name or local path gets into a binary
   (`.cargo/release-remap.ps1`).
3. **Builds both apps** for x64 and x86 with `MARQUEE_RELEASE_BUILD=1`, the driver embedded in
   each, and copies the x64 `MarqueeLauncher.exe` and `MarqueeAsio.exe` to the repo root.
4. **Checks the number**: `slint-app/.app-version` and all four exes' version resources must agree.
5. **Keeps the symbols** (the exact binaries and their PDBs) in `dist/symbols/<version>/`.
   Never shipped.
6. **Packages** `dist/MarqueeLauncher-<version>-windows-{x64,x86}.zip` (both exes) and
   `dist/MarqueeAsio-<version>-windows-{x64,x86}.zip` (the tray app alone), named as the release
   workflow names them. See [What a package holds](#what-a-package-holds).

To cut a release under a number chosen beforehand, set `MARQUEE_APP_VERSION` before running it.

## Linux AppImage

On x86-64 Linux, install the [native build dependencies](../README.md#linux) plus Python 3
with Pillow, curl, binutils, patchelf, desktop-file-utils and AppStream (`appstreamcli`).
The packager also needs DejaVu Sans, libxkbcommon, libxkbcommon-x11 and libxcb-xkb
with their licence files. It recognises Debian and Arch package layouts.

From the repository root, run

```sh
python3 packaging/linux/build-appimage.py
```

This builds the launcher with the locked dependencies and the release number above.
Set `MARQUEE_APP_VERSION` to reuse a specific release number. The script downloads
and verifies pinned copies of appimagetool, the AppImage runtime and Noto Sans CJK.
It stages the launcher, keyboard libraries, fallback fonts, desktop metadata and
notices in a temporary directory, validates the metadata and runs the packaged
launcher with `--version` before replacing the output.

- `dist/MarqueeLauncher-<version>-x86_64.AppImage` is the executable. Its SHA-256
  checksum is in the adjacent `.AppImage.sha256` file.
- `dist/symbols/<version>/linux/` keeps the matching stripped executable and debug
  symbols for debugging. Keep these separate from the download.

Build on the oldest distribution you intend to support. The AppImage uses the host's
glibc, OpenSSL, Fontconfig and graphics stack. For example, building against Ubuntu
22.04 targets glibc 2.35 and OpenSSL 3. On a newer build host, you can pass
`--sysroot /path/to/ubuntu` to link against an unpacked Debian-style x86-64 root.
Include the glibc development files, OpenSSL and Fontconfig development files,
keyboard libraries, fonts and their licence files in that root. The host still
provides the compiler and packaging tools. Check the finished image on the target
system before distributing it.

### Arch Linux (AUR)

On x86-64 Arch Linux, use the release number to stage `marqueelauncher-bin` from
the published AppImage. The preparation script verifies the download and writes
the recipe and `.SRCINFO` under `dist/aur/`.

```sh
version=2026.12.21.2
packaging/linux/aur/prepare.sh "$version"
(cd "dist/aur/$version/marqueelauncher-bin" && makepkg)
packaging/linux/aur/check.sh "dist/aur/$version"
```

For a GitHub draft, run `prepare.sh --draft` with the version and an authenticated
`gh`, then use `SRCDEST="$PWD/../.draft-cache" makepkg` in the staged package directory.
For a packaging revision, `--pkgrel N` with `N` greater than 1 changes the staging
directory to `dist/aur/<version>-<N>/`.

## What a package holds

Each Windows package includes three files alongside the program, whether built locally
or by the release workflow.

| File | From |
| --- | --- |
| `README.md` | Written for the person who downloaded it, not for a reader of the repository: `packaging/user-README.md` in the launcher's zip, `asio/marquee-asio-tray/README.md` in the tray app's own zip, which must not mention the launcher. |
| `LICENSE.txt` | The GPL (`LICENSE`) under a short preamble saying whose program it is, under which version, and where the source is: `packaging/licence-preamble-launcher.txt` or `packaging/licence-preamble-asio.txt`. |
| `THIRD-PARTY-NOTICES.txt` | Every linked crate with its licence text, made from cargo's dependency graph by `.cargo/third-party-notices.ps1`. |

The user README states what the program does, needs, contacts and stores. Keep it true when one
of those changes, and keep it short.

## On GitHub

Nothing runs automatically on pushes or pull requests; contributors run the checks locally
([CONTRIBUTING.md](../CONTRIBUTING.md#before-proposing-a-change)), and
[`.github/workflows/checks.yml`](../.github/workflows/checks.yml) can also be run on demand
(**Actions → Checks → Run workflow**).

`.github/workflows/release.yml` runs the Linux and Windows checks and `cargo audit`.
It builds the x86-64 Linux AppImage on Ubuntu 22.04 and four Windows zips
(`MarqueeLauncher` and standalone `MarqueeAsio` for x64 and x86). Each platform
keeps its packages and debug symbols in separate workflow artifacts.

- **On a tag** `v<number>` (and only a tag of that shape): the number is checked first (its
  form, and that it is dated today, yesterday or tomorrow by the runners' UTC clock), then
  [checks](../.github/workflows/checks.yml) run on both platforms. Both jobs use the
  same version. The Linux job checks the extracted AppImage's version and SHA-256.
  After both jobs succeed, a **draft** GitHub release includes the AppImage, four
  zips and a combined `SHA256SUMS.txt`, with notes generated from the commits.
  The owner publishes the draft. A rerun can update an existing draft and leaves
  published releases alone.
- **By hand** (**Actions → Release → Run workflow**): an optional number (default: today's `.1`),
  and an optional "test build" toggle to skip checks. Artifacts only, no release.
- Only the draft-release job may write to the repository (`contents: write`); everything else
  runs read-only. Third-party actions are pinned to commit SHAs, which Dependabot keeps current.

So a release from a tag:

```sh
git tag v2026.12.3.1
git push origin v2026.12.3.1
```

then read the draft on the Releases page and publish it.

## The toolchain

`rust-toolchain.toml` names the Rust version the workspace is built and checked with; rustup
installs it on the first cargo command in the checkout, and the workflows read the version from
that file. Raising it is a change like any other: run the checks with the new version first,
since a newer clippy brings new lints.
