# Soundboard implementation status

This is work toward Wave Link parity, not a finished user-facing feature.

## Current backup and shortcut behavior

Export, inspection and restore preparation run on an owned background worker.
Slow media reads, hashing and archive encoding therefore leave the controller
available for playback observations and controls. Configuration edits during
preparation invalidate that snapshot; export publication begins only after the
controller accepts a consistent snapshot. Once accepted, later edits are newer
than that archive. Shutdown cancels unaccepted work and waits for the worker to
exit before releasing ownership; an already accepted export reports its actual
publication result. The three-second playback-target freshness limit is unchanged.

Configuration backups now use schema 2 to include Soundboard library metadata
and exactly the referenced original audio and artwork. Content hashes are
verified on capture and restore. New media is published before library metadata;
existing matching blobs are reused, conflicting blobs are refused, and unrelated
or previously used media is never deleted. An interrupted restore rolls forward
from its durable journal. Older schema-1 backups leave Soundboard state alone,
including during recovery.

Limits are 256 MiB per archive, 96 MiB of original audio/artwork before text encoding, 50,000,000 bytes
per original audio file and 8 MiB per artwork file. Exceeding a limit fails the
backup explicitly; it never produces a partial archive. These are OpenWave
resource limits, not claims about Wave Link's backup format. Soundboard-only
configurations are included in automatic pre-version snapshots too.

Background shortcuts are opt-in and use the desktop's GlobalShortcuts portal.
The client uses the same request token for options and response subscription,
decodes the portal's historical string session handle, verifies each activation's
session and sound ID, and still accepts activations when an existing OpenWave
window is not focused. A timeout closes the outstanding request; failed binding
closes the session. A private-bus GTK regression covers these paths. Actual
shortcut availability and assignment remain desktop/backend-dependent.

The full Linux workspace tests pass with these changes. Installed Soundboard
import, live gain, Stop, cached shuffle and undo/redo playback passed the normal-
scheduling baseline smoke. Self-contained media restore now also passes an
installed native-dialog export/preview/restore/restart/cold-playback case. The
latest acceptance section below records its exact scope and evidence.

## Installed media backup acceptance — 2026-12-08

`packaging/smoke-install.sh --case soundboard-backup` runs the actual installed
application with a private PipeWire/Pulse server, Xvfb and session/accessibility
buses. It imports a 60-second stereo WAV through the public action, edits its
category with the native editor and imports PNG artwork through the real file
chooser. Generated media and names belong only to the fixture.

Export uses the real Save dialog while playback continues. A fixed three-second
PCM warmup ends before activating Export; every complete 10 ms RMS window and
100 ms peak window through the chooser, archive publication and two subsequent
seconds is checked against the unchanged expected signal. Playback progress and
the actual UI completion are verified too. The archive must contain schema 2,
the five configuration files, complete library metadata and exactly its
referenced original audio and canonical PNG bytes.

After the application exits and releases its configuration lease, the fixture
prepares a valid empty library and removes only its verified known media hashes.
External import originals are already absent; all decoder-cache prefixes must
be gone. Unrelated sentinel files remain. The next installed process opens the
real Preview chooser and cancels without changing configuration or publishing
any missing media. A second preview still has no media on disk immediately
before explicit confirmation. Restore must close the application successfully,
publish exact audio/artwork/library/configuration bytes, remove its journal and
retain a private before-image. A fresh process then loads the restored thumbnail
and cold-decodes the restored original for real stereo playback and Stop.

The external driver uses bounded AT-SPI queries and standard keyboard navigation.
It reads the actual chooser entry back before accepting it, scopes dialog buttons
to the requested preview, and never invokes an arbitrary action index as a click.
It does not import the application controller or add private mutation actions.
The default full smoke remains a separate test, with its routing/plugin/GTK
coverage and PCM criteria unchanged. This device-free fixture does not establish
physical USB behavior, native first-run/Polkit, host services or managed-package
and real Flatpak installation.

To reproduce from an ordinary user checkout with the documented native and smoke
dependencies installed:

```bash
cargo build --release --locked --workspace --bins
cargo build --release --locked -p openwave-runtime --examples
stage=$(mktemp -d /tmp/openwave-backup-stage.XXXXXX)
make install DESTDIR="$stage" PREFIX=/usr BINARY_DIR="$PWD/target/release"
bash packaging/smoke-install.sh --stage "$stage" \
  --driver "$PWD/target/release/examples/smoke-control" --case soundboard-backup
```

Sound and category names are rendered literally, including valid-looking markup,
`<`, `>` and `&amp;`. Native rows disable markup before receiving user text;
category group headings escape only the display boundary. Stored names, IDs,
editor values and dispatched commands remain unchanged. Two focused GTK cases
pass with fatal warnings enabled; the same cases are part of the installed suite.

Loading and output availability now update Play/Shuffle sensitivity in place.
They no longer rebuild the library or reset its scroll position, focus and
thumbnail widgets. The GTK case checks identity across loading, output loss/
recovery and lifecycle changes. Installed acceptance also checks the same visible
thumbnail after cold Play/Stop without refocusing or scrolling to repair the view.

Pinned Rust 1.98.1 workspace/all-target checks, eight regular desktop tests,
three external-driver tests and the two focused GTK cases pass. The complete
media workflow passes at `target/evidence/soundboard-backup.Jq6BeT`, with console
`target/soundboard-backup-installed.log`. It verifies 369,120 continuous frames
after the fixed warmup; the actual chooser/export occupies frames 192,512 through
407,040 within that checked interval. Cold restored playback and a repeat through
the native Play and Stop controls both measure 0.001000 per channel while playing
and 0.000000 after Stop. Exact library/configuration/media/artwork,
sentinel preservation, pre-confirmation absence and recovery-journal checks pass.
Actual dark screenshots before playback and after Stop were inspected together.
The CI workflow includes the separate backup case and retains its evidence;
registration alone does not establish a hosted CI run.

## Runtime behavior and earlier validation notes

The notes below retain earlier implementation and test statuses. The current
acceptance above supersedes older pending statements about media backups.

The core implements trim, linear fades, gain, Play/Stop, Restart, Overlap and
Loop, cross-sound playback policy, category shuffle and validated library
metadata. Media staging accepts the seven documented extensions and a 50 MB
input limit, stores content-addressed originals, and never modifies a selected
file. Staging alone does not establish that the bytes contain playable audio.

`LibraryStore` saves validated metadata in `soundboard.json`, with originals in
`soundboard-assets`. The caller must own the configuration lease and serialize
edits. Import validates names/categories, stages and decodes the sound, then
atomically publishes its measured frame count and metadata. Failed imports do
not publish a library entry; unreferenced staged blobs can remain until future
garbage collection. Restart loading rechecks the original hash and decoded
length. Metadata edits cannot forge a media identity or frame count.

Playback loading is also split: `plan_playback` captures the selected media
identity without disk IO, and its movable plan decodes on a worker.
`resolve_playback` rechecks the result against the current library before
triggering, rejects removal/replacement or cancellation, and returns the current
trim, gain and playback mode. It never writes metadata. A threaded regression
covers edits during loading, removed sounds and cancelled-result cleanup; these
checks passed subsequent Linux/Nix runs.

The controller now accepts `PlaySound` and `StopSoundboard`. It requires an
owned, current app-channel target, decodes on an owned background worker and
rechecks metadata/destination before starting. Cached clips permit immediate
retriggering; a single cold load is admitted at a time (others receive Busy),
with at most 64 retained decoded clips and free-space checks. Stop, shutdown
and destination changes cancel/join loading and stop the session before cache
directories are removed. A command acknowledgement confirms renderer control,
not audible output. Output failures are separately reported as controller issues.
Live library gain/policy edits are forwarded to the running session without
retriggering voices. Configuration changes are coalesced while its bounded
queue drains, and worker errors remain visible. A ramp-source regression checks
that changing master gain continues at the next frame and invalid settings
preserve both gain and simultaneous-playback policy. That exact worker test
passes in the Windows harness and Linux/Nix; installed run `47438126853` also
verified live controller gain changes in the published mix's PCM.
The initial GTK Soundboard window is available from the application menu. It
offers native file import/cancellation, app-channel selection, the four playback
modes, trigger buttons, master volume, simultaneous-playback policy and Stop all.
The view identifies the current playback load, disables further starts until
it finishes and keeps Stop all available. The controller publishes the active
voice count from the output session; this is transport state, not acoustic proof.
Stop clears both loading and active-count state before completing pending commands.
Volume commands coalesce for 150 ms before saving; gain and policy edits apply
to current metadata instead of overwriting unrelated pending changes. The
snapshot exposes the pending volume, and persistent controls avoid rolling back
in-flight input when an unchanged observation arrives. New controller and GTK
regressions for these controls passed Linux CI. Rendering does not submit mutations; edits
retain the controller's stale-library guard. Playback is disabled without a
current output target. A registered GTK regression checks command dispatch and
captures `soundboard.png`; the initial view and master controls passed interaction
and visual inspection. Each sound now opens a transactional editor for
name, volume, start/end and fade-in/fade-out duration. Invalid ranges disable
Save. Untouched numeric fields retain their original precision rather than
being quantized by the displayed decimal places. Changes apply on the next
trigger and do not rewrite the managed original. `EditSound` checks the current
sound against its expected value while preserving edits to other library
settings; media identity/length forgery remains rejected. Controller and GTK
editor regressions passed, and `soundboard-editor.png` was inspected.
Category shuffle, per-sound progress, foreground shortcuts and category UI have
subsequently passed installed Linux checks (evidence below). Waveform rendering,
edge dragging and undo/redo playback behavior have passed installed GTK/PCM
checks. Custom image selection, managed storage, controller handling and
on-demand thumbnails are implemented, but their new Linux build, GTK and visual
acceptance are still pending. Background shortcuts, media backup, Stream Deck
integration and MyInstants import remain gaps.

Missing metadata is not seeded on read. Corrupt, oversized and nonregular files
are rejected, and an external byte change detected before saving prevents
replacement. That check is not an atomic compare-and-swap against processes
ignoring the configuration lease. Publication syncs the file and directory;
an uncertain write failure freezes further saves until reopen. The library is
not yet included in backup archives.

The controller loads the library at startup and publishes a known library or
an explicit load error in `AppSnapshot.soundboard`. `UpdateSoundboard` persists
metadata under the configuration lease and rejects stale expected library
contents, newly selected nonexistent channels, and edits while configuration is
read-only. `ReloadSoundboard` rereads repaired or externally edited metadata.
Neither operation decodes media on the controller thread. Controller regression
tests for these metadata operations have passed the Nix source build.

Imports now have separate preparation and publication APIs. `plan_import`
validates metadata without IO; its movable plan stages and decodes on an import
thread without writing `soundboard.json`. `commit_import` appends the verified
entry to the current library, rechecks category validity and cancellation, and
preserves settings edited while decoding was running. Prepared entries cannot
be committed to a different configuration root.

`ImportSound` now owns one background preparation job in the controller.
`AppSnapshot.soundboard_import` identifies the active command, and
`CancelSoundImport` cancels that specific job. Other metadata commands continue
to run while decoding. The controller polls completion, publishes against the
current library, then releases the cache before acknowledging the import.
Shutdown and controller teardown cancel and join before releasing configuration
ownership; completed but unpublished results are discarded during shutdown.
Decode storage is bounded by available disk space minus 64 MiB, and decoding
has a five-minute deadline. Cancellation cannot impose a hard deadline on a
blocked filesystem read. Controller import and teardown tests await Linux CI.

Mixer observations now report `source_inputs` for owned application-channel
sinks before DSP and per-mix sends. Ownership, current server cookie and Pulse
module ID must agree. Unknown graph observations clear that map. The controller
exposes `soundboard_output` only for the selected application channel in a
current routing revision; changing topology/selection, an unknown graph or
shutdown clears the destination. This supplies target identity for the upcoming
playback lifecycle, but does not yet start playback from a UI command.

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
identity independently of PCM production, stages a 48-frame float WAV sine,
deletes the selected source, decodes the managed asset through the installed
maintenance helper, then loops that PCM cache through the actual playback
worker and output adapter and records the sink monitor. FFmpeg is included in
the isolated smoke tool set; this does not establish Flatpak codec packaging.
It requires the existing 96,000-frame stereo peak and 10 ms RMS continuity
checks at gain 0.5, then checks silence after an acknowledged stop and output
teardown. This case passed installed runs `47434260654` and `47434560909`. It verifies
the transport components, not user-facing import or application mix routing.

The decoder-only revision `5a12c33` passed the Nix source build and both real
FFmpeg integration tests in run `47426030339`. Revision `6fc148f` passed Nix
source run `47426543321`, including the seven-format cache-player test and
positional-source/failure tests. Revision `39e9e35` passed Nix source run
`47427558880`, including the worker tests and all three output helper-process
tests. Revision `878140a` passed Nix source run `47428451929`, including library
round-trip, external-edit/symlink refusal and import/restart verification. The
split-import concurrency test also passed subsequent Nix source builds. The worker's exact
source and two integration tests also pass in an isolated Windows Rust harness:
ordered controls/dropped acknowledgements, off-thread disk reads, bounded queue
admission and recovery after a source failure. This does not test PipeWire.

Revision `5d608a8` passed Nix source run `47429903043`, including controller
import publication and cache lifetime during cancellation/join. The newer
source-input ownership and controller target-revision regressions passed later
Nix source builds, including `47436791407`.

`PlaybackSession` now owns the render worker and output pump together. Controls
are submitted without writing PCM on the caller thread; cancellation joins both
workers and stops the helper. Missing, changed or stale target observations end
the output session. Transport startup is explicitly distinct from audible output.
Two exact-source tests pass in an isolated Windows harness with a bounded fake
output: loop samples/control ordering and stop under output backpressure, plus
target loss and rejection of subsequent controls. The installed smoke uses the
session API; run `47434260654` passed its PipeWire loop-and-stop PCM checks.

Run `47430849486` exposed a missing `source_inputs` field in the GTK fixture,
now corrected. Run `47430366385` failed before playback with a generic decoder
error. With bounded stderr retained, run `47432635181` established that FFmpeg
could not start: `libblas.so.3` was unavailable inside the smoke namespace.
The system library symlink directory `/etc/alternatives` is now exposed read-only
alongside the existing system libraries. Run `47434260654` confirms the fix:
decoded-WAV/session playback passed at stereo peak 0.125 and stopped output
passed at zero. All 30 GTK cases passed, including the first Soundboard window;
its captured layout was inspected and is legible. The overall run failed later
at Smart Switch replug (tone onset 3.429 s, beyond the existing deadline), so it
is not an all-green acceptance. No thresholds or isolation checks were relaxed.

Revision `87bdcf6` passed Nix source run `47432414682`, including the short
float-WAV regression, bounded child diagnostics and both playback-session tests.
This does not establish installed PipeWire playback success.

Earlier revision `5d608a8` passed installed run `47429903205`: 29 GTK tests and
the Soundboard worker/output loop-and-stop PCM case. That fixture used in-memory
PCM, so it does not prove the newer decoded-WAV/session/controller path.

Revision `0445312` passed Nix source run `47433253687`, including cancellation
joining before playback cache deletion, configured triggers, and controller
rejection of playback without an owned output. This does not prove successful
controller playback into PipeWire.

Local GApplication actions now expose sound import, trigger/stop, output,
gain/policy and a sanitized read-only soundboard state. See ARCHITECTURE.md for
signatures. Core state projection tests pass locally; new action parsing and
controller target-selection checks passed Nix source run `47436791407`.
These do not establish Stream Deck integration.

Installed run `47434560909` passed the complete suite, including decoded-WAV
session playback and Smart Switch replug. Later run `47436197949` passed the
Soundboard master controls/loading/voice GTK case but caught a one-ULP gain
change when saving an untouched sound editor. Untouched gain now retains its
original value; edited percentages divide before converting back to f32.
The existing precision regression remains unchanged and awaits the corrected run.

The installed harness additionally registers `soundboard-app`: it imports a
minute-long float WAV via public GApplication actions, deletes the original,
selects Music, cold-loads and plays through the actual controller and mix path.
With no external fixture tone running, it records the published Personal mix
at peak 0.002, changes the live Soundboard gain to 0.5 and requires peak 0.001,
then stops and requires silence. All three recordings use the existing peak
and continuity thresholds. This new controller acceptance case awaits Linux CI.

Each sound row now has an explicit Stop control, also exposed as the local
`stop-sound` action. It cancels only a matching cold load and queues a stop for
all overlapping voices of that ID. It does not need the sound to remain in the
library. Other voices keep their playback position. Five exact-source worker
tests pass locally, including overlapping voices and a continuing ramp that
detects accidental restarts. Controller, action and GTK checks await Linux CI;
the installed app PCM case now uses this targeted stop before checking silence.

Still required: remaining UI integration and broader controller playback acceptance,
channel routing and controls; abandoned-cache and unreferenced-asset cleanup;
broader PipeWire playback/continuity coverage; images and shortcuts;
Stream Deck integration; library/media backup; Flatpak decoder packaging; and
end-to-end playback acceptance. Native/Nix dependency declarations include
FFmpeg, but this does not establish codec coverage on every distribution.

Category management now has semantic controller commands and local actions for
creation, renaming, placement and removal. Each operates on the current library
under its configuration lease rather than replacing an old whole-library view.
Renaming/removal require the observed category identity and name; stale names
are rejected. Placement resolves the destination in the current order. Removing
a category retains its sounds, media references and playback settings as
uncategorized. A registered controller test covers interleaved gain changes,
stale edits, invalid names/destinations, ordering and persisted retained sounds.
Linux verification remains pending. The Soundboard now offers a New category
dialog with name validation, and the sound editor offers category assignment
including Uncategorized. Edits remain staged until confirmation. GTK regressions
cover creation without premature commands and assigning a category while editing
trim/gain. A collapsed Manage categories section now exposes rename, confirmed
removal and up/down placement. Boundary moves are disabled. Rename keeps the
observed category as its concurrency guard; removal explicitly describes retained
sounds. GTK checks also cover rename dispatch and placement by category identity.
These newer controls still await installed GTK and visual verification.

Nix source run `47438839622` passed the semantic category regression, the
output-replacement retirement-pass regression and targeted overlapping-voice
stop test. Ignored GTK tests are not included in that acceptance.
The sound list now groups entries in saved category order, preserving sound
order within each group and placing Uncategorized last. Empty groups are omitted
from playback but remain in category management. The GTK case checks reordered
groups and that category removal keeps the sound playable in Uncategorized;
this newest grouping check awaits the installed runner.

Nix source run `47439101989` passed revision `c4a4470`, including compilation of
the category creation and sound-assignment UI; its ignored GTK cases still need
the installed runner. The `aa12098` Soundboard screenshot from run `47436791393`
was inspected: master volume, simultaneous-playback option, output selector and
sound row remain legible at 620 by 520 without clipping. That capture predates
the targeted-stop and category controls, so it does not verify their layout.

Installed run `47437899977` passed revision `029fbbc`: all 31 GTK cases, the
decoded-WAV/session loop and stop, Smart Switch replug and the remaining mixer
PCM checks through restart. The sound-editor precision regression now passes.
Its captured 480-by-620 dialog was inspected: name, volume, trim and both fade
controls are legible, with the final explanatory text below the scroll viewport.
This revision predates the controller-driven Soundboard PCM case and categories;
those still require their own installed results.

Installed run `47438126853` passed revision `6a7c7d0` in full: all 31 GTK cases
and the new controller-driven Soundboard path. A 60-second WAV was imported via
the public action and its original removed before playback. The published
Personal mix measured stereo peaks 0.002, then 0.001 after live master gain
changed to 0.5, then zero after Stop all. Each recording checked 96,000 frames
with the existing 100 ms peak and 10 ms RMS windows. The controller state
reported no Soundboard errors. Remaining mixer PCM checks through restart also
passed. This establishes that path, not later per-sound stop/category UI or
physical Wave XLR MK.2 behavior.

Individual sounds now expose Move up/down in an Arrange menu, backed by a
semantic placement command and local `place-sound` action. Moves retain all
metadata and resolve against the current order within the observed category.
Missing destinations and changed categories reject the entire move. Four core
library tests pass locally, including ordering, unchanged other categories,
stale-target rejection and serialization. GTK action dispatch and the new menu's
layout still await the Linux runner.

Installed runs `47438477300` (`7d7d747`) and `47438839055` (`dea57a6`) passed.
The latter confirms all 31 GTK cases, controller playback/live gain and silence
after the targeted `stop-sound` action, followed by the remaining mixer checks
through restart. This includes the semantic category commands but predates their
creation/management UI. Older grouping revision `43348ed` failed installed run
`47439531591` because its assertion read the helper's reverse sibling traversal
as presentation order. Revision `28df769` already corrects that test; its running
installed result must be checked before declaring grouping accepted.

Category Shuffle is now connected to the controller, local action and category
header button. One selection per category may be pending. Its candidate bag is
committed only on an Applied renderer reply; rejected or cancelled requests
release it without consuming the selection. Categories have independent cycles,
and the existing core reconciles added/removed members without a UI-order reset.
Runtime selection uses rejection sampling from the random bytes of UUID v4.
Renderer acknowledgement is not proof of audible output. Cycles are session-local
and reset on application restart. Nine core playback/shuffle tests pass locally;
new reservation, controller-admission and GTK dispatch tests await Linux CI.

Installed run `47439330006` passed category-management revision `7242588`:
32 GTK cases and all controller/mixer PCM checks through restart. Its main
Soundboard and category-assignment editor captures were inspected; controls are
legible, with later editor fields reached by scrolling. The collapsed manager
does not provide visual evidence for its expanded controls, so the GTK case now
also captures the expanded manager and checks its removal confirmation signals.

Corrected grouping revision `28df769` passed its GTK grouping assertions and
Soundboard PCM checks in run `47439569631`, but the complete run failed later:
the Smart Switch checkbox toggle replaced its AT-SPI object while the smoke
driver kept polling the old object path. The driver now resolves the current
unique name/role while observing the result, without repeating the Space gesture
or weakening state/PCM checks. Installed verification of that correction is pending.

The installed app case now additionally starts a cached clip through
`shuffle-sound-category` after targeted-stop silence and measures its mix PCM at
the retained 0.5 master gain. It keeps a one-member Uncategorized fixture for a
deterministic audio assertion; multi-member cycle and cancellation behavior are
covered separately by core/reservation tests. The new recording uses the same
peak and continuity checks and awaits Linux CI.

Each sound's More actions menu now offers confirmed removal. The controller
compares the complete observed entry before admitting a targeted stop, cancelling
any matching cold load and saving the current library without that entry.
Unrelated settings and sounds are retained; managed media is not unlinked (asset
garbage collection remains pending). A save failure can leave playback stopped
while the entry remains, and is reported as a failed operation. Controller tests
cover stale removal, retained assets/settings, persistence and repeated removal;
GTK checks cover the cancellation/default response and exact entry dispatch.
These new checks await Linux CI.

Nix source run `47441401802` passed the Shuffle reservation/cancellation test,
sound-order regression and local-action parsing on revision `8e6d3a9`.
Installed Shuffle PCM remains pending. Metadata saves now index existing sounds
by ID once instead of performing a full-library search for every sound. The
asset/frame-count/image identity checks remain unchanged; this avoids quadratic
lookup work on the controller thread for large libraries. Existing metadata
forgery and persistence tests cover that contract; the optimization awaits CI.

Foreground keyboard shortcuts now have editor input and GTK application bindings
to the existing `play-sound` action. The Soundboard window joins the application's
window set. Shortcuts are canonicalized; plain typing keys require Ctrl/Alt/Super
or Meta, while function keys can stand alone. The editor rejects collisions in
its observed library, and runtime bindings disable all normalized duplicates in
externally edited metadata. Existing application accelerators are not overwritten.
Bindings are removed while loading, without a current output, on shutdown or when
the entry disappears/changes. This does not implement global/background shortcuts.
Registered GTK tests cover normalization, rebinding, conflict refusal, target loss
and editor validation. Compilation, real keypress playback and visual acceptance
of these new controls remain pending.

Follow-up verification: installed runs `47440702367` (sound ordering),
`47441401813` (Shuffle integration before its PCM case), and `47441632389`
(current AT-SPI checkbox lookup) passed. The expanded category-manager capture
from run `47441740787` was inspected: category controls and the Shuffle header
are legible; playback rows continue below the scroll viewport.

Installed run `47441962263` passed revision `3e17275`, including 32 GTK cases,
confirmed sound removal, cached Shuffle PCM at 0.001 on both channels, targeted
stop silence and routing restoration after restart. An earlier run
`47441740787` timed out waiting for Shuffle activation with zero voices and no
playback-projected error. This intermittent failure is not considered resolved
by the later successful run. The smoke case now captures the general controller
snapshot too for routing context, without relaxing playback or PCM assertions.
That general remote projection does not include controller issues; admission
errors are exposed by the subsequent dedicated Soundboard error-target change.

Nix source run `47442798138` passed the foreground-shortcut implementation.
The ignored GTK case now additionally sends actual X11 key events to its focused
application window and asserts exactly one target action, removal of old keys,
canonical duplicate refusal and no dispatch after output loss. This extension
awaits installed CI; it tests key-to-action dispatch, not key-to-PCM playback.

Soundboard command-admission failures now have their own error target and share
the UI/remote error projection with library and playback failures. Previously,
stale edits, queue pressure and unavailable outputs were reported only as generic
controller command errors, leaving the Soundboard's status unchanged. A new
Soundboard attempt clears its previous admission error; unrelated commands do
not clear it, and library/transport errors are retained. The local model suite
passes (10 tests); controller rejection/recovery and GTK status regression checks
await Linux CI. This fixes missing feedback, not the unexplained intermittent
Shuffle activation failure.

Per-sound playback progress now travels with each rendered block through the
output session to controller snapshots and the public `soundboard` read action.
Each voice reports its sound ID, source-frame position and trim bounds; it does
not expose media paths. The controller publishes position changes at roughly
100 ms intervals and handles voice-count changes/teardown promptly. Count and
positions in a published snapshot describe the same sampled block.

Sound rows show elapsed/trimmed duration while playing, with the newest overlap's
position and a voice count when several copies play. Idle rows return to their
trimmed duration. Progress updates retain the existing controls and touch only
current/previous active rows, not every library entry. These are rendered source
positions, not device-clock/acoustic playheads; output buffering adds latency.
This is a time display, not a waveform or interactive seek control.

Local verification passes 10 core playback tests, 10 model tests, six exact-source
worker tests and two session tests with the bounded fixture output. Coverage
includes trim offsets, overlaps, restart, loop wrap, completion, targeted stop,
block-aligned position reports and session teardown. Linux CI additionally checks
the GTK row update/reset without rebuilding controls, captures the progress view,
and requires real controller playback progress followed by empty progress after
stop in the installed PCM scenario. Those new installed checks are pending.

Installed run `47442797959` passed revision `eff185f`: 33 GTK cases, cached
Shuffle PCM at 0.001 per channel and routing checks through restart. This is the
shortcut registration/editor version, before the real X11 key-event extension.
Its editor screenshot exposed a missing shortcut explanation: the PreferencesGroup
description treated `<Control>` as Pango markup and rejected the whole label,
also recorded in `gtk-test-33.log`. The literal brackets are now escaped, and the
GTK test requires the mapped label to contain the actual `<Control>F8` text.
The remaining editor controls were legible, with later fields reached by scrolling.
The corrected explanation's installed/visual verification is pending.

Run `47443879136` passed all 33 GTK cases, including real X11 shortcut key events
(the shortcut case completed in 2.03 seconds). The later cached Shuffle case
again timed out at zero voices, so the complete installed run failed. No claim
of resolved Shuffle reliability follows from the earlier successful runs.

Sound and category ActionRow titles now explicitly disable markup. Libadwaita's
[PreferencesRow markup property](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/main/property.PreferencesRow.use-markup.html)
defaults to enabled, which can interpret or discard user names containing markup
characters. The GTK case checks the actual label text for `<b>Applause</b> & echo`
and `<Music> & effects`, preserving the entered names literally. Installed
verification of this correction remains pending.

Nix source run `47445160160` passed progress revision `7ea8ba0`, including the
trim/overlap/restart/loop progress regression, block-position worker test, session
teardown test and controller import/admission regression. This verifies Linux
compilation and non-display tests of the progress pipeline; the installed GTK
capture and real PipeWire progress assertions remain a separate pending gate.

Installed run `47444426346` passed the error-feedback revision `e65c364`: 33 GTK
cases (including real shortcut key events and admission-error status), cached
Shuffle PCM at 0.001 per channel and routing restoration after restart. The
previous intermittent Shuffle failure did not reproduce in this run; its cause
is still unproven.

Shortcut normalization and detailed-action construction are now cached against
the immutable library identity. Meter and playback-position updates therefore
reuse the prepared bindings instead of reparsing every library shortcut. Output
loss, loading, shutdown and unknown libraries still clear the bindings; changed
library snapshots rebuild them. Application-accelerator conflict checks remain
in the registration path. This removes repeated parsing/allocation, without a
claimed benchmark or latency guarantee; existing real-key regression cases
remain the installed acceptance gate for the refactor.

Installed run `47445160175` passed progress revision `7ea8ba0` end to end:
33 GTK cases, controller playback with a positive frame position for the selected
sound, empty progress after targeted stop, cached Shuffle PCM at 0.001 per channel,
and routing restoration after restart. The saved Shuffle snapshot has one voice
at frame 4800 of 2880000 with no Soundboard errors. The progress screenshot was
inspected: `0.5 / 1.0 seconds · 2 voices` fits in the sound row, with all playback
controls visible at the 620-by-520 window size. That overlap view is a GTK fixture;
real overlapping PCM remains covered separately by deterministic renderer tests,
not by this single-sound installed recording.

Waveform groundwork now analyses a decoded Clip in reads of at most 256 stereo
frames, returning at most 4096 peak bins covering every source frame exactly.
It preserves both channels' extrema rather than averaging opposite phases, and
rejects short reads, nonfinite/invalid samples and cancellation without returning
a partial envelope. Runtime preparation reuses managed-media decoding under one
decode/analysis deadline, releases the decoded temporary file before returning
peaks, and rechecks the library root plus sound ID/asset/frame count before use.
Metadata edits remain compatible with the full-source envelope. Three local core
tests pass; the real-decoder/background identity/cache-cleanup regression awaits
Linux CI. Controller admission and editor rendering are still to be implemented;
this is not yet a user-visible waveform feature.

Run `47445351543` passed the escaped shortcut explanation; its editor capture was
inspected and the literal `<Control>F8` instructions are visible. Run `47445628826`
passed all 33 GTK cases including literal sound/category names and the controller
Soundboard PCM/progress/Shuffle checks, then failed the later plugin-bypass PCM
settling deadline. Its recording contains the old 0.0005 signal, a silent interval,
then the requested 0.002 signal only around three seconds. This is an unresolved
transition-latency failure, not a reason to relax the PCM measurement deadline.

Waveform requests are now wired into the controller as a single background job,
identified by a caller-provided UUID and sound ID. Snapshots expose loading,
completed peaks or failure for that request. A new request supersedes and drains
the previous job; cancellation only affects a matching request, and shutdown
joins the worker before deleting its cache. Analysis does not require a playback
output and never starts audio. Runtime tests cover real-decoder results, stale
editor cancellation, missing sounds and cache lifetime; those await Linux CI.
The editor still needs the request/cancel wiring and waveform rendering.

The production sound editor now requests a waveform, renders source peaks and
highlights the current Start/End range. It reads completed snapshots on the GTK
thread without performing file IO or decoding there. Errors offer a retry while
numeric editing remains available; retries use fresh request identities, stale
results are ignored, and dialog closure cancels only its own latest request.
Closing a preview no longer clears unrelated Soundboard command failures (for
example, a rejected save). The view uses the native foreground color and scales
overshoots to fit; it does not claim calibrated dB metering. Zoom and audition
controls are not yet implemented.

The new GTK case exercises wrong-request rejection, failure/retry, successful
drawing and cancellation without saving/playing, and captures the actual editor
with the waveform. Compilation, installed execution and visual inspection of
this UI change are pending. Backend revision `d21dd0a` passed Nix source run
`47448052442`, including real-decoder waveform generation, identity rechecks,
controller request handling and cancellation-before-cache-removal tests.

Waveform edges now have visible handles and a 12-pixel hit region. Dragging edits
only the local Start or End field, clamps to the source, and preserves at least
one frame. Edited fields use five decimal places so saving a one-frame selection
at 48 kHz cannot round it to zero. Numeric controls remain the keyboard alternative.
The GTK regression additionally exercises gesture signals, interior-hit rejection,
crossing both boundaries, and precision after SpinButton update. It now also
injects a bounded sequence of real X11 pointer events into the mapped editor,
checks the resulting Start position against the delivered pixel displacement,
and confirms that End and submitted commands stay unchanged. Installed runs
`47449637366` (gesture callbacks) and `47449890112` (real X11 pointer delivery)
passed all 34 GTK cases, Soundboard PCM and restart PCM. The latter waveform
capture was inspected: both edge handles and the wrapped drag instructions are
visible. The capture precedes input; the test assertions establish the subsequent
drag result and one-frame precision. Preview revision
`2d25af6` passed Nix source build `47448776246` and full Tests run `47448776193`.
The latter passed 34 GTK cases including waveform request/retry/cancellation,
installed Soundboard PCM and restart PCM at 0.00025. Its actual waveform editor
capture was inspected: source envelope, selection shading and boundaries are
visible without overlap; numeric range controls remain below in the scrolling
editor. This predates direct dragging and does not establish pointer acceptance.

The library store now retains in-session undo/redo snapshots of successfully
committed metadata and imports. History is capped at 64 snapshots and 16 MiB of
encoded metadata; managed media is retained separately. Undo/redo use the same
external-change detection, atomic publication and uncertain-write freeze as
normal edits. Failed edits and no-ops preserve redo; a successful new change
starts a new branch. Reopening the store clears history. Tests cover durable
restoration, branch behavior, retention bounds, external changes and restoring
removed/imported sounds from managed media after deleting the selected original.
Controller restoration now checks the expected current library and verifies that
the restored output is still an app channel. It cancels pending volume edits and
imports, stops playback, then commits the restoration. Failures are reported as
Soundboard command issues; stopping audio does not imply a failed save succeeded.
Snapshots expose history availability and the Soundboard has Undo/Redo buttons
with playback-stop tooltips. Controller tests cover stale requests, durable
undo/redo and history clearing on reload; GTK tests cover availability and exact
command dispatch without mutation during rendering. Nix source run `47450578168`
passed the controller stale-request/durable-restoration test and both store
history regressions. Installed GTK execution and visual acceptance of the new
controls are still pending.

Public `undo-soundboard` and `redo-soundboard` actions now use the current
snapshot as their expected-library guard, and the Soundboard JSON exposes
`can_undo`/`can_redo`. The installed audio test invokes undo during cached
playback, requires restored master gain and zero voices/progress, measures silence,
then redoes the gain edit and explicitly retriggers to measure the restored
0.001 peak signal. These new PCM assertions await Linux execution; they do not
establish physical-device behavior.

Installed run `47450783119` passed all 34 GTK cases, measured silence after undo
(both channels 0.000000), measured the explicitly restarted sound after redo
(both channels 0.001000), and completed restart PCM at 0.000250. This verifies
the public-action/controller/audio path in the isolated Linux fixture, not MK.2
hardware. The separate deferred-gain cancellation regression passed Nix source
run `47452215186`; its full installed run remains pending.

Custom sound artwork preparation has begun. The core accepts PNG/JPEG/WebP/GIF
content up to 8 MiB, rejects dimensions above 8192 or more than 16 million pixels,
and configures codec allocation limits. It applies orientation, takes the first
frame, preserves transparency and emits an RGBA PNG thumbnail fitting 512 x 512
without upscaling or retaining source metadata. Cancellation checks run between
codec operations, not inside them. Three local tests cover formats, orientation,
transparency, scaling, malformed/oversized input and cancellation. The pinned
image dependency uses only the four selected codecs; see
https://docs.rs/image/0.25.10/image/struct.ImageReader.html for the decoding API.
Managed artwork storage, controller integration, file selection and presentation
are still missing; this is not yet a user-visible image feature.

Artwork now has a runtime preparation/publication split. Preparation reads a
bounded regular file without following its final symlink and normalizes it on
the caller's worker. Publication rechecks the full expected sound and library
root, stores the canonical PNG by SHA-256 in private `soundboard-images`, then
commits the reference through the normal transaction/history path. Existing
damaged entries are rejected without overwrite. Clearing a picture retains its
managed bytes for undo/redo. Failed metadata publication can leave an unreferenced
image, as with audio imports. `collect_unused_artwork` retains references from
current metadata and every undo/redo snapshot, then removes only unreferenced,
regular files whose SHA-256 matches their 64-character filename. It runs on
successful metadata edits and undo/redo after history is updated. Cleanup errors
are best effort and do not turn an already-persisted edit into a reported
failure. Symlinks, unknown names, and corrupt content remain untouched.
A Linux regression covers stale edits, original preservation, stored dimensions,
clear/undo/redo, persistence, corrupt content, source symlinks and cancellation.
Controller jobs, loading stored images and UI integration remain outstanding.

Stored artwork loading now also has a worker plan and guarded resolution. It
checks the managed file's SHA-256 before bounded decoding, then rejects results
if the image reference changed or the sound disappeared while loading. Display
bytes are normalized again rather than trusting a valid hash as proof of valid
image content. Runtime tests extend the publication case with background loading,
cancelled preparation/resolution, clearing during a load and corrupted files.
Controller jobs and UI integration are still outstanding. The artwork CI runs
were cancelled externally before acceptance; subsequent compilation and Linux
execution must still be established.

Controller commands now import, cancel and clear sound artwork. A single owned
worker performs preparation; only the serialized controller commits its result.
Snapshots expose the active artwork command ID, failures use Soundboard command
issues, and undo, reload and shutdown cancel/join the worker before proceeding.
The controller regression covers successful preparation/publication, original
preservation, stale clear rejection, clear/undo, invalid-content failure and no
audio start. It awaits Linux execution. Repository Actions and both workflows
remain enabled, but recent pushes have no Actions check suites following the
external cancellations; this is not successful CI evidence. UI selection and
image display/loading integration are still required.

Each sound's More menu now offers Choose/Change image and Remove image. The
native file chooser filters PNG/JPEG/WebP/GIF; local file selections submit the
captured expected sound to the guarded background import. Dismissal submits no
change. Active image imports show status and a Cancel image import button, and
image mutations are disabled until completion. The GTK regression exercises
remove availability, exact expected-image dispatch and active-import cancellation
without sending commands during rendering. Native chooser interaction and Linux
GTK execution remain unverified; thumbnail display is the next integration step.

Image previews now have request-scoped controller commands and snapshot results.
Only one bounded load is retained: a new UUID request cancels/joins its predecessor,
and stale cancellation cannot clear the current result. The request names the
sound and expected image hash; both are checked before loading and again when
resolving. Preview cancellation does not clear unrelated Soundboard mutation
errors. Reload and shutdown drain the worker. The controller test verifies PNG
bytes, request/image identity and stale versus matching cancellation. Ten local
model tests pass; Linux execution and thumbnail rendering remain outstanding.

Sound rows with custom images now contain a thumbnail/retry control. The view
requests only rows intersecting the scroll viewport, scans at most 128 rows per
100 ms tick and issues one preview at a time. Its cache retains at most 64 results
and at most 64 row textures; offscreen rows release displayed textures. Completed
responses must match request, sound and image identities. Errors show a retryable
placeholder; loading times out after 30 seconds instead of waiting indefinitely
after a superseded request. Hiding or rebuilding the view cancels its request.
A new GTK case exercises wrong-request rejection, failure/retry, PNG rendering,
offscreen release and cached restoration and retains a thumbnail screenshot.
Formatting is checked locally; compilation, GTK execution, actual chooser input
and visual inspection remain pending because new Linux CI runs are absent.

A source/API review corrected thumbnail state inspection: placeholder icons now
use `Gtk.Image`'s storage type instead of calling `get_paintable`, whose documented
precondition excludes icon-name storage. The view also cancels loading and stops
new requests when the library observation is unavailable. The GTK case covers
that transition and verifies no repeated requests while unavailable. These fixes
remain unexecuted under Linux; neither static review nor formatting substitutes
for the missing build/UI run.

The thumbnail GTK fixture now uses a 512 x 256 source texture and requires the
image widget's minimum and natural sizes to remain 40 x 40. It also advances the
pending-request clock beyond 30 seconds, checks cancellation and retry feedback,
and verifies that a timeout does not automatically resubmit. This is additional
test coverage awaiting execution, not visual or runtime acceptance.
