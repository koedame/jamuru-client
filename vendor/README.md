# Vendored crates

## cpal

`cpal/` is cpal 0.18.2 as published on crates.io (Apache-2.0, see `cpal/LICENSE`), plus the changes
below:

- [Lost wake-ups](#lost-wake-ups) in the ALSA host (`cpal/src/host/alsa/mod.rs`).
- [Lengths reported by the system](#lengths-reported-by-the-system) in the CoreAudio and PipeWire
  hosts.
- [Period sizes at one rate](#period-sizes-at-one-rate) in the ALSA host.

## Lost wake-ups

### Why

The `pipewire-alsa` plugin of PipeWire before 1.2.0 can lose its own wake-up: two threads update its
event file descriptor without a lock
([PipeWire #3711](https://gitlab.freedesktop.org/pipewire/pipewire/-/issues/3711), fixed upstream by
`2b11efdf`, `6ab10237` and `62aa77d4`). Ubuntu 24.04 ships 1.0.5 without the fix. cpal waits for that
wake-up without a time limit, so the audio callback stops until the app opens the device again, about
a second of silence each time.

### What changed

- A stream opened without a timeout now waits at most two periods (and not less than 10 ms).
- When the wait runs out on a running or prepared stream, the events are claimed as ready. That makes
  the plugin look again at what it has, and a period is processed only if one is really there.
- The stream then keeps going without waiting until less than a period is left. The plugin signals
  only when its state changes, so it recovers only after it has seen the stream caught up. Handling
  one period per time limit would leave it silent for good, with the audio arriving far too slowly.

## Lengths reported by the system

Three reads trusted a length that can be larger than what was actually written.

- `cpal/src/host/coreaudio/macos/enumerate.rs` (device list) and `.../macos/device.rs` (sample rate
  ranges, twice) sized their buffer with one call and filled it with another. If the list shrank in
  between, for example because a device was unplugged, the tail of the buffer was read
  uninitialised. The length now comes from the size the second call reports.
- `cpal/src/host/pipewire/stream.rs` built the input buffer from the chunk size the server reports.
  It is now limited to the mapped buffer. The app does not build the `pipewire` feature.

## Period sizes at one rate

`supported_input_configs` and `supported_output_configs` report one range of period sizes for all
the rates a device converts to. ALSA's `dmix` and `dsnoop` run at one period, but behind the `plug`
in front of them the listed range starts at that period counted at 4 kHz, so a size inside the range
is still refused when the stream opens. `alsa::Device::period_size_range` asks for the range at the
rate, channel count and format the stream will use.

## Changing the copy

`tests/vendored_cpal_test.rs` pins a hash of every file in `cpal/` except its `Cargo.lock`, which a
path dependency does not use (`.gitattributes` keeps a checkout from rewriting their line endings). After an intended change, compare the difference against the published
crate and put the new hash in the test (the failure message of the test shows it).

`cargo audit` and Dependabot skip path dependencies, so
`scripts/audit-vendored.sh` audits each copy here under its crates.io name and
version; the Audit workflow runs it.

## When to remove it

Remove `cpal/`, the three `[patch.crates-io]` entries and the audit step when a cpal release covers
the changes above. The lost wake-ups also stop mattering once every distribution the app supports
ships PipeWire 1.2.0 or later (or the fix backported). A version update of cpal has to bring along
whatever the release does not cover: a patch whose version no longer matches is silently unused,
which `tests/vendored_cpal_test.rs` catches.
