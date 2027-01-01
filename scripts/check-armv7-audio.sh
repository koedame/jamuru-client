#!/usr/bin/env bash
set -euo pipefail

triple=arm-linux-gnueabihf

export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_LIBDIR="/usr/lib/${triple}/pkgconfig:/usr/share/pkgconfig"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_LINKER="${triple}-gcc"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABIHF_RUNNER=qemu-arm
export CC_armv7_unknown_linux_gnueabihf="${triple}-gcc"

cargo test --locked --target armv7-unknown-linux-gnueabihf --test alsa_timestamp_test
