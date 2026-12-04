# VST3 worker

This separate executable loads native VST3 modules with `vst3-host` 0.11.2.
It currently processes **offline** interleaved little-endian float32 PCM. It is
not connected to the mixer or installed as a user-facing effect host yet.
Third-party code executes only in the worker process. The future supervisor
must enforce deadlines and reap crashed/hung workers; this binary alone is
neither a sandbox nor a timeout mechanism.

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
Caching and the mixer-facing plugin picker remain open.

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
`OPENWAVE_TEST_VST3`, the path to the gain example built from the locked `vst3`
0.3.0 crate. It verifies isolated class/bus inspection, actual VST3 processing, state-envelope restoration,
class mismatch rejection and no-overwrite behavior. That fixture does not
persist gain in opaque state; full opaque state recall still needs a stateful
effect fixture. Linux CI builds/runs this test independently of the local
Windows test.

Remaining integration: discovery with deadlines, ordered per-source chains,
live PipeWire transport, bypass and crash recovery, parameter/editor UI,
scene persistence, latency handling, installation and end-to-end live audio.
