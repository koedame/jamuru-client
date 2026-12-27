# Vendored crates

## cpal

`cpal/` is cpal 0.18.2 as published on crates.io (Apache-2.0, see `cpal/LICENSE`), plus one change to
the ALSA host in `cpal/src/host/alsa/mod.rs`.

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

### Changing the copy

`tests/vendored_cpal_test.rs` pins a hash of every file in `cpal/` except its `Cargo.lock`, which a
path dependency does not use (`.gitattributes` keeps a checkout from rewriting their line endings). After an intended change, compare the difference against the published
crate and put the new hash in the test (the failure message of the test shows it).

`cargo audit` and Dependabot skip path dependencies, so
`scripts/audit-vendored.sh` audits each copy here under its crates.io name and
version; the Audit workflow runs it.

### When to remove it

Remove `cpal/`, the two `[patch.crates-io]` entries and the audit step when every distribution the app supports ships
PipeWire 1.2.0 or later (or the fix backported), or when a cpal release recovers from a lost wake-up
by itself. A version update of cpal has to bring the change along: a patch whose version no longer
matches is silently unused, which `tests/vendored_cpal_test.rs` catches.
