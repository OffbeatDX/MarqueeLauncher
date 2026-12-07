<!-- See CONTRIBUTING.md. -->

**What changes, and why**

**How it was checked**

- [ ] `cargo fmt --all --check`, `cargo test` and `cargo clippy --all-targets -- -D warnings` pass (use `--workspace` on Windows, `-p marquee-slint` on Linux)
- [ ] New behaviour has a test
- [ ] Driver changes: run with `asio-test-host`, and the hardware ASIO driver it was tried with is named above

By proposing this change you agree that it is published under the project's licence,
GPL-3.0-or-later (`LICENSE`).
