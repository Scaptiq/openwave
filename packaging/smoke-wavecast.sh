#!/usr/bin/env bash
set -euo pipefail
umask 077

if [[ ${1-} != --inside ]]; then
    if (( $# < 3 || $# > 4 )); then
        echo 'Usage: smoke-wavecast.sh STAGE EXAMPLE EMPTY_EVIDENCE_DIRECTORY [LANES]' >&2
        exit 2
    fi
    lanes=${4:-5}
    [[ $lanes =~ ^[1-5]$ ]] || { echo 'LANES must be 1..5' >&2; exit 2; }
    stage=$(realpath "$1")
    example=$(realpath "$2")
    output=$(realpath "$3")
    test -x "$stage/usr/libexec/openwave-maintenance"
    test -x "$example"
    test -d "$output"
    [[ -z $(find "$output" -mindepth 1 -maxdepth 1 -print -quit) ]]
    dbus-uuidgen >"$output/machine-id"
    args=(--unshare-user --unshare-pid --unshare-net --unshare-ipc --unshare-uts
        --die-with-parent --new-session --cap-drop ALL --clearenv)
    for path in /nix/store /usr /bin /sbin /lib /lib64 /etc/passwd /etc/group /etc/alternatives /etc/ld.so.cache; do
        [[ ! -e $path ]] || args+=(--ro-bind "$path" "$path")
    done
    args+=(--ro-bind "$output/machine-id" /etc/machine-id --proc /proc --dev /dev --tmpfs /tmp --dir /run
        --bind "$output" /work --ro-bind "$stage/usr" /installed
        --ro-bind "$example" /wavecast-peer
        --ro-bind "$(realpath "$0")" /wavecast-test
        --setenv PATH /usr/bin --setenv HOME /work --setenv LANG C.UTF-8
        --setenv OPENWAVE_WAVECAST_SMOKE 1 --setenv OPENWAVE_WAVECAST_LANES "$lanes" --chdir /work)
    exec timeout --signal=TERM --kill-after=5 160 bwrap "${args[@]}" bash /wavecast-test --inside
fi

[[ ${OPENWAVE_WAVECAST_SMOKE-} == 1 && $HOME == /work && ! -e /dev/snd && ! -e /dev/bus/usb ]]
[[ ${OPENWAVE_WAVECAST_LANES-} =~ ^[1-5]$ && $PWD == /work ]]
lanes=$OPENWAVE_WAVECAST_LANES
pw_peer=/wavecast-peer
jobs=()
cleanup() {
    trap - EXIT INT TERM
    if (("${#jobs[@]}")); then
        kill -TERM "${jobs[@]}" 2>/dev/null || true
        for pid in "${jobs[@]}"; do wait "$pid" 2>/dev/null || true; done
    fi
    rm -f /work/a.key /work/b.key
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT

# Give each mixer independent configuration and audio sockets. Physical
# discovery, portals and host audio sockets remain outside.
policy_args=(--profile=policy)
if [[ $(wireplumber --version) == *"libwireplumber 0.4."* ]]; then
    policy_args=(--config-file=policy.conf)
fi
for side in a b; do
    mkdir -p "/work/$side/run/pulse" "/work/$side/config/wireplumber/wireplumber.conf.d"
    chmod 700 "/work/$side/run"
    cat >"/work/$side/config/wireplumber/wireplumber.conf.d/90-wavecast.conf" <<'POLICY'
wireplumber.profiles = {
    policy = {
        hardware.audio = disabled
        hardware.bluetooth = disabled
        support.logind = disabled
        support.reserve-device = disabled
        support.portal-permissionstore = disabled
        script.client.access-portal = disabled
    }
}
POLICY
done

cat >/work/pipewire.conf <<'PIPEWIRE'
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    default.clock.rate = 48000
    default.clock.quantum = 256
    default.clock.min-quantum = 256
    default.clock.max-quantum = 256
    mem.warn-mlock = false
}
context.spa-libs = {
    audio.convert.* = audioconvert/libspa-audioconvert
    support.* = support/libspa-support
}
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-access args = { access.force = unrestricted } }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-spa-node-factory }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-link-factory }
]
context.objects = [
    { factory = metadata args = { metadata.name = default } }
    { factory = spa-node-factory args = {
        factory.name = support.node.driver
        node.name = Dummy-Driver
        node.group = pipewire.dummy
        priority.driver = 20000
    } }
]
PIPEWIRE
cat >/work/pulse.conf <<'PULSE'
context.properties = { log.level = 2 }
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-protocol-pulse args = {
        server.address = [ "unix:pulse/native" ]
        pulse.min.req = 256/48000
        pulse.default.req = 256/48000
        pulse.min.quantum = 256/48000
    } }
]
PULSE

instance() {
    local side=$1
    shift
    env XDG_RUNTIME_DIR="/work/$side/run" XDG_CONFIG_HOME="/work/$side/config" \
        PIPEWIRE_RUNTIME_DIR="/work/$side/run" PIPEWIRE_REMOTE=pipewire-0 \
        DBUS_SESSION_BUS_ADDRESS="unix:path=/work/$side/run/bus" \
        PULSE_SERVER="unix:/work/$side/run/pulse/native" "$@"
}
start() {
    local side=$1 log=$2
    shift 2
    (
        export XDG_RUNTIME_DIR="/work/$side/run" XDG_CONFIG_HOME="/work/$side/config"
        export PIPEWIRE_RUNTIME_DIR="/work/$side/run" PIPEWIRE_REMOTE=pipewire-0
        export PULSE_SERVER="unix:/work/$side/run/pulse/native"
        export DBUS_SESSION_BUS_ADDRESS="unix:path=/work/$side/run/bus"
        exec "$@"
    ) >"/work/$side/$log.log" 2>&1 &
    recent=$!
    jobs+=("$recent")
}
wait_for() {
    for ((attempt=0;attempt<180;attempt++)); do
        "$@" && return 0
        sleep .15
    done
    echo "Timed out: $*" >&2
    tail -25 /work/a/*.log /work/b/*.log >&2
    return 1
}
server_ready() {
    [[ -S /work/$1/run/pipewire-0 && -S /work/$1/run/pulse/native ]]
}

for side in a b; do
    sed "s@unix:pulse/native@unix:/work/$side/run/pulse/native@" /work/pulse.conf >"/work/$side/pulse.conf"
    start "$side" dbus dbus-daemon --session --address="unix:path=/work/$side/run/bus" --nofork --nopidfile
    wait_for test -S "/work/$side/run/bus"
    start "$side" pipewire pipewire -c /work/pipewire.conf
    start "$side" pulse pipewire-pulse -c "/work/$side/pulse.conf"
    wait_for server_ready "$side"
    start "$side" policy wireplumber "${policy_args[@]}"
    instance "$side" pactl load-module module-null-sink sink_name=fixture_output channels=2 channel_map=front-left,front-right
    instance "$side" pactl set-default-sink fixture_output
done

cat >/work/signals.py <<'PY'
def signal(side, lane):
    baseline = {"a": ((1000, 0.16), (1500, 0.055)), "b": ((2000, 0.11), (500, 0.075))}
    left, right = baseline[side]
    return ((left[0] + lane * 100, left[1] - lane * 0.01),
            (right[0] + lane * 100, right[1] + lane * 0.004))
PY
cat >/work/tone.py <<'PY'
import math
import struct
import sys
from signals import signal

left, right = signal(sys.argv[1], int(sys.argv[2]))
block = b"".join(struct.pack("<ff", left[1] * math.sin(2 * math.pi * left[0] * n / 48000),
                             right[1] * math.sin(2 * math.pi * right[0] * n / 48000)) for n in range(480))
try:
    while True:
        sys.stdout.buffer.write(block)
except BrokenPipeError:
    pass
PY

"$pw_peer" identity /work/a.der /work/a.key
"$pw_peer" identity /work/b.der /work/b.key
make_config() {
    local side=$1 other=$2 app=$3 bind=$4 connect=$5
    jq -n --arg side "$side" --arg other "$other" --arg app "$app" --arg bind "$bind" --arg connect "$connect" --argjson lanes "$lanes" '
      {openwave: "/installed/bin/openwave", tone_app: $app, bind: $bind,
       connect: (if $connect == "" then null else $connect end),
       certificate: ("/work/" + $side + ".der"), private_key: ("/work/" + $side + ".key"),
       peer_certificate: ("/work/" + $other + ".der"), ready: ("/work/" + $side + ".ready"),
       monitor: null, lanes: $lanes }
    ' >"/work/$side.json"
}
make_config a b "Fixture Wave A" "127.0.0.1:41400" ""
make_config b a "Fixture Wave B" "127.0.0.1:0" "127.0.0.1:41400"
start a peer "$pw_peer" peer /work/a.json
peer_a=$recent
start b peer "$pw_peer" peer /work/b.json
peer_b=$recent
wait_for test -s /work/a.ready
wait_for test -s /work/b.ready
wait_for grep -q '^WAVECAST_PEER_CONNECTED ' /work/a/peer.log
wait_for grep -q '^WAVECAST_PEER_CONNECTED ' /work/b/peer.log

tones=()
for side in a b; do
    letter=${side^^}
    for ((lane=0;lane<lanes;lane++)); do
        title="Fixture Wave $letter"
        if ((lane > 0)); then title+=" $((lane + 1))"; fi
        start "$side" "tone-$lane" timeout --signal=TERM --kill-after=2 120 bash -o pipefail -c '
            python3 -Bu /work/tone.py "$1" "$2" |
              pacat --playback --raw --format=float32le --rate=48000 --channels=2 --client-name="$3" --property="application.name=$3" --device=fixture_output
        ' bash "$side" "$lane" "$title"
        tones+=("$recent")
    done
done

serial() {
    local node=openwave_capture_wavecast_rx
    if (($2 > 0)); then node+="_$(($2 + 1))"; fi
    jq -er --arg node "$node" '
      first(.[] | select(.info.props["node.name"] == $node)
                | .info.props["object.serial"])
    ' "/work/$1/graph.json"
}

sleep 3
for side in a b; do
    instance "$side" pw-dump >"/work/$side/graph.json"
    instance "$side" pactl --format=json list sink-inputs >"/work/$side/streams.json"
done
cat >/work/record <<'BASH'
#!/usr/bin/env bash
set -euo pipefail
raw=()
if pw-cat --help 2>&1 | grep -qw -- --raw; then raw=(--raw); fi
code=0
timeout --signal=INT --kill-after=2 6 pw-cat "${raw[@]}" --record \
    --format=f32 --rate=48000 --channels=2 --target="$1" - > "$2" || code=$?
[[ $code == 124 ]]
BASH
recorders=()
for side in a b; do
    for ((lane=0;lane<lanes;lane++)); do
        start "$side" "record-$lane" bash /work/record "$(serial "$side" "$lane")" "/work/$side/rx-$lane.f32"
        recorders+=("$recent")
    done
done
for recorder in "${recorders[@]}"; do wait "$recorder"; done
# Remove the synthetic senders before mixer shutdown restores app streams.
# This avoids racing the private Pulse policy with each example's teardown.
kill -TERM "${tones[@]}"
for tone in "${tones[@]}"; do wait "$tone" || true; done
no_fixture_streams() {
    instance "$1" pactl --format=json list sink-inputs |
        jq -e 'all(.[]; (.properties["application.name"] // "") | startswith("Fixture Wave ") | not)' >/dev/null
}
wait_for no_fixture_streams a
wait_for no_fixture_streams b
status=0
kill -TERM "$peer_a" "$peer_b"
wait "$peer_a" || status=1
wait "$peer_b" || status=1

python3 -B - <<'PY'
import array
import json
import math
import os
import pathlib
from signals import signal

report = {}
for side, other in [("a", "b"), ("b", "a")]:
    report[side] = []
    for lane in range(int(os.environ["OPENWAVE_WAVECAST_LANES"])):
        data = array.array("f", pathlib.Path(f"/work/{side}/rx-{lane}.f32").read_bytes())
        assert len(data) >= 48000 * 10, (side, lane, len(data))
        for channel, (frequency, peak) in enumerate(signal(other, lane)):
            samples = data[channel + 2 * 96000:channel + 2 * 192000:2]
            rms = [math.sqrt(sum(v * v for v in samples[i:i+480]) / 480)
                   for i in range(0, len(samples), 480)]
            expected = peak / math.sqrt(2)
            frequency_seen = sum(a <= 0 < b for a, b in zip(samples, samples[1:])) / 2
            actual = {"lane": lane, "channel": channel, "rms_min": min(rms), "rms_max": max(rms),
                      "frequency": frequency_seen, "expected_rms": expected, "expected_frequency": frequency}
            print(side, actual, flush=True)
            assert math.isclose(frequency_seen, frequency, rel_tol=0.02), (side, actual)
            assert all(math.isclose(v, expected, rel_tol=0.05) for v in rms), (side, actual)
            report[side].append(actual)
pathlib.Path("/work/result.json").write_text(json.dumps(report, indent=2) + "\n")
PY
exit "$status"
