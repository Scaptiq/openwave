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
    if [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 ]]; then
        command -v pw-profiler >/dev/null
        args+=(--setenv OPENWAVE_WAVECAST_PCM_DIAGNOSTICS 1)
    fi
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
    # Like a desktop session, raise data threads through RLIMIT_RTPRIO when
    # the host allows it. Without a limit this module only logs and continues.
    { name = libpipewire-module-rt
        args = { rtportal.enabled = false rtkit.enabled = false }
        flags = [ ifexists nofail ] }
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-profiler }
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
    { name = libpipewire-module-rt
        args = { rtportal.enabled = false rtkit.enabled = false }
        flags = [ ifexists nofail ] }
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

# Desktop sources and recorders such as games or OBS run their audio on
# realtime data threads. Give the single-threaded fixture clients the same
# treatment when RLIMIT_RTPRIO allows it, so CPU contention measures OpenWave
# rather than a starved test fixture. Without a limit the fixtures run as before.
fixture_rt=()
if chrt -f 10 true 2>/dev/null; then
    fixture_rt=(chrt -f 10)
    echo 'Fixture tone sources and recorders use SCHED_FIFO priority 10.'
fi
export FIXTURE_RT="${fixture_rt[*]}"

tones=()
for side in a b; do
    letter=${side^^}
    for ((lane=0;lane<lanes;lane++)); do
        title="Fixture Wave $letter"
        if ((lane > 0)); then title+=" $((lane + 1))"; fi
        start "$side" "tone-$lane" timeout --signal=TERM --kill-after=2 120 ${fixture_rt[@]+"${fixture_rt[@]}"} bash -o pipefail -c '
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
properties=()
help=$(pw-cat --help 2>&1 || true)
if grep -qw -- --raw <<<"$help"; then raw=(--raw); fi
if [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 ]] && grep -qw -- --properties <<<"$help"; then
    name=${2##*/}
    properties=(--properties "{\"node.name\":\"wavecast_smoke_record_${name%.f32}\"}")
fi
code=0
read -ra fixture_rt <<<"${FIXTURE_RT-}"
timeout --signal=INT --kill-after=2 6 ${fixture_rt[@]+"${fixture_rt[@]}"} pw-cat "${raw[@]}" "${properties[@]}" --record \
    --format=f32 --rate=48000 --channels=2 --target="$1" - > "$2" || code=$?
[[ $code == 124 ]]
BASH
profilers=()
if [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 ]]; then
    # The five-lane graphs peak around 2,400 profiler samples/s per side.
    # Start on the ready graph and leave headroom for the full six-second capture
    # even with additional drivers active. Bound both wall time and sample count.
    for side in a b; do
        start "$side" profiler timeout --signal=INT --kill-after=2 12 pw-profiler -J -n 40000
        profilers+=("$recent")
    done
    for side in a b; do
        wait_for grep -q '"type": "clock"' "/work/$side/profiler.log"
    done
    # Pin each raw file to the profiler's monotonic clock without changing the
    # recorder's stdout buffering. The first write is a bound, not a sample timestamp.
    python3 -B - "$lanes" >/work/capture-first-write.json <<'ANCHOR' &
import json
from pathlib import Path
import sys
from time import monotonic_ns, sleep

start = monotonic_ns()
waiting = {f"{side}/rx-{lane}.f32": start for side in "ab" for lane in range(int(sys.argv[1]))}
seen = {}
while waiting and monotonic_ns() - start < 4_000_000_000:
    for path, last_empty in list(waiting.items()):
        before = monotonic_ns()
        try:
            size = Path(path).stat().st_size
        except FileNotFoundError:
            size = 0
        if size:
            seen[path] = {"last_empty_ns": last_empty, "first_nonempty_ns": monotonic_ns(), "bytes": size}
            del waiting[path]
        else:
            waiting[path] = before
    if waiting:
        sleep(.002)
print(json.dumps(seen))
ANCHOR
    anchor_pid=$!
    jobs+=("$anchor_pid")
fi
recorders=()
for side in a b; do
    for ((lane=0;lane<lanes;lane++)); do
        start "$side" "record-$lane" bash /work/record "$(serial "$side" "$lane")" "/work/$side/rx-$lane.f32"
        recorders+=("$recent")
    done
done
status=0
for recorder in "${recorders[@]}"; do wait "$recorder" || status=1; done
if (("${#profilers[@]}")); then
    wait "$anchor_pid" || status=1
    for profiler in "${profilers[@]}"; do
        if ! kill -INT "$profiler" 2>/dev/null; then
            echo 'PipeWire profiling stopped before the PCM recorders finished.' >&2
            status=1
        fi
    done
    for profiler in "${profilers[@]}"; do wait "$profiler" || true; done
fi
# Remove the synthetic senders before mixer shutdown restores app streams.
# This avoids racing the private Pulse policy with each example's teardown.
kill -TERM "${tones[@]}" || status=1
for tone in "${tones[@]}"; do wait "$tone" || true; done
no_fixture_streams() {
    instance "$1" pactl --format=json list sink-inputs |
        jq -e 'all(.[]; (.properties["application.name"] // "") | startswith("Fixture Wave ") | not)' >/dev/null
}
wait_for no_fixture_streams a || status=1
wait_for no_fixture_streams b || status=1
kill -TERM "$peer_a" "$peer_b" || status=1
wait "$peer_a" || status=1
wait "$peer_b" || status=1

python3 -B - "$status" <<'PY'
import array
import collections
import json
import math
import os
import pathlib
import sys
from signals import signal

RATE = 48000
START = 2 * RATE
END = 4 * RATE
MIN_FRAMES = 5 * RATE
WINDOW = 480
RMS_TOLERANCE = 0.05
FREQUENCY_TOLERANCE = 0.02
root = pathlib.Path.cwd()


def zero_runs(data):
    """Report exact stereo zero runs, excluding isolated tone zero crossings."""
    whole = collections.Counter()
    measured = collections.Counter()
    start = None
    first = None
    measured_frames = 0
    frames = len(data) // 2
    for frame in range(frames + 1):
        if frame < frames and data[2 * frame] == data[2 * frame + 1] == 0.0:
            if start is None:
                start = frame
            continue
        if start is None:
            continue
        length = frame - start
        if length > 1:
            whole[length] += 1
            overlap = min(frame, END) - max(start, START)
            if overlap > 0:
                measured[length] += 1
                measured_frames += overlap
                if first is None:
                    first = {"start_frame": start, "length_frames": length}
        start = None
    return {
        "capture_run_counts_by_length_frames": dict(sorted(whole.items())),
        "overlapping_measurement_run_counts_by_length_frames": dict(sorted(measured.items())),
        "zero_frames_in_measurement": measured_frames,
        "first_run_overlapping_measurement": first,
    }


def receive_counters(path):
    lanes = []
    invalid = None
    try:
        lines = path.read_text(errors="replace").splitlines()
    except OSError:
        return {"lanes": lanes, "invalid": invalid}
    for line in lines:
        marker, _, fields = line.partition(" ")
        if marker not in ("WAVECAST_RECEIVE_LANE", "WAVECAST_RECEIVE_INVALID"):
            continue
        try:
            values = (field.split("=", 1) for field in fields.split())
            counters = {key: int(value) for key, value in values}
        except ValueError:
            continue
        if marker == "WAVECAST_RECEIVE_LANE":
            lanes.append(counters)
        else:
            invalid = counters
    return {"lanes": lanes, "invalid": invalid}


report = {}
diagnostics = {"measurement": {"sample_rate": RATE, "start_frame": START, "end_frame": END,
                               "rms_window_frames": WINDOW, "minimum_capture_frames": MIN_FRAMES,
                               "rms_relative_tolerance": RMS_TOLERANCE,
                               "frequency_relative_tolerance": FREQUENCY_TOLERANCE},
               "processes_ok": sys.argv[1] == "0"}
failed_channels = 0
for side, other in [("a", "b"), ("b", "a")]:
    report[side] = []
    recordings = []
    directory = root / side
    diagnostics[side] = {"recordings": recordings, "receive_counters": receive_counters(directory / "peer.log")}
    for lane in range(int(os.environ["OPENWAVE_WAVECAST_LANES"])):
        data = None
        recording_error = None
        try:
            data = array.array("f", (directory / f"rx-{lane}.f32").read_bytes())
        except (OSError, ValueError) as error:
            recording_error = str(error)
        frames = None if data is None else len(data) // 2
        if data is not None:
            if len(data) % 2:
                recording_error = "incomplete stereo frame"
            elif frames < MIN_FRAMES:
                recording_error = f"expected at least {MIN_FRAMES} stereo frames, got {frames}"
        recordings.append({"lane": lane, "frames": frames, "error": recording_error,
                           "stereo_zero_runs": None if data is None else zero_runs(data)})
        for channel, (frequency, peak) in enumerate(signal(other, lane)):
            expected = peak / math.sqrt(2)
            actual = {"lane": lane, "channel": channel, "expected_rms": expected,
                      "expected_frequency": frequency, "rms_min": None, "rms_max": None, "frequency": None,
                      "failed_rms_windows": None, "first_failed_rms_window": None, "problems": []}
            if recording_error is not None:
                actual["problems"].append("capture")
            else:
                samples = data[channel + 2 * START:channel + 2 * END:2]
                rms = [math.sqrt(sum(v * v for v in samples[i:i + WINDOW]) / WINDOW)
                       for i in range(0, len(samples), WINDOW)]
                measured_rms = [value for value in rms if math.isfinite(value)]
                failed_rms = [i for i, value in enumerate(rms)
                              if not math.isclose(value, expected, rel_tol=RMS_TOLERANCE)]
                crossings = sum(a <= 0 < b for a, b in zip(samples, samples[1:]))
                actual.update(rms_min=min(measured_rms, default=None), rms_max=max(measured_rms, default=None),
                              frequency=crossings / ((END - START) / RATE), failed_rms_windows=len(failed_rms))
                if not math.isclose(actual["frequency"], frequency, rel_tol=FREQUENCY_TOLERANCE):
                    actual["problems"].append("frequency")
                if failed_rms:
                    index = failed_rms[0]
                    actual["problems"].append("rms")
                    actual["first_failed_rms_window"] = {
                        "index": index,
                        "start_frame": START + index * WINDOW,
                        "rms": rms[index] if math.isfinite(rms[index]) else None,
                    }
            print(side, actual, flush=True)
            failed_channels += bool(actual["problems"])
            report[side].append(actual)
diagnostics["failed_channels"] = failed_channels
(root / "result.json").write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
(root / "diagnostics.json").write_text(json.dumps(diagnostics, indent=2, allow_nan=False) + "\n")
if failed_channels:
    print(f"{failed_channels} PCM channel checks failed (result.json, diagnostics.json)", file=sys.stderr)
    raise SystemExit(1)
PY
exit "$status"
