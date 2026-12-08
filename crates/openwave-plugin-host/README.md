# VST3 worker

This separate executable loads native VST3 modules with `vst3-host` 0.11.2.
The offline transport processes interleaved little-endian float32 PCM. Linux
also has an installed `openwave-plugin-live` PipeWire worker, supervised by the
mixer as one effect chain per source, after built-in DSP and before mix sends.
Third-party code executes in separate worker processes. This separation is
crash isolation, not a filesystem/network sandbox. See the acceptance evidence
and outstanding limitations below before treating live audio as verified.

Module inspection is available through the library's `inspect(module, probe,
timeout)` API and the `openwave-plugin-probe` helper. The supervisor uses a
private result directory, bounds the JSON response to 16 MiB, checks its schema
and module identity, and kills/reaps the direct child on timeout. Plugin stdout
cannot corrupt the result or fill an unread pipe. It returns factory class IDs
and the default audio class's bus information; it does not assert that every
class has that bus layout. Call it on a background task. This is crash isolation,
not filesystem/network confinement or containment of plugin-spawned descendants.
Directory enumeration is available through `discovery::inventory` (no code
loading) and `discovery::scan` (isolated inspection of each candidate). Symlink
aliases and overlapping roots are deduplicated; directory cycles terminate.
Searches stop at VST3 bundle boundaries and report depth/entry/module limits.
Failed modules are retained as diagnostics while later modules are inspected.
The app's chain editor supports module inspection and class selection; a cached
catalog spanning discovery roots remains open.

```sh
cargo build -p openwave-plugin-host --bins
target/debug/openwave-plugin-scan --root "$HOME/.vst3" --root /usr/lib/vst3 \
  --timeout 10 --report catalog.json
```

Search roots are explicit; use paths appropriate to your installation. The
scanner finds its probe next to itself unless `--probe` supplies another path.
The catalog contains successful `plugins` and individual `failures`. Success
does not imply every plugin loaded: consumers must display those failures.

```sh
cargo run -p openwave-plugin-host -- \
  --request request.json --input input.f32 --output output.f32 --report report.json
```

Request fields:

```json
{
  "module": "/absolute/path/to/Effect.vst3",
  "class_id": "0123456789ABCDEF0123456789ABCDEF",
  "sample_rate": 48000,
  "channels": 2,
  "block_size": 256,
  "parameters": {"0": 0.5},
  "state": null
}
```

Use the effect's actual class ID and parameter IDs. Only a single active mono
or stereo input/output bus is accepted. State is restored before explicit
normalized parameter overrides. Saved state is bound to the class ID. The
result report contains identity, frame count, reported latency/tail and the
opaque state envelope suitable for the next request's `state` field.

The render keeps the input frame count. It neither compensates plugin latency
nor appends the reported tail. Plugins may allocate/block internally; no
real-time guarantee is made. Audio is validated for finite samples. A failed
render does not publish PCM, and existing output files are never overwritten.
Publishing the PCM and JSON is not one atomic filesystem operation: accept a
result only after successful process exit and the presence of both files.
Plugins can abort/hang or print arbitrary text, so stdout is not the protocol.

`cargo test -p openwave-plugin-host` checks block framing, stereo order,
invalid-audio handling and failed/hung probe subprocesses. The ignored `worker` integration test takes
`OPENWAVE_TEST_VST3`, the path to the test-only `openwave-plugin-fixture` native
library. It verifies isolated class/bus inspection, actual VST3 processing,
opaque state restoration without parameter overrides, corrupt-state and class
mismatch rejection, and no-overwrite behavior. The fixture derives from the
locked `vst3` 0.3.0 gain example, retaining its MIT license, with independent
class IDs and processor/controller gain persistence. Linux CI builds/runs this
test independently of the passing local Windows test. This verifies the worker's
state transport, not scene integration or arbitrary third-party compatibility.

Implemented integration includes per-source chain ownership, explicit bypass,
worker restart, a generic parameter editor, scene configuration persistence and
installation. Active chains fail closed while their worker is unavailable.
Remaining work includes catalog caching, support for Wayland-only native
windows, dynamic latency and bus changes, and acceptance with more
third-party effects.

## Editing a running plugin

The mixer opens an enabled entry's native window on the exact instance already
processing its input. Windows use X11 or Xwayland. The worker pumps X11 and
plugin events on its owner thread between audio callbacks. Plugin code can
still block that worker. The private control socket moves serialization and
I/O off the PipeWire and GTK loops.

Closing the native window triggers state capture by stable entry ID. If the
graph has not processed an edit yet, the worker sends a VST3 zero-sample
parameter flush before asking for the plugin state. The saved state supersedes
older parameter overrides. The mixer retains its worker and links when the
captured state is the only processing change. Captured state is limited to 4
MiB per plugin. A plugin that requests a component reload, audio bus change or
changed latency ends its worker so routing can recover.

The installed `packaging/smoke-install.sh --case plugin-editor` test uses a
native fixture with a clickable gain and resize control. It measures the
live PCM change, verifies route identity, and tests persisted state recall.

## Ordered chains

Both worker transports accept a chain request as well as the original single
effect request. A chain declares `sample_rate`, `channels`, `block_size` and an
ordered `effects` array. Each entry contains a unique `id`, `module`, `class_id`,
optional `bypassed` (default false), `parameters` and `state`. The common format
is validated for every entry; 1–32 entries are accepted. Multiple instances of
the same plugin class retain separate IDs and opaque states.

Processing follows array order without allocating new audio buffers between
plugins. Explicitly bypassed entries retain settings/state without loading the
module; an all-bypassed chain passes dry audio. An active missing/failed plugin
fails the chain instead. Active plugin latency is summed with overflow checks;
dynamic latency changes are still unsupported. An offline chain result's
`request` field can be submitted directly for recall. Saved opaque state is
authoritative: old parameter overrides are cleared in the saved request.

The stateful fixture has gain and bias parameters. The worker integration test
checks gain-then-bias versus bias-then-gain, two instances' state recall, per-entry
bypass including an unavailable module, all-bypassed dry audio, duplicate IDs and
active-module failure. These tests pass on Windows and Linux. The app exposes
chain ordering, removal, bypass and normalized parameter editing; the generic
editor distinguishes discrete choices and read-only values. Changes are staged
until Apply and rejected if their base configuration has become stale.

## Live worker under development

On Linux, build dependencies now include `libpipewire-0.3-dev`. The C shim uses
the PipeWire filter API and maps mono DSP ports to a preallocated Rust buffer.
The plugin is loaded and configured with the same `EffectRequest` as offline
rendering. The worker publishes explicitly linked `input_FL`/`input_FR` and
`output_FL`/`output_FR` ports (or `MONO`), with the requested node name and owner.
For a hardware-input chain, the runtime also marks the processed output as an
`Audio/Source` capture node named OpenWave MicrophoneFX, including the input's
display name. Mixes and microphone-capture clients can share that processed
output. OpenWave does not make it the system default, so apps must select the
additional source explicitly. This host-side route does not insert processed
audio back into the physical microphone endpoint or implement Wave Link's
low-latency hardware monitor path. App-input plugin chains remain filters.

```sh
target/debug/openwave-plugin-live --request request.json \
  --node openwave_plugin_example --owner example-session \
  --description "OpenWave VST3"
```

Set `block_size` to the maximum supported PipeWire quantum, at most 4096.
Callbacks use the actual frame count. A different graph sample rate or a
quantum exceeding capacity fails closed; no implicit resampling occurs. The
initial plugin latency is advertised through `ProcessLatency`. Dynamic plugin
latency/bus changes are not handled yet. SIGINT/SIGTERM stop the loop; processing
errors and nonfinite samples silence the current output and terminate with an
error. Rust panics do not unwind into C. Plugin aborts still terminate the worker.

Callbacks currently run on the worker main loop, not with `RT_PROCESS`, because
the selected host library's processing path is not a hard-real-time guarantee.
Ports explicitly negotiate two buffers without the `format.dsp` shorthand's
locked single-buffer alternative. Acquired buffers remain owned until processing
finishes; staggered stereo output buffers are retained until both are available.
Server disconnection terminates the worker so the mixer can recreate it.
Windows tests cover the shared engine. Reliability with other third-party
plugins and under load remains a separate acceptance task.

Linux CI now supplies the live executable and the locked gain fixture to the
private installed-app smoke session. Before launching the app, it links the
fixture monitor into the plugin and records both processed output channels,
requiring a 0.0625 peak from the 0.25 source and 0.25 gain, then repeats with two
0.5-gain instances. Peak-only historical results were insufficient: later
recordings exposed silent blocks despite correct peaks. Acceptance now also
requires the expected RMS in every 10 ms window of both channels over two
seconds. Run `47371915823` at `596df0c` passed both standalone recordings and all
16 isolated GTK tests. Its installed-app dry mixer recording failed continuity,
so this is not a full workflow or integrated-plugin acceptance. Simultaneous
source/mix/output taps are being used to locate that remaining loss.
