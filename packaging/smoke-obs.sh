#!/usr/bin/env bash
# Invoke this file with bash; the inside phase is bound read-only into bwrap.
set +x
set -euo pipefail
umask 077

if [[ ${1-} != --inside ]]; then
    driver_hint=${CARGO_TARGET_DIR:-target}/debug/examples/obs-audio-smoke
    gtk_tests= output_hint= keyring_hint=
    while (($#)); do
        case $1 in
            --help) echo 'Usage: bash packaging/smoke-obs.sh [--driver FILE] [--gtk-tests FILE] [--output-dir NEW_DIRECTORY] [--keyring-fixture-root DIRECTORY]'; exit 0;;
            --driver|--gtk-tests|--output-dir|--keyring-fixture-root)
                (($# >= 2)) || { echo "Missing argument for $1" >&2; exit 1; }
                case $1 in --driver) driver_hint=$2;; --gtk-tests) gtk_tests=$2;; --output-dir) output_hint=$2;; --keyring-fixture-root) keyring_hint=$2;; esac
                shift 2;;
            --*) echo "Unknown OBS smoke option: $1" >&2; exit 1;;
            *) driver_hint=$1; shift;;
        esac
    done
    [[ $(id -u) != 0 ]] || { echo 'Run the OBS fixture as an ordinary user.' >&2; exit 1; }
    driver=$(realpath -- "$driver_hint")
    [[ -x $driver && -f $driver ]] || { echo 'Build the native obs-audio-smoke example first.' >&2; exit 1; }
    if [[ -n $gtk_tests ]]; then
        gtk_tests=$(realpath -- "$gtk_tests")
        [[ -x $gtk_tests && -f $gtk_tests ]] || { echo 'Missing native GTK test executable.' >&2; exit 1; }
    fi
    keyring_root=
    if [[ -n $keyring_hint ]]; then
        keyring_root=$(realpath -e -- "$keyring_hint")
        [[ -x $keyring_root/usr/bin/gnome-keyring-daemon && -d $keyring_root/usr/lib ]] || { echo 'Missing explicitly supplied private keyring fixture.' >&2; exit 1; }
    fi
    script=$(realpath -- "${BASH_SOURCE[0]}")
    for tool in bwrap obs Xvfb xdotool dbus-run-session dbus-uuidgen python3 pipewire pipewire-pulse wireplumber pactl timeout; do
        command -v "$tool" >/dev/null || { echo "Missing OBS fixture capability: $tool" >&2; exit 1; }
    done
    mkdir -p "$PWD/target/evidence"
    if [[ -n $output_hint ]]; then
        mkdir -m700 -- "$output_hint"
        output=$(realpath -- "$output_hint")
    else
        output=$(mktemp -d "$PWD/target/evidence/obs-disposable.XXXXXX")
    fi
    mkdir -m700 "$output/logs" "$output/evidence" "$output/home" "$output/run" "$output/config" "$output/data" "$output/cache" "$output/state"
    dbus-uuidgen >"$output/machine-id"
    printf '%s\n' "$output" >target/obs-disposable-path
    args=(--unshare-user --unshare-pid --unshare-net --unshare-ipc --unshare-uts --die-with-parent --new-session --cap-drop ALL --clearenv)
    for root in /usr /bin /sbin /lib /lib64 /nix/store; do
        [[ ! -e $root ]] || args+=(--ro-bind "$root" "$root")
    done
    args+=(--dir /etc)
    for resource in /etc/fonts /etc/ld.so.cache /etc/ld.so.conf /etc/ld.so.conf.d /etc/alternatives /etc/passwd /etc/group; do
        [[ ! -e $resource ]] || args+=(--ro-bind "$resource" "$resource")
    done
    args+=(--ro-bind "$output/machine-id" /etc/machine-id --proc /proc)
    [[ ! -e /proc/asound ]] || args+=(--tmpfs /proc/asound)
    args+=(--dev /dev --tmpfs /tmp --dir /run --dir /var --dir /var/tmp
        --bind "$output" /work --ro-bind "$driver" /obs-audio-smoke --ro-bind "$script" /obs-disposable.sh
        --setenv PATH /usr/bin:/bin --setenv HOME /work/home
        --setenv XDG_CONFIG_HOME /work/config --setenv XDG_DATA_HOME /work/data
        --setenv XDG_STATE_HOME /work/state --setenv XDG_CACHE_HOME /work/cache
        --setenv XDG_RUNTIME_DIR /work/run --setenv XDG_DATA_DIRS /usr/local/share:/usr/share
        --setenv OPENWAVE_OBS_DISPOSABLE 1 --setenv LC_ALL C --setenv DISPLAY :99 --setenv GSK_RENDERER cairo --chdir /work)
    if [[ -n $gtk_tests ]]; then args+=(--ro-bind "$gtk_tests" /gtk-tests); fi
    if [[ -n $keyring_root ]]; then args+=(--ro-bind "$keyring_root" /keyring-fixture); fi
    echo "Disposable OBS evidence: $output"
    # No host fallback. The PID/network/device namespaces own every child and
    # cannot connect to another OBS instance or the user's audio/session bus.
    timeout --signal=TERM --kill-after=10 180 bwrap "${args[@]}" \
        dbus-run-session -- bash /obs-disposable.sh --inside 2>&1 | tee "$output/logs/session.log"
    cat "$output/evidence/result.txt"
    exit 0
fi

[[ ${OPENWAVE_OBS_DISPOSABLE-} == 1 && $HOME == /work/home && $XDG_RUNTIME_DIR == /work/run && ! -e /dev/snd && ! -e /dev/bus/usb ]] || { echo 'Disposable OBS sandbox guard failed.' >&2; exit 1; }
pids=()
cleanup() {
    status=$?
    trap - EXIT INT TERM HUP
    # Let OBS exit while its display and audio services are still alive.
    for ((index=${#pids[@]}-1;index>=0;index--)); do
        kill -TERM "${pids[index]}" 2>/dev/null || true
        wait "${pids[index]}" 2>/dev/null || true
    done
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
start() {
    local variable=$1 logfile=$2; shift 2
    timeout --signal=TERM --kill-after=5 150 "$@" >"/work/logs/$logfile" 2>&1 &
    local pid=$!
    pids+=("$pid")
    printf -v "$variable" '%s' "$pid"
}
wait_for() {
    for ((attempt=0;attempt<125;attempt++)); do
        if "$@"; then return 0; fi
        sleep .2
    done
    echo "Disposable OBS readiness failed: $*" >&2
    return 1
}

export DISPLAY=:99 QT_QPA_PLATFORM=xcb LIBGL_ALWAYS_SOFTWARE=1 GALLIUM_DRIVER=llvmpipe __GLX_VENDOR_LIBRARY_NAME=mesa
[[ ! -f /usr/share/glvnd/egl_vendor.d/50_mesa.json ]] || export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
start xvfb_pid xvfb.log Xvfb :99 -screen 0 1440x1000x24 -nolisten tcp +extension GLX +render -noreset
wait_for xdotool getdisplaygeometry >/work/evidence/display.txt

cat >/work/private-pipewire.conf <<'PIPEWIRE'
context.properties = {
    core.daemon = true
    core.name = pipewire-0
    default.clock.rate = 48000
    default.clock.quantum = 256
    default.clock.min-quantum = 256
    default.clock.max-quantum = 256
    mem.warn-mlock = false
}
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }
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
    { factory = spa-node-factory args = { factory.name = support.node.driver node.name = Dummy-Driver node.group = pipewire.dummy priority.driver = 20000 } }
]
PIPEWIRE
cat >/work/private-pulse.conf <<'PULSE'
context.properties = { log.level = 2 }
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-protocol-pulse args = {
        server.address = [ "unix:/work/run/pulse/native" ]
        pulse.min.req = 256/48000
        pulse.default.req = 256/48000
        pulse.min.quantum = 256/48000
        pulse.default.quantum = 256/48000
    } }
]
PULSE
mkdir -p /work/run/pulse /work/config/wireplumber/wireplumber.conf.d
cat >/work/config/wireplumber/wireplumber.conf.d/90-private-obs.conf <<'POLICY'
wireplumber.profiles = {
    policy = {
        hardware.audio = disabled
        hardware.bluetooth = disabled
        hardware.video-capture = disabled
        support.logind = disabled
        support.reserve-device = disabled
        support.portal-permissionstore = disabled
        script.client.access-portal = disabled
    }
}
POLICY
export PIPEWIRE_RUNTIME_DIR=/work/run PIPEWIRE_REMOTE=pipewire-0 PULSE_SERVER=unix:/work/run/pulse/native
start pipewire_pid pipewire.log pipewire -c /work/private-pipewire.conf
start pulse_pid pulse.log pipewire-pulse -c /work/private-pulse.conf
wait_for test -S /work/run/pipewire-0
wait_for test -S /work/run/pulse/native
policy_args=(--profile=policy)
if [[ $(wireplumber --version) == *'libwireplumber 0.4.'* ]]; then policy_args=(--config-file=policy.conf); fi
start policy_pid policy.log wireplumber "${policy_args[@]}"
wait_for timeout 3 pactl info >/work/evidence/pactl-info.txt
for sink in openwave_obsfixture_mix fixture_obs_microphone fixture_obs_spare; do
    pactl load-module module-null-sink "sink_name=$sink" channels=2 channel_map=front-left,front-right
done
for source in openwave_capture_obsfixture fixture_obs_replacement; do
    pactl load-module module-remap-source master=fixture_obs_microphone.monitor "source_name=$source" channels=2 channel_map=front-left,front-right master_channel_map=front-left,front-right remix=no
done
pactl set-default-sink openwave_obsfixture_mix
pactl set-default-source openwave_capture_obsfixture

export OPENWAVE_OBS_PORT=4457
export OPENWAVE_OBS_PASSWORD
OPENWAVE_OBS_PASSWORD=$(python3 -c 'import secrets; print(secrets.token_hex(18))')
export OPENWAVE_OBS_COLLECTION
OPENWAVE_OBS_COLLECTION="OpenWave OBS Smoke $(python3 -c 'import uuid; print(uuid.uuid4())')"
printf '%s\n' "$OPENWAVE_OBS_COLLECTION" >/work/disposable-proof
python3 - <<'PY'
import json, os
from pathlib import Path
root = Path(os.environ['XDG_CONFIG_HOME']) / 'obs-studio'
for path in ['basic/profiles/OpenWaveDisposable', 'basic/scenes', 'plugin_config/obs-websocket']:
    (root / path).mkdir(parents=True, exist_ok=True)
global_ini = '''[General]
FirstRun=true
EnableAutoUpdates=false
[Basic]
Profile=OpenWave Disposable
ProfileDir=OpenWaveDisposable
SceneCollection={collection}
SceneCollectionFile=OpenWaveDisposable
[BasicWindow]
PreviewEnabled=true
'''.format(collection=os.environ['OPENWAVE_OBS_COLLECTION'])
for filename in ['global.ini', 'user.ini']:
    (root / filename).write_text(global_ini)
(root / 'basic/profiles/OpenWaveDisposable/basic.ini').write_text('''[General]
Name=OpenWave Disposable
[Video]
BaseCX=640
BaseCY=360
OutputCX=640
OutputCY=360
FPSType=0
FPSCommon=30
[Audio]
SampleRate=48000
ChannelSetup=Stereo
[Output]
Mode=Simple
''')
scene = {'name': os.environ['OPENWAVE_OBS_COLLECTION'], 'current_scene': 'OpenWave Fixture',
         'current_program_scene': 'OpenWave Fixture', 'scene_order': [{'name': 'OpenWave Fixture'}],
         'sources': [{'name': 'OpenWave Fixture', 'id': 'scene', 'versioned_id': 'scene',
                      'settings': {'items': []}}], 'groups': []}
(root / 'basic/scenes/OpenWaveDisposable.json').write_text(json.dumps(scene))
websocket = {'first_load': False, 'server_enabled': True, 'alerts_enabled': False,
             'auth_required': True, 'server_port': int(os.environ['OPENWAVE_OBS_PORT']),
             'server_password': os.environ['OPENWAVE_OBS_PASSWORD']}
(root / 'plugin_config/obs-websocket/config.json').write_text(json.dumps(websocket))
PY

if [[ -x /keyring-fixture/usr/bin/gnome-keyring-daemon ]]; then
    mkdir -m700 /work/run/keyring
    # Private wallet password enters only stdin, never argv, environment or log.
    wallet_password=$(cat /proc/sys/kernel/random/uuid)
    timeout --signal=TERM --kill-after=5 150 env LD_LIBRARY_PATH=/keyring-fixture/usr/lib \
        /keyring-fixture/usr/bin/gnome-keyring-daemon --foreground --components=secrets \
        --control-directory=/work/run/keyring --unlock \
        > /work/logs/keyring.log 2>&1 <<<"$wallet_password" &
    keyring_pid=$!
    pids+=("$keyring_pid")
    unset wallet_password
    keyring_ready() {
        gdbus call --session --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
            --method org.freedesktop.DBus.NameHasOwner org.freedesktop.secrets | grep -q true
    }
    wait_for keyring_ready
    export OPENWAVE_OBS_PRIVATE_KEYRING=1
fi

start obs_pid obs.log obs --multi --only-bundled-plugins --disable-missing-files-check --profile 'OpenWave Disposable' --collection "$OPENWAVE_OBS_COLLECTION" --websocket_port "$OPENWAVE_OBS_PORT"
timeout --signal=TERM --kill-after=5 110 /obs-audio-smoke | tee /work/logs/driver.log
if [[ -x /gtk-tests ]]; then
    G_DEBUG=fatal-criticals /gtk-tests --ignored --exact ui::obs::live_tests::live_obs_connection_export_preview_and_confirmed_restore --test-threads=1 2>&1 | tee /work/logs/gtk-live.log
    echo OPENWAVE_OBS_GTK_PASSED
    echo 'PASS: actual GTK connection, export/preview completion, explicit confirmation and verified restore against the disposable OBS instance.' >>/work/evidence/result.txt
fi
