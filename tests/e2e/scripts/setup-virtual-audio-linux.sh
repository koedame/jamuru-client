#!/bin/bash
# Setup virtual audio devices on Linux using PipeWire
#
# Creates the virtual sinks and source the GUI E2E tests run against.
# Requires PipeWire and WirePlumber to be installed and running.
#
# Usage: ./setup-virtual-audio-linux.sh [create|alsa-config|destroy|status]
#
# Run the app and the tests with ALSA_CONFIG_PATH pointing at the output of
# alsa-config, and PIPEWIRE_PROPS='{ stream.capture.sink=true channelmix.upmix=false }'
# so that a capture opened on a sink reads that sink's monitor, and a stereo
# stream is not spread over channels 3-8.

set -euo pipefail

SINK_NAME="jamjam-test-sink"
DEFAULT_SINK_NAME="jamjam-default-sink"
SOURCE_NAME="jamjam-silent-source"
SINK_8CH_NAME="jamjam-test-8ch"

create_null_sink() { # <name> <channels> <positions> [extra properties]
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 \
        node.description=$1 media.class=Audio/Sink object.linger=true audio.channels=$2 \
        audio.position=[$3] monitor.channel-volumes=true monitor.passthrough=true ${4:-} }" >/dev/null
}

require_nodes() { # <name>...
    local name listed missing
    for _ in $(seq 1 50); do
        listed=$(pw-cli list-objects Node)
        missing=""
        for name in "$@"; do
            grep -qF "node.name = \"$name\"" <<<"$listed" || missing="$missing $name"
        done
        [ -z "$missing" ] && return 0
        sleep 0.1
    done
    echo "Error: PipeWire did not create:$missing" >&2
    return 1
}

create_devices() {
    if ! pgrep -x "pipewire" > /dev/null; then
        echo "Error: PipeWire is not running" >&2
        echo "Start PipeWire with: systemctl --user start pipewire pipewire-pulse wireplumber" >&2
        exit 1
    fi

    create_null_sink "$SINK_NAME" 2 "FL FR"
    # The default output and input are kept apart from the sink the tests play
    # into. Otherwise an app that does not pin a device writes into the test sink
    # while its default input is that sink's monitor, and two apps feed each
    # other's output back in a loop that never dies down.
    create_null_sink "$DEFAULT_SINK_NAME" 2 "FL FR" "priority.session=3000"
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$SOURCE_NAME \
        node.description=$SOURCE_NAME media.class=Audio/Source/Virtual object.linger=true audio.channels=2 \
        audio.position=[FL FR] priority.session=3000 }" >/dev/null
    # Stands in for a multi-channel interface. The positions are UNK so a channel
    # is only ever reached by its number (FL FR FC ... would be down- and up-mixed).
    create_null_sink "$SINK_8CH_NAME" 8 "UNK UNK UNK UNK UNK UNK UNK UNK"

    require_nodes "$SINK_NAME" "$DEFAULT_SINK_NAME" "$SOURCE_NAME" "$SINK_8CH_NAME"
}

# The ALSA PCMs cpal finds the sinks by (alsa:<name>).
print_alsa_config() {
    echo '@hooks [ { func load files [ "/usr/share/alsa/alsa.conf" "/etc/asound.conf" ] } ]'
    local name
    for name in "$SINK_NAME" "$SINK_8CH_NAME"; do
        cat <<ASOUND
pcm.$name {
  type pipewire
  playback_node "$name"
  capture_node "$name"
  hint { show on description "$name" }
}
ASOUND
    done
}

destroy_devices() {
    local name
    for name in "$SINK_NAME" "$DEFAULT_SINK_NAME" "$SOURCE_NAME" "$SINK_8CH_NAME"; do
        pw-cli destroy "$name"
    done
}

status() {
    echo "Virtual audio device status:"
    echo ""
    echo "PipeWire nodes:"
    pw-cli list-objects Node | grep -E "jamjam-" || echo "No jamuru devices found"
    echo ""
    echo "PipeWire links:"
    pw-link -l 2>/dev/null | grep -E "jamjam-" || echo "No jamuru links found"
}

usage() {
    echo "Usage: $0 [create|alsa-config|destroy|status]"
    echo ""
    echo "Commands:"
    echo "  create      - Create virtual audio devices"
    echo "  alsa-config - Print the ALSA configuration that names the sinks"
    echo "  destroy     - Destroy virtual audio devices"
    echo "  status      - Show current virtual audio device status"
}

case "${1:-create}" in
    create)
        create_devices
        ;;
    alsa-config)
        print_alsa_config
        ;;
    destroy)
        destroy_devices
        ;;
    status)
        status
        ;;
    *)
        usage
        exit 1
        ;;
esac
