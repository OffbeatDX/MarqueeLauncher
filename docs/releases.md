# Releases

## The version

A release is numbered `YYYY.M.D.count`: the date it was cut (local time, no leading zeros) and
that day's release count (`2026.12.3.1`, `.2`, ...). Both apps of a release carry the same
number. It is the only release scheme: the tag is the number with a `v` in front
(`v2026.12.3.1`), and nothing else is accepted as a release number anywhere.

The `marquee-build-version` crate (`build-version/`) works it out for both apps' build scripts
(`APP_VERSION`):

- **Only a release build takes a number.** That is a build with `MARQUEE_RELEASE_BUILD=1` (set
  by `create-release.bat`) in a profile that inherits from `release`, or one given its number in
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

## What a package holds

Besides the program, every package carries three files, the same from `create-release.bat` and
from the workflow:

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

`.github/workflows/release.yml` runs the checks (formatting, tests, clippy, and `cargo audit`),
builds the Windows zips (`MarqueeLauncher` and standalone `MarqueeAsio` for x64 and x86), and keeps
the packages and debug symbols as the run's artifacts.

- **On a tag** `v<number>` (and only a tag of that shape): the number is checked first (its
  form, and that it is dated today, yesterday or tomorrow by the runners' UTC clock), then
  [checks](../.github/workflows/checks.yml) run on Windows along with `cargo audit`, then both
  apps and drivers build with that number and confirm `.app-version` and both exes' version
  resources match. The run ends with a **draft** GitHub release holding the two zips and
  `SHA256SUMS.txt`, with notes generated from the commits. Nothing is public until the owner
  publishes the draft. Running the tag again updates the draft; a published release is never
  changed.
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
