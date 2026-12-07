# Contributing to Marquee Launcher

This repository holds two apps and a driver: Marquee Launcher (`marquee-core/` for
framework-independent core logic and `slint-app/` for the Slint UI),
the Marquee ASIO virtual driver with its audio host (`asio/marquee-asio/`), and the tray app
that fronts the driver on its own (`asio/marquee-asio-tray/`).
[asio/ARCHITECTURE.md](asio/ARCHITECTURE.md) has the driver's design, the rules its realtime
code follows and how to validate it; [docs/releases.md](docs/releases.md) has versions and
releases.

## Building

You need Rust from [rustup](https://rustup.rs), which installs the version `rust-toolchain.toml`
names on the first build; the driver and the tray app build on Windows only. On Linux the launcher builds on its own and needs the packages listed in the
[README](README.md#building).

```sh
cargo run -p marquee-slint               # the launcher, debug build
cargo build -p marquee-asio-tray         # MarqueeAsio.exe
cargo build --profile driver -p marquee-asio --target x86_64-pc-windows-msvc   # the driver
cargo run -p asio-test-host              # drive the built driver without a game
```

A plain build of the apps has no driver inside it (Register is unavailable) and is versioned
`YYYY.M.D-dev`. `create-release.bat` builds the driver for both architectures first and embeds
it, numbers the release and produces the zips in `dist/`; [docs/releases.md](docs/releases.md)
has the numbering and the release workflow.

## Before proposing a change

Run what CI runs ([.github/workflows/checks.yml](.github/workflows/checks.yml), which the
release workflow also runs before it builds a tag):

On Windows:
```sh
cargo fmt --all --check
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

On Linux (where the Windows-only ASIO/tray crates aren't built):
```sh
cargo fmt --all --check
cargo test -p marquee-core -p marquee-slint -p marquee-build-version
cargo clippy -p marquee-core -p marquee-slint -p marquee-build-version --all-targets -- -D warnings
```

If you touched a crate's Win32 surface, also build that crate alone (`cargo build -p <crate>`):
features unify across the workspace, so a missing `windows` feature can hide in a workspace
build. If you touched the driver, run `cargo run -p asio-test-host` against it, and say in the
pull request which hardware ASIO driver you tried it with. If you touched the launcher's
platform code, say whether you ran it on Windows, Linux or both.

## Conventions the code follows

- **Format with rustfmt.** CI checks it.
- **Every `unsafe` block says why it holds.** All workspace crates enable
  `clippy::undocumented_unsafe_blocks`: each block or `unsafe impl` has a `// SAFETY:` note.
  Anything read from the shared-memory transport was written by another process:
  bounds-check it and use atomic/volatile reads instead of aliasing references.
- **The realtime rules are not negotiable.** No lock, allocation or blocking call on the
  audio callback path; nothing handed to a hardware driver by pointer may be freed while the
  stream lives. [asio/ARCHITECTURE.md](asio/ARCHITECTURE.md#realtime-rules) lists them, each
  one learned from a crash.
- **The operating system goes through `marquee-core/src/platform/`.** The launcher runs on Windows
  and Linux; what differs between them is behind that module, and the UI hides what a system
  does not have.
- **UI callbacks are wired in `slint-app/src/wiring/`**, one module per feature, and panel
  state lives in a global in `ui/stores.slint`. Use the tokens in `ui/theme.slint` rather than
  literal sizes and colours.
- **The tray app stands alone.** Nothing its user can see (paths, dialogs, its README) may
  mention the launcher, and the driver does not mention games: it serves any ASIO program.
- **A new behaviour comes with a test.** Tests are inline `#[cfg(test)]` modules beside the
  code they cover.
- **Settings files stay readable by older builds.** Prefer a new `#[serde(default)]` field to
  a version bump.
- **One version scheme.** A release is `YYYY.M.D.count` and its tag is that with a `v` in front.
  The driver's forward-only update orders builds by those numbers, so no other form of version
  may be introduced ([docs/releases.md](docs/releases.md)).
- **Commit messages**: an imperative subject that starts with the area
  (`Backdrop: twice as fast`), and a short body saying what changed and why when the subject
  does not.

## Rules that protect users

- **Nothing is elevated without being asked.** Both apps run as the invoking user. The only
  elevated code is registering and unregistering the driver, which the user starts and
  Windows prompts for.
- **No download is installed unchecked without saying so.** The spice2x updater verifies the
  release's SHA-256 digest and refuses a mismatch.
- **No game files, and nothing that belongs to someone else.** The repository and the
  releases carry no game data, keys, dumps or copyrighted artwork; fixtures are made up.
- **No ASIO SDK.** The ASIO ABI in `asio/marquee-asio/src/abi.rs` is written from the public
  interface, not from Steinberg's headers. Do not paste SDK code into a change.

## Licence

Marquee Launcher and Marquee ASIO are under the GNU General Public License, version 3 or later
([LICENSE](LICENSE), the [README](README.md#licence)). By proposing a change you agree that it
is published under that licence. A file taken from elsewhere keeps its own licence: say where
it comes from and under which terms, and keep its licence file beside it; the terms must be
compatible with GPL-3.0.
