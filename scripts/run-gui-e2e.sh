#!/bin/bash
# Runs the GUI E2E scenarios (tests/e2e, `gui` feature) on Linux with no
# display and no sound card: the app runs under Xvfb, and its audio devices are
# PipeWire null sinks reached through ALSA PCMs.
#
#   scripts/run-gui-e2e.sh [cargo test filter...]
#
# Needs: xvfb, dbus, pipewire, pipewire-pulse, pipewire-alsa, wireplumber, and
# what the app needs to build (libwebkit2gtk-4.1-dev ...). Everything the
# script starts is stopped on exit, and nothing outside a temporary directory
# is written (the ALSA PCMs are passed in through ALSA_CONFIG_PATH).
set -u

repo="$(cd "$(dirname "$0")/.." && pwd)"

runtime_dir="$(mktemp -d /tmp/jamuru-gui-e2e.XXXXXX)"
chmod 700 "$runtime_dir"
export XDG_RUNTIME_DIR="$runtime_dir"

pids=()
cleanup() {
  rc=$?
  for pid in "${pids[@]:-}"; do
    [ -n "$pid" ] && kill "$pid" 2>/dev/null
  done
  wait 2>/dev/null
  rm -rf "$runtime_dir"
  exit "$rc"
}
trap cleanup EXIT INT TERM

# Without a session bus WirePlumber exits right after it starts, and the nodes
# below stay suspended.
dbus-daemon --session --print-address=1 >"$runtime_dir/dbus-address" 2>/dev/null &
pids+=($!)
for _ in $(seq 1 50); do
  [ -s "$runtime_dir/dbus-address" ] && break
  sleep 0.1
done
if [ ! -s "$runtime_dir/dbus-address" ]; then
  echo "could not start dbus-daemon" >&2
  exit 2
fi
DBUS_SESSION_BUS_ADDRESS="$(cat "$runtime_dir/dbus-address")"
export DBUS_SESSION_BUS_ADDRESS

pipewire &>/dev/null &
pids+=($!)
sleep 1
pipewire-pulse &>/dev/null &
pids+=($!)
sleep 1
wireplumber &>/dev/null &
pids+=($!)
sleep 2

create_null_sink() { # <name> <channels> <positions> [extra properties]
  pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 \
    node.description=$1 media.class=Audio/Sink object.linger=true audio.channels=$2 \
    audio.position=[$3] monitor.channel-volumes=true monitor.passthrough=true ${4:-} }" >/dev/null 2>&1
}
create_null_sink jamjam-test-sink 2 "FL FR"
# The default output and input are kept apart from the sink the tests play
# into. Otherwise an app that does not pin a device writes into the test sink
# while its default input is that sink's monitor, and two apps feed each
# other's output back in a loop that never dies down.
create_null_sink jamjam-default-sink 2 "FL FR" "priority.session=3000"
pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=jamjam-silent-source \
  node.description=jamjam-silent-source media.class=Audio/Source/Virtual object.linger=true audio.channels=2 \
  audio.position=[FL FR] priority.session=3000 }" >/dev/null 2>&1
# Stands in for a multi-channel interface. The positions are UNK so a channel
# is only ever reached by its number (FL FR FC ... would be down- and up-mixed).
create_null_sink jamjam-test-8ch 8 "UNK UNK UNK UNK UNK UNK UNK UNK"

# The ALSA PCMs cpal finds the sinks by (alsa:<name>).
cat >"$runtime_dir/asound.conf" <<'ASOUND'
@hooks [ { func load files [ "/usr/share/alsa/alsa.conf" "/etc/asound.conf" ] } ]
pcm.jamjam-test-sink {
  type pipewire
  playback_node "jamjam-test-sink"
  capture_node "jamjam-test-sink"
  hint { show on description "jamjam-test-sink" }
}
pcm.jamjam-test-8ch {
  type pipewire
  playback_node "jamjam-test-8ch"
  capture_node "jamjam-test-8ch"
  hint { show on description "jamjam-test-8ch" }
}
ASOUND
export ALSA_CONFIG_PATH="$runtime_dir/asound.conf"
# A capture opened on a sink reads that sink's monitor; a stereo stream is not
# spread over channels 3-8 of the 8-channel sink.
export PIPEWIRE_PROPS="{ stream.capture.sink=true channelmix.upmix=false }"

echo "XDG variables set: $(compgen -e | grep '^XDG_' | tr '\n' ' ')"

# The app embeds ui/dist at build time, so build it fresh.
(
  cd "$repo/ui" || exit 1
  [ -d node_modules ] || npm ci --no-audit --no-fund || exit 1
  npm run build || exit 1
) || exit 1

# The tests start src-tauri/target/debug/jamuru-app.
cargo build --manifest-path "$repo/src-tauri/Cargo.toml" --features e2e-control,debug-remote || exit 1

cd "$repo/tests/e2e" || exit 1
xvfb-run -a -s "-screen 0 1280x800x24" \
  cargo test --features gui --test gui -- --test-threads=1 "$@"
