#!/usr/bin/env bash
# Two copies of the app, each behind its own NAT router (the kernel's iptables, in containers),
# trying to reach each other through a STUN server on a third network. Which kinds of
# NAT the two sit behind is what changes from case to case; the table at the end says which
# cases the peers heard each other in.
#
#   tests/nat/run.sh [case-name ...]       (all cases without names)
#   NAT_LAB_PEER=<path> tests/nat/run.sh   (a peer binary built from another version)
#   NAT_LAB_CLI=<path> tests/nat/run.sh cli-idle-host
#                                          (a `jamuru` binary built from another version)
#   NAT_LAB_AUDIO_SECS=10 tests/nat/run.sh (also send audio once the route is settled, and
#                                           report the delay and loss it had; a case whose
#                                           peers heard each other fails when either lost
#                                           more than NAT_LAB_MAX_LOSS of it, 0.02 unless set)
#
# The case cli-idle-host is of another kind: the real CLI creates a room from behind a router that
# forgets an idle TCP connection, waits there alone for longer than that, and a second CLI joins.
# Both have to hear each other. The signaling server is the one the CLI's tests run.
#
# Needs docker and the ability to give a container NET_ADMIN. Nothing from this checkout is
# bind-mounted: the binaries are copied into the containers, and the two peers trade their offers
# through a docker volume (kept with NAT_LAB_KEEP=1, as the containers are).
#
# What the routers can and cannot be: the kernel gives a port per destination *address and port*
# only with --random. "sequential" is a port per destination *address* (a rule per address, in a
# row), so it is a NAT whose port depends on the address alone: it stands in for one that counts
# up as it meets new destinations, and says nothing about one that counts up per destination port.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
suffix=${NAT_LAB_SUFFIX:-$$}
wan_prefix=${NAT_LAB_WAN_PREFIX:-45.153.18.}
wan=jamuru-nat-wan-$suffix
lan_a=jamuru-nat-lan-a-$suffix
lan_b=jamuru-nat-lan-b-$suffix
prefix=jamuru-nat-$suffix
lab_volume=jamuru-nat-lab-$suffix
router_image=jamuru-nat-router:lab
client_image=jamuru-nat-client:lab
stun_ips="${wan_prefix}11 ${wan_prefix}12 ${wan_prefix}13"
stuns=${stun_ips// /,}
stun_arg=$(for ip in $stun_ips; do printf '%s:3478,' "$ip"; done)
stun_arg=${stun_arg%,}
wan_a=${wan_prefix}2
wan_b=${wan_prefix}3
base_port=${NAT_LAB_BASE_PORT:-30000}
settle=${NAT_LAB_SETTLE_SECS:-20}
audio=${NAT_LAB_AUDIO_SECS:-0}
max_loss=${NAT_LAB_MAX_LOSS:-0.02}
work_root=$root/target/nat-lab
results=()
fail=0

cleanup() {
  docker rm -f "$prefix-stun" "$prefix-router-a" "$prefix-router-b" "$prefix-a" "$prefix-b" \
    >/dev/null 2>&1 || true
  docker volume rm "$lab_volume" >/dev/null 2>&1 || true
  docker network rm "$wan" "$lan_a" "$lan_b" >/dev/null 2>&1 || true
}
[ -n "${NAT_LAB_KEEP:-}" ] || trap cleanup EXIT

(cd "$root" && cargo build --bins --examples >&2)
peer_bin=${NAT_LAB_PEER:-$root/target/debug/examples/nat_lab_peer}
stun_bin=$root/target/debug/examples/nat_lab_stun
signaling_bin=$root/target/debug/examples/nat_lab_signaling
cli_bin=${NAT_LAB_CLI:-$root/target/debug/jamuru}
docker build -q -t "$router_image" "$here" >/dev/null
docker build -q -t "$client_image" -f "$here/Dockerfile.client" "$here" >/dev/null

# start_router <a|b> <env...>
start_router() {
  local side=$1; shift
  local lan=$lan_a own=$wan_a other=$wan_b net=1
  if [ "$side" = b ]; then lan=$lan_b own=$wan_b other=$wan_a net=2; fi
  docker create --name "$prefix-router-$side" --cap-add NET_ADMIN \
    --sysctl net.ipv4.ip_forward=1 ${NAT_LAB_UDP_TIMEOUT:+--sysctl net.netfilter.nf_conntrack_udp_timeout=$NAT_LAB_UDP_TIMEOUT} ${NAT_LAB_UDP_TIMEOUT:+-e UDP_TIMEOUT=$NAT_LAB_UDP_TIMEOUT} ${NAT_LAB_CT_EVENTS:+-e CT_EVENTS=1} -e WAN_PREFIX="$wan_prefix" -e STUNS="$stuns" \
    -e PEER_WAN="$other" -e BASE="$base_port" "$@" \
    --network "$wan" --ip "$own" "$router_image" >/dev/null
  docker network connect --ip "10.78.$net.2" "$lan" "$prefix-router-$side"
  docker start "$prefix-router-$side" >/dev/null
}

create_with_binary() { # create_with_binary <name> <binary> <docker create args...>
  local name=$1 binary=$2; shift 2
  docker create --name "$name" "$@" >/dev/null
  docker cp "$binary" "$name":/bin-under-test
}

start_with_binary() { # start_with_binary <name> <binary> <docker create args...>
  create_with_binary "$@"
  docker start "$1" >/dev/null
}

create_client() { # create_client <a|b> <peer args...>; /connect-at, if copied in before the start, is added to them
  local side=$1; shift
  local lan=$lan_a net=1 other=b
  if [ "$side" = b ]; then lan=$lan_b net=2 other=a; fi
  create_with_binary "$prefix-$side" "$peer_bin" --cap-add NET_ADMIN --network "$lan" --ip "10.78.$net.10" \
    -v "$lab_volume":/lab "$client_image" \
    sh -c "ip route replace default via 10.78.$net.2 && exec /bin-under-test --name $side --peer $other --dir /lab --stun $stun_arg --settle-secs $settle --audio-secs $audio \$(cat /connect-at 2>/dev/null) ${NAT_LAB_PEER_ARGS:-} \"\$@\"" sh "$@"
}

# run_case <name> <a mode> <b mode> <gap> <expected: heard|silent> [skew ms] [records: a|b|ab] [patient] [moved: a|b] [no-restun] [joined: a|b]
# skew: how many ms after B's first packet A's goes out (negative: before); empty leaves the two to
# start when each has the other's offer. record=1: a router keeps the packets nobody had sent for
# (the app's first packet to that address is then given another port). Which routers: a, b or ab
# patient: the peers go quiet for long enough for the router to forget what it kept (the flows
# time out after 8 s here, and the kernel removes them within a minute of that), and take turns
# sending first. The default is 30 s and 100 s, which takes minutes more per case.
# moved: the router a|b gives the app another port after it was told the first one (before the
# peers connect). no-restun: the peers do not ask STUN again, as the app did before. joined: that
# side entered the room, so the other learns of it later (its first probe waits longer).
run_case() {
  local name=$1 mode_a=$2 mode_b=$3 gap=$4 expected=$5 skew=${6:--} record=${7:--} patient=${8:--} moved=${9:--} norestun=${10:--} joined=${11:--}
  local settle=$settle saved_timeout=${NAT_LAB_UDP_TIMEOUT:-} saved_args=${NAT_LAB_PEER_ARGS:-}
  if [ "$patient" != - ]; then
    settle=280
    NAT_LAB_UDP_TIMEOUT=8
    NAT_LAB_PEER_ARGS="--punch-settle-ms 3000 --punch-quiet-ms 75000 --punch-second-ms 1500 --punch-window-ms 5000"
  fi
  if [ "$norestun" != - ]; then NAT_LAB_PEER_ARGS="${NAT_LAB_PEER_ARGS:-} --no-restun"; fi
  cleanup
  work=$work_root/$suffix-$name
  rm -rf "$work"; mkdir -p "$work"
  docker network create --subnet "${wan_prefix}0/24" "$wan" >/dev/null
  docker network create --internal --subnet 10.78.1.0/24 "$lan_a" >/dev/null
  docker network create --internal --subnet 10.78.2.0/24 "$lan_b" >/dev/null
  docker volume create "$lab_volume" >/dev/null
  start_with_binary "$prefix-stun" "$stun_bin" --cap-add NET_ADMIN --network "$wan" --ip "${wan_prefix}11" \
    "$client_image" \
    sh -c "ip addr add ${wan_prefix}12/24 dev eth0; ip addr add ${wan_prefix}13/24 dev eth0; ip addr add ${wan_prefix}14/24 dev eth0; ip addr add ${wan_prefix}15/24 dev eth0; exec /bin-under-test $(for ip in $stun_ips ${wan_prefix}14 ${wan_prefix}15; do printf '%s:3478 ' "$ip"; done)"
  # copying a binary takes seconds: done before any clock the case depends on starts
  local args_a=() args_b=()
  [ "$joined" != a ] || args_a=(--advertised-just-now)
  [ "$joined" != b ] || args_b=(--advertised-just-now)
  create_client a "${args_a[@]}"
  create_client b "${args_b[@]}"
  local move_ms=""
  if [ "$moved" != - ]; then move_ms=$(( $(date +%s%3N) + 9000 )); fi
  start_router a ${move_ms:+$([ "$moved" = a ] && echo "-e MOVE_AT_MS=$move_ms")} -e MODE="$mode_a" -e GAP="$gap" -e PORTSET_MIDDLE=5 -e PORTSET_BLOCKS=3,10,17,24,31,38,45,52 -e SAMPLE=1 -e RECORD_UNSOLICITED="$([[ $record == *a* ]] && echo 1 || echo 0)"
  start_router b ${move_ms:+$([ "$moved" = b ] && echo "-e MOVE_AT_MS=$move_ms")} -e MODE="$mode_b" -e GAP="$gap" -e PORTSET_MIDDLE=5 -e PORTSET_BLOCKS=3,10,17,24,31,38,45,52 -e SAMPLE=1 -e RECORD_UNSOLICITED="$([[ $record == *b* ]] && echo 1 || echo 0)"
  sleep 1.5
  if [ "$skew" != - ]; then
    # far enough on for both to have gathered and traded offers
    local base_ms=$(( $(date +%s%3N) + 6000 ))
    [ -z "$move_ms" ] || base_ms=$(( move_ms + 1500 ))
    echo "--connect-at-ms $((base_ms + skew))" >"$work/connect-at-a"
    echo "--connect-at-ms $base_ms" >"$work/connect-at-b"
    docker cp "$work/connect-at-a" "$prefix-a":/connect-at
    docker cp "$work/connect-at-b" "$prefix-b":/connect-at
  fi
  docker start "$prefix-a" >/dev/null
  docker start "$prefix-b" >/dev/null
  for _ in $(seq $(( (60 + settle + audio) * 2 ))); do
    docker logs "$prefix-a" 2>&1 | grep -q '^DONE' && docker logs "$prefix-b" 2>&1 | grep -q '^DONE' && break
    sleep 0.5
  done
  local log_a log_b
  log_a=$(docker logs "$prefix-a" 2>&1); log_b=$(docker logs "$prefix-b" 2>&1)
  local recv_a recv_b route_a route_b ms_a ms_b pps_a pps_b
  recv_a=$(sed -n 's/^STATS sent=[0-9]* received=//p' <<<"$log_a")
  recv_b=$(sed -n 's/^STATS sent=[0-9]* received=//p' <<<"$log_b")
  route_a=$(grep '^ROUTE' <<<"$log_a" | tail -1 | awk '{print $2}')
  route_b=$(grep '^ROUTE' <<<"$log_b" | tail -1 | awk '{print $2}')
  ms_a=$(grep -o 'at_ms=[0-9]*' <<<"$log_a" | tail -1 | cut -d= -f2 || true)
  ms_b=$(grep -o 'at_ms=[0-9]*' <<<"$log_b" | tail -1 | cut -d= -f2 || true)
  pps_a=$(docker logs "$prefix-router-a" 2>&1 | sed -n 's/^OUT_PPS //p' | sort -n | tail -1)
  pps_b=$(docker logs "$prefix-router-b" 2>&1 | sed -n 's/^OUT_PPS //p' | sort -n | tail -1)
  local got=silent
  if [ "${recv_a:-0}" -gt 0 ] && [ "${recv_b:-0}" -gt 0 ]; then got=heard; fi
  local verdict=ok
  if [ "$got" != "$expected" ]; then verdict="UNEXPECTED(want $expected)"; fail=1; fi
  # A moved case says something only when the app was told the port it had before the move: a
  # client that started late (a loaded machine) asks STUN after it and offers the new port
  if [ "$moved" != - ]; then
    local moved_log=$log_a; [ "$moved" = b ] && moved_log=$log_b
    if grep -Eq '^CANDIDATE reflexive .*:500[0-9][0-9]$' <<<"$moved_log"; then
      verdict="MOVED-BEFORE-GATHER(run it again)"; fail=1
    fi
  fi
  # Heard is not enough when audio was sent: a route that lets a few packets a second through
  # is heard, and nobody could play over it
  if [ "$verdict" = ok ] && [ "$got" = heard ] && [ "$audio" -gt 0 ]; then
    local side loss
    for side in a b; do
      local log=$log_a; [ "$side" = b ] && log=$log_b
      loss=$(grep '^AUDIO' <<<"$log" | grep -o 'loss=[0-9.]*' | cut -d= -f2)
      if [ -z "$loss" ] || awk -v l="$loss" -v m="$max_loss" 'BEGIN {exit !(l > m)}'; then
        verdict="LOST(${side} ${loss:-?} > $max_loss)"; fail=1
      fi
    done
  fi
  results+=("$(printf '%-22s A=%-10s B=%-10s gap=%-3s %-7s recv a=%s b=%s  route a=%s b=%s  moved-at a=%sms b=%sms  max-out-pps a=%s b=%s  %s' \
    "$name" "$mode_a" "$mode_b" "$gap" "$got" "${recv_a:-?}" "${recv_b:-?}" "${route_a:-?}" "${route_b:-?}" "${ms_a:--}" "${ms_b:--}" "${pps_a:-?}" "${pps_b:-?}" "$verdict")")
  if [ "$verdict" != ok ]; then
    echo "--- A:"; echo "$log_a"; echo "--- B:"; echo "$log_b"
  fi
  echo "${results[-1]}"
  NAT_LAB_UDP_TIMEOUT=$saved_timeout NAT_LAB_PEER_ARGS=$saved_args
  grep -h "^GATHER_MS\|^AUDIO" <<<"$log_a" | sed "s/^/    a: /"
  grep -h "^GATHER_MS\|^AUDIO" <<<"$log_b" | sed "s/^/    b: /"
}

run_cli_idle_host() {
  local name=cli-idle-host tcp_idle=${NAT_LAB_TCP_IDLE_SECS:-20} alone=60 server=${wan_prefix}11:8080 wan_joiner=${wan_prefix}20
  cleanup
  docker network create --subnet "${wan_prefix}0/24" "$wan" >/dev/null
  docker network create --internal --subnet 10.78.1.0/24 "$lan_a" >/dev/null
  docker network create --internal --subnet 10.78.2.0/24 "$lan_b" >/dev/null
  start_with_binary "$prefix-stun" "$signaling_bin" --network "$wan" --ip "${wan_prefix}11" \
    "$client_image" /bin-under-test "$server"
  start_router a -e MODE=cone -e TCP_IDLE="$tcp_idle" \
    --sysctl net.netfilter.nf_conntrack_tcp_timeout_established="$tcp_idle" \
    --sysctl net.netfilter.nf_conntrack_tcp_loose=0
  sleep 1.5
  local audio_args="--preset balanced --sample-rate 48000"
  start_with_binary "$prefix-a" "$cli_bin" -i --cap-add NET_ADMIN --network "$lan_a" --ip 10.78.1.10 \
    "$client_image" \
    sh -c "ip route replace default via 10.78.1.2 && HOME=/tmp exec /bin-under-test create-room --server http://$server --input-tone 440 --output-file /tmp/played.f32 $audio_args"
  local code=""
  for _ in $(seq 60); do
    code=$(docker logs "$prefix-a" 2>/dev/null | awk '/^Invite code:/ {print $3; exit}')
    [ -z "$code" ] || break
    sleep 0.5
  done
  local got=silent kept=0
  if [ -n "$code" ]; then
    echo "    the host waits alone for ${alone}s (the router forgets a TCP connection idle for ${tcp_idle}s)"
    sleep "$alone"
    kept=$(docker exec "$prefix-router-a" conntrack -L -p tcp --orig-src 10.78.1.10 2>/dev/null | grep -c ESTABLISHED || true)
    start_with_binary "$prefix-b" "$cli_bin" -i --network "$wan" --ip "$wan_joiner" "$client_image" \
      sh -c "HOME=/tmp exec /bin-under-test join-room --server http://$server --room $code --input-tone 660 --output-file /tmp/played.f32 $audio_args"
    for _ in $(seq 60); do
      if docker logs "$prefix-a" 2>/dev/null | grep -q 'Audio is flowing' &&
        docker logs "$prefix-b" 2>/dev/null | grep -q 'Audio is flowing'; then
        got=heard
        break
      fi
      sleep 0.5
    done
  fi
  local verdict=ok
  if [ "$got" != heard ]; then
    verdict="UNEXPECTED(want heard)"; fail=1
    echo "--- A:"; docker logs "$prefix-a" 2>&1 || true
    echo "--- B:"; docker logs "$prefix-b" 2>&1 || true
    echo "--- server:"; docker logs "$prefix-stun" 2>&1 || true
  fi
  results+=("$(printf '%-22s %-7s  connections to the server the router still knew after %ss: %s  %s' \
    "$name" "$got" "$alone" "$kept" "$verdict")")
  echo "${results[-1]}"
}

cases=(
  "both-cone            cone       cone       0  heard"
  "b-sequential         cone       sequential 0  heard"
  "b-sequential-gap6    cone       sequential 6  heard"
  "b-sequential-gap13   cone       sequential 13 heard"
  "b-sequential-gap25   cone       sequential 25 silent"
  "both-sequential      sequential sequential 0  heard"
  "b-random             cone       random     0  silent"
  "both-random          random     random     0  silent"
  "b-portset            cone       portset    0  heard"
  "record-b-b-first      cone       cone       0  heard  1000  b"
  "record-b-a-first      cone       cone       0  silent -1000 b"
  "record-b-same-time    cone       cone       0  heard  0     b"
  "record-b-a-first-300  cone       cone       0  heard  -300  b"
  "record-a-a-first      cone       cone       0  heard  -1000 a"
  "record-a-b-first      cone       cone       0  silent 1000  a"
  "record-both-a-first   cone       cone       0  silent -1000 ab"
  "record-both-same-time cone       cone       0  heard  0     ab"
  "record-b-a-joined-first cone    cone       0  heard  -1000 b  -  -  -  a"
  "record-b-a-joined-first-1700 cone cone     0  heard  -1700 b  -  -  -  a"
  "patient-b-a-first     cone       cone       0  heard  -1000 b  1"
  "patient-b-same-time   cone       cone       0  heard  0     b  1"
  "patient-a-b-first     cone       cone       0  heard  1000  a  1"
  "patient-both-a-first  cone       cone       0  silent -1000 ab 1"
  "moved-a-no-restun     cone       cone       0  silent 0     -  -  a  1"
  "moved-a               cone       cone       0  heard  0     -  -  a"
  "moved-b               cone       cone       0  heard  0     -  -  b"
)
for line in "${cases[@]}"; do
  read -r name mode_a mode_b gap expected skew record patient moved norestun joined <<<"$line"
  if [ "$#" -gt 0 ] && ! printf '%s\n' "$@" | grep -qx "$name"; then continue; fi
  run_case "$name" "$mode_a" "$mode_b" "$gap" "$expected" "${skew:--}" "${record:--}" "${patient:--}" "${moved:--}" "${norestun:--}" "${joined:--}"
done
if [ "$#" -eq 0 ] || printf '%s\n' "$@" | grep -qx cli-idle-host; then
  run_cli_idle_host
fi

if [ "${#results[@]}" -eq 0 ]; then
  echo "no case ran (no case is named: $*)" >&2
  exit 1
fi

echo
echo "== results"
printf '%s\n' "${results[@]}"
exit $fail
