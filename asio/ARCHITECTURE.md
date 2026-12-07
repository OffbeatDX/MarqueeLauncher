# Marquee ASIO audio ownership

The game loads `marquee_asio.dll`, but the vendor ASIO driver is loaded by a
matching `MarqueeAsioHost32.exe` or `MarqueeAsioHost64.exe`. Registration installs
all four files. The DLL and host speak a versioned protocol, so they are always
replaced as a set: once registered, each app installs its own build's four files
without elevation (the registry only holds fixed paths into the user's driver
folder), and only while no game has any of them loaded, so a running game never
pairs an old DLL with a new host.

Updates only go forward. The tray ships in its own zip, so it can run next to a
launcher from a different release. The stamp beside the files (`driver.json`)
records the installing app's `APP_VERSION` (`YYYY.M.D.count`), and an app only
replaces files whose stamp is older than itself, missing, or unreadable; a newer
install is reported as such and left alone. That number is the only release
scheme, because builds are ordered by comparing it. A build that isn't a release
is `YYYY.M.D-dev` and ranks by its date alone, below that day's releases; dev
builds of one day replace each other's files, so driver work can iterate. The stamp also records each file's
size and mtime as written, so the status poll can confirm nothing changed with a
stamp read and four `stat`s instead of reading the files.

The hardware owner is launched through a short-lived bootstrap. The bootstrap
exits before initialization completes, leaving the owner outside the live game
process tree. `taskkill /T /F` against the game therefore closes the control pipe
without killing the hardware owner. The owner stops, disposes and releases the
vendor driver on its control thread, then exits. A per-device mutex prevents the
next connection from opening the hardware before that cleanup finishes.

## Audio and latency

Each hardware callback requests the corresponding game buffer through shared
memory, then waits for that request's completion event before converting samples
and calling the vendor's outputReady. The original hardware buffer index and
sample position are preserved. The game callback runs under MMCSS. The audio
path uses no pipe RPC, heap allocation, or Rust mutex in the hardware callback.

This replaces the original fixed-period pipeline, which discarded game buffers
that completed after an artificial deadline. Real game logs showed hundreds of
these discards even at 256 frames. Empty callback tests did not expose the issue.

The completion wait is capped at 100 ms to handle an unresponsive game. This is
a failure timeout, not a buffering delay: normal callbacks return as soon as the
game finishes. Pipe disconnect or stop cancels the wait immediately, before
stopping the vendor. Timeout emits silence and increments a diagnostic counter.
Slots have explicit ownership, so a late callback cannot race hardware reads or
have its storage reused while still writing.

No additional whole-period transport latency is added. The shared-memory/event
handoff consumes part of the hardware callback's processing budget; scheduling
and game processing still have to fit the device's real deadline. This cannot
prevent hardware underruns caused by excessive game stalls or system load.
Auto preserves the vendor's preferred size, including 16 frames; an explicit
Marquee buffer setting overrides that preference. Hardware sample
rate is not changed to accommodate the transport.

The game sees two output channels and no inputs. The owner converts to the first
two hardware output channels, supporting little-endian 16/24/32-bit PCM,
float32/64, and the ASIO aligned integer formats. Unsupported formats fail buffer
creation instead of being interpreted as another format.

The game-side volume and loopback pass finishes before output is published. The
game-facing `outputReady` reports unsupported: an early signal must not let the
hardware read samples before that processing finishes. Loopback is independent
of the output gain and uses the negotiated hardware rate. Its realtime tap fills
a stack chunk of stereo frames and pushes it into a lock-free SPSC ring, so the
mirror thread can never block the audio callback. The WASAPI mirror remains
best-effort; independent endpoint clocks and game stalls can cause mirror drops.

## Realtime rules

Each of these was learned from a crash.

- Anything handed to a downstream driver by pointer must **outlive the stream**. Real drivers
  retain the `ASIOCallbacks*` and re-read it from their realtime thread. Hence
  `Inner.down_cbs` is boxed, and the host keeps disposed streams alive until the vendor driver
  is released.
- A **null callback slot means "unsupported"**. Never null a slot the host provided: the host
  answers 1 to `kAsioSupportsTimeInfo`, so the downstream calls `bufferSwitchTimeInfo`, and a
  nulled slot is an instant crash.
- `getSamplePosition` is polled on the realtime thread inside every `bufferSwitch`. It must
  stay lock-free (it forwards via the cached `AsioObject.position_obj`). Never hold the `Inner`
  mutex across a downstream call.
- Anything read from the shared-memory transport was written by another process: bounds-check
  it and use volatile or atomic accesses.
- The DLL and host speak a versioned protocol (`broker::VERSION`) and must come from the same
  build, which is why registration installs all four files together.

## Failure handling and controls

Initialization fails visibly if the helper or vendor driver cannot be loaded.
It does not report successful initialization followed by silent fallback.
Stop/dispose errors preserve lifecycle flags for retry. Callbacks and buffers
remain alive through downstream release. A second initialized driver object in
the same game process is rejected rather than replacing the active callback
router.

Both frontends share registration, `asio-settings.json`, and the live volume
mapping. Settings writes lock a sibling file, merge edited fields against the
latest disk state, assign a revision under that lock, and replace JSON through a
unique temporary file. UI polling does not replay delayed persisted volume over
a newer live drag. The volume mapping supports either elevation/startup order.

## Validation

Build driver DLLs and owners with the `driver` profile; the release script embeds
both architectures in both frontends. `asio-test-host` leaves live volume alone
unless `--volume-sweep` is explicitly passed.

```powershell
cargo test -p marquee-asio -p marquee-asio-shared -p marquee-asio-admin --lib
cargo build --profile driver -p marquee-asio -p asio-test-host
.\asio\test-reconnect.ps1 -Loopback -Cycles 3
cargo build --profile driver -p marquee-asio -p asio-test-host --target i686-pc-windows-msvc
.\asio\test-reconnect.ps1 -BuildDirectory target\i686-pc-windows-msvc\driver -Loopback -Cycles 3
```

The reconnect script opens the real hardware. Run it with games closed. It uses
an isolated AppData fixture under `target/asio-validation`, checks cleanup after
forced process-tree termination, and verifies the next connection. It does not
register the test driver or alter the user's saved settings. `-Loopback` copies
the configured mirror endpoint into the fixture. Protocol tests use silent
buffers; these tests do not replace an audible game/OBS soak test.

`asio-driver.log` records the game-side lifecycle. `asio-host-<pid>.log` records
hardware stop/dispose results, disconnect cleanup, callback timeouts, and the
maximum handoff duration, and callbacks exceeding one hardware period. These
distinguish failed cleanup from scheduling underruns. Hardware/kernel failures
that also defeat the vendor's own stop/release still need device-specific
investigation; process isolation cannot repair vendor firmware.

Regression coverage also passes nonzero stereo samples across repeated slot wraps
at 64/256/1024 frames, with deliberate 10 ms consumer stalls. It checks timeout
ownership and disconnect cancellation. The test host's `--stall-callback` option
sleeps 10 ms every 32 callbacks; `--buffer=64` selects a supported size explicitly,
and `--restart` verifies a stop → start → stop cycle before teardown.
Those hardware protocol tests remain silent and do not certify audible playback.
