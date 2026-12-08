#!/usr/bin/env bash
# Actual installed OpenWave, private audio and real GTK/AT-SPI. No host daemon,
# USB, sound device, user bus, service manager, installation or settings access.
set -euo pipefail
umask 077

usage() {
    cat <<'USAGE'
Usage: smoke-install.sh --stage DIR [--output-dir DIR] [--driver FILE]
                        [--gtk-tests FILE] [--source-archive FILE --sha256 HEX]
                        [--plugin-worker FILE --plugin-fixture FILE]
                        [--wavecast-peer FILE] [--wavecast-diagnostics]
                        [--case full|audio-flow|audio-flow-recording|compact-mixer|microphone-fx|smart-switch|soundboard-backup|pre-update-backup|damaged-config-restore|plugin-editor|wavecast-ui|streamcontroller-mixes]

DIR is either an installed prefix or a DESTDIR containing usr/bin/openwave.
Build the external driver beforehand (not during a concurrent source edit):
  cargo build --locked -p openwave-runtime --example smoke-control
The optional --gtk-tests is the compiled openwave-desktop library test binary.
Its ignored display-requiring cases run separately on the private Xvfb/bus.
Run this finite smoke under the harness process supervisor. Its PID namespace
owns and reaps every child; no host X/audio/session socket is bound. Evidence,
private state and logs remain in --output-dir (must be empty). The optional
archive/digest pair ties installed supplied artwork/CSS/VERSION to the single
prepared release source archive. No package publication or build occurs here.
The audio-flow case traces a real PipeWire playback stream in the installed UI,
checks output PCM through an unplug and replug cycle, and follows a real client
recording the independently published Record mix.
The audio-flow-recording case runs just the recording-output portion.
The compact-mixer case checks that both compact windows open alongside the
matrix and reopen at their saved sizes. It also requires xprop.
The microphone-fx case requires the worker and native gain fixture. It measures
wet, bypassed and wet PCM on the same installed capture and recording links.
The smart-switch case uses the Listening controls and measures automatic
output fallback, priority recovery, and switching back to manual selection.
The soundboard-backup case checks automatic and pre-update history, media
export and restore, and cold playback in the installed app.
The pre-update-backup case runs the pre-update archive and GTK restore checks
on their own with the same Soundboard media fixture.
The damaged-config-restore case recovers a read-only configuration from that
archive, checks its private byte-exact safety copy, and relaunches the app.
The plugin-editor case requires the worker and native gain fixture. It tests
the installed worker over private IPC and the desktop's native editor workflow
with X11 and measured PCM.
The wavecast-ui case requires --wavecast-peer (the wavecast-peer-smoke example)
and Python 3. It tests the installed GTK controls and measures bidirectional PCM
between two private audio graphs over authenticated loopback QUIC. The peer also
edits the installed mixer with an explicit permission grant from the GTK app.
Use --wavecast-diagnostics with that case to retain both endpoints' PCM and
route-gate traces and a bounded profiler capture from each private PipeWire server.
An external taskset can constrain the whole fixture without changing its PCM checks.
The streamcontroller-mixes case checks the installed public mix actions and
measures their effect on two independent published stereo mixes. It needs no deck.

Requires bubblewrap with user/PID namespaces, Xvfb, D-Bus/AT-SPI activation,
xdotool, ImageMagick import, jq, PipeWire/Pulse clients (including pacat), and the
runtime audio helpers. A missing capability is a FAILURE, never a skipped pass.
If namespaces are denied, run in a disposable VM/container with these namespace
capabilities and no host devices/sockets; there is no unsafe host-mode fallback.
USAGE
}

if [[ ${1-} != --inside && ${1-} != --session ]]; then
    stage= output= driver= gtk_tests= archive= digest= plugin_worker= plugin_fixture= wavecast_peer= wavecast_diagnostics=0 smoke_case=full
    while (($#)); do
        case $1 in
            --stage|--output-dir|--driver|--gtk-tests|--source-archive|--sha256|--plugin-worker|--plugin-fixture|--wavecast-peer|--case)
                (($# >= 2)) || { usage >&2; exit 2; }
                case $1 in --stage) stage=$2;; --output-dir) output=$2;; --driver) driver=$2;; --gtk-tests) gtk_tests=$2;; --source-archive) archive=$2;; --sha256) digest=$2;; --plugin-worker) plugin_worker=$2;; --plugin-fixture) plugin_fixture=$2;; --wavecast-peer) wavecast_peer=$2;; --case) smoke_case=$2;; esac
                shift 2;;
            --wavecast-diagnostics) wavecast_diagnostics=1; shift;;
            --help|-h) usage; exit 0;;
            *) echo "Unknown smoke argument: $1" >&2; usage >&2; exit 2;;
        esac
    done
    case $smoke_case in full|audio-flow|audio-flow-recording|compact-mixer|microphone-fx|smart-switch|soundboard-backup|pre-update-backup|damaged-config-restore|plugin-editor|wavecast-ui|streamcontroller-mixes) ;; *) echo 'Unknown installed smoke case.' >&2; exit 2;; esac
    if [[ $wavecast_diagnostics == 1 && $smoke_case != wavecast-ui ]]; then
        echo 'Use --wavecast-diagnostics with --case wavecast-ui.' >&2
        exit 2
    fi
    # SSH/job launchers can propagate SCHED_IDLE into every audio child. A
    # continuity failure under that policy is not a valid native-session test.
    while read -r field separator value rest; do
        if [[ $field == policy && $separator == : && $value == 5 ]]; then
            echo 'Smoke requires normal or realtime scheduling; this launcher inherited SCHED_IDLE. Start it with normal scheduling before entering the private sandbox.' >&2
            exit 1
        fi
    done < /proc/self/sched
    [[ -n $stage ]] || { usage >&2; exit 2; }
    [[ $(id -u) != 0 ]] || { echo 'Run smoke as an ordinary user in an isolated builder, not root.' >&2; exit 1; }
    stage=$(realpath "$stage")
    if [[ -x $stage/bin/openwave ]]; then prefix=$stage
    elif [[ -x $stage/usr/bin/openwave ]]; then prefix=$stage/usr
    else echo "No installed openwave in $stage/bin or $stage/usr/bin" >&2; exit 1; fi
    source_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)
    if [[ -z $driver ]]; then
        for candidate in "${CARGO_TARGET_DIR:-$source_root/target}/debug/examples/smoke-control" "${CARGO_TARGET_DIR:-$source_root/target}/release/examples/smoke-control"; do
            if [[ -x $candidate ]]; then driver=$candidate; break; fi
        done
    fi
    [[ -n $driver && -x $driver ]] || { echo 'Missing built smoke-control example; use --driver FILE (see --help).' >&2; exit 1; }
    driver=$(realpath "$driver")
    if [[ -n $plugin_worker || -n $plugin_fixture ]]; then
        [[ -x $plugin_worker && -f $plugin_fixture ]] || { echo 'Live plugin smoke requires both worker and native gain fixture.' >&2; exit 2; }
        plugin_worker=$(realpath "$plugin_worker")
        plugin_fixture=$(realpath "$plugin_fixture")
    fi
    if [[ ( $smoke_case == plugin-editor || $smoke_case == microphone-fx ) && -z $plugin_worker ]]; then
        printf 'The %s case requires --plugin-worker and --plugin-fixture.\n' "$smoke_case" >&2
        exit 2
    fi
    if [[ $smoke_case == wavecast-ui ]]; then
        [[ -f $wavecast_peer && -x $wavecast_peer ]] || { echo 'Missing built wavecast-peer-smoke example; use --wavecast-peer FILE.' >&2; exit 2; }
        wavecast_peer=$(realpath "$wavecast_peer")
    fi
    if [[ -n $gtk_tests ]]; then
        [[ -f $gtk_tests && -x $gtk_tests ]] || { echo 'Missing compiled desktop GTK tests.' >&2; exit 1; }
        gtk_tests=$(realpath "$gtk_tests")
    fi
    [[ -n $output ]] || output=$(mktemp -d "${TMPDIR:-/tmp}/openwave-smoke.XXXXXXXX")
    mkdir -p -- "$output"
    output=$(realpath "$output")
    [[ -z $(printf '%s\n' "$output"/{*,.[!.]*,..?*} | while IFS= read -r p; do [[ ! -e $p && ! -L $p ]] || printf '%s\n' "$p"; done) ]] || { echo 'Smoke output directory must be empty.' >&2; exit 1; }
    chmod 700 "$output"
    [[ $output != "$prefix" && $output != "$prefix/"* ]] || { echo 'Output must not be inside the installation.' >&2; exit 1; }
    mkdir -p "$output"/{home,config,data,state,cache,run,logs,evidence}
    chmod 700 "$output/run"
    if [[ -n $archive || -n $digest ]]; then
        [[ -f $archive && $digest =~ ^[a-fA-F0-9]{64}$ ]] || { echo 'Archive requires a SHA256 digest.' >&2; exit 2; }
        archive=$(realpath "$archive")
        actual=$(sha256sum "$archive"); actual=${actual%% *}
        [[ ${actual,,} == ${digest,,} ]] || { echo 'Source archive digest mismatch.' >&2; exit 1; }
        version=$(<"$prefix/share/openwave/VERSION")
        [[ $version =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] || { echo 'Invalid installed VERSION.' >&2; exit 1; }
        mkdir "$output/archive-proof"
        for name in VERSION data/style.css icons/openwave.svg icons/openwave-white.svg icons/openwave-black.svg icons/openwave-red.svg; do
            mkdir -p "$output/archive-proof/$(dirname "$name")"
            tar -xOf "$archive" "openwave-$version/$name" > "$output/archive-proof/$name"
            case $name in data/style.css) installed=style.css;; *) installed=$name;; esac
            cmp "$output/archive-proof/$name" "$prefix/share/openwave/$installed"
        done
        printf '%s  %s\n' "$actual" "$(basename "$archive")" > "$output/evidence/source-archive.sha256"
    fi
    # Expose required executables, not their entire parent directories: doing
    # the latter advertises host service-manager tools in a manager-free fixture.
    # Nix wrappers and their store dependencies are available read-only; neither
    # /run/current-system nor a home/profile directory is exposed to the sandbox.
    mkdir -p "$output/bin"
    tools=(bash env dbus-run-session dbus-daemon dbus-uuidgen Xvfb xdotool import jq pipewire pipewire-pulse wireplumber pw-dump pw-cli pw-link pw-loopback pw-cat pw-top ffmpeg pactl pacat wpctl amixer aplay timeout stdbuf sleep mkdir chmod cat cp cmp rm sha256sum date tee)
    if [[ $smoke_case == compact-mixer ]]; then tools+=(xprop); fi
    if [[ $smoke_case == wavecast-ui ]]; then tools+=(grep python3); fi
    if [[ $wavecast_diagnostics == 1 ]]; then tools+=(pw-profiler); fi
    for tool in "${tools[@]}"; do
        executable=$(type -P "$tool") || { echo "Missing smoke capability: $tool" >&2; exit 1; }
        executable=$(realpath "$executable")
        ln -s -- "$executable" "$output/bin/$tool"
    done
    command -v bwrap >/dev/null || { echo 'Missing bubblewrap; use a disposable namespace-capable VM/container.' >&2; exit 1; }
    dbus-uuidgen > "$output/machine-id"
    bwrap_args=(--unshare-user --unshare-pid --unshare-net --unshare-ipc --unshare-uts --die-with-parent --new-session --cap-drop ALL --clearenv)
    for root in /nix/store /usr /bin /sbin /lib /lib64; do
        [[ ! -e $root ]] || bwrap_args+=(--ro-bind "$root" "$root")
    done
    bwrap_args+=(--dir /etc)
    # Debian/Ubuntu library SONAMEs (including FFmpeg's BLAS/LAPACK dependencies)
    # may resolve through /etc/alternatives into the already exposed /usr tree.
    for resource in /etc/fonts /etc/ld.so.cache /etc/ld.so.conf /etc/ld.so.conf.d /etc/alternatives /etc/passwd /etc/group; do
        [[ ! -e $resource ]] || bwrap_args+=(--ro-bind "$resource" "$resource")
    done
    bwrap_args+=(--ro-bind "$output/machine-id" /etc/machine-id --proc /proc)
    # ALSA proc entries are kernel-global, even in a fresh PID namespace.
    [[ ! -e /proc/asound ]] || bwrap_args+=(--tmpfs /proc/asound)
    bwrap_args+=(--dev /dev --tmpfs /tmp --dir /run --dir /var --dir /var/tmp
        --bind "$output" /work --ro-bind "$prefix" /installed --ro-bind "$driver" /smoke-control
        --ro-bind "$source_root/packaging/smoke-install.sh" /smoke-install.sh
        --setenv PATH /work/bin --setenv HOME /work/home
        --setenv XDG_CONFIG_HOME /work/config --setenv XDG_DATA_HOME /work/data
        --setenv XDG_STATE_HOME /work/state --setenv XDG_CACHE_HOME /work/cache
        --setenv XDG_RUNTIME_DIR /work/run --setenv OPENWAVE_SMOKE_SANDBOX 1
        --setenv OPENWAVE_SMOKE_CASE "$smoke_case"
        --setenv LC_ALL C --setenv GDK_BACKEND x11 --setenv GSK_RENDERER cairo
        --setenv GTK_A11Y atspi --setenv NO_AT_BRIDGE 0 --chdir /work)
    if [[ -n $gtk_tests ]]; then
        bwrap_args+=(--ro-bind "$gtk_tests" /gtk-tests
            --setenv OPENWAVE_TEST_DATA_DIR /installed/share/openwave)
    fi
    if [[ -n $plugin_worker ]]; then
        bwrap_args+=(--ro-bind "$plugin_worker" /plugin-worker
            --ro-bind "$plugin_fixture" /plugin-gain.so)
    fi
    if [[ $smoke_case == wavecast-ui ]]; then
        bwrap_args+=(--ro-bind "$wavecast_peer" /wavecast-peer)
        if [[ $wavecast_diagnostics == 1 ]]; then
            bwrap_args+=(--setenv OPENWAVE_WAVECAST_PCM_DIAGNOSTICS 1)
        fi
    fi
    # The selected Nix AT-SPI launcher has this compile-time daemon path.
    # Expose only the resolved executable, not the host system profile.
    dbus_daemon=$(realpath "$(command -v dbus-daemon)")
    bwrap_args+=(--ro-bind "$dbus_daemon" /run/current-system/sw/bin/dbus-daemon)
    # System data only (AT-SPI/D-Bus service descriptions, schemas and icons).
    data_dirs=/usr/local/share:/usr/share
    IFS=: read -ra candidates <<< "${XDG_DATA_DIRS-}"
    for candidate in "${candidates[@]}"; do
        [[ $candidate != /nix/store/* ]] || data_dirs="$data_dirs:$candidate"
    done
    bwrap_args+=(--setenv XDG_DATA_DIRS "$data_dirs")
    for name in LADSPA_PATH GIO_EXTRA_MODULES GDK_PIXBUF_MODULE_FILE; do
        value=${!name-}
        [[ -z $value ]] || bwrap_args+=(--setenv "$name" "$value")
    done
    printf 'Evidence directory: %s\n' "$output"
    # No direct fallback: a namespace creation error must not launch anything on
    # the user's audio/session bus. bwrap's PID-1 reaper owns the whole subtree.
    if timeout --signal=TERM --kill-after=10 480 bwrap "${bwrap_args[@]}" bash /smoke-install.sh --inside 2>&1 | tee "$output/logs/session.log"; then
        cat "$output/evidence/result.txt"
        printf 'Screenshots and evidence: %s/evidence/\n' "$output"
    else
        status=$?
        cat "$output/logs/session.log" >&2
        printf 'Smoke FAILED (%s). Evidence: %s. If namespaces are denied, use a disposable namespace-capable VM/container; no host fallback is permitted.\n' "$status" "$output" >&2
        exit "$status"
    fi
    exit 0
fi

# The internal entry points are not a user-selectable host execution mode.
[[ ${OPENWAVE_SMOKE_SANDBOX-} == 1 && $HOME == /work/home && $XDG_RUNTIME_DIR == /work/run && ! -e /dev/snd && ! -e /dev/bus/usb ]] || { echo 'Private sandbox guard failed.' >&2; exit 1; }
case ${OPENWAVE_SMOKE_CASE-} in full|audio-flow|audio-flow-recording|compact-mixer|microphone-fx|smart-switch|soundboard-backup|pre-update-backup|damaged-config-restore|plugin-editor|wavecast-ui|streamcontroller-mixes) ;; *) echo 'Private smoke case guard failed.' >&2; exit 1;; esac
if [[ $1 == --inside ]]; then
    # Activate only the accessibility bus required by the GTK checks. Importing
    # host service directories advertises unrelated services, including a
    # systemd manager that deliberately does not exist in this private session.
    mkdir -p /work/dbus-services
    IFS=: read -ra service_data_dirs <<< "$XDG_DATA_DIRS"
    for data_dir in "${service_data_dirs[@]}"; do
        service="$data_dir/dbus-1/services/org.a11y.Bus.service"
        if [[ -f $service ]]; then
            cp -- "$service" /work/dbus-services/org.a11y.Bus.service
            break
        fi
    done
    [[ -f /work/dbus-services/org.a11y.Bus.service ]] || { echo 'Missing AT-SPI D-Bus activation service.' >&2; exit 1; }
    cat > /work/session.conf <<'DBUS'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/work/run</listen>
  <auth>EXTERNAL</auth>
  <servicedir>/work/dbus-services</servicedir>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
DBUS
    exec dbus-run-session --config-file=/work/session.conf -- bash /smoke-install.sh --session
fi

pids=()
app_pid= watcher_pid= tone_pid= pipewire_pid= pulse_pid= policy_pid= xvfb_pid= plugin_pid=
cleanup() {
    local status=$?
    trap - EXIT INT TERM HUP
    if ((status != 0)) && [[ ${PIPEWIRE_RUNTIME_DIR-} == /work/run ]]; then
        timeout 3 pw-dump > /work/evidence/failure-graph.json 2>/dev/null || true
        timeout 3 pactl --format=json list sink-inputs > /work/evidence/failure-streams.json 2>/dev/null || true
    fi
    if ((status != 0)) && [[ ${DISPLAY-} == :99 ]]; then
        timeout 5 import -window root /work/evidence/failure-ui.png 2>/dev/null || true
        timeout 10 /smoke-control ui dump > /work/evidence/failure-accessibility.txt 2>/dev/null || true
    fi
    if ((status != 0)) && [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 && -n $app_pid && -s /work/tray-item.json ]]; then
        # A failed GTK assertion must still let the app close its Wave Cast
        # session and flush traces before the private audio servers go away.
        if timeout 8 /smoke-control tray /work/tray-item.json quit; then
            timeout 8 bash -c 'while kill -0 "$1" 2>/dev/null; do sleep .2; done' bash "$app_pid" || true
        fi
    fi
    # Let the standalone worker flush its aggregate diagnostics while its
    # PipeWire server is still alive. Concurrent server/client teardown can
    # otherwise lose the shutdown report needed to explain a PCM failure.
    stop plugin_pid
    # Captured PIDs are direct unreaped children. Never kill by executable/name.
    for pid in "${pids[@]}"; do kill -TERM "$pid" 2>/dev/null || true; done
    for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done
    if [[ $OPENWAVE_SMOKE_CASE == wavecast-ui ]]; then
        rm -f /work/b.key /work/config/openwave/.wavecast-identity
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
start() {
    local variable=$1 logfile=$2; shift 2
    timeout --signal=TERM --kill-after=5 420 "$@" >"/work/logs/$logfile" 2>&1 &
    local pid=$!
    pids+=("$pid")
    printf -v "$variable" '%s' "$pid"
}
stop() {
    local variable=$1 pid=${!1} next=() item
    [[ -n $pid ]] || return 0
    kill -TERM "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    for item in "${pids[@]}"; do [[ $item == "$pid" ]] || next+=("$item"); done
    pids=("${next[@]}")
    printf -v "$variable" ''
}
finish() {
    local variable=$1 pid=${!1} next=() item status=0
    wait "$pid" || status=$?
    # wait reaped this child: remove its PID without signalling it again.
    for item in "${pids[@]}"; do [[ $item == "$pid" ]] || next+=("$item"); done
    pids=("${next[@]}")
    printf -v "$variable" ''
    return "$status"
}
wait_command() {
    local count
    for ((count=0;count<150;count++)); do
        if "$@"; then return 0; fi
        sleep .2
    done
    echo "Readiness failed: $*" >&2
    return 1
}
assert_state() {
    local filter=$1
    for ((i=0;i<150;i++)); do
        if /smoke-control state snapshot > /work/evidence/snapshot.json && jq -e "$filter" /work/evidence/snapshot.json >/dev/null; then return 0; fi
        sleep .2
    done
    echo "State did not converge: $filter" >&2
    cat /work/evidence/snapshot.json >&2
    return 1
}
visible_window() { xdotool search --onlyvisible --name '^OpenWave$'; }
screenshot() { import -window root "/work/evidence/$1.png"; }

# Informational and dry-run paths execute before sandbox-mode FLATPAK_ID is set.
expected=$(</installed/share/openwave/VERSION)
for launcher in openwave openwave-daemon openwave-diag openwave-probe; do
    timeout 15 "/installed/bin/$launcher" --help > "/work/evidence/$launcher.help"
    actual=$(timeout 15 "/installed/bin/$launcher" --version)
    [[ $actual == "$launcher $expected" ]] || { echo "Wrong installed version: $actual" >&2; exit 1; }
    printf '%s\n' "$actual" > "/work/evidence/$launcher.version"
done
sha256sum /installed/bin/openwave /installed/bin/openwave-daemon /installed/bin/openwave-diag /installed/bin/openwave-probe /installed/libexec/openwave-maintenance /smoke-control > /work/evidence/executed-binaries.sha256
timeout 15 /installed/bin/openwave --uninstall --dry-run > /work/evidence/uninstall-inspection.txt
for resource in VERSION style.css pipewire/52-openwave-mixes.conf wireplumber/51-openwave-wave-xlr.conf icons/openwave.svg icons/openwave-white.svg icons/openwave-black.svg icons/openwave-red.svg install-manifest.json; do
    [[ -s /installed/share/openwave/$resource ]] || { echo "Missing installed asset: $resource" >&2; exit 1; }
done
for name in openwave openwave-white openwave-black openwave-red; do
    context=status; [[ $name != openwave ]] || context=apps
    cmp "/installed/share/openwave/icons/$name.svg" "/installed/share/icons/hicolor/scalable/$context/$name.svg"
done
cmp /installed/share/openwave/icons/openwave.svg /installed/share/doc/openwave/icons/openwave.svg
[[ -x /installed/libexec/openwave-maintenance ]]
/smoke-control fixtures /work/config/openwave
if [[ $OPENWAVE_SMOKE_CASE == microphone-fx ]]; then
    /smoke-control microphone-fx prepare
fi

# The server has no udev, ALSA, JACK, systemd or host discovery.
cat > /work/private-pipewire.conf <<'PIPEWIRE'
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
    # pw-top requires the Profiler interface, even in batch mode. Without it
    # the client can exit successfully without producing a single sample.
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
write_pulse_config() {
    local file=$1 socket=$2
    cat > "$file" <<PULSE
context.properties = { log.level = 2 }
context.spa-libs = { audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }
context.modules = [
    { name = libpipewire-module-protocol-native }
    { name = libpipewire-module-client-node }
    { name = libpipewire-module-adapter }
    { name = libpipewire-module-metadata }
    { name = libpipewire-module-protocol-pulse args = {
    server.address = [ "$socket" ]
    pulse.min.req = 256/48000
    pulse.default.req = 256/48000
    pulse.min.quantum = 256/48000
} } ]
PULSE
}
write_pulse_config /work/private-pulse.conf unix:/work/run/pulse/native
export PIPEWIRE_RUNTIME_DIR=/work/run PIPEWIRE_REMOTE=pipewire-0 PULSE_SERVER=unix:/work/run/pulse/native
mkdir -p /work/config/pipewire /work/run/pulse
# Pulse clients need session policy to negotiate ports and complete connection.
# WirePlumber's upstream policy-only profile does not load hardware monitors;
# explicitly disable discovery and host-session integrations as a second guard.
mkdir -p /work/config/wireplumber/wireplumber.conf.d
cat > /work/config/wireplumber/wireplumber.conf.d/90-private-smoke.conf <<'POLICY'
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
# Ubuntu 24.04 ships WirePlumber 0.4, whose upstream policy-only configuration
# is a separate file rather than the named profile introduced in 0.5.
policy_args=(--profile=policy)
if [[ $(wireplumber --version) == *"libwireplumber 0.4."* ]]; then
    policy_args=(--config-file=policy.conf)
fi
server_ready() { [[ -S /work/run/pipewire-0 && -S /work/run/pulse/native ]] && timeout 3 pactl info > /work/evidence/pactl-info.txt && timeout 3 pw-dump > /work/evidence/ready-graph.json; }
start_audio() {
    start pipewire_pid pipewire.log pipewire -c /work/private-pipewire.conf
    start pulse_pid pulse.log pipewire-pulse -c /work/private-pulse.conf
    wait_command server_ready
    start policy_pid policy.log wireplumber "${policy_args[@]}"
    /smoke-control fixture-output > /work/evidence/fixture-output-module.txt
    /smoke-control fixture-output secondary > /work/evidence/fixture-output-secondary-module.txt
    pactl set-default-sink fixture_output
    for suffix in a b; do
        pactl load-module module-null-sink "sink_name=fixture_capture_$suffix" channels=2 channel_map=front-left,front-right
        pactl load-module module-remap-source "master=fixture_capture_$suffix.monitor" "source_name=fixture_mic_$suffix" channels=2 channel_map=front-left,front-right master_channel_map=front-left,front-right remix=no
    done
    /smoke-control wait-node fixture_mic_a
    /smoke-control wait-node fixture_mic_b
    pactl set-source-mute fixture_mic_b 1
    printf '%s\n' OPENWAVE_SMOKE_AUDIO_READY
}
start_tone() {
    # A Pulse playback client is essential: the app must perform its real
    # sink-input move and not merely copy an unclaimed native stream.
    start tone_pid tone.log bash -o pipefail -c '/smoke-control tone | pacat --playback --raw --format=float32le --rate=48000 --channels=2 --client-name="Fixture Music" --stream-name="Fixture Music" --property="application.name=Fixture Music" --property="node.name=fixture_music" --device=fixture_output'
}
exercise_output_fanout() {
    local fanout_status=0
    /smoke-control ui click 'Personal output' 'toggle button'
    /smoke-control ui dump > /work/evidence/accessibility-output-picker.txt
    /smoke-control ui click 'Fixture Output' 'check box'
    xdotool key Escape
    assert_state '.outputs.personal == "fixture_output"'
    /smoke-control wait-node openwave_loop_output_personal
    /smoke-control ui click 'Personal output' 'toggle button'
    /smoke-control ui click 'Fixture Secondary Output' 'check box'
    xdotool key Escape
    assert_state '.outputs.personal == ["fixture_output", "fixture_output_secondary"]'

    # Observe the shared mix and both output fixtures over the same stage.
    # Retain every recorder on failure to distinguish common starvation from
    # a single fanout branch.
    start fanout_mix_pid fanout-mix.log /smoke-control record openwave_personal_mix /work/evidence/fanout-mix.f32 0.00025
    start fanout_secondary_pid fanout-secondary.log /smoke-control record fixture_output_secondary /work/evidence/fanout-secondary.f32 0.00025
    /smoke-control record fixture_output /work/evidence/fanout-primary.f32 0.00025 || fanout_status=$?
    finish fanout_mix_pid || fanout_status=1
    finish fanout_secondary_pid || fanout_status=1
    ((fanout_status == 0)) || return "$fanout_status"

    if [[ $OPENWAVE_SMOKE_CASE == audio-flow ]]; then
        /smoke-control audio-flow baseline
        screenshot audio-flow-baseline
    fi
    pactl unload-module "$(cat /work/evidence/fixture-output-secondary-module.txt)"
    /smoke-control record fixture_output /work/evidence/fanout-after-unplug.f32 0.00025
    if [[ $OPENWAVE_SMOKE_CASE == audio-flow ]]; then
        assert_state '.outputs.personal == ["fixture_output", "fixture_output_secondary"]'
        /smoke-control audio-flow disconnected
        screenshot audio-flow-disconnected
    fi
    /smoke-control fixture-output secondary > /work/evidence/fixture-output-secondary-module.txt
    /smoke-control record fixture_output_secondary /work/evidence/fanout-after-replug.f32 0.00025
    if [[ $OPENWAVE_SMOKE_CASE == audio-flow ]]; then
        assert_state '.outputs.personal == ["fixture_output", "fixture_output_secondary"]'
        /smoke-control audio-flow reconnected
        screenshot audio-flow-reconnected
    fi
}

exercise_smart_switch() {
    # Configure the current listening mix from its toolbar, then verify the
    # resolved output of each hardware change in both GTK and recorded audio.
    /smoke-control ui click 'Smart Switch' 'toggle button'
    /smoke-control ui click 'Add Fixture Secondary Output'
    assert_state '.smart_switch.priority == ["fixture_output_secondary"]'
    /smoke-control ui click 'Add Fixture Output'
    assert_state '.smart_switch.priority == ["fixture_output_secondary", "fixture_output"]'
    /smoke-control ui click 'Automatically listen to this mix' 'check box'
    screenshot smart-switch-listening-priority
    xdotool key Escape
    assert_state '.smart_switch.enabled and .outputs.personal == "fixture_output_secondary"'
    /smoke-control record fixture_output_secondary /work/evidence/smart-switch-preferred.f32 0.00025
    pactl unload-module "$(cat /work/evidence/fixture-output-secondary-module.txt)"
    assert_state '.smart_switch.enabled and .outputs.personal == "fixture_output"'
    wait_command bash -c '/smoke-control ui dump > /work/evidence/accessibility-smart-switch-fallback.txt &&
        [[ $(</work/evidence/accessibility-smart-switch-fallback.txt) == *"[combo box] Smart Switch — Fixture Output"* ]]'
    /smoke-control record fixture_output /work/evidence/smart-switch-fallback.f32 0.00025
    /smoke-control fixture-output secondary > /work/evidence/fixture-output-secondary-module.txt
    assert_state '.smart_switch.enabled and .outputs.personal == "fixture_output_secondary"'
    /smoke-control record fixture_output_secondary /work/evidence/smart-switch-replug.f32 0.00025
    # GTK's internal drop-down rows have no stable accessible names on all
    # supported versions. The isolated GTK test covers manual row selection.
    /smoke-control action set-listening-output "'fixture_output_secondary'"
    assert_state '.smart_switch.enabled == false and .outputs.personal == "fixture_output_secondary"'
    /smoke-control ui click 'Personal output' 'toggle button'
    /smoke-control ui click 'Not monitored' 'check box'
    xdotool key Escape
    assert_state '.outputs.personal == "none" and .smart_switch.enabled == false'
    /smoke-control record fixture_output_secondary /work/evidence/smart-switch-manual-off.f32 0
}
named_x11_window() {
    local id title found=
    # xdotool's title search can miss GTK windows with a UTF-8 WM name.
    for id in $(xdotool search --onlyvisible --class .); do
        title=$(LC_ALL=C.UTF-8 xprop -id "$id" -notype _NET_WM_NAME 2>/dev/null) || continue
        [[ $title == "_NET_WM_NAME = \"$1\"" ]] || continue
        [[ -z $found ]] || return 1
        found=$id
    done
    [[ -n $found ]] && printf '%s\n' "$found"
}
compact_window() { named_x11_window "Compact Mixer — $1"; }
compact_geometry() {
    local key value width= height=
    while IFS='=' read -r key value; do
        case $key in WIDTH) width=$value ;; HEIGHT) height=$value ;; esac
    done < <(xdotool getwindowgeometry --shell "$1")
    [[ $width =~ ^[0-9]+$ && $height =~ ^[0-9]+$ ]] || return 1
    printf '%s %s\n' "$width" "$height"
}
compact_size_matches() {
    local width height
    [[ $2 =~ ^[0-9]+$ && $3 =~ ^[0-9]+$ ]] || return 1
    read -r width height < <(compact_geometry "$1") || return 1
    # GTK content dimensions and X11 window dimensions can include different borders.
    ((width >= $2 - 24 && width <= $2 + 24 && height >= $3 - 24 && height <= $3 + 24))
}
compact_global_state() {
    local layout
    layout=$(jq -ec '{ layout: (.layout // "matrix"), compact_horizontal: (.compact_horizontal // false),
        compact_view: (.compact_view // "follow_listening") }' /work/config/openwave/ui-state.json) || return
    /smoke-control state snapshot | jq -Se --argjson layout "$layout" '{ layout: $layout, smart_switch, outputs }'
}
exercise_compact_windows() {
    local main vertical horizontal vertical_width vertical_height horizontal_width horizontal_height
    local preferences=/work/config/openwave/ui-state.json
    main=$(named_x11_window OpenWave)
    [[ $main =~ ^[0-9]+$ ]] || { printf 'Expected one main window, got %q\n' "$main" >&2; return 1; }
    compact_global_state > /work/evidence/compact-global-before.json
    jq -e '.layout.layout == "matrix" and .smart_switch.listening_mix == "personal"' \
        /work/evidence/compact-global-before.json >/dev/null

    /smoke-control window-action 1 compact-vertical
    wait_command compact_window Vertical
    vertical=$(compact_window Vertical)
    [[ $vertical =~ ^[0-9]+$ && $vertical != "$main" && $(named_x11_window OpenWave) == "$main" ]]
    /smoke-control window-action 1 compact-horizontal
    wait_command compact_window Horizontal
    horizontal=$(compact_window Horizontal)
    [[ $horizontal =~ ^[0-9]+$ && $horizontal != "$main" && $horizontal != "$vertical" ]]
    [[ $(compact_window Vertical) == "$vertical" && $(named_x11_window OpenWave) == "$main" ]]
    read -r vertical_width vertical_height < <(compact_geometry "$vertical")
    read -r horizontal_width horizontal_height < <(compact_geometry "$horizontal")
    ((vertical_width < vertical_height && horizontal_width > horizontal_height))
    /smoke-control window-action 1 compact-vertical
    [[ $(compact_window Vertical) == "$vertical" && $(compact_window Horizontal) == "$horizontal" ]]
    compact_global_state > /work/evidence/compact-global-both-open.json
    cmp /work/evidence/compact-global-{before,both-open}.json

    xdotool windowsize "$vertical" 560 790
    xdotool windowsize "$horizontal" 1080 500
    wait_command compact_size_matches "$vertical" 560 790
    wait_command compact_size_matches "$horizontal" 1080 500
    screenshot compact-windows-open

    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    jq -e '{ vertical: .compact_vertical_window, horizontal: .compact_horizontal_window } |
        select(.vertical.open and .horizontal.open and
            .vertical.width >= 536 and .vertical.height >= 766 and
            .horizontal.width >= 1056 and .horizontal.height >= 476)' \
        "$preferences" > /work/evidence/compact-saved-windows.json
    read -r vertical_width vertical_height < <(jq -r '.vertical | [.width, .height] | @tsv' /work/evidence/compact-saved-windows.json)
    read -r horizontal_width horizontal_height < <(jq -r '.horizontal | [.width, .height] | @tsv' /work/evidence/compact-saved-windows.json)

    rm -f /work/tray-item.json
    start app_pid openwave-compact-restored.log env FLATPAK_ID=com.github.openwave /installed/bin/openwave
    wait_command test -s /work/tray-item.json
    wait_command named_x11_window OpenWave
    wait_command compact_window Vertical
    wait_command compact_window Horizontal
    /smoke-control wait-node openwave_capture_personal
    vertical=$(compact_window Vertical)
    horizontal=$(compact_window Horizontal)
    [[ $vertical =~ ^[0-9]+$ && $horizontal =~ ^[0-9]+$ && $vertical != "$horizontal" ]]
    wait_command compact_size_matches "$vertical" "$vertical_width" "$vertical_height"
    wait_command compact_size_matches "$horizontal" "$horizontal_width" "$horizontal_height"
    compact_global_state > /work/evidence/compact-global-restored.json
    cmp /work/evidence/compact-global-{before,restored}.json
    screenshot compact-windows-restored
    xdotool windowraise "$vertical"
    import -window "$vertical" /work/evidence/compact-vertical.png
    xdotool windowraise "$horizontal"
    import -window "$horizontal" /work/evidence/compact-horizontal.png
    printf '%s\n' OPENWAVE_SMOKE_COMPACT_WINDOWS_PASSED
}
start_watcher() {
    rm -f /work/tray-item.json /work/watcher-ready
    start watcher_pid watcher.log /smoke-control watcher /work/tray-item.json /work/watcher-ready
    wait_command test -s /work/watcher-ready
}
start_watcher_window() {
    # Watcher stays live across app restarts. Wait for a fresh tray item file.
    rm -f /work/tray-item.json
    start app_pid "$1" env FLATPAK_ID=com.github.openwave /installed/bin/openwave --hide
    wait_command test -s /work/tray-item.json
    /smoke-control tray /work/tray-item.json open
    wait_command visible_window
}
start_watcher_session_app() {
    start_watcher_window "$1"
    /smoke-control wait-node openwave_capture_personal
}
wavecast_b_ready() {
    [[ -S /work/wavecast-b/run/pipewire-0 && -S /work/wavecast-b/run/pulse/native ]] &&
        "${wavecast_b[@]}" timeout 3 pactl info > /work/evidence/wavecast-peer-pactl.txt
}

child_exited() { ! kill -0 "$1" 2>/dev/null; }

run_wavecast_ui() {
    local peer_runtime=/work/wavecast-b/run peer_config=/work/wavecast-b/config
    local peer_pulse="unix:$peer_runtime/pulse/native"
    local b_bus_pid= b_pipewire_pid= b_pulse_pid= b_policy_pid= b_peer_pid= b_tone_pid= failed=0
    local profiler_pid= b_profiler_pid=
    local wavecast_b=(env XDG_RUNTIME_DIR="$peer_runtime" XDG_CONFIG_HOME="$peer_config"
        PIPEWIRE_RUNTIME_DIR="$peer_runtime" PIPEWIRE_REMOTE=pipewire-0 PULSE_SERVER="$peer_pulse"
        DBUS_SESSION_BUS_ADDRESS="unix:path=$peer_runtime/bus")
    # smoke-control guards the primary fixture's XDG path. PipeWire and Pulse
    # still use the secondary graph's explicit sockets for the capture.
    local b_control=("${wavecast_b[@]}" XDG_RUNTIME_DIR=/work/run /smoke-control)

    mkdir -p "$peer_runtime/pulse" "$peer_config"
    cp -R /work/config/wireplumber "$peer_config/"
    write_pulse_config /work/wavecast-b/pulse.conf "$peer_pulse"
    start b_bus_pid wavecast-peer-bus.log "${wavecast_b[@]}" dbus-daemon --config-file=/work/session.conf \
        --address="unix:path=$peer_runtime/bus" --nofork --nopidfile
    wait_command test -S "$peer_runtime/bus"
    start b_pipewire_pid wavecast-peer-pipewire.log "${wavecast_b[@]}" pipewire -c /work/private-pipewire.conf
    start b_pulse_pid wavecast-peer-pulse.log "${wavecast_b[@]}" pipewire-pulse -c /work/wavecast-b/pulse.conf
    wait_command wavecast_b_ready
    start b_policy_pid wavecast-peer-policy.log "${wavecast_b[@]}" wireplumber "${policy_args[@]}"
    "${b_control[@]}" fixture-output > /work/evidence/wavecast-peer-output-module.txt
    "${wavecast_b[@]}" pactl set-default-sink fixture_output

    start_tone
    /smoke-control wait-node fixture_music
    /wavecast-peer identity /work/b.der /work/b.key
    /smoke-control wavecast-ui prepare-remote /work/b.der
    cat > /work/wavecast-b/peer.json <<'JSON'
{
  "openwave": "/installed/bin/openwave",
  "tone_app": "Fixture Wave B",
  "bind": "127.0.0.1:0",
  "connect": "127.0.0.1:41400",
  "certificate": "/work/b.der",
  "private_key": "/work/b.key",
  "peer_certificate": "/work/a.der",
  "ready": "/work/b.ready",
  "monitor": null,
  "lanes": 1,
  "remote_mix": "personal",
  "remote_mixer_test": true
}
JSON
    start b_peer_pid wavecast-peer.log "${wavecast_b[@]}" /wavecast-peer peer /work/wavecast-b/peer.json
    wait_command test -s /work/b.ready
    wait_command grep -q '^WAVECAST_PEER_CONNECTED ' /work/logs/wavecast-peer.log
    cat > /work/wavecast-b/tone.py <<'PY'
import math
import struct
import sys

frames = (0.125 * math.sin(math.tau * frame / 48) for frame in range(48))
block = b"".join(struct.pack("<ff", sample, sample) for sample in frames) * 10
try:
    while True:
        sys.stdout.buffer.write(block)
except BrokenPipeError:
    pass
PY
    start b_tone_pid wavecast-peer-tone.log "${wavecast_b[@]}" bash -o pipefail -c '
        python3 -Bu /work/wavecast-b/tone.py |
          pacat --playback --raw --format=float32le --rate=48000 --channels=2 --client-name="Fixture Wave B" --property="application.name=Fixture Wave B" --property="node.name=fixture_wavecast_b" --device=fixture_output
    '
    "${b_control[@]}" wait-node fixture_wavecast_b
    if [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 ]]; then
        grep '^Cpus_allowed_list:' /proc/self/status > /work/evidence/wavecast-cpu-affinity.txt
        start profiler_pid wavecast-installed-profiler.log timeout --signal=INT --kill-after=2 24 pw-profiler -J -n 40000
        start b_profiler_pid wavecast-peer-profiler.log "${wavecast_b[@]}" timeout --signal=INT --kill-after=2 24 pw-profiler -J -n 40000
    fi
    /smoke-control wavecast-ui verify || failed=1
    "${b_control[@]}" record openwave_capture_wavecast_rx /work/evidence/wavecast-peer-receive.f32 0.25 || failed=1
    "${wavecast_b[@]}" pw-dump > /work/evidence/wavecast-peer-graph.json

    /smoke-control identity openwave_capture_personal > /work/evidence/wavecast-send-capture-before.json
    # Release the pending fixture only after the clean baseline was recorded.
    (set -o noclobber; : > /work/wavecast-b/remote-start)
    wait_command grep -Eq '^WAVECAST_REMOTE_MIXER_APPLIED [^ ]+ [^ ]+$' /work/logs/wavecast-peer.log
    /smoke-control wavecast-ui verify-remote-mixer
    # Normalized send 0.5 applies a cubic gain to the original 0.25 peak.
    "${b_control[@]}" record openwave_capture_wavecast_rx /work/evidence/wavecast-peer-adjusted.f32 0.03125 || failed=1
    /smoke-control identity openwave_capture_personal > /work/evidence/wavecast-send-capture-after.json
    cmp /work/evidence/wavecast-send-capture-{before,after}.json

    /smoke-control wavecast-ui stop-remote
    wait_command child_exited "$b_peer_pid"
    finish b_peer_pid || { cat /work/logs/wavecast-peer.log >&2; return 1; }
    grep -Eq '^WAVECAST_PEER_STOPPED sent=[1-9][0-9]* received=[1-9][0-9]* ' /work/logs/wavecast-peer.log
    stop b_tone_pid
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop tone_pid
    sha256sum /wavecast-peer > /work/evidence/wavecast-peer.sha256
    if [[ ${OPENWAVE_WAVECAST_PCM_DIAGNOSTICS-} == 1 ]]; then
        stop profiler_pid
        stop b_profiler_pid
        grep -q '^WAVECAST_PCM_DIAGNOSTICS ' /work/logs/openwave.log || failed=1
        grep -q '^WAVECAST_PCM_DIAGNOSTICS ' /work/logs/wavecast-peer.log || failed=1
        grep -q '"type": "clock"' /work/logs/wavecast-installed-profiler.log || failed=1
        grep -q '"type": "clock"' /work/logs/wavecast-peer-profiler.log || failed=1
    fi
    ((failed == 0)) || return 1
    cat > /work/evidence/result.txt <<'RESULT'
PASS: installed GTK Wave Cast connection and disconnect over loopback QUIC.
The connection details exposed network RTT, recent packet loss and positive
received-audio counts during streaming, and stayed hidden outside the session.
The installed app received 0.125 stereo peak on Record and sent 0.25 stereo peak
from Music via Personal. The GTK permission switch started off. With permission,
the paired peer created a channel and mix and changed send, master and mute states.
The installed mixer reported the same edits and rejected a return to the same peer.
The remote Personal send change produced 0.03125 on the same connection and
capture publication. Disconnect released the listener port, ended the peer
session and reset the permission. Both sides used separate device-free audio graphs.
RESULT
    printf '%s\n' OPENWAVE_SMOKE_WAVECAST_UI_PASSED
}

start_audio
if [[ $OPENWAVE_SMOKE_CASE == full ]]; then
# Exercise the actual soundboard player/worker/output against the private sink.
# No application routes or physical devices are involved in this transport test.
start soundboard_stats_pid soundboard-stats.log stdbuf -oL pw-top --batch-mode --iterations=30
start soundboard_pid soundboard-output.log /smoke-control soundboard-output
wait_command test -s /work/soundboard-ready
/smoke-control record fixture_output /work/evidence/soundboard-loop.f32 0.125
: > /work/soundboard-stop
wait_command test -s /work/soundboard-stopped
finish soundboard_pid
/smoke-control record fixture_output /work/evidence/soundboard-stopped.f32 0
stop soundboard_stats_pid
printf '%s\n' OPENWAVE_SMOKE_SOUNDBOARD_OUTPUT_PASSED
export OPENWAVE_PLUGIN_DIAGNOSTICS=1
if [[ -x /plugin-worker ]]; then
    /smoke-control inspect-plugin /plugin-gain.so > /work/evidence/installed-plugin-inspection.txt
    # Independent live-transport test before the application starts. Only
    # fixture ports are linked; the normal mixer is not repaired by this test.
    cat > /work/evidence/plugin-live-request.json <<'PLUGIN'
{"module":"/plugin-gain.so","class_id":"4F50454E574156454741494E00000001","sample_rate":48000,"channels":2,"block_size":4096,"parameters":{"0":0.25}}
PLUGIN
    start_tone
    /smoke-control wait-node fixture_music
    start plugin_pid plugin-live.log /plugin-worker --request /work/evidence/plugin-live-request.json --node openwave_plugin_fixture --owner smoke-plugin
    /smoke-control wait-node openwave_plugin_fixture
    /smoke-control link-fixture fixture_output openwave_plugin_fixture
    /smoke-control record openwave_plugin_fixture /work/evidence/plugin-live-quarter-gain.f32 0.0625
    pw-dump > /work/evidence/plugin-live-graph.json
    jq -e 'any(.[]; .type == "PipeWire:Interface:Node" and .info.props["node.name"] == "openwave_plugin_fixture" and .info.props["openwave.owner"] == "smoke-plugin")' /work/evidence/plugin-live-graph.json >/dev/null
    stop plugin_pid
    cat > /work/evidence/plugin-chain-request.json <<'CHAIN'
{"sample_rate":48000,"channels":2,"block_size":4096,"effects":[{"id":"first","module":"/plugin-gain.so","class_id":"4F50454E574156454741494E00000001","parameters":{"0":0.5}},{"id":"second","module":"/plugin-gain.so","class_id":"4F50454E574156454741494E00000001","parameters":{"0":0.5}}]}
CHAIN
    [[ $(< /work/logs/plugin-live.log) == *"filter transport: status=0"* ]] || {
        echo 'Single-plugin worker did not complete graceful shutdown' >&2; exit 1;
    }
    start plugin_pid plugin-chain.log /plugin-worker --request /work/evidence/plugin-chain-request.json --node openwave_plugin_chain_fixture --owner smoke-plugin-chain
    /smoke-control wait-node openwave_plugin_chain_fixture
    /smoke-control link-fixture fixture_output openwave_plugin_chain_fixture
    /smoke-control record openwave_plugin_chain_fixture /work/evidence/plugin-live-chain.f32 0.0625
    stop plugin_pid
    [[ $(< /work/logs/plugin-chain.log) == *"filter transport: status=0"* ]] || {
        echo 'Plugin-chain worker did not complete graceful shutdown' >&2; exit 1;
    }
    stop tone_pid
    printf '%s\n' OPENWAVE_SMOKE_LIVE_VST3_PASSED
fi
fi
# GTK uses Cairo here. Do not initialize host GLX/EGL drivers in this device-free
# X server (proprietary drivers may crash when their devices are absent).
start xvfb_pid xvfb.log Xvfb :99 -screen 0 1440x1000x24 -nolisten tcp -noreset -extension GLX
export DISPLAY=:99
wait_command xdotool getdisplaygeometry
if [[ $OPENWAVE_SMOKE_CASE == plugin-editor ]]; then
    cmp /plugin-worker /installed/libexec/openwave-plugin-live
    sha256sum /installed/libexec/openwave-plugin-live /plugin-gain.so > /work/evidence/editor-binaries.sha256
    start_tone
    /smoke-control wait-node fixture_music
    /smoke-control plugin-editor
    stop tone_pid
    printf '%s\n' OPENWAVE_SMOKE_VST3_WORKER_EDITOR_PASSED
fi
if [[ $OPENWAVE_SMOKE_CASE == full && -x /gtk-tests ]]; then
    /gtk-tests --list --ignored --format terse > /work/evidence/gtk-tests.txt
    gtk_count=0
    while IFS= read -r test_case; do
        [[ $test_case == *": test" ]] || continue
        test_case=${test_case%: test}
        if [[ $test_case == ui::obs::live_tests::live_obs_connection_export_preview_and_confirmed_restore ]]; then
            echo 'OBS live GTK acceptance runs separately with packaging/smoke-obs.sh --gtk-tests; no OBS claim in this run.'
            continue
        fi
        gtk_count=$((gtk_count + 1))
        timeout --signal=TERM --kill-after=3 30 /gtk-tests \
            --ignored --exact "$test_case" --test-threads=1 \
            2>&1 | tee "/work/logs/gtk-test-$gtk_count.log"
    done < /work/evidence/gtk-tests.txt
    ((gtk_count > 0)) || { echo 'No isolated GTK tests were registered.' >&2; exit 1; }
    printf 'OPENWAVE_SMOKE_GTK_TESTS_PASSED %s\n' "$gtk_count"
fi
start_watcher
# FLATPAK_ID is set ONLY for this deliberately device-free process, to test
# its matrix/panel/routing mode, not native first-run setup or Polkit success.
start app_pid openwave.log env FLATPAK_ID=com.github.openwave /installed/bin/openwave --hide
wait_command test -s /work/tray-item.json
/smoke-control tray /work/tray-item.json assert-disconnected
sleep 1
if visible_window; then echo '--hide exposed a window despite an active tray host.' >&2; exit 1; fi
/smoke-control tray /work/tray-item.json open
wait_command visible_window
screenshot matrix-startup
printf '%s\n' OPENWAVE_SMOKE_GUI_READY
/smoke-control wait-node openwave_capture_personal
if [[ $OPENWAVE_SMOKE_CASE == compact-mixer ]]; then
    exercise_compact_windows
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    cat > /work/evidence/result.txt <<'RESULT'
PASS: both compact mixer windows open alongside the main matrix and restore
their sizes after a foreground relaunch. The matrix layout and monitoring
selections remain unchanged.
Scope: private device-free PipeWire and X11.
RESULT
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == microphone-fx ]]; then
    cmp /plugin-worker /installed/libexec/openwave-plugin-live
    sha256sum /installed/libexec/openwave-plugin-live /plugin-gain.so > /work/evidence/microphone-fx-binaries.sha256
    pactl get-default-source > /work/evidence/microphone-fx-default-before.txt
    start microphone_tone_pid microphone-tone.log bash -o pipefail -c '
        /smoke-control tone | pacat --playback --raw --format=float32le --rate=48000 --channels=2 --client-name="Fixture Microphone Feed" --device=fixture_capture_a
    '
    /smoke-control record fixture_mic_a /work/evidence/microphone-fx-raw.f32 0.25
    /smoke-control microphone-fx verify
    /smoke-control record fixture_mic_a /work/evidence/microphone-fx-raw-with-vst.f32 0.25
    pactl get-default-source > /work/evidence/microphone-fx-default-after.txt
    cmp /work/evidence/microphone-fx-default-{before,after}.txt
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop microphone_tone_pid
    cat > /work/evidence/result.txt <<'RESULT'
PASS: one native recording client retained the installed MicrophoneFX source
and its stereo links while the VST went from active to bypassed and active.
Measured PCM retains the built-in EQ in all three stages. The unprocessed
source retained its peak while the VST was active and the default source stayed
the same.
Scope: private PipeWire with a virtual microphone and native VST3 gain fixture.
RESULT
    printf '%s\n' OPENWAVE_SMOKE_MICROPHONE_FX_PASSED
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == wavecast-ui ]]; then
    run_wavecast_ui
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == streamcontroller-mixes ]]; then
    check_streamcontroller_mixes() {
        local state_file=$1 level=$2 muted=$3
        /smoke-control state control-mixes > "$state_file" &&
            jq -e --argjson level "$level" --argjson muted "$muted" '
                keys == ["mixes"] and (.mixes | sort_by(.id)) == [
                    {id:"chat", name:"Chat", level:1, muted:false},
                    {id:"personal", name:"Personal", level:1, muted:false},
                    {id:"record", name:"Record", level:$level, muted:$muted}
                ]
            ' "$state_file" >/dev/null
    }
    measure_streamcontroller_mixes() {
        local phase=$1 record_peak=$2 personal_pid status=0
        start personal_pid "streamcontroller-$phase-personal.log" /smoke-control record \
            openwave_capture_personal "/work/evidence/streamcontroller-$phase-personal.f32" 0.002
        /smoke-control record openwave_capture_record \
            "/work/evidence/streamcontroller-$phase-record.f32" "$record_peak" || status=$?
        finish personal_pid || status=1
        ((status == 0))
    }

    streamcontroller_route_state='
        .smart_switch.listening_mix == "personal" and
        .outputs.personal == "none" and .outputs.record == "none" and
        .cells["music.personal"] == {volume:0.4, muted:false} and
        .cells["music.record"] == {volume:0.5, muted:false} and
        any(.sources[]; .id == "music" and .level == 0.5 and .muted == false)
    '
    /smoke-control action set-source-level "('music', 0.5)"
    /smoke-control action set-cell-level "('music', 'record', 0.5)"
    assert_state "$streamcontroller_route_state"
    start_tone
    /smoke-control assert-routes
    /smoke-control wait-node openwave_capture_record
    for mix in personal record; do
        /smoke-control identity "openwave_capture_$mix" > "/work/evidence/streamcontroller-$mix-before.json"
    done

    # At unity master the 0.25 tone is scaled by cubed input and send levels.
    # Use the non-default mix as the action target and keep Personal audible.
    wait_command check_streamcontroller_mixes /work/evidence/streamcontroller-baseline.json 1 false
    measure_streamcontroller_mixes baseline 0.00390625
    /smoke-control action adjust-mix-level "('record', -0.5)"
    wait_command check_streamcontroller_mixes /work/evidence/streamcontroller-adjusted.json 0.5 false
    measure_streamcontroller_mixes adjusted 0.00048828125
    /smoke-control action toggle-mix-mute "'record'"
    wait_command check_streamcontroller_mixes /work/evidence/streamcontroller-muted.json 0.5 true
    /smoke-control action adjust-mix-level "('record', 0.25)"
    wait_command check_streamcontroller_mixes /work/evidence/streamcontroller-muted-adjusted.json 0.75 true
    measure_streamcontroller_mixes muted 0
    /smoke-control action toggle-mix-mute "'record'"
    wait_command check_streamcontroller_mixes /work/evidence/streamcontroller-unmuted.json 0.75 false
    measure_streamcontroller_mixes unmuted 0.00164794921875
    assert_state "$streamcontroller_route_state"

    for mix in personal record; do
        /smoke-control identity "openwave_capture_$mix" > "/work/evidence/streamcontroller-$mix-after.json"
        cmp "/work/evidence/streamcontroller-$mix-before.json" "/work/evidence/streamcontroller-$mix-after.json"
    done
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop tone_pid
    cat > /work/evidence/result.txt <<'RESULT'
PASS: installed public mix actions change the Record master independently.
Stereo PCM follows Record gain, mute and unmute. The Personal mix stays audible
at the same level, both capture publications keep their identity, and public
mix state reports the new gain even while muted.
Scope: private Gio session bus and PipeWire with a real playback fixture.
Physical deck input is outside this run.
RESULT
    printf '%s\n' OPENWAVE_SMOKE_STREAMCONTROLLER_MIXES_PASSED
    exit 0
fi
/smoke-control action set-source-level "('music', 0.5)"
/smoke-control action adjust-source-level "('music', 0.125)"
assert_state '.sources[] | select(.id == "music") | .level == 0.625'
/smoke-control state control-sources | jq -e '
    .sources[] | select(.id == "music") |
    .level == 0.625 and (keys == ["id", "level", "muted", "name"])
' >/dev/null
/smoke-control action adjust-source-level "('music', -0.125)"
/smoke-control action set-cell-level "('music', 'personal', 0.4)"
assert_state '.sources[] | select(.id == "music") | .level == 0.5'
if [[ $OPENWAVE_SMOKE_CASE == smart-switch ]]; then
    start_tone
    /smoke-control assert-routes
    /smoke-control ui set 'Personal master volume' 0.5
    assert_state '.volumes.personal.volume == 0.5'
    exercise_smart_switch
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop tone_pid
    cat > /work/evidence/result.txt <<'RESULT'
PASS: Smart Switch in the Listening toolbar follows device priority on
disconnect and reconnect. Both outputs deliver the expected stereo PCM when
selected. Manual selection of the same output disables Smart Switch.
Scope: private device-free PipeWire and X11.
RESULT
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == audio-flow || $OPENWAVE_SMOKE_CASE == audio-flow-recording ]]; then
    start flow_stats_pid audio-flow-pipewire-stats.log stdbuf -oL pw-top --batch-mode --iterations=60
    start_tone
    /smoke-control assert-routes
    if [[ $OPENWAVE_SMOKE_CASE == audio-flow ]]; then
        /smoke-control ui set 'Personal master volume' 0.5
        assert_state '.volumes.personal.volume == 0.5'
        exercise_output_fanout
    else
        /smoke-control audio-flow open
    fi
    /smoke-control action set-cell-level "('music', 'record', 0.4)"
    assert_state '.outputs.record == "none" and .cells["music.record"].volume == 0.4 and (.cells["music.record"].muted | not)'
    /smoke-control audio-flow recording
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop tone_pid
    if [[ $OPENWAVE_SMOKE_CASE == audio-flow ]]; then
        cat > /work/evidence/result.txt <<'RESULT'
PASS: installed Audio Flow traces the playing Fixture Music stream through its
bound channel and the Personal mix to both output branches. The issue selects
the unavailable output on disconnect and disappears when it returns.
Continuous PCM passes on both outputs, on the primary alone during the
disconnect, and on the recovered secondary.
RESULT
    fi
    cat >> /work/evidence/result.txt <<'RESULT'
PASS: Record stays unmonitored while its published output delivers stereo PCM. The
same Audio Flow output card detects the recording client joining and leaving.
Scope: private device-free PipeWire and X11.
RESULT
    printf '%s\n' OPENWAVE_SMOKE_AUDIO_FLOW_PASSED
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == plugin-editor ]]; then
    /smoke-control action apply-scene "'app-plugin'"
    assert_state '.sources[] | select(.id == "music") | .plugins[0].id == "gain"'
    start_tone
    /smoke-control wait-node fixture_music
    /smoke-control plugin-editor app-edit
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    start_watcher_session_app openwave-plugin-recalled.log
    /smoke-control plugin-editor app-recall
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    stop tone_pid
    printf '%s\n' OPENWAVE_SMOKE_VST3_GTK_EDITOR_PASSED
    cat > /work/evidence/result.txt <<'RESULT'
PASS: installed live VST3 worker and installed GTK editor workflow under X11.
The worker case measures gain changes and recall with a native fixture editor.
It exercises resize, detach, reopen, disconnect and clean worker shutdown.
The GTK case opens the editor from Music FX, clicks native Gain, measures the
live Personal mix, closes via WM_DELETE_WINDOW and verifies saved plugin state
and unchanged PipeWire worker and links. A fresh app recalls the measured gain.
Scope: X11 fixture and device-free PipeWire. Other native plugins, Wayland-only
sessions and physical routing require separate acceptance.
RESULT
    exit 0
fi
if [[ $OPENWAVE_SMOKE_CASE == soundboard-backup || $OPENWAVE_SMOKE_CASE == pre-update-backup || $OPENWAVE_SMOKE_CASE == damaged-config-restore ]]; then
    check_pre_update_restore() {
        /smoke-control soundboard-backup before-update
        /smoke-control soundboard-backup before-update-forget
        TZ=Etc/GMT-5 start_watcher_session_app openwave-backup-before-update-empty.log
        TZ=Etc/GMT-5 /smoke-control soundboard-backup before-update-restore
        wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
        finish app_pid
        /smoke-control soundboard-backup before-update-verify-offline
    }
    /smoke-control soundboard-backup prepare
    screenshot soundboard-backup-ready
    if [[ $OPENWAVE_SMOKE_CASE == damaged-config-restore ]]; then
        /smoke-control tray /work/tray-item.json quit
        wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
        finish app_pid
        /smoke-control soundboard-backup before-update
        /smoke-control soundboard-backup before-update-forget
        /smoke-control soundboard-backup damage-config
        start_watcher_window openwave-damaged-config.log
        /smoke-control soundboard-backup recover-config
        wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
        finish app_pid
        /smoke-control soundboard-backup verify-recovery
        start_watcher_session_app openwave-recovered-config.log
        /smoke-control soundboard-backup verify-relaunch
        /smoke-control tray /work/tray-item.json quit
        wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
        finish app_pid
        cat > /work/evidence/result.txt <<'RESULT'
PASS: installed GTK recovers a read-only configuration with broken sources and
version JSON. Preview leaves the existing files intact. Confirmation retains a
private byte-exact safety copy and manifest, restores the exact backup including
both media blobs, and relaunches with a valid marker and a live Personal route.
Scope: private device-free installed panel/routing mode and original media recovery.
RESULT
        echo OPENWAVE_SMOKE_DAMAGED_CONFIG_RESTORE_PASSED
        exit 0
    fi
    if [[ $OPENWAVE_SMOKE_CASE == pre-update-backup ]]; then
        /smoke-control tray /work/tray-item.json quit
        wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
        finish app_pid
        check_pre_update_restore
        cat > /work/evidence/result.txt <<'RESULT'
PASS: installed same-user maintenance saves a pre-update archive without modifying
the incumbent stores or version marker. Its local date is selectable in the GTK
backup dialog. Confirming restores that exact configuration, audio and artwork.
Scope: private device-free installed panel/routing mode and original media recovery.
RESULT
        echo OPENWAVE_SMOKE_PRE_UPDATE_BACKUP_PASSED
        exit 0
    fi
    /smoke-control soundboard-backup automatic
    /smoke-control soundboard-backup export
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    /smoke-control soundboard-backup forget

    start_watcher_session_app openwave-backup-empty.log
    /smoke-control soundboard-backup preview-cancel
    screenshot soundboard-backup-cancelled
    /smoke-control soundboard-backup restore
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    /smoke-control soundboard-backup verify-offline
    start_watcher_session_app openwave-backup-restored.log
    /smoke-control soundboard-backup verify-playback
    screenshot soundboard-backup-after-playback
    /smoke-control tray /work/tray-item.json quit
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid

    /smoke-control soundboard-backup automatic-forget
    start_watcher_session_app openwave-backup-automatic-empty.log
    /smoke-control soundboard-backup automatic-restore
    wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
    finish app_pid
    /smoke-control soundboard-backup automatic-verify-offline

    check_pre_update_restore
    cat > /work/evidence/result.txt <<'RESULT'
PASS: installed automatic history captures all five configuration stores and the
exact Soundboard audio and artwork while the app responds to public actions. Its
native file chooser opens in history, and closing preview preserves live state.
PASS: installed Soundboard media export with continuous PCM, native Save/Open dialogs,
cancelled preview, explicit restore/shutdown, exact audio/artwork recovery and cold
playback after removing original sources, managed fixtures and decoded caches.
PASS: explicitly restoring the same automatic archive shuts down the installed app,
recreates the missing Soundboard audio and artwork byte-for-byte, and recovers all
five configuration stores after a live Music level change.
PASS: installed same-user maintenance saves a pre-update archive without modifying
the incumbent stores or version marker. Its local date is selectable in the GTK
backup dialog. Confirming restores that exact configuration, audio and artwork.
Scope: private device-free installed panel/routing mode; physical USB, native first-run,
host services, managed-package installation and the separate full smoke are outside this run.
RESULT
    echo OPENWAVE_SMOKE_SOUNDBOARD_BACKUP_PASSED
    exit 0
fi
# No external tone is running: every recorded sample must come from the
# installed app's import, cold load, controller, worker and ordinary mix path.
start soundboard_app_stats_pid soundboard-app-stats.log stdbuf -oL pw-top --batch-mode --iterations=120
/smoke-control soundboard-app
stop soundboard_app_stats_pid
start_tone
/smoke-control assert-routes
# Simultaneous taps distinguish source starvation, mix-send loss and the final
# virtual-source bridge. Every tap retains the same strict continuity checks.
audio_stats_ready() {
    local line
    [[ -s /work/logs/$audio_stats_log ]] || return 1
    kill -0 "$audio_stats_pid" 2>/dev/null || return 1
    while IFS= read -r line; do
        [[ $line != *openwave_personal_mix* ]] || return 0
    done < "/work/logs/$audio_stats_log"
    return 1
}
start_audio_stats() {
    audio_stats_log=$1
    start audio_stats_pid "$audio_stats_log" stdbuf -oL pw-top --batch-mode --iterations=300
    # A running PID or header alone does not establish useful diagnostics.
    wait_command audio_stats_ready
}
start_audio_stats audio-stats.log
start intake_probe_pid intake-probe.log /smoke-control record openwave_src_music /work/evidence/source-intake.f32 0.25
start mix_probe_pid mix-probe.log /smoke-control record openwave_personal_mix /work/evidence/source-mix.f32 0.002
baseline_status=0
/smoke-control record openwave_capture_personal /work/evidence/source-send.f32 0.002 || baseline_status=$?
finish intake_probe_pid || baseline_status=1
finish mix_probe_pid || baseline_status=1
((baseline_status == 0)) || exit "$baseline_status"
# The 1 kHz app tone must pass through the input EQ before the mix send.
# -6 dB gives 0.002 * 10^(-6/20); dry fallback would fail this measurement.
/smoke-control action apply-scene "'app-eq'"
assert_state '.sources[] | select(.id == "music") | .fx.eq_mid == -6.0'
/smoke-control wait-node openwave_fx_music
/smoke-control record openwave_capture_personal /work/evidence/app-eq.f32 0.0010023745
/smoke-control identity openwave_loop_5_music_personal > /work/evidence/send-before-bypass.json
/smoke-control action apply-scene "'app-dry'"
assert_state '.sources[] | select(.id == "music") | .fx.eq_mid == 0.0'
# Retain upstream PCM for the same bypass interval. A published-output dropout
# alone cannot distinguish source starvation, mix processing and capture loss.
# As in the baseline probes, await every recorder even if one check fails.
start bypass_intake_pid bypass-intake.log /smoke-control record openwave_src_music /work/evidence/app-eq-bypass-intake.f32 0.25
start bypass_mix_pid bypass-mix.log /smoke-control record openwave_personal_mix /work/evidence/app-eq-bypass-mix.f32 0.002
bypass_status=0
/smoke-control record openwave_capture_personal /work/evidence/app-eq-bypass.f32 0.002 || bypass_status=$?
finish bypass_intake_pid || bypass_status=1
finish bypass_mix_pid || bypass_status=1
((bypass_status == 0)) || exit "$bypass_status"
/smoke-control identity openwave_loop_5_music_personal > /work/evidence/send-after-bypass.json
cmp /work/evidence/send-before-bypass.json /work/evidence/send-after-bypass.json
if [[ -f /plugin-gain.so ]]; then
    /smoke-control action apply-scene "'app-plugin'"
    assert_state '.sources[] | select(.id == "music") | .plugins[0].id == "gain"'
    /smoke-control wait-node openwave_fx_music_vst3
    /smoke-control record openwave_capture_personal /work/evidence/app-plugin.f32 0.0005
    /smoke-control action apply-scene "'app-plugin-bypass'"
    assert_state '.sources[] | select(.id == "music") | .plugins[0].bypassed == true'
    /smoke-control record openwave_capture_personal /work/evidence/app-plugin-bypass.f32 0.002
    /smoke-control action apply-scene "'app-dry'"
    assert_state '.sources[] | select(.id == "music") | .plugins == []'
fi
/smoke-control identity openwave_capture_personal > /work/evidence/publication-before.json
screenshot matrix
/smoke-control ui dump > /work/evidence/accessibility-matrix.txt

# Standard AT-SPI Value/Action interfaces operate the actual visible widgets;
# there are deliberately no private GActions for output/master smoke shortcuts.
/smoke-control ui set 'music send to personal' 0.0
assert_state '.cells["music.personal"].volume == 0.0 and .cells["music.personal"].muted'
/smoke-control ui set 'music send to personal' 0.4
assert_state '.cells["music.personal"].volume == 0.4 and (.cells["music.personal"].muted | not)'
/smoke-control ui set 'Personal master volume' 0.5
assert_state '.volumes.personal.volume == 0.5'
/smoke-control record openwave_capture_personal /work/evidence/master-scaled.f32 0.00025
/smoke-control identity openwave_capture_personal > /work/evidence/publication-after-master.json
cmp /work/evidence/publication-before.json /work/evidence/publication-after-master.json
exercise_output_fanout
exercise_smart_switch
/smoke-control action toggle-source-mute "'music'"
assert_state '.sources[] | select(.id == "music") | .muted'
/smoke-control record openwave_capture_personal /work/evidence/source-muted.f32 0
/smoke-control external-unmute /work/evidence/external-unmute.json
/smoke-control record openwave_capture_personal /work/evidence/external-unmute-restored.f32 0
/smoke-control action toggle-source-mute "'music'"
/smoke-control action switch-group "'Mics'"
assert_state '([.sources[] | select(.group == "Mics" and .muted == false)] | length) == 1 and ([.sources[] | select(.id == "mic_b" and .muted == false)] | length) == 1'
/smoke-control action save-scene "'Smoke scene'"
wait_command bash -c '/smoke-control state scenes > /work/evidence/scenes.json && jq -e '\''to_entries | any(.value == "Smoke scene")'\'' /work/evidence/scenes.json >/dev/null'
scene=$(jq -r 'to_entries[] | select(.value == "Smoke scene") | .key' /work/evidence/scenes.json)
/smoke-control action set-cell-level "('music', 'personal', 0.2)"
assert_state '.cells["music.personal"].volume == 0.2'
/smoke-control action apply-scene "'$scene'"
assert_state '.cells["music.personal"].volume == 0.4 and .volumes.personal.volume == 0.5'
/smoke-control record openwave_capture_personal /work/evidence/scene-restored.f32 0.00025
/smoke-control break-link /work/evidence/repaired-link.json
/smoke-control record openwave_capture_personal /work/evidence/repaired-link.f32 0.00025
for mix in personal chat record; do /smoke-control action set-cell-level "('music', '$mix', 0.0)"; done
assert_state '[.cells | to_entries[] | select(.key | startswith("music.")) | .value.volume] | all(. == 0)'
/smoke-control record openwave_capture_personal /work/evidence/all-sends-zero.f32 0
/smoke-control assert-routes
/smoke-control action apply-scene "'$scene'"
assert_state '.cells["music.personal"].volume == 0.4'
/smoke-control window-action 1 settings
sleep 1
screenshot settings
/smoke-control ui dump > /work/evidence/accessibility-settings.txt
/smoke-control window-action 1 save-scene-as
sleep 1
screenshot save-scene-dialog
xdotool key Escape

# Activate GTK's actual close button. xdotool windowclose calls XDestroyWindow
# and would bypass close-request, so it is deliberately not used.
/smoke-control ui click 'Close'
wait_command bash -c '! xdotool search --onlyvisible --name "^OpenWave$"'
/smoke-control tray /work/tray-item.json open
wait_command visible_window
/smoke-control ui click 'Close'
wait_command bash -c '! xdotool search --onlyvisible --name "^OpenWave$"'
stop watcher_pid
wait_command visible_window
screenshot host-loss
start_watcher
wait_command test -s /work/tray-item.json
/smoke-control tray /work/tray-item.json assert-disconnected
/smoke-control ui click 'Close'
wait_command bash -c '! xdotool search --onlyvisible --name "^OpenWave$"'
/smoke-control activate
wait_command visible_window
screenshot host-return

# Restart ONLY our captured private server children. Snapshot state stays in
# the running app; recreated nodes must restore master attenuation before use.
/smoke-control identity openwave_capture_personal > /work/evidence/before-restart.json
stop tone_pid
stop audio_stats_pid
stop policy_pid
stop pulse_pid
stop pipewire_pid
start_audio
start_tone
/smoke-control wait-node openwave_capture_personal
start_audio_stats audio-stats-restart.log
/smoke-control assert-routes
/smoke-control identity openwave_capture_personal > /work/evidence/after-restart.json
if cmp -s /work/evidence/before-restart.json /work/evidence/after-restart.json; then echo 'Private server restart did not change publication generation.' >&2; exit 1; fi
/smoke-control record openwave_capture_personal /work/evidence/restart-restored.f32 0.00025
/smoke-control action levels
/smoke-control state levels > /work/evidence/quiet-levels.json
instrument='has("src:music") and has("mix:personal") and .["src:music"] > 0'
# The restored .00025 PCM is below the preserved Python .004 meter quiet floor.
# Verify that floor, then raise only this private fixture to exercise live meters.
jq -e "$instrument and .[\"mix:personal\"] == 0" /work/evidence/quiet-levels.json >/dev/null
/smoke-control action set-source-level "('music', 1.0)"
/smoke-control ui set 'Personal master volume' 1.0
assert_state '(.sources[] | select(.id == "music") | .level == 1.0) and .volumes.personal.volume == 1.0'
/smoke-control record openwave_capture_personal /work/evidence/meter-audible.f32 0.016
/smoke-control action levels
/smoke-control state levels > /work/evidence/levels.json
jq -e 'has("src:music") and has("mix:personal") and .["src:music"] > 0 and .["mix:personal"] > 0' /work/evidence/levels.json >/dev/null
pw-dump > /work/evidence/final-graph.json
/smoke-control tray /work/tray-item.json quit
wait_command bash -c '! /smoke-control state snapshot >/dev/null 2>&1'
wait "$app_pid"
next=(); for pid in "${pids[@]}"; do [[ $pid == "$app_pid" ]] || next+=("$pid"); done; pids=("${next[@]}"); app_pid=
cat > /work/evidence/result.txt <<'RESULT'
PASS: actual installed informational commands/assets and isolated GTK/audio smoke.
Real PCM: Python-compatible 0.002/0.00025 attenuation, source mute and zero sends, scene restoration,
publication identity, owned-link repair and private-server generation restoration.
Real external GTK/GActions: master/output, trim/send/mute/group/scenes, settings,
scene dialog, close/reopen, SNI host disappearance/return and asynchronous quit.
Screenshots are actual OpenWave; visual layout acceptance remains human-reviewed.
Scope: device-free FLATPAK_ID panel/routing mode, NOT native first-run/Polkit,
physical USB, host service, package-manager or real Flatpak-package acceptance.
RESULT
