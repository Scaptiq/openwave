# Soundboard implementation status

This is work toward Wave Link parity, not a finished user-facing feature.

The core implements trim, linear fades, gain, Play/Stop, Restart, Overlap and
Loop, cross-sound playback policy, category shuffle and validated library
metadata. Media staging accepts the seven documented extensions and a 50 MB
input limit, stores content-addressed originals, and never modifies a selected
file. Staging alone does not establish that the bytes contain playable audio.

The runtime decoder verifies the staged hash and uses a supervised FFmpeg
process to produce a temporary 48 kHz stereo float PCM cache. It admits only
MP3, WAV, OGG, MOV/M4A, AAC, FLAC and ASF/WMA demuxers and local-file input.
It requires successful decoder completion, nonempty whole stereo frames,
finite samples, and the caller's storage/time budget. Budget exhaustion rejects
the import instead of accepting a truncated sound. Cancellation and errors
drop the child and temporary cache. No audio device is opened for decoding.

Decoded reads are positional and bounded in memory, allowing multiple voices
to read different positions independently. They must run on a worker, not a
device callback. Float overshoots from lossy codecs are preserved. The core
player accepts positional PCM sources, including the decoder cache, and reads
at most 256 frames per source call. Memory and cache sources share the same
trim, fade, loop and retrigger implementation. Non-finite samples, numerical
overflow, short reads and IO failures silence the entire output block, stop
active voices and return an error for the worker to report.

Linux integration tests generate and decode all seven formats, check exact WAV
and FLAC samples, backward seeks and EOF, and exercise an exact storage budget,
pre-cancellation, damaged asset hashes and invalid audio. These tests require
FFmpeg and the built maintenance helper; their CI result is authoritative.
The seven-format test also plays the cache through the core player across a
loop boundary and verifies that the active clip retains the temporary cache.
Core tests compare positional reads with memory playback and inject source
failures after a partially rendered block.

The playback worker owns the player and its cache reads on a named thread.
It accepts at most 32 queued commands without blocking the submitting thread,
returns one acknowledgement per accepted operation, and renders fixed 480-frame
blocks on request. Dropping an acknowledgement does not repeat or cancel the
operation. The eventual transport must request only the next block it needs.
Shutdown rejects new work and cancels queued operations, but waits for an
in-flight filesystem read; this is not a hard IO timeout.

The output adapter sends native-endian float blocks to a supervised `pw-cat`
input pipe using a concrete positive target serial. Its stream disables fallback,
movement and reconnection. Before each write the caller must supply a freshly
observed matching server cookie and serial; absent or changed identity stops the
adapter. Writes are nonblocking, cancellable and time-limited. Any write failure
invalidates the pipe and terminates its owned process, preventing partial-block
retries. Helper-process tests cover byte ordering, target changes, a stalled
reader, cancellation and non-finite blocks. These tests are not a real PipeWire
routing/continuity acceptance.

The installed smoke harness now has a separate soundboard transport case before
the application starts. It resolves the private fixture sink, monitors its
identity independently of PCM production, sends a 48-frame sine loop through
the actual playback worker and output adapter, and records the sink monitor.
It requires the existing 96,000-frame stereo peak and 10 ms RMS continuity
checks at gain 0.5, then checks silence after an acknowledged stop and output
teardown. This case is registered but has not yet passed Linux CI. It verifies
the transport components, not user-facing import or application mix routing.

The decoder-only revision `5a12c33` passed the Nix source build and both real
FFmpeg integration tests in run `47426030339`. Cache-player integration and
the worker need their own subsequent Linux acceptance. Revision `6fc148f` has
since passed Nix source run `47426543321`, including the seven-format cache-player
test and positional-source/failure tests. The worker's exact
source and two integration tests also pass in an isolated Windows Rust harness:
ordered controls/dropped acknowledgements, off-thread disk reads, bounded queue
admission and recovery after a source failure. This does not test PipeWire.

Still required: decoder/cache lifecycle integration with persistent library
transactions; connecting worker/output to channel routing and controls;
isolated PipeWire playback/continuity tests; images and shortcuts;
Stream Deck integration; library/media backup; Flatpak decoder packaging; and
end-to-end playback acceptance. Native/Nix dependency declarations include
FFmpeg, but this does not establish codec coverage on every distribution.
