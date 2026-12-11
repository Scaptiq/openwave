# Wave Link parity acceptance record

Updated 2026-12-08. This fork is **not yet feature-complete** relative to Wave Link.
The target remains a usable Linux equivalent with verified Wave XLR MK.2 support,
not just settings-byte compatibility. A passing software test does not establish
hardware behavior or acoustic equivalence.

## Interface and interaction target

Bring OpenWave's appearance and everyday interactions closer to Wave Link 3.
Use Wave Link 3 as the reference for visual hierarchy, navigation, mixer and
compact layouts, and common channel and mix workflows. Keep a distinct
OpenWave design and a consistent dark theme. Verify the revised workflows in
the installed Linux application.

## Current status

The Soundboard release passed all 45 isolated GTK cases and the complete
PCM/routing/recovery smoke under normal scheduling. Earlier VM dropouts were traced to
SCHED_IDLE/nice +16 inherited from SSH; the test launcher now uses normal
scheduling without changing the quantum or PCM criteria. See the final
2026-12-08 validation sections for retained evidence and scope.

The current source additionally includes self-contained Soundboard media backups,
fixed portal background shortcuts and a read-only MK.2 USB capture-tap display.
The complete Linux workspace and focused portal/MK.2 GTK regressions pass. The
new release also passes the full installed smoke, and an additional real WAV/PNG
test restores and decodes media after deleting every original and cache. Large-
archive work now runs on an owned worker, with snapshot witnesses, publication
approval and shutdown drain. Pinned Rust 1.98.1 workspace checks and all 699
regular tests pass, including the slow-worker and cancellation regressions.

System/English/German preference, embedded Fluent catalogs and live translation
of the main interface, sidebar, menu and tray are implemented. The three focused
GTK regressions pass with fatal criticals enabled; actual dark EN/DE captures
were inspected. User names, routing identity, focus and scroll position are
preserved. Some dialogs and technical views remain English; this is the initial
localization foundation, not the complete Wave Link language set. The fresh
worker/language release also passes the full installed smoke with exit 0.

Manual OBS audio backup/preview/restore now supports existing audio inputs,
with live PulseAudio device relinking and explicit confirmation. The actual
disposable OBS and GTK-to-worker-to-OBS tests pass. See the latest OBS acceptance
section for scope and retained evidence.

The current release adds opt-in OBS keyring login, idle connection monitoring
and a private automatic audio history. Workspace, private-keyring, real OBS/GTK
and complete installed release acceptance pass; evidence is recorded below.

Native VST3 editors can open an enabled plugin on its live Linux audio worker
under X11 or Xwayland. The installed X11 fixture changes measured mix audio,
preserves its PipeWire route through state save, and recalls the saved gain
after an application restart. The Soundboard media export and recovery case
also passes with native dialogs and continuous PCM during export.

Major remaining work includes additional localization, complete OBS pre-update
backup and source/scene restoration, Wave Cast cross-host validation and
interoperability, MyInstants, additional Stream Deck controls, broader native VST3
compatibility, hardware
VST reinsertion and monitor-point selection, and full physical MK.2 validation.
Software tests and an extra MicrophoneFX source do not complete those items.

The early Soundboard implementation notes immediately below are historical
milestones and have been superseded by the current-release table and acceptance
matrix farther down this document.

## Latest completed integration acceptance

Soundboard runtime media staging now accepts the seven documented extensions,
enforces a 50,000,000-byte input limit, streams through an 8 KiB buffer and
stores content under its SHA-256 in a private owned asset directory. Publication
is synced and no-clobber; existing hashes are reused only after content proof.
Source files stay unchanged, and symlink/nonregular/empty/oversize inputs are
rejected. Three Linux tests cover deduplication, tampering, invalid inputs and
symlinked existing assets; execution is pending. Extension admission is not
codec validation: staged bytes do not become library entries until a decoder
has verified them. Decoding, library storage/commit, playback output and UI are
still absent, and media bytes are not yet integrated into configuration backups.

Soundboard metadata now has a versioned, size-bounded library model covering
ordered sounds/categories, managed media/image hashes, frame length, trims,
fades, playback mode, per-sound/master gain, output-source selection and shortcut
preferences. Validation rejects duplicate IDs/exact shortcut strings, dangling
categories, path-like assets and invalid ranges. Category removal keeps sounds
uncategorised as an OpenWave data-preservation policy. Ten local playback/library
tests pass. Runtime shortcut parsing/canonicalization, asset import/storage,
backup integration and the actual library file are not implemented yet.

The soundboard core now includes one shuffle bag per category, exhausting its
members before refill and avoiding immediate repeats across cycles when multiple
choices exist. Added members join the active cycle; removed members cannot be
drawn, and UI reorder does not reset progress. Empty/single-member categories
and invalid random-selector results are covered without partially changing
state. Seven local soundboard tests pass. Runtime randomness, category storage,
import and UI remain unimplemented; this is core behavior only.

Soundboard implementation has started with a deterministic 48 kHz stereo
playback core: Play/Stop, Restart, Overlap and Loop, optional simultaneous
different sounds, trimmed frame ranges, linear fades, per-voice/master gain and
explicit stop controls. Five local tests pass, including callback-size
independence, exact trim/restart boundaries and invalid-trigger atomicity.
Normalized finite input and a 64-voice overlap limit bound summed levels; the
sum is not automatically normalized. These are OpenWave implementation choices,
not claims about Elgato's internal DSP. There is no import, persistence, runtime
audio output or user-facing soundboard yet.

The behavior baseline was rechecked against Elgato's
[Soundboard guide](https://www.elgato.com/ca/en/explorer/products/wave/how-to-make-a-free-soundboard/):
four retrigger modes, category shuffle without repeats within a cycle, foreground
and optional background shortcuts, channel routing, seven import formats and
a 50 MB per-file limit. Their implementation and hardware/installed acceptance
are tracked in the current-release table and acceptance matrix below.

Installed run 47421178702 at `0d0ae2b` failed the restore-dialog regression at
its generic GTK observation deadline. The retained preview screenshot verifies
that counts, changes, restart guidance and both Close/Restore responses fit and
are legible. The test previously emitted a response and forced closure before
waiting for mapping. It now waits for mapped dialogs and clicks their real
response buttons, allowing asynchronous close/response handling to complete.
Timeout diagnostics now include lifecycle, dialog count, status and restore
command state. This is a fixture correction awaiting Linux execution, not a
claim that the full restore interaction has passed. Artifact:
`target/evidence-restore-ui-47421178702`.

Installed run 47420370634 at `13ef416` succeeded: 28 GTK cases and 28 PCM
reports. Every PCM report checks 96,000 frames with 480-frame RMS windows.
Smart Switch preferred-output, unplug fallback, replug selection and manual-off
measurements all pass without relaxing thresholds. This is installed evidence
for the output-route continuity correction, not proof against every possible
future dropout or physical-device behavior. The retained backup-preview image
shows all counts and change descriptions legibly in one dialog. This revision
predates the Restore action, so its screenshot/GTK result does not accept that
later confirmation flow. Evidence: `target/evidence-backup-preview-47420370634`.

Nix source run 47421907080 at `72784c4` passed production-policy controller
regressions for backup before mix-definition seeding and read-only diagnostics
without routing/seeding after a required version backup fails.

Nix source run 47421552026 at `e727518` passed all three version-snapshot
regressions: one archive per version transition with earlier archives retained,
failed capture preserving the previous version marker, and refusal to replace
unsafe/corrupt markers. This predates production startup integration in
`72784c4`, whose execution remains pending. Installed run 47420370634 is still
actively executing its isolated GTK/audio step; it has not produced a terminal
result or a new downloadable preview artifact yet.

A controller fault-injection regression changes saved sources from inside
worker shutdown, after restore preflight but before commit. It verifies the
post-drain recheck rejects the restore, preserves the external change, leaves
the controller frozen and publishes neither journal nor pre-restore archive.
Linux execution is pending. This covers a separate window from an already-stale
preview or a worker that fails to stop.

Nix source run 47420913353 at `cd7ef6d` passed confirmed restore/stop with retained
backup and stale-preview/failed-drain refusal. Run 47421178740 at `0d0ae2b`
passed the synchronized unknown-discovery regression. Installed GTK/PCM evidence
for these revisions is still pending.

Production launch now runs the version-transition snapshot under the
configuration lease, after pending-restore recovery and before store loading or
seeding. Failed required snapshots load all stores read-only without creating
missing mix definitions; diagnostics remain visible and routing/persisted edits
are blocked. The existing injected-backend entry point keeps its no-transition
semantics; a version-aware entry point exercises the production policy in two
new controller regressions, checking pre-seeding archive contents and the
read-only failure path. Linux execution and installed acceptance are pending.

The runtime now has a pre-version-change snapshot operation. It captures the
first encounter with existing configuration and each version transition,
including downgrades; repeated starts at the same version create no duplicate.
It retains older archives and publishes the version marker only after the new
archive is synced. Empty configurations need only the marker. Corrupt stores
or unsafe markers fail without advancing the version or rewriting stores.
Three Linux regressions cover these cases; execution is pending. Startup
integration is still open, including how to preserve the existing read-only
diagnostic experience for corrupted configuration without allowing migrations
to proceed after an unsuccessful required backup.

Nix source run 47420370675 at `13ef416` passed exclusive-owner rejection,
lock release with a duplicated descriptor, recovery before store loading and
startup refusal for a corrupt restore journal.

An installed GTK regression now drives the restore dialog's response handler
through cancellation and explicit confirmation using the real controller and
temporary stores. It checks unchanged configuration on cancellation, target
contents after confirmation, retained pre-restore backup and one backend drain.
It does not automate the native file chooser. Linux execution is pending.

Native run 47420080398 at `b55c330` stopped before installed GTK/PCM at
`unknown_discovery_retains_snapshot_and_does_not_mutate` (mutation count 19 vs
18). The fixture set its failure flag between a successful graph read and that
read's reconciliation, then incorrectly used the flag update as its baseline.
The baseline is now captured under the backend lock at the first actual failed
snapshot; the test checks no mutations through three further failed cycles.
Production unknown-graph behavior is unchanged. This failure gives no installed
PCM evidence for or against the output-route continuity correction.

The backup preview now offers an explicit "Restore and close OpenWave" action;
Close remains the default. Confirmation submits the exact inspected archive,
not the selected filename. The controller rejects stale previews and pending
edits before shutdown, drains workers without normalizing preferences, rechecks
persisted configuration, then runs the durable restore under its lifetime lock.
Success closes OpenWave; reopening loads the restored configuration. A retained
pre-restore archive remains in the configuration folder. Drain failure writes
no restore journal; later failures leave edits frozen and provide restart
recovery guidance. New controller regressions cover successful restore/stop,
retained backup, stale preview and failed drain. Linux execution and installed
UI/visual acceptance of this end-to-end integration are still pending.

Nix source run 47420080387 at `b55c330` passed interruption recovery at every
store boundary, stale-preview/corrupt-journal refusal, completed restore with
backup retention and symlink refusal, and the fanout reordering regression.
These are simulated backend/filesystem tests, not physical-device acceptance
or proof that the installed PCM gap is gone.

Controller startup now acquires a private, no-follow configuration lock and
retains it until its worker exits. The lock is never unlinked; explicit unlock
handles descriptors inherited briefly by forked helpers. A second controller
for the same directory is rejected before store loading or backend startup.
Under that lock, startup completes any durable restore journal before loading
or seeding stores. Invalid journals fail closed without starting the backend.
Linux regressions cover restart recovery, second-owner rejection, corrupt
journal preservation and lock release with a duplicated descriptor. Execution
is pending. The user-facing restore action and consumer shutdown still need
integration; the preview remains read-only.

The mixer now preserves output branches by physical identity within the same
mix when selection indices change. Previously reducing `[primary, secondary]`
to `[secondary]` retired both indexed branches and recreated the retained
secondary route, a concrete interruption path during Smart Switch activation.
Index permutations now move route ownership without restarting the child; a
new branch gets a distinct node name if a retained branch still owns its old
index-based name. Cross-mix handovers still retire the old assignment first.
A routing regression covers selecting the second output, adding the first back
and reordering while preserving the original secondary node identity. Linux
and installed PCM acceptance of this correction are pending; six local core
Smart Switch tests pass. It is not yet proven to eliminate the recorded gap.

Nix run 47419176999 at `8327445` exposed a compile error in the new preview GTK
test: AlertDialog's heading getter returns an optional string. The assertion
now compares `as_deref()` with `Some(...)`; preview visual acceptance is pending.

Run 47417534949 at `d950c97` passed all 27 installed GTK cases, including real
pointer drag, Smart Switch controls and backup export feedback. Continuous
pointer movement resolved the drag fixture's `NoTarget` failure in this run;
no production drag change was needed. The overall run failed later at
`smart-switch-preferred.f32`: the configured secondary output is selected, but
the retained recording contains a roughly 2.2-second silent interval between
correct stereo sine segments. The recorder could not obtain a complete settled
measurement. This is not a Smart Switch audio acceptance and its cause remains
unresolved. Evidence is retained in `target/evidence-continuous-drag-47417534949`.

Nix source run 47418650838 at `dab4e92` passed both new archive reader/inspection
tests, including FIFO/symlink/oversize rejection and preservation of configuration.

A runtime restore transaction primitive now retains a synced pre-restore backup
and publishes a synced target journal before replacing or removing stores. It
rechecks the preview against current configuration and can roll forward an
unfinished journal idempotently. Tests inject interruptions after journal
publication and each of the five store operations, and cover stale previews,
corrupt journals, completed restores and symlinked destinations. These Linux
tests are pending. This primitive is deliberately not called by the controller
yet: exclusive configuration ownership, startup recovery, consumer shutdown and
the explicit restore UI action still need integration before restoration ships.

The menu now offers "Preview configuration backup..." with a native open-file
chooser. Export and preview share a chooser gate; only the matching inspection
result opens the preview. It shows current/backup counts and changes to sources,
mix definitions, routing/levels, preferences and scenes, with an explicit notice
that restore is not yet available. Closing the preview does not apply anything.
An installed GTK regression checks stale and duplicate events, matching results,
the close-only dialog and completion feedback, and retains a preview screenshot.
Build, GTK execution and visual acceptance of this new surface remain pending.

The controller now accepts `InspectBackup`, rejects inspection while debounced
control edits are pending, and emits `BackupInspected` with the originating
command ID and the retained inspection. Failure follows the normal rejected
command path without a preview event. A controller regression checks matching
IDs and exact archived/current contents, unchanged configuration, no routing or
device commands, and rejection of a corrupt archive. Linux execution is pending;
the desktop now requests and presents this event as described above.

Runtime restore inspection now reads a selected archive through a bounded,
nonblocking, no-follow regular-file reader, validates it, captures the saved
configuration and returns both decoded archives with their comparison. The
selected contents remain in memory even if the path is later replaced. Nothing
is written, no plugin is loaded, and no device is accessed. A future commit step
must recheck the current configuration and use the inspected target contents.
Linux tests cover changed routing, unchanged configuration bytes, replacement of
the selected path, corrupt current/target data, oversize archives, symlinks,
directories and FIFOs; execution is pending. The four core backup tests still
pass locally. The inspection now has a controller command; the UI is pending.

Installed run 47416800289 at `1260001` again failed the existing pointer-drag
case with `NoTarget` and zero placement commands. It predates the continuous
pointer-motion diagnostic in `d950c97`; that run remains in progress.

Restore preview now compares two validated archives without filesystem writes,
plugin loading or device access. It reports create/replace/remove/unchanged for
each owned store, plus before/after source, mix, scene and plugin counts. Missing
mix definitions use the application defaults; archive timestamps and producer
versions do not count as configuration changes. Four local backup tests pass,
including invalid-input rejection and preservation of both compared archives.
This is the core comparison API; import UI and recovery-safe restore are pending.

Nix source run 47416800320 at `1260001` passed the runtime capture tests and
`backup_export_uses_persisted_stores_and_never_overwrites_existing_files`.
Nix source run 47417113294 at `9141518` also built the export menu successfully;
its installed interactive GTK acceptance remains pending.

Run 47415664044 at `1ea6d70` confirms the drag starts, then cancels with
`NoTarget`; it emits no placement. Source bounds (0,102,306,34), target bounds
(0,140,420,34) and retained images show both rows visible. The test now uses
incremental pointer motion including movement after reaching the target and
logs GTK's drag threshold, to test incomplete gesture/Xdnd negotiation from
sparse injected movement. This is a diagnostic change, not a confirmed fix.
The same artifact's menu screenshot confirms the single-scroll-area correction:
output rows, both preference names and the Add action are readable. The overall
installed run still fails on drag, before audio acceptance.

The application menu now offers manual configuration export through a native
save dialog with a unique suggested filename. Only one chooser/export is active
at a time; cancellation submits no command, and success is reported only after
the matching controller completion. A GTK regression distinguishes unrelated
completion, export success and rejection. Build, chooser interaction and GTK
execution remain pending; the source build passed as recorded above. Restore
and automatic backups are still absent.

Manual backup export is now a controller command. It rejects pending debounced
control edits, captures the persisted stores, then publishes a new archive via
a flushed/synced temporary file without replacing an existing destination.
Configuration store paths are forbidden as backup destinations, including
currently absent stores. Controller tests cover all five files, existing-file
preservation, reserved paths and corrupt input; Linux execution passed as
recorded above. Export UI acceptance, preview UI, restore and automatic/pre-upgrade
backup remain open.

Installed run 47414810350 at `236436e` passed the connected-capture confirmation
and manual-picker GTK case before failing the already-known pointer-drag case.
Thus that dialog/picker behavior has installed GTK evidence, while the overall
run and Smart Switch drag acceptance remain failed.

Runtime backup capture now reads only the five configuration stores through an
opened directory descriptor, rejects symlink/nonregular entries, enforces an
aggregate byte limit and validates the archive. A repeated read rejects detected
external changes; callers must serialize application edits, and this is not a
transaction lock against other processes. Linux tests for missing files,
extension preservation, corrupt data and symlinks passed as recorded above.
Controller export and destination writing are implemented; restore is pending.

Configuration backup now has a versioned core archive for the five stores owned
by ConfigStore: sources, mix definitions, routing matrix, UI preferences and
scenes. It retains original JSON and explicit file absence, validates each
present store with its existing decoder, rejects incomplete/foreign file sets
and unsupported versions, and limits encoded/decoded archives to 64 MiB.
Runtime export and core preview are now implemented as recorded above;
recovery-safe restore and automatic/pre-upgrade snapshots remain pending.
Installed plugin binaries and unsaved live device/plugin state
are not captured by this archive foundation.

Smart Switch now commits only if the resulting policy or routing matrix changes.
Duplicate adds and stale drops onto a removed preference therefore do not issue
a new routing revision. The controller regression checks unchanged persisted
bytes and no backend Routing command after those actions; Linux execution of
this added assertion is pending.

Nix source run 47414810313 at `236436e` passed the connected-removal/reconnect,
shared-owner marker, unknown-graph removal and corrupt-preference refusal
regressions. Run 47414992470 at `8aeb0c9` also passed the extended removal case
that reconstructs a fresh controller from persisted files before rediscovery.
These establish controller/persistence behavior on Linux. The connected-input
dialog test is ignored in these source builds; installed GTK acceptance is
still required. The actual pointer-drag and Smart Switch PCM checks remain
separate outstanding gates.

Installed run 47413853791 at `0399b56` failed the pointer-driven Smart Switch
drag case: zero placement commands were observed, instead of one. No drag fix
is claimed. The test now retains pre-drag/failure images, mapped source/target
bounds, pointer position and drag begin/end/cancel events to distinguish missed
input from gesture or drop negotiation failure. The original assertion remains.

Installed run 47413382297 at `6c0b2cd` retained the expanded Smart Switch menu
image before failing the known collapsed-expander fixture assertion. Inspection
found clipped output and priority lists caused by nested scrolling allocations.
The menu now uses one outer scroll area, a wider body and wrapped preferred
device names; the manual-output explanation sits with its own controls. This
is the first visual correction batch; confirmation of its rendered result is
pending. Nix run 47414525538 at `7aa93fd` failed the corrupt-preference removal
case, which the subsequent persisted-marker correction in `236436e` addresses;
that correction still needs its own passing run.

Installed run 47412800819 at `3b75140` failed the Smart Switch widget test:
it traversed the expander's widget descendants while collapsed. The fixture now
expands it before checking its rows. This is a pending test correction, not a
passing installed/UI acceptance. The device-removal GTK case also now checks
explicit confirmation and that the still-connected capture remains selectable
in Add Source. Removal checks persisted offered-node markers, not merely their
volatile UI mirror, so a corrupt preference store cannot silently lose the
user's dismissal across restart.

Connected automatically discovered inputs can now be removed from the mixer.
Removal retains the persisted offered-node marker so later observations and
reconnects do not recreate the row; Add Source still offers that capture for an
explicit return. Removal is also available while graph discovery is unknown.
For previously unmarked captures the dismissal is persisted before row removal.
Controller cases cover connected removal, repeated observation, reconnect,
explicit re-add, shared capture owners and unknown discovery. The removal case
also loads the persisted source, matrix and preference files into a fresh
controller and rediscovers the capture, to distinguish durable suppression
from an in-memory marker. Linux execution
and UI acceptance of this behavior are pending.

Nix source run 47413133759 at `a4942f0` passed, including the controller case
with consecutive priority edits. GTK cases are ignored in that source build.
The installed audio harness now configures Smart Switch using accessible UI
controls, then checks preferred output, unplug fallback, replug return and
manual-off silence. Four additional PCM reports use the existing tolerances
(28 expected in a complete run). The public read-only snapshot now includes
the policy to let clients observe its actual persisted state. This new audio
sequence is implemented but has not yet passed Linux execution.

Nix source run 47412801097 at `3b75140` passed after the controller visibility
correction. This builds the first Smart Switch controls and executes the initial
controller hotplug regression; ignored GTK tests are not UI acceptance.

Installed Tests run 47410585715 at `f5c8ee7` passed. Its artifact contains 24
successful PCM reports, each checking 96,000 frames with 480-frame RMS windows,
including the concurrent fanout mix/primary/secondary captures. The inspected EQ
review screenshot shows all four bands and all three actions readable in one
dialog. This accepts the EQ review presentation and one full audio run with the
added diagnostic captures; it does not establish a cause or permanent fix for
the previously intermittent fanout gap, or physical MK.2 behavior.

A mapped GTK output-menu regression now captures Smart Switch expanded with
connected and disconnected preferences in a 960-by-640 window. It asserts that
opening the menu submits no routing commands and retains an image for visual
acceptance. Execution and inspection of that new image remain pending.

Installed Tests run 47409267458 at `ffb8e76` passed. Its retained dynamics
review screenshot was inspected: a single readable dialog is visible, without
the previously stacked reviews. This accepts the mapped-frame generation fix;
it is not evidence for the later EQ dialog or physical device operation.

Smart Switch now has a tested core policy and validated matrix persistence:
ordered explicit device names, retained disconnected preferences, transfer of
only the selected output between mixes, manual override, and distinction
between unknown graph state and a successful empty observation. Legacy matrices
default to disabled. The controller now accepts a validated policy and
reconciles successful graph observations only at the current routing revision.
Manual selection and scene output recall disable the policy for its listening
mix; deleting that mix disables it and selects a remaining mix. Unknown or stale
observations preserve routing. Four local Smart Switch tests and four existing
output tests pass. A controller regression covers hotplug, stale/unknown graph
events, recall and removal, but still requires Linux execution. Each mix's
output menu now includes an expandable Smart Switch section: add connected
outputs, retain disconnected preferences, move priority up/down, remove entries,
and explicitly enable listening to that mix. Removing the last preference
disables the policy. A GTK regression covers explicit enablement, reorder,
removal and silent rendering. These controls still require installed Linux
execution and visual acceptance. Preferred-device labels now support dragging
before/after another row, retaining arrow buttons for keyboard use. The drop
sends a relative placement action to the controller, preserving intervening
edits; removed sources/targets are not resurrected by a stale drag. Six local
policy tests pass. An isolated GTK regression now drives X11 pointer motion,
press, drag and release through xdotool using mapped widget bounds, and requires
exactly one relative placement command. Its execution remains pending, so actual
pointer-driven drag acceptance is not yet established.
Controls now submit individual priority actions rather than whole policies from
UI snapshots. The controller applies each action to its latest persisted state,
so rapid adds/reorders cannot replace earlier unacknowledged edits. Five local
core policy tests pass; GTK and controller cases now include consecutive adds
without an intervening UI acknowledgment. Their Linux results remain pending.
The behavior baseline is
[Elgato's Wave Link 3.5 description](https://www.elgato.com/us/en/explorer/products/wave/whats-new-in-wave-link-3-5/).

Nix source run 47409882452 at `f2ff701` passed exact-EQ validation/admission
and all three EQ device transaction/queue regressions: preserved settings and
verified readback, mixed-batch rejection, and stale/unknown/invalid-input refusal.
The later EQ controller/dialog revision remains under test.

A renewed read-only Windows check on 2026-12-04 found the attached MK.2 vendor
interface present with Status OK and Wave Link's service running. The probe
again failed at CreateFile with Win32 5, before opening WinUSB or submitting any
control transfer. This supplies no new hardware-state or acoustic evidence and
does not identify whether the service or access permissions caused the denial.

Installed run 47407985882 at `0cf7285` passed all 22 GTK cases, including
pending dynamics projection, then failed primary-output fanout PCM. The first
reported 10 ms RMS window measured 0.00013693 instead of 0.00017678 (tolerance
0.00001). Retained PCM has deficient windows at 2.33, 2.34 and 2.35 seconds; the
failure graph shows the source, mix, publication and both output-loop nodes
running. Profiler ERR counts on the personal mix/capture do not locate the
cause. No audio fix is claimed. The harness now records the shared personal mix
and both fanout outputs concurrently, retaining all three on failure; this adds
diagnostic load without changing tolerances. The old dynamics screenshot is
readable but still has stacked dialogs, preceding the later generation fix.

EQ calibration is now connected to controller review and explicit acceptance.
The device-effects review offers EQ review (or the main review does when no
dynamics candidate is available). EQ review lists all four bands, says that it
replaces the existing device EQ and disables the separate low cut, keeps current
settings as the default, and leaves gain/dynamics/host effects unchanged. Changed
input, EQ or low-cut observations expire the proposal. Controller regression
covers premature acceptance, success, readback failure, stale low cut and no
completion before device result. The GTK case checks the actions and captures
`mk2-calibration-eq.png`. These integration tests await Linux/visual acceptance.

Nix source run 47409267475 at `ffb8e76` passed, accepting compilation of the
`Cell`-based dialog frame check and the gain/dynamics controller barrier tests.
It does not execute ignored GTK cases or prove the dialog-stack fix visually.

EQ calibration now has a dedicated device-queue setting carrying the reviewed
input/EQ/low-cut reference and exact proposed values. Ordinary config patching
refuses that setting; mixed batches fail before USB access and the device mirror
is updated only after verified completion. Acceptance cancels earlier debounced
EQ edits on the same unit, and the sidebar projects pending EQ/low-cut values.
Twenty local protocol tests pass, including invalid references, non-exact values
and bypass of ordinary patching. The backend queue regression also exercises
ignored writes and success, but awaits Linux. User-facing EQ proposal review and
physical/acoustic validation remain outstanding.

The device owner now has a guarded EQ-calibration transaction. It compares the
measured input and reviewed EQ/low-cut state against fresh USB settings, refuses
unsupported firmware or non-exact candidate values, writes the four EQ bands,
EQ-enable and low-cut together, and verifies the entire settings block. Other
controls and reserved bits are preserved; unchanged values skip the write and
uncertain writes are not retried. Sixteen calibration and seven EQ tests pass
locally, including rejection of silent rounding/clamping. USB fault tests cover
stale input/EQ/low-cut, unknown layouts, short reads, write/ack/readback failures,
no-op writes and unrelated settings. Linux acceptance and command/UI integration
of this EQ transaction are pending; no physical write has been performed.

Nix source run 47408574600 at `ce14c53` caught a Rust callback error in the
dialog-generation correction: GTK requires an `Fn` callback, so its frame counter
cannot be mutated directly. The counter now uses `Cell`, preserving the same
three-frame generation check. Linux and screenshot acceptance remain pending.

The core now derives an explicit complete MK.2 EQ replacement proposal from
validated raw level/tone measurements: an 80/120 Hz high-pass using OpenWave's
existing deep-voice/room-rumble heuristic, two disabled neutral bell bands and a
4 kHz high shelf bounded to +/-4 dB. It proposes disabling the separate low-cut
switch to avoid stacking it with that high-pass. Positive shelf gain is further
limited by observed peak reserve and rounded down to quarter dB; peaks above
-6 dBFS require gain adjustment and new measurements first. This limits nominal
boost, not filtered waveform transients or the unmeasured physical response.
The candidate is normalized through the actual wire codec, including Q. Sixteen
local calibration tests pass, covering deep-voice protection, malformed inputs,
nominal boost limits and exact wire roundtrip/reserved-bit preservation. The EQ
candidate is not yet presented or applied; guarded application, review and
physical/acoustic validation remain outstanding.

Nix source run 47407985864 at `0cf7285` passed the integrated dynamics
controller review/acceptance/change-expiration test and all three device
application/queue fault tests. The sidebar intent GTK case is compiled but
ignored in this runner; installed GTK/audio and the later dialog-opening fix
still await acceptance. Gain and dynamics controller tests now also submit a
subsequent rejected command as an event-stream barrier before injecting the
device result, asserting no premature completion. This added check awaits Linux.

Installed run 47405970413 at `3bc08a7` passed 21 GTK tests and all 23 strict
PCM reports (96,000 checked frames each, 480-frame RMS windows). The gain-review
screenshot has readable current/proposed gain and separate actions, but also
reveals the preceding dialog still visible underneath. Thus it is not complete
visual acceptance. Libadwaita 1.5's [dialog implementation](https://raw.githubusercontent.com/GNOME/libadwaita/1.5.0/src/adw-dialog.c)
opens the sheet on its second mapped frame; closing before that can be followed
by the delayed opening. Calibration dialogs now recheck their generation after
those frames and force-close if superseded. The GTK case asserts exactly one
open dialog after rapid gain and dynamics review transitions. This correction
awaits Linux/visual verification. No PCM tolerances were changed.

Both workflows at `2bf579f` failed compilation because the sidebar's exhaustive
pending-intent match omitted `CalibrationDynamics`. The sidebar now projects
that proposal onto the expander/compressor switches and all dynamics sliders,
then returns to observed values when the intent clears. A private GTK regression
checks both transitions and that rendering emits no commands. Linux acceptance
of this correction is pending; the later dialog revision contains the same
missing-match defect until this correction is included.

The calibration UI now offers a separate device-dynamics review when measured
speech and observed MK.2 controls support a candidate. That review lists all ten
parameters, explains that expander/compressor are enabled without changing gain
or host effects, and defaults to keeping current settings. The controller
requires this review before acceptance, expires the proposal on observed
input/dynamics changes, sends the guarded queue operation and waits for device
completion. Controller tests cover premature acceptance, success, readback
failure and changed enable flags; the private GTK case also checks the review
buttons/text and captures `mk2-calibration-dynamics.png`. These new integration
checks await Linux. No physical DSP/acoustic acceptance is claimed.

Nix source run 47406715676 at `7659b7f` passed both direct dynamics application
regressions: stale/incomplete proposals are refused and fresh unrelated settings
survive verified writes, including the failed/short/ignored-write paths.
This precedes the queue and UI integration revisions.

Nix source run 47405970469 at `3bc08a7` passed, including explicit gain
acceptance and success/error completion in the controller. The GTK gain-review
case is ignored in that runner; installed run 47405970413 is still pending.

Calibration dynamics now has a dedicated device-queue setting carrying exact
hardware parameters and the reviewed input/dynamics reference. Ordinary config
patching refuses it; the owner rejects mixed batches before USB access and
updates its mirror only after verified completion. Acceptance cancels earlier
debounced dynamics edits on that unit. Nineteen local protocol and fourteen
calibration tests pass. New owner queue/fault tests await Linux; user-facing
proposal presentation and explicit acceptance still need integration.

The device owner now has a guarded onboard-dynamics application primitive.
It requires all ten exactly representable parameters, supported MK.2 firmware,
and unchanged measured input plus reviewed dynamics/enable flags. It enables
expander and compressor in one settings-block write, preserving fresh unrelated
controls, and requires complete readback equality. No-op application skips the
write; uncertain acknowledgements/readback are not retried or rolled back.
Fault tests cover stale input/dynamics, invalid candidates, unsupported firmware,
short reads, failed/short/ignored writes and preservation of other settings.
Linux acceptance is pending. This primitive is not yet connected to the command
queue or confirmation UI and has not been exercised on physical hardware.

The core now derives an onboard MK.2 dynamics candidate from raw measurements
at unchanged input gain. Expander threshold is noise +8 dB, capped six dB below
quiet speech and rounded downward; measurements outside the hardware's lower
threshold range are refused. Compressor threshold is loud speech -6 dB, rounded
downward. Ratios/timing/range are explicit OpenWave speech presets (expander
2:1, 5/150 ms, 20 dB range; compressor 3:1, 10/150 ms, zero makeup), not inferred
vendor settings. Fourteen local calibration tests pass, including hardware wire
roundtrip, reserved-field preservation and refusal of unsafe measurements. This
candidate is not yet exposed or applied; guarded application, confirmation,
onboard EQ/tone proposals and physical acoustic validation remain outstanding.

Installed run 47403027931 at `4f36d18` passed 20 GTK cases and all 23
strict PCM reports, each checking 96,000 frames with 480-frame RMS windows.
The simultaneous EQ-bypass intake, mix and output recordings passed. This
accepts the fixture synchronization change and expanded diagnostics; the earlier
intermittent dropout did not recur in this run and its cause remains unresolved.

Nix source run 47404400683 at `9c56784` passed guarded calibration-gain
admission, mixed-batch rejection, stale/locked/unsupported-input refusal and
verified readback tests. This is software validation, not a physical gain test.

Both Linux workflows at `7153954` failed compilation because gain-proposal
rendering was placed in the setup method instead of the calibration method.
Commit `3bc08a7` moves it to the correct scope and fixes the displayed gain
transition character. Formatting and diff checks pass locally; replacement
runs 47405970413 (Tests) and 47405970469 (Nix source) are pending.

The calibration dialog now presents the MK.2 gain candidate and has a separate
`Apply microphone gain` action alongside software effects when both are valid.
Clear quiet speech can review gain alone. Keeping current settings remains the
default. Gain acceptance submits the captured reference through the verified
USB queue, discards old measurements, leaves source effects unchanged and waits
for device completion. Controller success/error cases and a private GTK review
case with screenshot are added; their Linux acceptance is pending. This does
not yet configure onboard DSP or prove physical calibration behavior.

Nix source run 47402646509 at `e47d8bb` passed both the retained-description
lease-release regression and the previously failing original-user lease retry.
The later full installed run at `4f36d18` also passed. Auto Gain level analysis now
permits clear quiet speech to request more hardware gain while retaining
signal-to-noise, clipping and measurement-validity checks. Host-effect analysis
still refuses unusably quiet input. Twelve local calibration tests pass; UI and
physical application of the gain candidate remain unverified.

The core now computes a one-time MK.2 gain candidate. OpenWave's documented
policy targets -12 dBFS loud speech, caps the highest observed transient at
-6 dBFS and projected median noise at -25 dBFS, rounds gain downward to integer
dB, and respects 0..80 dB. It refuses clipped/invalid/noisy measurements and
signals when the hardware range prevents reaching the target. Eleven local
calibration tests pass, including transient reserve and hardware limits. This
candidate is not yet presented or applied by the controller/UI; existing
calibration acceptance still changes host effects only.

[Elgato's Auto Gain explanation](https://www.elgato.com/ww/en/explorer/products/wave/automatic-gain-vs-manual-gain/)
(updated 2026-10-30, checked 2026-12-04) describes a one-time voice-sample setup
that then keeps gain fixed and mentions -12..-6 dBFS as a common speech peak
range. It does not disclose its calculation; OpenWave's policy is an independent
implementation, not a claim of identical vendor coefficients or acoustic results.

Run 47402052075 at `596c78f` failed the trim-routing regression: its baseline
counted 5 level operations while the later assertion saw 9. The retune fixture
previously returned as soon as route state matched, before the initializing
reconciliation completed. It now waits for the current revision's final
observation before recording mutation counters; trim assertions are unchanged.
The resulting poisoned-mutex destructor panic was secondary to that assertion.
The synchronization correction passed installed run 47403027931.

The EQ-bypass smoke stage now retains simultaneous source-intake and mix PCM
alongside published-output PCM, just as the baseline stage already does. Every
probe retains the same strict signal checks and is joined even if another probe
fails. These extra probes provide localization evidence and add load; they do
not themselves fix or explain the previously observed audio interruption.

Run 47401779729 at `84c5cae` failed the original-user installation-lease retry
at privilege/tests.rs:75 with Busy immediately after dropping the previous
lease. A concurrently forked process can retain the same open-file description
until exec despite CLOEXEC. Lease drop now explicitly unlocks; a deterministic
duplicated-description regression checks release and preservation of the next
owner's lock. This mechanism explains a possible race, not a traced proof of
which child retained the descriptor in the failed run. Nix source run
47401779664 at that revision passed; it does not erase the native failure.

Installed run 47400960099 at `903bdb0` passed 20 GTK cases but failed strict PCM
continuity on app-EQ bypass: the 10 ms window near 3.34 seconds has RMS
0.0009606 instead of 0.0014142. Retained PCM also has deficient windows near
4.07 and 4.08 seconds. Multiple nodes have nonzero profiler ERR counts,
including the fixture source, virtual source, capture and recorder; these
counts do not establish which node caused the gap. No audio tolerance has been
relaxed and no audio fix is claimed for this failure.

Full installed run 47399985514 at `afeefea` passed 20 GTK cases and 21 PCM
reports, all checking 96,000 frames with 480-frame RMS windows. This accepts the
capture-tap probe and transaction revision, not later queue/worker changes.
Nix source run 47401417848 at `2e17475` passed controller expiration on observed
input changes and direct USB checks around capture, including tap restoration
after rejected measurements. Later session-reference propagation (`84c5cae`)
and refusal of host-only fallback for identified unbound MK.2 inputs (`596c78f`)
remain under test. Physical hardware validation is still outstanding.

Nix source run 47400506010 at `5396fc6` passed the device-owner capture queue
regression, including serialization, cancellation and waiting for cleanup.
Calibration-worker integration at `903bdb0` passed Nix source run
47400960068, including exact-unit binding/replacement and preservation of
restoration errors after cancellation. Full installed acceptance is pending. The next change
adds session invalidation on observed gain/mute/phantom changes and direct USB
input-state comparisons around capture. The session reference now travels with
every queued measurement and must match the fresh USB state before recording;
this closes the stale-controller-observation gap between phases. These checks do not prove that no
physical control changed and returned between observations; hardware-backed
validation and complete Auto Gain proposal/application remain outstanding.

Commit `52389b5` adds `openwave-probe capture-tap`, a read-only MK.2 diagnostic
for the USB capture point before/after hardware DSP. Its core decoder passed
locally for every selector-byte value and rejects incomplete or oversized
blocks. The probe regression covers all four selections, unsupported firmware
and models, incomplete reads, no serial output and no writes. Linux run
47399218553 and Nix source run 47399218821 found a fall-through into the
status read after capture-tap output. An explicit flush/return fixes this;
the corrected probe and three transaction fault regressions passed in Nix
source run 47399985840 at `afeefea`. The following queue and calibration-worker
integration is not covered by that acceptance. It binds the session to an exact
MK.2 incarnation and runs each capture with temporary raw tap selection and
restoration through the device owner. Full Auto Gain remains incomplete: gain
consistency, onboard DSP proposals and physical capture validation are outstanding.

Run 47394237804 at `49d1eec` failed during explicit VST3 bypass after its
19 GTK cases passed. The retained PCM has the previous 0.0005 peak, then
silence, with dry 0.002 audio first appearing at 3.4667 seconds; adding the
required 100 ms settling interval exceeds the existing three-second deadline.
The profiler's only nonzero ERR counter was 1 on `openwave_capture_record`,
not evidence assigning this interruption to that node. The routing code now
preserves live mix-send processes while a terminated plugin disappears from
the graph snapshot, matching the existing built-in-DSP bypass behavior.
A two-mix regression checks unchanged send identities and gains. It passed
in Nix source run 47397085954 at `a6a11d0`, together with the existing built-in
bypass and fail-closed plugin-chain regressions. The full installed run
47397085923 passed at `a6a11d0`: 20 GTK cases and 21 PCM reports, each checking
96,000 frames with 480-frame RMS windows. The bypass report reaches the dry
0.002 peak on both channels within the existing deadline. No timing or signal
tolerance was relaxed. This proves this run passed, not that every transition
is seamless on every physical audio system.

MK.2 status polling and sidebar rendering passed the full installed workflow
[47388548376](https://github.com/Scaptiq/openwave/actions/runs/47388548376)
at `22345d7`: 18 GTK cases and 21 strict PCM reports, each checking 96,000
frames with 480-frame RMS windows. The separate Nix source run 47388548183
also passed. The final screenshot was inspected: all four status values are
readable without overlap; connection text and sample rate stay on one line.
Physical readback and acoustic validation remain outstanding.

Read-only hardware meter diagnostics were added at `e3c9e6a`. The core codec
and production transport/probe regressions passed in Nix source run
[47390092273](https://github.com/Scaptiq/openwave/actions/runs/47390092273).
The full Ubuntu installed run 47390092675 also passed: 18 GTK cases and
21 PCM reports with 96,000 checked frames and 480-frame RMS windows each.
Subsequent commits add serialized meter polling and a sidebar Hardware levels
section; their acceptance remains pending. Build checks found a duplicate
legacy method name and incorrect GTK test subtitle types; both were corrected
by `b8d5883`. Nix source run 47392325938 passed the actual meter transport,
read-only probe and independent-error/recovery tests at that revision. The GTK
case is compiled but ignored in Nix. The full Ubuntu installed run
[47392325948](https://github.com/Scaptiq/openwave/actions/runs/47392325948)
at `b8d5883` passed 19 GTK cases and 21 strict PCM reports. The meter screenshot
was inspected at sidebar width: all six stereo points and both dynamics rows
are readable without overlap. This is synthetic software acceptance, not
physical calibration evidence.

[Run 47377222283](https://github.com/Scaptiq/openwave/actions/runs/47377222283)
at `99921fe` completed successfully on Linux. It covers the installed app,
16 isolated GTK tests, strict stereo PCM continuity for app EQ and VST3/bypass,
master gain, actual keyboard-driven output selection, two simultaneous outputs,
output removal/reconnect, mute restoration, scenes, repaired links and restart.
The routing regression also checks that changing only an effect's display name
preserves its live worker and both mix routes. This supersedes older pending
acceptance statements for those cases at that commit, not for later edits.
The subsequent inline name editor passed the full workflow in
[run 47377480793](https://github.com/Scaptiq/openwave/actions/runs/47377480793)
at `415b371`. Its GTK regression verifies draft-only renaming, invalid-name
rejection and preservation through reorder/removal before Apply. The captured
editor screenshot was inspected: both name fields and row controls are visible
without overlap. A subsequent change adds per-plugin copying and pasting
between input editors using an application-session clipboard. Copies preserve
the name, bypass state, parameters and stored plugin state, receive fresh
instance IDs, and remain drafts until Apply. The new GTK regression covers an
already-open destination, copy snapshot independence, no live changes before
Apply, and the 32-plugin limit. This passed in
[run 47383338900](https://github.com/Scaptiq/openwave/actions/runs/47383338900)
at `415e7c1`, with 17 GTK cases and 21 strict PCM reports. The updated editor
screenshot was inspected: both row copy buttons, the paste action, name fields
and existing controls are visible without overlap. Live capture of opaque
plugin state remains a separate gap; copying preserves the configured state.

[Run 47379812553](https://github.com/Scaptiq/openwave/actions/runs/47379812553)
at `b1e118e` also completed successfully: 16 GTK cases and 21 PCM reports,
each checking 96,000 frames with 480-frame RMS windows. Its `audio-stats.log`
was nevertheless empty. The private server did not load the profiler module;
[PipeWire 1.0.5's pw-top](https://github.com/PipeWire/pipewire/blob/1.0.5/src/tools/pw-top.c)
exits when no Profiler interface exists. The smoke configuration now loads
`libpipewire-module-profiler`, requires a live logger with an actual mix-node
row, and restarts the logger into a separate file after the intentional server
restart. That correction passed in
[run 47382315404](https://github.com/Scaptiq/openwave/actions/runs/47382315404)
at `47be5fc`: all 21 strict PCM reports passed, and both profiler logs contain
running-node samples (6,358 before restart, 885 after restart). Maximum observed
nonzero ERR counters were 2 for `openwave_meter_mix:personal`, 1 for
`openwave_loop_output_personal_cap`, and 1 for the restarted
`openwave_capture_personal_cap`. These counters are not proof of an audible
failure; this run's measured PCM passed. Correlation with a failing recording
remains necessary before assigning the earlier intermittent dropout a cause.

This is not a reliability or hardware-completion claim. Run 47376854537 at
`ec44f32` failed app-EQ PCM with a brief dropout followed by a transient peak;
its diagnostic logger could not find `stdbuf` in the private PATH. Commit
`f1401bc` exposes that required executable and retains line-buffered `pw-top`
logging across the entire smoke session for subsequent investigation. Hardware
MK.2 acceptance and the wider feature gaps below remain open. The `nix-binary`
job tests an upstream prebuilt package, not the fork's implementation. A new
`Nix source package` workflow builds the current checkout through the locked
flake and runs the installed-package check, including the private plugin
executables and installation receipt.
The first completed source run, 47383338876, compiled the fork but failed the
private process-ownership fixture during Bubblewrap loopback setup
(`RTM_NEWADDR: Operation not permitted`). Unlike the native Ubuntu workflow,
it had no AppArmor user-namespace exception for its Bubblewrap executable.
The source workflow now resolves Bubblewrap from the same locked nixpkgs and
permits that exact immutable executable, then checks namespace creation before
building. The corrected source build and installed-package check passed in
[run 47384808998](https://github.com/Scaptiq/openwave/actions/runs/47384808998)
at `1e19adc`. The formerly failing process-ownership fixture passed without
being skipped. The new MK.2 status probe regression also passed, verifying
firmware/model gating, exact read lengths, no writes and omitted serial output.
This establishes the Nix source build and informational/receipt checks, not a
Nix-installed live audio/GTK session or physical MK.2 status behavior.

MK.2 lighting now has a lossless LED codec, firmware-gated verified writes,
serialized controller edits and sidebar brightness/color controls. Nix source
run 47395072242 at `29af07e` passed the controller/transport regressions,
including independent debounce targets and recovery without audio changes.
The UI at `a8fd98b` passed installed run 47395678428 (20 GTK cases, 21 strict
PCM reports) and Nix source run 47395678608. Its screenshot shows both sliders
and all three color buttons without overlap; rendering and stale color-result
admission are tested. This passing run predates the separate VST3 bypass fix.
Physical LED color, brightness and persistence validation remains open.

## Reference and scope

Elgato's [Wave Link 3 overview](https://www.elgato.com/us/en/explorer/products/wave/wave-link-30-redefining-creator-audio-control/)
describes grouped app inputs, four Wave devices plus eight other input channels,
five independently routed mixes, simultaneous hardware outputs per mix, and
per-input effects for both hardware and software sources. Its
[Wave XLR MK.2 overview](https://www.elgato.com/us/en/explorer/products/wave/wave-xlr-mk2-give-your-mic-superpowers/)
adds onboard DSP, Clipguard 2.0, VST Insert, Auto Gain, mode-specific LED colors
and Stream Deck controls. These pages are the baseline, not evidence that newer
Wave Link releases have no additional features. Release-note reconciliation is
still required before a completion claim. The 2026-12-04 audit also reviewed
the official Windows 3.3, 3.4 and 3.5 release notes. The following additions
are explicitly outstanding; this is not yet a complete cross-platform audit.

### Current-release additions

[Wave Link 3.5 (2026-11-11)](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)
adds capabilities beyond the initial baseline:

| Requirement | Remaining acceptance |
|---|---|
| Soundboard | Installed Linux acceptance covers import, trim/fades, playback modes, categories/order, shuffle, progress, foreground shortcuts, waveform/drag, thumbnails and undo/redo. Schema-2 media/artwork backup now also passes actual installed native-dialog export, cancelled preview, confirmed restore, restart and cold playback after original/cache removal. Background shortcuts use the XDG GlobalShortcuts portal; private-bus tests pass, while actual desktop/backend acceptance remains required. Stream Deck and MyInstants remain incomplete. See `SOUNDBOARD.md` for scoped evidence. |
| Smart Switch | User-ordered output preference with automatic disconnect/reconnect selection. Explicit output lists alone do not satisfy this. |
| Audio Flow | Four stages trace capture devices, app streams, Soundboard and Wave Cast inputs through channels and mixes to monitor outputs and verified recording publications. The Potential issues list jumps to affected cards. Recording cards identify directly connected apps. Broader physical-device topology validation remains open. |
| Wave Cast | Two OpenWave peers exchange share codes, assign send and receive mixes, and control the session from the GTK dialog. QUIC carries up to five stereo mixes in both directions. The private two-server PCM test checks all 20 receive channels at once. The remote mixer supports session-scoped permission, level and mute edits, and adding app channels and mixes. Live connection details show network round-trip time, recent transport loss and audio buffer activity. Cross-host validation and official protocol interoperability remain open. |
| Backup/restore | Full manual export, automatic history, preview and restore cover the OpenWave configuration and Soundboard media. Recovery preserves malformed settings byte-for-byte before restoring a valid archive. Native source installs save a backup before replacing application files. External package managers can use a separate login-user command, and first launch saves the existing state before version migrations. |
| OBS integration | Audio backup, preview and verified restoration through OBS WebSocket cover existing audio sources and PulseAudio device relinking. Opt-in keyring startup and private automatic history are implemented. Source recreation, pre-update hooks and wider scene/filter audio restoration remain open. See the latest acceptance section for validation scope. |
| Monitor selection and layout | Explicit listening-mix/output controls, three main-window layouts and simultaneous detached vertical and horizontal compact mixers are implemented. Detached windows restore their saved open state and size on normal launch. Desktop window placement and broader device acceptance remain open. |
| Routing isolation and output defaults | The controller refuses an implicit default-output fallback when a mix has no eligible output (`no_output_still_publishes_and_missing_explicit_output_never_falls_back`). Current installed acceptance must prove a mix with no outputs stays silent, a fresh setup routes the default output only through Personal Mix, and MK.2 stereo mixes do not become one-sided or leak across mixes after driver update/reconnect. Wave Link 3.5 documents these as fixed Windows/macOS regressions. |
| Localization | System/selected language handling across the advertised 14 languages. Missing. |

[3.3](https://help.elgato.com/hc/en-us/articles/50957117157265-Elgato-Wave-Link-3-3-Windows-Release-Notes)
adds VOXARA-specific voice processing and lighting;
[3.4](https://help.elgato.com/hc/en-us/articles/51888062551441-Elgato-Wave-Link-3-4-Windows-Release-Notes)
adds Wave Go support. These broaden the hardware baseline; generic USB audio
enumeration must not be presented as complete device-control parity. MK.2
remains the first hardware validation priority.

[Windows 3.1](https://help.elgato.com/hc/en-us/articles/45962094845329-Elgato-Wave-Link-3-1-Windows-Release-Notes)
also requires effect renaming/copy/paste across channels, unused-device
deactivation, Inline Boost Compatibility, categorized app selection and visible
scan progress/failure reporting. Reordering and isolated inspection exist;
categorized app selection now groups running application streams by category
(`openwave_core::routing::categorize_app` and `dialogs.rs`, with local core tests
passing and Linux GTK acceptance pending); the remaining operations still need
acceptance. Managed static analysis now ties Wave
Link's `IsXLR1DetectionOff` parameter to its MK.2 settings map and generic
audio-engine boolean API; the MK.2 USB field and firmware scope remain unknown.
The inline-booster setting needs that protocol evidence and physical acceptance,
not an alias for phantom power. See the [MK.2 investigation](MK2-INLINE-BOOST-INVESTIGATION.md).
Double-monitoring warnings now have core analysis in `openwave_core::audio_flow`, a banner in Audio Flow, and header warning output when hardware direct monitoring coincides with active software monitoring on the same Wave unit (covered by local core tests; Linux GTK/hardware acceptance pending). Sleep/wake recovery and preserving external applications' device references across upgrades still need explicit tests.

[Windows 3.2](https://help.elgato.com/hc/en-us/articles/47156413046289-Elgato-Wave-Link-3-2-Windows-Release-Notes)
adds removing a connected Wave channel without unplugging hardware, firmware
availability notification and device-communication errors. Verify removal
without losing independent hardware controls or recreating the channel on
refresh. A firmware notification must not silently perform a firmware update.

[macOS 3.5](https://help.elgato.com/hc/en-us/articles/52925055811601-Elgato-Wave-Link-3-5-macOS-Release-Notes)
confirms MK.2 Inline Boost Compatibility and highlights acceptance cases for
stereo mix isolation, output sample-rate changes, mono gain and Sound Check
output switching. Sound Check recording/playback and ducking remain distinct
requirements; input calibration and a compressor do not substitute for them.
Soundboard import also needs undo/redo. Earlier macOS releases and Windows
3.1/3.2 patch releases remain to be reconciled before the final scope audit.

## Acceptance matrix

| Requirement | Current evidence and gap | Evidence required to finish |
|---|---|---|
| Native Linux install and session lifecycle | CI builds/installs the fork and exercises isolated PipeWire/GTK sessions. Nix binary verification uses a prebuilt upstream package and does not prove fork features. | Current commit passes native build, install, startup, shutdown and real PCM smoke tests; fork-native Nix packaging verified separately. |
| Multi-device and grouped application inputs | Identity-scoped device queues and app matching exist. | Four Wave units plus eight other channels, same-model duplicates and app grouping tested together; hotplug preserves other routes. |
| Independent mixes and routing matrix | Dynamic mixes, source trims, send gain/mute and capture publication exist. | Five concurrent mixes with distinct PCM signals/levels, persisted routing, device removal/reconnect and capture consumers verified. |
| Multiple playback devices for one mix | Output lists, scenes, independent routes and checkbox selection implemented. Explicit assignments transfer outputs between mixes; routing claims each physical identity once and retires old assignments first. | Pass current Linux/GTK tests and new PCM checks on both outputs, unplug and replug; validate with physical outputs. |
| Effects on every input | Built-in PipeWire DSP now accepts capture and app sources. Apps are processed from their owned stereo intake bus before mix sends; scenes include both source kinds. | Run current routing/controller/GTK checks and installed PCM test proving a 6 dB app EQ cut and bypass restoration; validate grouped app streams, stereo separation and failure recovery. |
| Channel effects panel | The FX popover follows Wave Link's channel effects list (`AudioEffectListViewModel`): one card per effect (Low Cut, Noise Gate, Compressor, Equalizer, Clipguard) with its own bypass switch and expandable settings, the channel's VST3 entries with bypass and plugin-window buttons, then *Add effect*. Bypassing keeps an effect's settings (`fx.eq` bypasses the EQ without clearing gains). Channel Boost is not shown: Wave Link only offers it for the XLR Pro USB Aux input. | Elgato's own Voice Focus, Wave Compressor/EQ/Expander and Sample Recorder are VST3 plugins that are not available on Linux. Rename/copy of individual entries stays in the chain editor. |
| Third-party effects | Native VST3 scanner, ordered live worker, mixer/scene integration and draft chain/parameter dialogs implemented. Enabled effects can open X11/Xwayland editors on their running instance. Closing the window captures plugin state for recall. | Verify other third-party plugins, Wayland-only native windows, and plugins that change their audio format or latency. |
| MK.2 base controls | VID/PID and vendor interface supported. Settings-block transport and four DSP switch bits were read back/restored on firmware 1.0.15 under Windows. The sidebar identifies the physical dial as device-controlled; its selected mode is not reported. The headphone-mode switch uses Wave Link's High Power Mode label and shows the `hiz_enabled` bit directly, as Wave Link 3.5 does. A headphone output mute switch uses byte 1 bit 0. | Linux reads/writes, gain/mute/phantom/headphones/crossfade, physical controls and reconnect verified on the actual device. Confirm headphone-mode readback/acoustics and determine whether dial-mode state can be read from a documented interface. |
| MK.2 onboard DSP and Clipguard | Low cut, expander, Voice Tune strength, compressor parameters, four-band EQ and Clipguard controls implemented with firmware/layout guards. | Current Linux/GTK tests pass; controlled hardware readback and acoustic comparisons for each effect, bypass, band type and parameter range. |
| Auto Gain | Host PCM calibration can propose gain and source DSP with explicit acceptance. | Verify MK.2 raw measurement tap, gain mapping and the resulting hardware DSP proposal against the intended Auto Gain workflow. Current software proposal is not full Wave FX initialization. |
| VST Insert | Hardware-input VST3 chains publish an additional PipeWire recording source called `OpenWave MicrophoneFX`. Its identity and client links persist across VST bypass and reactivation. Applications select this source to record the host-processed signal. | Measure latency on physical hardware and verify the MK.2 hardware return path and raw, post-DSP and post-VST monitor points. Elgato's [VST Insert description](https://www.elgato.com/ca/en/explorer/products/wave/what-is-vst-insert/) describes the return to the physical signal path. |
| Hardware meters, status and LEDs | PCM meters exist. MK.2 status diagnostics, serialized polling and sidebar indicators passed Linux/GTK acceptance at 22345d7. Hardware meter diagnostics passed the Nix source transport/probe regressions; the read-only hardware/dynamics display passed installed GTK acceptance at b8d5883. LED codec/transport/controller tests passed; the lighting UI passed installed GTK and screenshot acceptance at a8fd98b. Physical LED behavior and dial-mode feedback remain open. | Firmware-scoped decoding and controls, physical mode/color/level checks and loss-of-device behavior. |
| Remote / Stream Deck controls | The Linux StreamController add-on binds source level and mute, scene recall and Soundboard playback to stable IDs. Private Gio session-bus tests cover action delivery, state readback and offline input. | FakeDeck and physical deck acceptance, per-mix controls, effects, monitor modes, headphone level and official plugin compatibility. |
| Scenes | Source DSP, mixes and serial-bound hardware settings including EQ are saved/recalled; phantom excluded. | Current integration tests plus real multi-device recall, including pending edits and partial device failures. |

## Immediate sequence

Effect switching is not gapless yet. The Linux smoke recording from
[`47348907334`](https://github.com/Scaptiq/openwave/actions/runs/47348907334)
contains residual EQ audio, then silence, then the correct dry level from about
2.2 seconds after recall. The bounded steady-state PCM check must ignore the
outgoing route's initial residual samples, but passing that check is **not**
proof of seamless bypass. Preserve/hand over active audio routes during effect
changes and verify interruption duration separately before claiming parity.
The mixer now retains existing send processes for an explicit effect bypass,
waits until the old filter identity disappears, then links dry audio into those
same sends. Native and PCM regressions require send identity and gain/mute to
survive this handover. Those native and PCM checks passed in
[run 47352070559](https://github.com/Scaptiq/openwave/actions/runs/47352070559),
which later failed at the output checkbox locator. This does not establish
gapless switching or seamless parameter edits.

1. Restore GitHub Actions availability before relying on hosted Linux
   acceptance. The workflows and push triggers are active, but manual dispatch
   currently returns HTTP 422, “Actions has been disabled for this repository”;
   GitHub's documented separate disabled state requires Support review. Then
   re-run the current GTK, routing and PCM acceptance on Linux.
2. Verify the existing MK.2 control/DSP implementation on Linux and the actual
   `00b6` device, including High Power Mode polarity, physical-control polling,
   reconnect and acoustic DSP comparisons. Preserve the original hardware
   settings and verify restoration for any authorized write.
3. Validate the new processed-microphone capture source against the identified
   Wave Link VST Insert behavior. The current PipeWire source is an explicitly
   selected host-side path; parity also requires processing on the original
   physical MK.2 capture endpoint and low-latency monitoring points. Verify app
   capture, active/bypassed chain behavior, latency, disconnect and recovery.
   General VST3 processing on mix sends does not cover this.
4. Reconcile the remaining current Wave Link release notes and complete the
   multi-mix, device, effect and installed workflow acceptance matrix.

Actions diagnosis on 2026-12-05: `main` on `Scaptiq/openwave` points to
`08735248219e288320cf4f87c87c959fd515f2b6`, but this commit has no push run.
The repository is public, not archived or disabled; the Actions permissions
endpoint says enabled, and all three workflows report `active`. A direct
`workflow_dispatch` POST for `tests.yml` still returns HTTP 422 with
“Actions has been disabled for this repository” (request ID
`5C00:1261E7:52CDA1:8E171B:6B13EB4A`, 2026-12-05 10:45:31 UTC). Other public
repositories under the same account have successful runs from 10:22 UTC, so
the evidence points to a repository-specific GitHub-controlled restriction,
not an account-wide Actions outage or a workflow trigger/configuration error.
GitHub documents this separate state as requiring Support review. The Nix run
47452765671 was cancelled while its package-build step was in progress; the
run/job API does not expose who requested cancellation, so it cannot establish
whether that cancellation was intentional. The Tests run 47452765515 remains
queued without a job, and there is no run for the current branch head.

After commits `c5c0c85` and `d326880` were pushed to `main`, the branch moved
to `d3268807c95aebe223368fc70f8aa6fc71b200b8` but no new Actions runs appeared;
the latest run listing still ends at `cc38304`. Hosted Linux acceptance is
therefore still unavailable for the current implementation.

## Wave XLR MK.2 VST Insert transport investigation

Current hardware presence check (2026-12-05): Windows PnP enumerates the
attached `0fd9:00b6` Wave XLR MK.2, USB revision `0210`, including its `MI_00`
audio interface, `MI_03` vendor interface and `MI_04` DFU interface, all with
Status OK. The audio driver reports version `6.16.0.24562`. This confirms the
physical unit is available for future acceptance, but does not validate Linux
enumeration or controls; read-only WinUSB access to `MI_03` remains denied while
Wave Link owns the device.

Read-only inspection of the installed Wave Link 3.5.0.5259 package found that
the MK.2 is not described as having a second physical USB audio interface for
the VST return. Its Elgato USB audio driver profile (`ElgatoUsbAudio.inf`,
version 6.16.0.24562) maps the physical `00b6` interface to a two-channel
`Mic In` capture and headphone playback. PnP reports those endpoints under the
physical device. The separate `Elgato Virtual Audio` device (`0fd9:0096` in the
driver's virtual-device profile) contains the `Wave Link MicrophoneFX` recording
profile on channel indices 20/21, also named `Mic Wet 1/2` in its virtual
channel profile.

Managed CIL from `Elgato.WaveLink.AppLogic.dll` shows
`AudioPluginHostService.SetVSTInsertHardwareStateIfNeeded` setting
`Device.IsVSTEnabled` per input when the input is not a legacy device; plugin
bypass/configuration state participates in that decision. The key mapping
resolves MK.2 input state through Wave Link's `/mic/vst_enabled` field. Native
Wave Link strings also name `/xlr1/vst_enabled` and other per-input variants,
plus a monitoring source choice that includes pre-DSP, post-DSP, and VST audio.
This establishes the software setting and the existence/names of the virtual
return bus. It does **not** establish the USB audio packet format, the live
Wave Link routing between the physical mic and virtual capture bus, exact
latency, or the MK.2 control block encoding for `IsVSTEnabled`.

OpenWave publishes configured hardware-input chains as an additional owned
PipeWire source. A private VST3 worker supplies that source while the hardware
capture remains available. With every VST bypassed, the private worker passes
the signal after built-in DSP. The publication survives worker replacements
and holds its input muted while a new feed is confirmed. Elgato describes VST
Insert as routing audio over a dedicated high-speed interface to Wave Link and
reinserting it into the hardware path; apps continue using the same physical
microphone, and monitoring can select raw, post-DSP or post-VST audio. See the
[VST Insert description](https://www.elgato.com/ca/en/explorer/products/wave/what-is-vst-insert/).
The driver's generic `Wave Link MicrophoneFX` virtual profile does not prove
that the MK.2 VST Insert path uses it. Hardware reinsertion, monitor-point
selection and physical end-to-end latency still require acceptance.

The installed CachyOS `--case microphone-fx` run at
`target/evidence/microphone-fx-installed.FrSARG` verified one real PipeWire
recording client with a virtual microphone. The publication, client, and both
stereo links retained their PipeWire identities across VST, bypass, and VST
again. The measured peaks were 0.031324, 0.125297, and 0.031324, with built-in
EQ in all three phases. The raw source stayed at 0.250000 and the configured
default source did not change. The verification windows began 1.5 and 1.6
seconds after the two scene changes, down from 4.9 and 4.8 seconds in the
earlier run. This measures switching and settling time in the fixture.

The routing regression also preserves the application links if a worker fails
to start or stop. It checks that an unsuccessful worker replacement mutes the
old feed and that an active chain stays silent until its worker recovers.
All 66 routing tests passed. The installed native and GTK VST3 editor
acceptance at `target/evidence/microphone-fx-editor-regression.aDS7Dj` also
passed, including live gain edits and recall after restarting OpenWave.

## Plugin host investigation

The separate Linux live worker passed its two-channel gain PCM check in
[run 47351333948](https://github.com/Scaptiq/openwave/actions/runs/47351333948).
This establishes one plugin's live PipeWire transport, not mixer/UI integration,
arbitrary plugin compatibility or full parity. That run later failed because
GTK exposed the output checkbox role as `checkbox` while the test required
`check box`; the locator now recognizes both exact role spellings.
[Run 47353127981](https://github.com/Scaptiq/openwave/actions/runs/47353127981)
then reached the control but GTK reported no action at index zero. The smoke
driver first tries focus and Space, then falls back to clicking the exact
accessible's reported screen bounds in Xvfb. The fallback was needed because
[run 47355445125](https://github.com/Scaptiq/openwave/actions/runs/47355445125)
reported `NotSupported` for checkbox focus. Two-output PCM acceptance remains
pending. That run passed both single-plugin and two-plugin-chain live PCM
checks, each producing 0.0625 on both channels; the earlier all-zero recording
therefore remains an intermittent failure, not a proven chain-processing defect.

The existing [PipeWire filter chain](https://pipewire.pages.freedesktop.org/pipewire/page_module_filter_chain.html)
hosts LADSPA, LV2 and built-in filters, not VST3. Adding an LV2 picker alone
would therefore leave the VST3 requirement open. Linux-native VST3 modules are
the initial target; Windows VST3 DLLs and macOS Audio Units require different
platform support and must not be advertised as loadable on Linux.

[`vst3-host` 0.11.2](https://docs.rs/vst3-host/0.11.2/vst3_host/)
is now pinned in the separate `openwave-plugin-host` offline worker. Its documented default audio path
is not yet real-time tuned, and its process-isolation helpers must be explicitly
packaged and located by the consuming application. Before integration, verify
Linux module discovery and editor support, callback allocation/blocking behavior,
bus negotiation, plugin state restoration, latency reporting and helper failure
recovery against actual test plugins. The first worker test verifies native
VST3 gain processing on Windows; the same test is wired into Linux CI. It does
not yet prove live audio. A new stateful fixture additionally proves opaque
state recall in a fresh worker without parameter overrides on Windows. The
native VST3 worker step of
[run 47354013382](https://github.com/Scaptiq/openwave/actions/runs/47354013382)
also passed on Linux, covering state recall, ordered repeated instances and
per-instance bypass. Its later live-transport recording contained only zeros;
the full workflow therefore failed. The C transport no longer clears mapped
output before Rust copies input, since input/output mappings may alias. That
fix still needs Linux PCM validation; it is not yet a proven cause of the run.
The host now consumes shared plugin configuration types from `openwave-core`,
without exposing the VST3 ABI to that crate. Input settings and scenes now
persist/recall ordered chains, and the mixer launches the same-install private
worker after built-in effects and before all mix sends. Missing active workers
hold those sends silent, with retries and operation errors. This initial path
uses stereo at 48 kHz, duplicates mono input, and requires Linux acceptance.
The FX menu now opens a draft plugin-chain editor with native bundle selection,
background inspection, per-instance enable switches, reordering and removal.
Apply uses an expected-chain check so a newer scene/edit cannot be overwritten.
GTK interaction and visual acceptance are pending; parameter/native plugin
editors, live state capture and seamless chain edits remain open.
Scene save currently preserves configured state and parameter overrides, not a
fresh opaque-state snapshot from the running worker.
The installed private probe now has a background-only runtime API with a
10-second deadline, cancellation, bounded JSON reading and exact module/schema
validation. It returns only unique audio classes for the picker; controller
classes are excluded. Local tests
cover malformed reports and decoding an actual native fixture's probe report;
the installed Linux inspection path is exercised by the smoke suite.
Parameter inspection now loads the exact class with its saved state and draft
overrides in the bounded worker. It returns validated normalized values,
read-only flags, controller-formatted values and labels for small discrete
ranges. The native fixture test verifies opaque-state restoration before
inspection and a display value that differs from its normalized position.
Read-only overrides are rejected by the audio loader. Each plugin row now opens
a generic parameter dialog after background inspection of that exact draft.
Small discrete ranges use controller-provided labels; continuous controls use
explicit percent positions and show the controller's value at opening, without
pretending normalized values are Hz/dB. Edits remain staged until both the
parameter dialog and chain are applied; changed instances reject stale results.
Native editor embedding and dynamic formatted values during editing remain open.
The new GTK parameter interaction test and its screenshot await Linux execution.

[Run 47356659889](https://github.com/Scaptiq/openwave/actions/runs/47356659889)
compiled the mixer integration and passed the new controller scene round-trip
test. It stopped at an older exact scene assertion that omitted `plugins: []`.
The assertion now includes the explicit empty chain needed to clear plugins on
recall; mixer routing and installed app PCM acceptance are still pending.

[Run 47357447584](https://github.com/Scaptiq/openwave/actions/runs/47357447584)
passed native behavior tests, including the plugin routing regression, but
stopped at installation's executable-version check: Clap used the package name
for the live worker. Live/probe CLI names are now explicit. Installed audio and
GTK acceptance still require a subsequent completed run.
A successful scan is not audio-hosting
acceptance. Keep plugin loading outside the GTK/controller process and publish
the processed source to the existing shared input path so all mix sends receive
the same chain result. Missing or crashed active plugins must produce a visible
error and silence, consistent with the existing effect failure policy.

## Live plugin transport validation

Linux live-plugin acceptance remains failing intermittently. Run 47359147626
recorded 240128 stereo frames of exact silence; run 47359766329 first received
the correct 0.0625 peak at 4.384 seconds, beyond the existing three-second onset
deadline. The earlier mapped-buffer alias correction is therefore insufficient.
The smoke runner now captures the graph with the recorder still present on
failure. `OPENWAVE_PLUGIN_DIAGNOSTICS=1` enables aggregate callback counts,
missing-buffer counts, first nonzero cycles and input/output peaks in the worker
shutdown log; it is enabled in the isolated smoke session only. These diagnostics
do not relax PCM assertions and do not yet establish the cause or a fix.

Source review of [PipeWire 1.0.5 filter.c](https://github.com/PipeWire/pipewire/blob/1.0.5/src/pipewire/filter.c)
identified a buffer-lifetime defect: `pw_filter_get_dsp_buffer` requeues the
buffer immediately, while a non-RT callback runs asynchronously with the data
loop that recycles/publishes it. The live worker now explicitly dequeues and
retains all buffers through processing, then queues them after the final access.
It also checks mapped capacity before access and treats empty chunks as silence.
This corrects ownership; whether it resolves the observed delayed/silent signal
still requires the installed Linux PCM test. No RT-thread or plugin-lifecycle
change is included.
The Linux workflow also compiles a deterministic C regression test against the
production callback: its fake buffer owner overwrites inputs immediately upon
return, asserts exclusive ownership during processing, and checks silence/error
paths and mapped-buffer bounds. This complements rather than replaces live PCM
acceptance; its first CI result is pending.

Run 47362663523 passed native behavior (including gain-lock scene recall after
an in-flight toggle) and the deterministic buffer ownership test. Installed PCM
acceptance was still pending at that observation. The worker now also treats a
transition back to `UNCONNECTED` as terminal server/node loss, rather than
remaining alive without a graph. Normal signal-driven teardown is distinguished
from failure. Callback lifecycle regression coverage is added; live server-restart
recovery remains to be verified.

Run 47363797867 passed the single-plugin live PCM check at 0.0625 on each channel
but recorded silence with the two-plugin chain. Neither worker produced its
shutdown aggregate, even with ordered teardown. Signal setup is now performed
before loading native plugins or creating PipeWire threads: SIGINT/SIGTERM are
blocked so newly created threads inherit the mask required by the main loop's
signal handling. The C test checks inheritance in a real pthread; live smoke
also requires a successful worker shutdown report after each passing PCM test.
This is a lifecycle correction, not proof that the intermittent silence is fixed.
An additional native-fixture test now processes 800 stereo blocks through two
instances with alternating 17/128/256/512-frame sizes inside a 4096-frame
capacity. It checks prolonged silence, signal onset, renewed silence and signal
return, with independent signed channels and poisoned output buffers. This
passes locally on Windows; it narrows the chain-processing investigation but
does not validate PipeWire transport or the Linux plugin binary.

Run 47365671118 finally produced graceful shutdown diagnostics. The two-plugin
worker received input peak 0.25 and could generate output peak 0.0625, but 987
of its 988 callbacks lacked a complete set of output buffers. Its first nonzero
output was only at callback 986. The single-plugin worker also reported 963
missing-output callbacks out of 1879 despite passing its steady PCM check.
The asynchronous stereo worker now retains an available output buffer until its
partner becomes available, instead of recycling the first channel with silence
and perpetuating out-of-phase availability. A buffer-removal callback clears
retained references during renegotiation. The C regression covers staggered
output availability and retained-buffer removal. Linux/live acceptance of this
correction is still pending.

Reanalysis of the previously peak-passing single-plugin recordings from runs
47363797867 and 47365671118 found that **all 200 ten-millisecond windows on both
channels fail continuity**: RMS was 0.0299–0.0325 instead of 0.04419. Their peak
checks were insufficient and must not be treated as uninterrupted audio
acceptance. The smoke recorder now additionally checks 10 ms RMS windows at
2% tolerance for the known 1 kHz fixture, with a regression rejecting periodic
256-frame dropouts even when 100 ms peaks remain correct. The workflow explicitly
runs the smoke-control example tests. Live continuity remains unverified.

Run 47367516872 passed both peak-only live checks and reached GTK, where
`plugin_edits_are_drafts_and_keep_instance_identity` failed its bypass assertion.
Reanalysis of both recordings still fails all 200 RMS windows per channel.
Stereo buffer retention alone therefore does not establish a working transport.
PipeWire's default DSP buffer negotiation requests one buffer. The asynchronous
worker now explicitly requests two bounded buffers per port, so ownership can
alternate without depriving the graph of a buffer each other quantum. This
change awaits the new RMS-gated Linux run; the GTK editor failure also remains
open.

PipeWire 1.0.5 source review also showed that `format.dsp` installs a locked
one-buffer alternative which user-supplied buffer parameters do not remove.
The worker therefore supplies explicit DSP `EnumFormat` and two-buffer
`Buffers` parameters without invoking that shorthand. The RMS-gated live test
must still confirm the resulting transport.

The GTK chain-test failure was traced to test selection, not a confirmed bypass
implementation defect: `descendants` traverses siblings in reverse order, so
the test toggled and removed the second instance while expecting the first to
be bypassed. It now locates rows by their visible fixture names, asserts that
the intended move is enabled and verifies bypass after the move. A completed
rerun is pending. The parameter-dialog interaction test passed in 47367516872;
its screenshot and the chain-editor screenshot were inspected with controls and
labels visible, without clipping at the tested size.

Diagnostic run 47361553554 (before the ownership correction) recorded silence
with both stereo links active at every stage: tone → fixture sink → plugin →
recorder. Thus the failure snapshot no longer loses the recorder links, but it
does not prove buffers were processed. The worker log contained state transitions
through streaming and no aggregate shutdown report. Smoke teardown now stops
and reaps the standalone plugin before stopping the PipeWire server, to preserve
that report. The corrected ownership path still awaits live acceptance.

## Local read-only hardware check

Run 47374316943 at `008f0f5` passed simultaneous intake/mix/publication RMS
checks, app EQ and bypass, integrated VST3 and bypass, and master attenuation.
All 16 GTK tests also passed. It then failed the visible output checkbox step:
the fallback used AT-SPI SCREEN coordinates, which GTK 4.14 implements as
zero regardless of the widget's position. The smoke driver now navigates with
Tab until the target reports FOCUSED, then presses Space and requires CHECKED
to change before returning. This fix still needs a Linux run. The previously
observed intermittent PCM loss is not disproven by one passing recording.
`pw-top` output is now line-buffered so early diagnostic shutdown retains data.

Linux run 47371915823 at `596df0c` passed both standalone VST3 recordings,
including the strict 10 ms RMS continuity checks, after removing the locked
single-buffer negotiation alternative. All 16 isolated GTK tests passed,
including chain editing and MK.2 device gain-lock targeting. This supersedes
the pending standalone/GTK results above, but is not full audio acceptance:
the installed app's dry source-send recording failed continuity. Its measured
2–4 second interval has eight failing 10 ms windows, unlike the earlier
every-other-quantum plugin failure. The smoke harness now records simultaneous
intake, mix and virtual-source taps and bounded `pw-top` statistics to locate
that loss; no continuity tolerance has been relaxed. Physical MK.2 gain-lock
behavior remains unverified.

The MK.2 device gain-lock bit now has firmware-guarded decoding, patching and a
separate sidebar switch. Local protocol tests cover all flag combinations and
preservation of the rest of the block. Linux transport/GTK tests are registered;
the actual device lock behavior remains unverified. Scenes now save the observed
lock, recall it only when the connected unit reports support, and supersede any
queued scene field edit. Already dispatched switch writes finish before the
scene's lock write; switches are immediate, not debounced. Legacy scenes leave
the lock alone. Core schema tests pass
locally; the new controller recall tests still require a completed Linux run.
Another read-only attempt on 2026-12-04 returned Win32 error 5 before any USB
transfer, so it supplied no new hardware-state evidence.

`diagnostics/read-mk2-windows.ps1 -DevicePath '<vendor-interface-path>'` reads only
documented blocks 0, 1, 4 and 5 at bank 0x0203. It requires the exact `00b6`,
interface-3 Windows symbolic path; it does not stop applications/services or
submit USB OUT transfers and now opens the interface with read-only access. Its
JSON omits the identity block/serial, retaining only
firmware and settings/headphone/monitor arrays. Handles are released on failure.
This diagnostic is not the Linux backend.

On 2026-12-04 the attached vendor interface was present and healthy, while the
probe's open returned Win32 error 5 (access denied). Wave Link's service was
running. No reads or writes reached the device in that attempt; the cause of the
access denial was not established. It is not evidence that the unit is absent or
that the new EQ layout was verified locally.

On 2026-12-05, the same interface remained present and enabled. Both enumerated
interface paths returned Win32 error 5 with the probe restricted to read-only
handle access, before USB initialization; no device blocks were read. The Wave
Link UI process and enabler service were running, but their role in the denial
is unconfirmed.

## CachyOS VM validation — 2026-12-07

Resumed the interrupted native check in the existing CachyOS VM (Rust 1.100.1).
Fixed desktop compilation errors in portal shortcut registration and the device
sidebar: explicit portal dictionary key types, GTK application trait import,
sender cloning before closure capture, Arc dereferencing at binding preparation,
and correct selected-device/profile and callback ownership.

`cargo check --locked --workspace --all-targets` passes. The menu assertion now
includes Audio Flow. Both shortcut tests pass individually under Xvfb/D-Bus after
GTK initialization; they are registered with the existing isolated GTK runner.

The full workspace test attempt is **not passing**: the runtime library reports
53 passed, 8 failed and 13 ignored. Three playback tests fail build identity
discovery; this Cargo places test executables under
`target/debug/build/<crate>/<hash>/out/`, while source identity discovery assumes
`target/debug/deps/`. Three meter lifecycle tests and a controller drain test
time out, and artwork publication fails its absent-directory assertion.
These failures remain open; the successful compile does not establish audio
continuity or feature parity. USB enumeration shows the Elgato 4K X (009b), with
no Wave XLR MK.2 passed through, so physical MK.2 behavior remains unverified.

The complete core suite passes. Targeted controller mutation tests pass (35/35).
Controller scene tests report 36 passed and two failures:
`controller_import_publishes_only_after_decode_and_keeps_saved_settings` and
`listening_mix_and_output_selection_tracks_smart_switch_and_persists` (persisted
output is null instead of "headset"). These also remain open.

Dark appearance: application startup now selects the native Libadwaita ForceDark color scheme for the mixer and dialogs, independent of desktop theme preference.

### Follow-up native validation — 2026-12-07

The runtime library now passes all 61 active tests (13 intentionally ignored).
All 38 controller scene tests and all nine path/lease tests pass. Source build
discovery supports Cargo's build/crate/hash/out artifact layout and exact CRLF
VERSION lines; trailing content is still rejected. The CRLF version witness was
also preventing owned meter/playback fixtures from starting. Artwork collection
no longer creates an empty managed directory before the first publication.
The Smart Switch fixture now acknowledges the graph produced by its own output
selection before issuing a subsequent output-discovery-dependent command.

A fresh full workspace run progressed through those tests and stopped in
uninstall tests: their private namespace mounted only the test artifact's parent,
excluding the maintenance helper with the new Cargo layout. The fixture now
mounts the Cargo profile (build artifacts only); its targeted rerun is pending.

The actual application was built and launched under Xvfb/D-Bus with fresh
temporary XDG directories. A screenshot confirms the dark mixer and native dark
first-time setup dialog, with legible dialog text and controls. Setup was not
authorized or executed in that session. This is appearance evidence, not live
audio or hardware acceptance.

The targeted uninstall rerun passes: 15 active tests, zero failures, one intentionally ignored. A complete workspace rerun after this fixture correction and installed GTK/audio acceptance are still required.

### Full workspace and installed acceptance — 2026-12-07

A fresh `cargo test --locked --workspace` run completed successfully on CachyOS
(exit 0), including the corrected private uninstall fixtures. Ignored GTK,
privileged and real-plugin tests remain separate gates; this is not full audio
acceptance.

A staged debug build entered the isolated installed smoke but timed out at
`openwave --uninstall --dry-run` (15-second gate, exit 124), before PipeWire or
GTK tests started. No audio or GTK pass is inferred from this run. Evidence
remains in the VM at `/tmp/openwave-smoke.g5Y5sz`. A release build is now being
prepared to test the intended shipping configuration; the debug timeout's root
cause is not yet established. Timeouts have not been relaxed.

Added Git line-ending rules for Rust and Linux payload files so Windows checkouts
retain Unix endings in shell scripts, VERSION, Makefile and Linux configuration.
The VM's transferred Linux payloads were normalized before staging.

### Release soundboard transport investigation — 2026-12-07

The release build and native staged installation complete successfully. Its
installed smoke passes the unchanged uninstall dry-run gate and starts private
PipeWire/Pulse. It then fails the first soundboard PCM recording: playback exits
before an audible test tone. Evidence:
`/tmp/openwave-smoke.6QwiJ7/logs/soundboard-output.log` in the CachyOS VM.

Playback now retains bounded child stderr and exit status. This revealed:
`sndfile: failed to open audio file "-": Format not recognised`.
The raw Float32 producer was being treated as an encoded input file by the
installed pw-cat. Playback now checks pw-cat's advertised options with a bounded
help query and selects explicit --raw only when supported, retaining implicit
stdin-raw behavior for older releases without that option. All three existing
output transport unit tests pass; the rebuilt real transport still requires
another installed smoke run. No PCM tolerance or timeout was relaxed.

The earlier debug dry-run, observed separately to completion, took 28 seconds
and reported the expected missing user service-bus blocker outside the private
smoke session. The release smoke passed its original 15-second dry-run gate.

### Raw PCM correction and installed measurements — 2026-12-07

The pw-cat option probe is now shared by playback, capture keepalive, meter
readers, calibration and the independent smoke recorder. On this PipeWire
version the recorder also defaulted to a container; interpreting its header as
Float32 produced impossible sample peaks. Explicit raw mode fixes both ends.
Fixture reader spawners keep their existing process seams and do not probe the
real tool. `cargo check --locked --workspace --all-targets` and all 61 active
runtime library tests pass after the change.

Installed release run `/tmp/openwave-smoke.EhKWGk` passes the actual Soundboard
loop and stop recordings (0.125000 on both channels while playing; 0.000000
after Stop) and emits OPENWAVE_SMOKE_SOUNDBOARD_OUTPUT_PASSED. Both standalone
single- and dual-VST3 PCM recordings measure 0.062500 per channel as expected.
GTK and the installed application's full routing acceptance remain pending
until this same run completes; these transport measurements do not prove
gapless effect switching or physical MK.2 behavior.

The first GTK-capable release run reached Xvfb after passing both VST3
recordings, then crashed in NVIDIA EGL initialization without GPU devices.
The Cairo-only smoke X server now disables GLX. A subsequent run reached the
GTK cases and failed Audio Flow's banner visibility assertion because the test
never presented the containing window. Presenting the parent and Audio Flow
window fixes that test; the current rebuilt GTK artifact passes it individually.

One intermediate run (`/tmp/openwave-smoke.yAmTuT`) failed Soundboard continuity
at 10 ms window 111, channel 0, RMS 0.0684653 instead of 0.0883883. Another
run passed that section. This intermittent dropout is unresolved and must not
be erased by later successes. No thresholds were changed. The new full isolated
run uses the exact desktop test executable from Cargo's JSON artifact output.

### Persistent VM evidence — 2026-12-07

The VM had been powered off between turns; its /tmp evidence was lost on boot.
New installed acceptance stores evidence below
`/home/dustin/openwave/target/evidence/` and the session console at
`/home/dustin/openwave/target/smoke-latest.log`. Earlier temporary paths in this
record are historical observations, not artifacts that remain available.

Run `target/evidence/smoke.w5Phnd` again passes all 39 isolated GTK tests and
the installed Soundboard recording at gain 1.0 (0.002000 stereo peak), followed
by gain 0.5 (0.001000 stereo peak). Its retained Soundboard snapshot reports one
active voice, the saved gain 0.5 and no errors. Thus the previous missing-tone
failure after gain adjustment is intermittent, not demonstrated fixed.
The remaining installed acceptance is still running.

Added bounded pw-top statistics around the standalone Soundboard transport and
the installed-app Soundboard section for subsequent dropout diagnosis. The
current run predates the latter instrumentation change.

Run `target/evidence/smoke.w5Phnd` terminated with exit 1 after
OPENWAVE_SMOKE_SOUNDBOARD_APP_PASSED: loop, live gain, Stop, cached shuffle,
undo silence and redo playback recordings all passed. All 39 GTK cases passed.
The subsequent ordinary music-input baseline failed strict 10 ms continuity
at all three simultaneous taps. Intake and mix probes both failed at window
152; publication failed at window 176 (recorders start separately).
The retained pw-top statistics include an error count of 1 on openwave_src_music
and error counts on other graph nodes. The fault is already visible at the
source intake, so this run does not isolate a defect to the final publication
bridge. Xruns versus production route defects remain unresolved. Thresholds
are unchanged. PCM errors now include their recording filename so parallel
probe failures are attributable without reconstructing shell output ordering.

## Normal-scheduler baseline and feature validation — 2026-12-07

Independent inspection found that the VM's sshd and its children inherited
SCHED_IDLE with nice +16. One failed recording lost exactly one 256-frame quantum;
the corresponding statistics showed simultaneous errors across multiple
independent graph drivers and meter/capture nodes. The test itself was being
starved. A per-process launcher resets only its own SSH child to SCHED_OTHER,
nice 0, before dropping to the ordinary user; no host service or global scheduler
setting was changed. The private sandbox and its dropped capabilities remain.

With that launcher, the unchanged release baseline completed the entire installed
smoke successfully at the original 256/48000 quantum and original PCM thresholds:
40 isolated GTK cases; Soundboard import/gain/stop/shuffle/undo/redo; input/mix/
publication continuity; EQ and VST3 plus bypass; master attenuation; fan-out;
Smart Switch fallback/replug/manual-off; mute/scene/link repair; server-generation
recovery; tray/window/quit behavior. Persistent VM evidence is at
`target/evidence/normal-sched.UHFdjH`; `target/normal-smoke.log` is the console.
The smoke now refuses a SCHED_IDLE launcher rather than misclassifying such a run
as native audio acceptance. No quantum, PCM tolerance or timeout was relaxed.
This does not prove hard realtime behavior under arbitrary load or physical USB.

After that baseline, the complete current workspace again passed
`cargo check --locked --workspace --all-targets` and
`cargo test --locked --workspace`. This includes the new schema-2 Soundboard
metadata/media/artwork backup, crash-recoverable restore, schema-1 preservation,
stale-preview rejection and Soundboard-only pre-version backup tests. The new
portal GTK test also passes request/bind/activation, an existing unfocused window,
unrelated-session/ID rejection, failed-binding session cleanup and timed-out
request cleanup. Real desktop portal assignment remains an external gate.

The MK.2 state and full diagnostics now expose the already-read USB capture tap
as a read-only, firmware-guarded observation. Selectors 1/2 are labeled after DSP,
not invented as VST modes. Protocol tests and the extended MK.2 GTK status case
pass, including old firmware, unknown selector, disconnect and hidden-parent
rendering. Physical device behavior remains unverified; hardware VST reinsertion,
monitor-point control, Inline Boost Compatibility and dial-mode parity remain
open. The new media-backup feature and MK.2 observation still need fresh installed
acceptance on the new release build; the earlier passing baseline predates them.

### Latest release and real media roundtrip

The freshly rebuilt current release completed the entire installed smoke with
exit 0 at `target/evidence/latest.3dxl5k` in the VM. All 40 GTK tests and all PCM,
route, unplug/replug, private-server recovery and GUI lifecycle checks passed.
`target/latest-smoke.log` is retained. The test's SCHED_IDLE rejection and normal
launch path were exercised separately; no host service was reconfigured.

The additional Linux test
`backup::restore::tests::exported_soundboard_media_restores_into_a_fresh_library_and_decodes_identically`
passes. It imports an actual WAV through the normal decoder, adds normalized PNG
artwork and Soundboard metadata, exports schema 2, deletes original files and
decoder caches, restores into a fresh directory, and verifies decoded frames,
trim/master/sound gain, EOF silence, metadata and artwork pixels. This is stronger
media-restoration evidence than the hash-only fixture blobs. It is not a native
file-chooser or physical-device test.

A source review identified a remaining performance/correctness gate: export and
inspection still do media capture, hashing and encoding synchronously in the
controller loop. That loop refreshes the Soundboard session's observed output;
if archive work takes over three seconds, the independent playback thread can
correctly reject the stale target and stop. Large/slow-I/O archive operations
must move to owned asynchronous jobs, with consistency witnesses and shutdown
drain, before uninterrupted backup-during-playback is accepted. Do not mask this
by relaxing the target-identity freshness deadline.

## Owned backup work and localization foundation — 2026-12-08

Export, inspection and restore preparation now run on a single owned worker.
The actor retains cheap store/library witnesses and approves export publication
only while those witnesses match and no edit is pending. Witnesses rotate before
attempted persistence, including failed writes and edits that later return to
their original value. A pending no-op edit also invalidates preparation.
Publication approval is the snapshot boundary: subsequent edits are newer, and
shutdown drains an accepted export to its actual result. Unaccepted work can be
cancelled, but the configuration lease is retained until the worker has joined.
Internal `.openwave-*` control files cannot be archive destinations, including
when selected through a symlinked parent alias.

Pinned Rust 1.98.1 checks all workspace targets and passes all 630 regular tests
across 66 test suites. The backup regressions cover a deliberately held worker
for over 3.2 seconds while graph observations and reconnect remain responsive,
matrix/library ABA edits, pending no-op edits, failed persistence, cancellation
and lease ownership, accepted snapshots and post-publication shutdown. This is
deterministic actor/lifecycle evidence, not a physical audio stress measurement.

The initial language preference supports System, English and German. Embedded
Fluent catalogs cover the main interface, sidebar, menu and tray with checked
message/argument parity. An explicit saved preference takes precedence over
GLib's ordered language preferences; unsupported system languages fall back to
English. Localization never changes the process locale, user names, stable IDs,
audio routing or capture identities. Some dialogs and technical views remain
English, and the other Wave Link languages remain outstanding.

Three focused GTK regressions pass with `G_DEBUG=fatal-criticals`: live
English/German/English switching with selector focus/scroll retention and stable
runtime state; D-Bus menu label notifications; interface reload retiring a stale
calibration dialog. The language test enters Settings through its real action,
checks mapped matrix controls and sidebar bounds, and disables animation only
inside that isolated test before capture. The actual dark GTK images
`target/evidence/languages/language-de.png` and `language-en.png` in the VM were
visually inspected. Normal application animations remain enabled.

The fresh pinned-toolchain release completed the entire installed smoke with
exit 0 at `target/evidence/resumed.WjEuAG` in the VM. All 42 isolated GTK cases,
standalone Soundboard/VST3 recordings, application Soundboard import/gain/stop/
shuffle/undo/redo, input/mix/publication continuity, EQ/VST bypass, master levels,
fan-out and Smart Switch unplug/replug, mutes/scenes/link repair, private-server
recovery and tray/window/quit checks pass. The original 256/48000 quantum and
strict PCM thresholds remain unchanged. `target/resumed-smoke.log`,
`target/resumed-release.log` and `target/resumed-gtk-artifacts.jsonl` retain the
console, pinned release build and exact GTK artifact selection. This is the
device-free installed FLATPAK_ID panel/routing test, not physical USB, native
first-run/Polkit, a real Flatpak package or host-service acceptance.

### OBS investigation before implementation

At commit 96912b4, OBS integration was unimplemented. The first increment was
planned around a
separate audio archive for existing Linux PulseAudio capture inputs, including
device relinking, levels, mute, tracks, balance, monitoring and sync offset.
It should not make OBS availability part of local configuration recovery.

The [official OBS WebSocket protocol](https://github.com/obsproject/obs-websocket/blob/master/docs/generated/protocol.md)
supports capability discovery and typed audio getters/setters. UUIDs arrived in
[obs-websocket 5.4](https://github.com/obsproject/obs-websocket/releases/tag/5.4.0),
so the OBS 28 baseline needs name-based requests with optional UUID support.
Live `device_id` property items must supply the actual enabled binding value;
friendly labels and numeric PipeWire IDs are insufficient. The
[OBS PulseAudio source](https://github.com/obsproject/obs-studio/blob/master/plugins/linux-pulseaudio/pulse-input.c)
uses monitor source names for output capture. Request batches provide ordered
execution, not rollback: a connection lost after a setter requires a reread and
an explicit partial/unknown outcome. Capture/preview/restore networking belongs
on an owned worker, with a durable before-image and stale-preview checks before
any approved mutation. No OBS state was changed during this investigation.

## Manual OBS audio backup and restoration — 2026-12-08

Application menu → OBS Studio now opens a native dark connection and backup
window in English or German. Its loopback-only OBS WebSocket client authenticates
using RPC 1 and retains the password only while connecting. Networking, archive
IO and restoration run on a separately owned worker; shutdown cancels and joins
that worker outside GTK. Frame logging is excluded even under explicit
`RUST_LOG=tungstenite::protocol::frame=trace`, while ordinary diagnostic tracing
remains available.

Schema-1 OBS audio archives are separate from OpenWave configuration backups.
They retain existing audio input identity, level, mute, all six track assignments,
balance, sync offset and monitoring. PulseAudio capture bindings additionally
retain the actual device value and a stable OpenWave mix association when it
can be proven. Input capture uses `openwave_capture_<mix_id>`; output capture
uses the mix sink's `.monitor` source. Neither friendly labels nor disabled
device items authorize a replacement. A native selection placeholder keeps
missing devices unresolved until an explicit valid choice is made.

Export requires two consistent reads. Preview resolves live input identities
and device choices, and restoration rechecks the full before-image, saves a
private durable no-clobber recovery archive, then rechecks again before writing.
Each setter is fenced against collection/input replacement and followed by
readback; a final full audio read prevents an earlier input's later drift from
being reported as success. Selected devices are checked against enabled live
choices immediately before binding writes and again at final verification;
an acknowledged but orphaned device ID cannot count as success. Lost responses
are not retried. Partial or unknown
outcomes retain the before-image and require a new connection/preview. Archived
Linux distribution metadata is informational; compatible source identities and
live device values remain the restoration guards across distributions.

Pinned Rust 1.98.1 workspace checks and all 667 regular tests across 67 suites
pass. This includes nine archive/model cases; sixteen stateful engine cases;
nine real mock-WebSocket transport cases; worker cancellation/private-directory
tests; and authentication-payload log exclusion. The native preview test passes
with `G_DEBUG=fatal-criticals`, exercising unavailable/duplicate-label device
choices, explicit confirmation, missing-source blocking and retained uncertain
results. Actual English/German dark captures in `target/evidence/obs-ui/` were
visually inspected.

The reproducible `packaging/smoke-obs.sh` runs OBS 33.0.3 / obs-websocket 5.7.6
with a disposable profile, network/PID/device namespaces, private PipeWire/Pulse,
session bus and Xvfb/Mesa. The complete actual OBS and GTK acceptance passes at
`target/evidence/obs-disposable.lP45ko` in the CachyOS VM, with console retained
as `target/obs-real-gtk.log`. It verifies authentication failure, export/read,
automatic and explicit device relinking, fourteen verified setters, stale
preview rejection, missing-device and genuinely retired-input rejection, and
unchanged video/scenes/filters/opaque plugin settings. The specialized GTK case
then drives the real Connect and Restore buttons, worker export/preview,
default-Cancel confirmation, actual OBS readback, a private before-image and
joined shutdown. File chooser completion commands are exercised; native file
chooser interaction itself is not. No physical audio or OBS PCM recording
acceptance is claimed. OBS 28/name-only compatibility is tested with protocol
fixtures, not a second installed OBS version.

Fixture setup marks OBS's first-run configuration complete and enables the
private preview. OBS starts its WebSocket listener before loading collections,
so the driver waits for the unique collection identity before any mutation.
Removed sources are checked only after OBS has rendered and pruned their scene
references, rather than treating a RemoveInput acknowledgement as retirement.

At this milestone this remained a manual existing-source feature. Startup secret storage and
automatic connection/backups, pre-update OBS snapshots, recreation of missing
sources and broader scene/filter audio restoration are still required for full
Wave Link parity. Physical MK.2, network transport, other language coverage,
Stream Deck/MyInstants and native plugin editor work also remain open.
At this milestone idle OBS connection closure was discovered by the next operation;
continuous liveness reporting and prompt idle close-handshake handling remain
part of the next connection-lifecycle increment.

The optimized pinned-toolchain build also passes the complete installed
OpenWave smoke at `target/evidence/obs-release.AvOBnc`, retained in
`target/obs-installed-smoke.log`. All 43 ordinary isolated GTK cases and the
unchanged strict PCM, Soundboard/VST3, routing, Smart Switch, unplug/replug,
private-server recovery and GUI lifecycle checks pass. The live-OBS GTK case
runs separately in the OBS fixture and is explicitly excluded from the generic
device-free smoke; neither run's case count implies coverage of the other.

## Automatic OBS audio history and keyring startup — 2026-12-08

The OBS window now has opt-in automatic login, automatic audio history, explicit
history selection and a manual snapshot action, in English and German with the
same native dark appearance. Merely opening the window starts no connection.
Automatic startup waits for loaded controller preferences, runs once, and never
presents a hidden settings window. Port and nonsecret switches live in
`ui-state.json`; neither configuration backups nor OBS archives contain passwords.

An explicit connection enables future automatic login only after authentication,
a consistent audio read and successful native Secret Service persistence. Native
libsecret negotiates encrypted sessions; plaintext fallback, ambiguous entries
and foreign identities are refused. Lookup never unlocks or prompts. Each saved
connection attempt reads the exact localhost/port credential afresh and releases
it after authentication. Explicit save may request a keyring unlock; cancellation
and deadlines remain owned by the worker, and an uncertain write is never retried.
Turning automatic login off leaves the item available in the user's keyring
manager. Source/native/Nix/Flatpak dependency and access declarations include
libsecret; this is not a new acceptance claim for each distribution or Flatpak.

The owned worker answers idle Ping/Close frames and notices closure without a
manual operation. Valid event bursts are consumed in bounded batches; invalid
messages and unsolicited responses still invalidate the stream. Saved sessions
can wait five seconds between read-only reconnect attempts. Authentication
rejection is terminal. A partial or unknown restore never initiates an automatic
reconnect or repeats a mutation.

Connected states and debounced configuration/input/scene events produce private
audio snapshots, with a 30-second fallback check. Two consistent OBS reads still
apply. Disabling automatic backups during capture prevents publication. State
dedupe ignores capture time, producer metadata, labels and input ordering, while
tracking input identity, collection, device binding and every observed audio field.
History is partitioned by port under
`$XDG_STATE_HOME/openwave/obs-backups/automatic/<port>` and retains 30 entries.
A single locked owner, 0700 directories, 0600 files, atomic manifests and content/
inode witnesses constrain publication and retention to verified owned archives.
Manual exports, recovery before-images, foreign files and unreferenced orphans
are never adopted or pruned by filename.

Selecting history only requests a preview. Restore still requires explicit
confirmation and all existing identity, freshness, device-choice and before-image
checks. Automatic results cannot complete an unrelated queued manual operation;
connection loss and operation errors invalidate the corresponding preview on
both worker and UI. The explicit `BeforeUpdate` archive reason always creates a
fresh entry, but no real updater hook invokes it yet. Startup after an upgrade
is not mislabeled as a pre-update snapshot. Missing source recreation and wider
scene/filter audio restoration remain unfinished.

Pinned Rust 1.98.1 workspace/all-target checks, all 699 regular tests across 67
suites, the actual private-keyring roundtrip and both focused GTK cases pass.
The 68 ordinary skipped cases include display/disposable-root/optional-provider
gates; they are not counted as passed. Keyring tests exercise no activation,
locked/ambiguous/foreign refusal, plaintext-session refusal, cancellation and
deadlines, then an explicitly supplied real isolated GNOME Keyring for store,
update, empty password, provider restart, port-specific deletion and diagnostic
password-canary checks. No personal wallet is opened or registered.

Actual OBS 33.0.3 / obs-websocket 5.7.6 acceptance passes at
`target/evidence/obs-disposable.hnfUcX`, console `target/obs-real-gtk.log`.
The extended GTK case proves connected/change history, selected-history preview,
actual device identities, manual snapshot completion, confirmed verified restore
and preview-invalidating joined shutdown. With the optional explicitly supplied
keyring fixture, a successful UI save acknowledgement is followed by a fresh
hidden view that connects exactly once using the saved credential and loads
history without changing OBS. See its `evidence/gtk-keyring-startup-result.txt`.
The fixture mounts extracted signed provider packages read-only and owns a
private unlocked wallet inside its existing network/PID/device/bus namespaces.
Its unlock material enters stdin only. Native chooser interaction, physical
OBS recording, a second installed OBS 28 build and real MK.2 hardware remain
outside this acceptance.

Current EN/DE native dark captures (`target/evidence/obs-ui/obs-automatic-*.png`)
were inspected together; the connection opt-in and history actions fit without
overflow. Production retains its scrollable window; the captures use 700×900 to
show the full settings surface.

The optimized pinned-toolchain release also passes the complete installed smoke
at `target/evidence/obs-release.mGMS06`, console `target/obs-installed-smoke.log`.
All 45 ordinary isolated GTK cases pass; the actual OBS case remains a separate
run. Strict PCM checks cover Soundboard playback/gain/stop/shuffle/undo/redo,
EQ and VST processing/bypass, routing/master gain/mute/groups/scenes, fanout,
Smart Switch removal/reconnect, private-server recovery and GUI lifecycle.
The final restored signal matches the unchanged expected 0.000250 per channel.
No compiler runs concurrently with the PCM fixture; scheduling is normal and
48 kHz/quantum 256 thresholds are unchanged. The additional installed
configuration export→restore→fresh Soundboard playback acceptance was still open at this milestone,
even though media roundtrip/decode and ordinary installed playback pass.
This fixture uses device-free panel/routing mode. Native first-run/Polkit, host
service integration, package-manager installation and a real installed Flatpak
remain separate acceptance gates.

## Installed Soundboard media recovery and stable playback view — 2026-12-08

The missing installed configuration-export → media-removal → explicit restore →
fresh playback gate now passes. `packaging/smoke-install.sh --case soundboard-backup`
uses the actual installed application, public import/playback controls, native
category editing and real artwork/Save/Open dialogs. All fixture data stays in
private network/PID/device/bus namespaces. It never uses a controller restore seam
or a private mutation action.

A 60-second stereo WAV and canonical PNG artwork are exported while PCM remains
continuous through the chooser and asynchronous archive preparation. The fixed
warmup ends before activating Export; the entire subsequent interval uses the
unchanged 10 ms RMS/100 ms peak criteria. After a successful export and joined
shutdown, a locked offline fixture resets to a valid empty library and removes
only verified known hash files. External import originals and decoder caches
are absent; unrelated sentinels remain. Preview/Close leaves configuration and
missing media unchanged. A second preview still has no media on disk immediately
before confirmation. Restore must exit successfully, publish byte/hash-matching
media/artwork/library/configuration, clear its journal and retain a before-image.
A fresh process renders the recovered thumbnail and cold-decodes the restored
original through the normal mix path, with measured PCM and silence after Stop.

Actual testing found and fixed two UI defects. User sound/category names now
remain literal even when they resemble markup or entities. Cold loading/output
availability updates Play/Shuffle sensitivity without replacing the rows,
images, focus or scroll position. GTK checks retain the same widget identities;
the installed case also verifies the already-visible thumbnail after Play/Stop
without any corrective focus/scroll step.

Pinned Rust 1.98.1 workspace/all-target checks, eight regular desktop tests,
three external-driver tests and both focused GTK cases pass. The final targeted
acceptance is retained at `target/evidence/soundboard-backup.Jq6BeT`, console
`target/soundboard-backup-installed.log`. Its 369,120 checked frames contain the
actual export interval (frames 192,512–407,040). Cold playback and repeat playback
through the native Play and Stop controls both reach 0.001000 in stereo and return
to 0.000000 after Stop within the unchanged criteria. Native dark
chooser/preview/thumbnail captures were inspected; the proof thumbnail files
are kept distinct from later overview captures.

The default full installed smoke also passes, covering 45 GTK cases along with
PCM routing, Soundboard, effects, scenes, removal/reconnection and private
PipeWire server restart. Its evidence is under
`target/evidence/soundboard-backup-full.vDuxtr`, with console
`target/soundboard-backup-full.log`. These installed cases use device-free
panel/routing mode, not physical MK.2, native first-run/Polkit, host services,
managed-package installation or real installed Flatpak acceptance. Background
shortcuts still need a real desktop/backend check. Stream Deck/MyInstants,
network transport, broader native VST3 compatibility, broader OBS restoration and
pre-update hooks, additional languages and physical MK.2/VST reinsertion remain
part of the full goal. The CI job now invokes and retains the dedicated backup
case; a workflow edit is not evidence that hosted Actions ran.

## Installed native VST3 editor and live state recall — 2026-12-08

The applied chain in the GTK Plugins dialog can open the selected entry's
native X11 editor. The private control socket belongs to the current
supervised audio worker. Audio, plugin editor events and state access stay on
the worker's owner thread. The controller checks the source, instance and
worker generation before saving state, after the editor closes. A VST3
zero-sample flush applies queued edits before capture when no audio block has
arrived. The mixer preserves its worker and links when the resulting change
matches the state captured from that specific instance.

The separate installed case first edits and resizes the native gain fixture
in a standalone worker. Its stereo peak changes from 0.250000 to 0.062500 on
the same PipeWire route, and a fresh worker recalls 0.062500. It also checks
close, reopen, supervisor disconnect and clean worker exit. The GTK case
opens the fixture from Music's FX menu. Personal mix PCM changes from
0.000500 to 0.002000, remains at 0.002000 after the native window closes,
and measures 0.002000 in a fresh OpenWave process. Node identity, owner and
inlet/outlet link serials match through the save. The fresh process loads
the saved opaque state without the old parameter overrides.

Pinned Rust 1.98.1 workspace/all-target checks, the worker-generation regression
and three real fixture worker tests pass. The combined installed editor run is
retained at `target/evidence/plugin-editor.u1GYS2`. Its console is at
`target/openwave-live-editor-smoke.log`. CI now includes this separate case.

Two wider runs encountered short PCM gaps in different measurements.
`target/evidence/plugin-editor-full.Kr5Mxf` lost samples in the direct
standalone worker recording with the editor control disabled. The direct
test and all 45 isolated GTK cases passed in
`target/evidence/plugin-editor-full.b85gRD`. That run stopped on a gap in
the parallel intake probe after bypassing app EQ. Its mix and published
capture recordings passed their strict continuity checks. These results
do not establish the cause of the gaps.

The subsequent installed run at `target/evidence/plugin-audio-candidate.NjvoMa`
passed all PCM, routing, native app lifecycle and private PipeWire restart
checks at the same thresholds and quantum. It reused the separately
verified GTK coverage. Console: `target/openwave-audio-candidate.log`.

This tests the supplied native fixture with a device-free PipeWire server
and an X11 display. Wayland-only native windows, other third-party plugin
editors and physical MK.2 reinsertion remain separate acceptance work.

## Physical Wave XLR MK.2 read-only verification — 2026-12-08

VMware passed only USB `0fd9:00b6` into CachyOS for the authorized test.
OpenWave's staged Linux probe ran as the guest's ordinary user with its own
systemd user session and the normal vendor ownership check. It read firmware
`1.0.15`, microphone and headphone connection, a 48 kHz sample rate, the
hardware meter block at rest, and capture tap `2` (after hardware DSP).
The Windows device returned after the VM's original USB settings were restored.
The retained console is `target/openwave-mk2-physical-read-with-session.log`.

The test issued status, meters and capture-tap reads. The Linux write path,
known-signal PCM, calibration and hardware VST reinsertion are still open.

## StreamController and German effect controls — 2026-12-08

The Linux StreamController add-on exposes source mute/relative level, scene
recall and Soundboard play/stop, with readback via the current OpenWave
session-bus owner. Relative dial input is applied against the current source
level in the controller. The compact read action publishes only source IDs,
names, levels and mute state. Bindings use IDs so names can change without
retargeting a deck control.

The VST3 chain, native editor launcher, generic parameter view and FX popover
now use the English and German Fluent catalogs. Plugin-provided labels and
values stay literal. The German parameter fixture checks translated labels
and original plugin values alongside normalized parameter controls.

The private Gio transport tests verify typed rotation, mute, scene and sound
commands, reported source state and discarded offline input. The ordered
controller test covers repeated relative edits and saturation. The installed
CachyOS run at `target/evidence/plugin-editor.1EB8Mo` verifies the compact
source readback, both relative edit directions, unchanged native editor
route identity through save and PCM recall after app restart. Pinned workspace
all-target checks and the focused GTK cases passed. The full StreamController
host and a physical deck were outside these runs.

## Bidirectional Wave Cast PCM transport — 2026-12-08

The network worker binds an explicit address and authenticates both peers
against exact pinned TLS certificates. A reliable control exchange agrees on
the lane assignments before the peers start audio. Five independent stereo
lanes per direction use bounded 48 kHz PCM datagrams with reorder buffers and
silence for missing blocks. Port identity and freshness come from the local
PipeWire mixer. Outgoing ports require an exclusive, verified feed from the
post-master mix. Incoming packets go to designated receive inputs which
cannot claim applications. The worker rejects routing a receive channel into
one of the same peer's outgoing mixes.

`packaging/smoke-wavecast.sh` runs two independent device-free PipeWire/Pulse
and D-Bus instances inside an isolated namespace. The CachyOS run at
`target/evidence/wavecast-pipewire.KkG2Kl` passed five simultaneous stereo
mixes in each direction. All 20 captured channels matched their distinct
frequencies and RMS levels across two seconds of 10 ms measurement windows.
The workers reported no concealed blocks or local playback backpressure.

This verifies the OpenWave-to-OpenWave audio engine on a private loopback
network. Independent hosts and clocks, cross-network recovery and compatibility
with Elgato receivers remain open.

## Installed Wave Cast dialog — 2026-12-08

The OpenWave menu opens a dark Libadwaita dialog in English or German.
Users exchange public share codes and assign up to five outgoing and incoming
mixes. The private key remains in the local configuration directory and outside
configuration backups. Receive inputs persist as mixer channels. Peer and lane
assignments live for the current application run.

The runtime preserves verified PipeWire node identities during fader edits,
pauses transfer when the graph observation lapses, and rejects replaced nodes
or a send back to the same peer. Early installed runs found 256-frame gaps in
the received PCM. Playback now refills a bounded local lead according to pipe
consumption, so a delayed network-worker wakeup does not permanently shrink
that lead. The receive buffer waits for a network packet lead before playback,
including when the PipeWire pipe requests several blocks at once. Disconnect
allows the QUIC driver to send its close frame before releasing the UDP socket.

`packaging/smoke-wavecast-ui.sh` exercises the installed GTK application and a
paired peer with separate PipeWire and D-Bus instances. The CachyOS run at
`target/evidence/wavecast-installed-ui.nLuEx8` paired through GTK, recorded
both stereo directions, and verified a live send fader change on the same
PipeWire publication and connection. The peer closed normally and the GTK
driver rebound the listener port after disconnect. The run saved a screenshot
of the dark dialog while streaming. The separate five-mix regression at
`target/evidence/wavecast-desktop-five-lane.9fyGL0` matched all 20 expected
frequencies and RMS levels at the original thresholds.

## Wave Cast remote mixer — 2026-12-08

Elgato's Wave Link 3.5 release describes adjusting levels, adding channels and
creating mixes on the paired computer. OpenWave exposes these operations in a
dark English and German remote mixer. The receiving user grants access for the
current session. The compact snapshot contains source and mix names, IDs,
levels and mute state. Edit replies follow controller commit and publication.
The controller rejects a send back to the same peer even when muted.
[Wave Link 3.5 release notes](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)

The installed CachyOS run at `target/evidence/wavecast-installed-ui.Dpf4oh`
used the GTK switch to grant access, ran authenticated edits from the other
PipeWire instance, and read the committed channel, mix, level and mute state
back from the installed app. It verified that the forbidden return route was
rejected. The remote send edit changed the measured stereo peak from `0.25`
to `0.03125` on the same connection and PipeWire publication. Disconnect
stopped both peers, relinquished the UDP port and reset the permission.

The focused GTK test at `target/evidence/wavecast-remote-gtk.pQcbeA` checked
the requester controls using mixer snapshots in English and German. Mix and
channel selections kept their IDs through refresh, and unsubmitted edits kept
their values. Both screenshots show the two creation actions at the default
window size.

The five-mix regression rerun at
`target/evidence/wavecast-desktop-five-lane.Pyl0AP` matched all 20 expected
frequencies and RMS levels. An earlier run at
`target/evidence/wavecast-desktop-five-lane.Ur1sGD`, without mixer requests,
recorded 256-frame gaps matching the PipeWire quantum and sustained 120-frame gaps on
one receiver lane. On the latter direction all sent packets were accounted
for by the receiver's accepted and discarded counters.

## Wave Cast receiver recovery — 2026-12-08

Per-lane counters separated receiver sequence failures from gaps downstream in
the PCM graph. In `target/evidence/wavecast-desktop-five-lane.Z71d8W`, a lane
rejected 1,429 packets ahead of its receive window and recorded zero late
packets. The receiver can now restart from fresh PCM after repeated overflows
near that window edge. It can also rebuild its lead when several distinct
packets miss their deadlines and then arrive late. Both paths preserve the
sequence floor and use bounded preroll.

The final CachyOS build passed all 20 channel measurements in the five-mix
audio smoke at `target/evidence/wavecast-desktop-five-lane.JpUTNU`.
On the isolated loopback, adding 35 ms (`wavecast-media-delay.s2UmXC`) and
removing 85 ms of delay (`wavecast-media-delay.BC1i4K`) triggered receiver
recovery. All four checks in each recorded window passed with zero silent
frames there. The final installed transport and remote mixer run at
`target/evidence/wavecast-installed-ui.cB4Sj9` passed as well. Diagnosing the
separate 256-frame PCM gaps remains open.

## Compact mixer workflow and MK.2 capture discovery

The window header now switches directly between the matrix and compact mixer
and reopens the last compact orientation. In the compact mixer, **All channels**
controls input levels and mutes, a named mix shows its own sends and master,
and **Follow listening mix** follows the monitor selection. Choosing an
editing scope leaves the monitor route intact. Both selection and orientation
persist, including migration of older horizontal layouts.

Native GTK acceptance at `target/evidence/compact-mixer.3qTrsM` checked both
orientations at a compact window size, control targeting, meter refresh, the
header shortcut, and live English/German localization. The workflow reference
is [the Wave Link 3 software overview](https://www.elgato.com/us/en/explorer/products/wave/wave-link-3-0-software-overview/).
The final installed Linux build also passed the Wave Cast and remote-mixing
smoke at `target/evidence/wavecast-installed-ui.nL72dp`.

Capture discovery now uses the supported device profiles, including Wave XLR
MK.2. The Linux controller fixture verifies that the MK.2 capture is offered
automatically. After intentional removal, the mixer row stays removed through
replug and restart, while the unit remains available for status and verified
headphone setting commands. The separate physical acceptance recorded above
covers authorized readback at rest.

## Live Wave Cast connection details

The streaming status now opens connection details in the dark GTK dialog in
English and German. The current network round-trip estimate and roughly
one-second counters show transport loss alongside sent and received audio
blocks, silence inserted for missing blocks, receive-buffer refills, and local
playback backpressure. Rows follow the configured send and receive directions.
The round-trip estimate measures the network path and excludes audio
processing and playback. The workflow reference is the connection information
in [Elgato's Wave Link 3.5 overview](https://www.elgato.com/us/en/explorer/products/wave/whats-new-in-wave-link-3-5/).

The installed CachyOS smoke at `target/evidence/wavecast-installed-ui.2gly3B`
showed a network round trip below one millisecond, zero recent declared
network losses and 405 incoming blocks in each sampled window. The details
were hidden while listening and after disconnect. Bidirectional stereo PCM,
remote mixer permission and edits, and release of the binding all passed.
Both Fluent catalogs and the GTK language-switch and remote-mixer tests
passed.

The five-mix diagnostic run at `target/evidence/wavecast-graph-pilot.LKMQDf`
passed all 20 PCM checks with zero silent frames in their measurement windows.
PipeWire profiling on side A recorded 11,862 cycles with zero observed xrun
increments or callbacks running beyond their graph period. The intermittent
256-frame gap did not recur in this test, so its source remains open.

## Audio Flow issue navigation

The Audio Flow header shows the count of potential issues. Each entry opens
and focuses the affected channel, mix, or output and highlights its route in the
dark view. A connected channel with no enabled send appears in the list. Idle
application channels stay out of the list unless they have an actionable issue.
The view distinguishes Linux capture mute from device and mixer mute and
limits a disconnected-output warning to that monitoring route. The issue
list uses the active English or German interface language.

The reference workflow is the Potential issues list described in
[Elgato's Wave Link 3.5 overview](https://www.elgato.com/us/en/explorer/products/wave/whats-new-in-wave-link-3-5/).

Core tests and the isolated GTK regression passed on CachyOS. The installed
`--case audio-flow` run at `target/evidence/audio-flow-installed.8WsGxH` used
two virtual PipeWire outputs. Selecting the disconnected secondary in the
issue list moved keyboard focus and the trace to its card while the primary
continued carrying stereo PCM. Recreating the secondary restored audio
and updated the selected trace. The warning cleared while the unrelated Chat
issue remained. The retained screenshots show the issue list and selected route
in the dark theme.

Audio Flow now has distinct Inputs, Channels, Mixes and Outputs columns.
Application cards follow the observed PipeWire destination when it matches the
assigned channel. Unassigned and pending inputs remain selectable. Capture
devices, the Soundboard bus and Wave Cast receive endpoints have their own
cards. Selecting one input traces only its path, even if several streams share
a channel. The headings and input statuses use the selected English or German
interface language. The detailed trace text is currently English.

The installed CachyOS run at `target/evidence/audio-flow-installed.COfazc`
selected a playing PipeWire stream and traced it through Music and Personal
to both outputs. Stereo PCM passed on both branches, on the primary alone
during secondary disconnect, and on the secondary after it returned. Seven
Core Audio Flow tests and the isolated GTK selection and focus regression passed.

Audio Flow also shows verified recording publications as independent outputs.
Each card lists applications with direct PipeWire recording links. The card
remains selectable when an application disconnects while the published source
is still present. A mix can expose a recording output while its monitor output
is disabled. Names of connected apps come from the local graph.

The installed CachyOS `--case audio-flow-recording` run at
`target/evidence/audio-flow-recording-installed.vqSybU` measured continuous
stereo PCM at 0.002000 peak on both channels with monitoring disabled. The
keyboard-selected Record output displayed Fixture Recorder while its two direct
PipeWire links were present. The name cleared when the recorder stopped, and
the source identity, output card and route selection stayed unchanged. The
combined `--case audio-flow` run at `target/evidence/audio-flow-installed.8haYeK`
also passed output fanout, unplug, replug and recording. Eight core Audio Flow
tests, 67 routing tests, and an isolated GTK interaction test passed. Both
installed cases retain native PipeWire statistics alongside strict PCM checks.
Passive updates preserve the focused card and the column's scroll position.
The focused GTK regression covers both a scrolled-to card and deliberate
scrolling away from it. The dark installed run at
`target/evidence/audio-flow-scrolled-installed.US2Nvz` shows the focused
recording card and its connection details after the recorder attaches.

Channel cards also show the level of each named mix send and whether it is
muted or off. Mix cards display the master level and master mute independently.
The focused GTK tests verify live level and mute updates in English and German
while preserving the route selection and keyboard focus.

A recording selection now waits for the same PipeWire cookie and object serial
when its publication briefly becomes unverified. It shows an unavailable
trace while the witness is missing and clears the remembered selection if the
user picks another card, the mix is removed, or a replacement is confirmed.
The focused GTK regression covers these transitions. In the installed run
`target/evidence/audio-flow-recovery-installed.m6WsdC`, the channel card showed
all three mix levels and the recording trace returned after the capture client
disconnected. Stereo PCM passed the unchanged continuity check.

## Searchable application assignments

Creating an application channel or editing its assignments opens a searchable
picker. Active PipeWire streams and installed desktop entries have separate
groups. The picker omits aliases of active streams explicitly assigned to
another channel. Installed entries use a suitable executable or desktop name,
and the manual name or executable field remains available. Saved rules show
whether the current PipeWire graph has a matching stream. The interaction
reference is [Elgato's Wave Link routing guide](https://www.elgato.com/us/en/explorer/products/wave/one-click-audio-routing-in-wave-link-with-stream-deck/).
The isolated CachyOS GTK tests cover searching, manual entry and removing the
last assignment while keeping the channel.

## MK.2 calibration from device controls

The selected Wave XLR MK.2 has a Calibrate action for a unique, usable raw
capture assigned to a mixer channel. It stays disabled when the input is
ambiguous, muted, or cannot establish its exact identity. The controller checks
the selected unit and capture identity before opening the existing host PCM
wizard. Recording and applying a proposal remain explicit steps. The
[Elgato MK.2 guide](https://www.elgato.com/us/en/explorer/products/wave/wave-xlr-mk2-give-your-mic-superpowers/)
describes the hardware Auto Gain workflow. The new entry point has software
coverage from a two-device GTK fixture and all 16 controller calibration tests.
Physical measurement, gain application and acoustic equivalence remain open.

## MK.2 headphone control from StreamController

The Linux StreamController add-on can display and adjust the observed headphone
level of a specifically assigned Wave XLR MK.2. The binding is independent of
the selected device in OpenWave. The current connection incarnation must also
match before the device owner accepts a queued turn. The owner retains firmware
checks, serializes writes and publishes confirmed readback. The private Gio
session-bus and two-unit controller fixtures cover dispatch and reconnect. A
physical Stream Deck and headset readback remain to be verified. The interaction
reference is [Elgato's Wave XLR MK.2 controls guide](https://www.elgato.com/us/en/explorer/products/wave/wave-xlr-mk2-give-your-mic-superpowers/).

A separate StreamController action controls the direct-monitor Mic/PC blend
using the same exact device binding. The display shows the confirmed PC share.
One raw unit corresponds to 0.5 percentage point and the range is mic-only to
PC-only. Both controls keep independent availability and readback. The Linux
controller tests cover bounds and a stale connection, and four private Gio
tests cover the integration. Physical confirmation still requires the device.

## Native Nix source package on CachyOS

The locked source flake at `ff11513` built in a private local Nix store on
CachyOS. The workspace checks reported 747 passing tests and zero failures.
`checks.x86_64-linux.installed` executed the staged launchers and checked the
Nix ownership receipt and generated udev rules. Its evidence is under
`target/evidence/nix-source-local.eE0eVu`. The first installed audio run
measured continuous stereo PCM and revealed that an Audio Flow selection could
be lost while the recording client disconnected. The same issue reproduced
with the native staged build.

A Windows `git archive` then exposed a separate packaging error: CRLF in the
Nix expressions broke shell commands during installation after the tests had
passed. The Git attributes now keep the Nix expressions and lock file LF in
Windows exports. The corrected archive at `9b40217` passed 750 workspace tests,
the installed Nix package check and the live Audio Flow recording test. The
Record selection survived the recorder disconnect and stereo PCM stayed
continuous. See `target/evidence/nix-source-local.eE0eVu/revision-9b402170.wcBrqp`.

## Smart Switch in the Listening toolbar

The listening toolbar opens the current mix's Smart Switch priority editor.
The listening output displays the currently resolved automatic device or that
no preferred device is available. Manually selecting the same resolved device
switches the mix to manual output. The per-mix controls still share the same
policy. The interaction reference is [Elgato's Smart Switch overview](https://www.elgato.com/us/en/explorer/products/wave/whats-new-in-wave-link-3-5/).

Two isolated GTK tests on CachyOS covered the listening toolbar, the current
mix, and the per-mix priority controls. The installed run
`target/evidence/smart-switch-installed.xEfl1y` used the toolbar to set priority,
checked the live fallback label, and measured continuous stereo PCM on the
preferred, fallback, and recovered outputs. The installed manual action
disabled Smart Switch while retaining the same selected output. The GTK
regression separately exercised the dropdown choice.

The listening-output dropdown now gives each selectable row an accessible
name and keeps the check mark beside the committed output. The installed
smoke opens the real dropdown and chooses the named output by keyboard,
then verifies that manual selection disables Smart Switch and that switching
off monitoring yields silence. The installed CachyOS case passed at
`target/evidence/goal-native-ui.o5WUS6/smart-switch`.

## Opt-in Wave Cast PCM diagnosis

`OPENWAVE_WAVECAST_PCM_DIAGNOSTICS=1` retains bounded per-lane events at PCM
capture and playback playout, including locally generated fill samples and
playout lead during a late timer wake. Enable it when running
`packaging/smoke-wavecast.sh` to retain the native PipeWire profile for each
mixer alongside the monotonic reference in its peer log. The standard PCM
thresholds and routing still apply. The trace adds work and is disabled by
default.

Two strict instrumented CachyOS runs retained native profiles and diagnostic
events. `target/evidence/wavecast-diagnostics.zSibjT` measured all 20 stereo
lane channels across both directions without continuity failures.
`target/evidence/wavecast-diagnostics.2bgZPC` reproduced interruptions on all
20 channels. Both peers observed a timer wake 12–14 ms late within 0.4 ms of
each other. Then all five lanes on each side captured silent spans locally.
Opposite-peer playout contained corresponding silent spans with zero
receiver-generated fill. The native profiles ended before that burst, so
the exact graph nodes and scheduling cause remain undetermined. Earlier
256-frame gaps in `wavecast-desktop-five-lane.Ur1sGD` replaced samples while
the tone phase advanced. A separate local Audio Flow
failure in `audio-flow-installed.vcsqM7` inserted 256 silent frames and delayed
the intact tone by the same duration. The shared block length is insufficient
to attribute both cases to one cause.

Profiling now starts on the ready graph just before recording. The instrumented
run at `target/evidence/wavecast-diagnostics.TtT00s` retained 12,054 clock
records per peer across 6.43 seconds and passed all 20 channel checks. The
correlated failing profile under default CPU affinity remains outstanding.

Each diagnostic recording now has a named PipeWire stream and a monotonic
first-write interval for correlation. All ten streams and markers were observed
in `target/evidence/wavecast-diagnostics.GXuFdA`. Four repeated default-affinity
runs passed their strict PCM checks. Constraining the private harness to one
vCPU reproduced capture gaps with PipeWire XRuns on sender intake, capture,
and receiver nodes near the same timestamps. This reproduces a scheduling
failure mode under restricted capacity. The precise trigger of the earlier
unconstrained failures remains open.

A separate one-vCPU comparison recorded both lane-0 send publications directly
while Wave Cast sent the same mixes (`target/evidence/wc-native-send-reference.FcLBKt`).
On side B, the direct tap and the sender each contained two 256-frame gaps. The
spacing agreed within one PipeWire quantum. Both consumers ran on the same
PipeWire driver and recorded nearby XRuns. Side A had no corresponding lane-0
gaps. The evidence places the reproduced disturbance in the shared local
audio path before transport. It does not isolate a single PipeWire node.

When a playout timer wakes at least two packet periods late, it now drains a
bounded set of datagrams already available from Quinn before selecting PCM.
That preserves a ready sequence that would otherwise be concealed by a delayed
timer branch. Lead and cadence are unchanged, and a real missing sequence is
still concealed. All 14 Wave Cast runtime tests passed, including a real QUIC
nonblocking-read check. The installed five-lane run at
`target/evidence/wavecast-diagnostics.nkdtIv` passed all 20 strict channel checks.
The one-vCPU comparison still failed with and without the change, so it does
not establish continuous PCM under that capacity constraint.

The owned audio helper stderr reader now waits for file-descriptor readiness
or explicit cancellation. It still drains live output, retains the first
64 KiB, and can exit when a descendant holds the pipe open. The native process
tests cover the cancellation and noisy-child cases. In a two-second regular
five-lane sample, the 60 stderr readers recorded 11,688 voluntary context
switches with periodic polling and zero with readiness waiting. Both regular
PCM runs passed all 20 channel checks. The one-vCPU runs still reproduced
interruptions on 4 channels with polling and 6 channels with readiness waiting.
That constrained comparison does not establish a PCM improvement.

## Independent compact mixer windows

The application menu opens separate vertical and horizontal compact mixers.
Both can stay open while the main matrix is visible. They share mixer controls
and metering, and each keeps its own orientation. A compact window can reopen
the main mixer. Open state and size are saved independently and restored after
a normal restart. Placement remains under desktop window management.

The reference workflow is [Wave Link's independent compact windows](https://www.elgato.com/eu/et/explorer/products/wave/whats-new-in-wave-link-33-beta/).

Two isolated GTK tests verified fixed orientations, shared fader updates while
the main window was hidden, and the window lifecycle. All 42 controller
mutation tests passed. The installed CachyOS `--case compact-mixer` run at
`target/evidence/detached-compact-installed.sz8Vh9` verified simultaneous
windows, singleton actions, and both sizes after quitting and relaunching.
The main layout and monitoring selections were preserved.

## Automatic configuration backup history — 2026-12-08

After startup or a saved configuration or Soundboard edit, OpenWave waits for
30 seconds of quiet before checking for a new snapshot. It skips an unchanged
archive and leaves manual backup and preview commands available. After writing
a new archive, the running process waits at least 15 minutes before writing the
next. OpenWave picks up any changes it saved but had no time to archive the next
time it runs.

OpenWave keeps up to five private archives in `backup-history/automatic` inside
the configuration directory, with a combined limit of 512 MiB after pruning.
Each uses the manual archive format and carries the five configuration stores
and referenced original Soundboard audio and artwork. **Restore from automatic
history…** opens the history folder and uses the same preview and explicit
confirmation as an imported archive. Package-managed pre-update snapshots
remain open. [Wave Link 3.5 backup and restore](https://www.elgato.com/us/en/explorer/products/wave/whats-new-in-wave-link-3-5/)

CachyOS passed all 758 regular workspace tests and the device-free installed
`--case soundboard-backup` run at
`target/evidence/soundboard-automatic-installed.Y8aTBo`. The native chooser
opened at the published archive. Cancelling preview preserved the running
state. Confirming the same archive after removing the managed test media
restored all five stores and the original audio and artwork byte-for-byte. The
test confirmed that the recovery archive still held the newer Music level.
The separate manual export and restore path also passed uninterrupted PCM
during export and cold playback after restore.

## StreamController mix master controls — 2026-12-08

The **Mix Level & Mute** add-on action binds a key or dial to a stable mix ID.
A press toggles the mix's master mute and a turn adjusts its master level by
two percentage points. The displayed mix name and level come from OpenWave.
The binding survives a rename, and the same commands can control mixes other
than the current listening mix. The controller applies each change to that
mix's current master and preserves its other settings.
[Wave Link's Stream Deck Mix Level action](https://www.elgato.com/se/en/explorer/products/wave/wave-link-plugin-for-stream-deck/)

The five native Gio transport tests and all 45 controller mutation tests
passed. The installed CachyOS `--case streamcontroller-mixes` run at
`target/evidence/streamcontroller-mixes-installed.R6Mz8k` measured independent
stereo PCM in Personal and Record across four states. Record followed the
adjusted gain, muted to silence and resumed at the gain set while muted.
Personal held the same level, and the two capture publications kept their
identities. The run used synthetic audio and a private Gio session bus.

## Native update recovery and dated backup selection — 2026-12-08

`install.sh` and direct `make install` take a full backup under the desktop
user's configuration lease before a live native replacement. A running
OpenWave or a pending restore blocks that replacement. The snapshot preserves
the version marker so first launch can still check for a version change before
loading or migrating settings. Package staging leaves the desktop profile
alone. External package managers can use `openwave --backup-before-update`
as the desktop user before their transaction.

**Configuration backups** brings manual export, archive preview, automatic
history and earlier update backups into one dark GTK dialog. Backup rows show
their saved date in local time and their size. The update section also shows
archives created at first launch after older version changes. Every preview
uses the same validation and explicit restore confirmation.

The writable-prefix CachyOS test at
`target/evidence/pre-update-install-order.y2vaZ3` verified that a held lease
blocks all destination writes, staging bypasses the login-user preflight,
and both direct `make install` and `install.sh` preserve the version marker
and write one exact schema-2 archive each. It used the real offline build and
payload copy, with dependency and toolchain provisioning stubbed. Both plugin
workers were present in the installed payload. The public command completed
against a separate profile with no desktop session.

The installed CachyOS `--case pre-update-backup` run at
`target/evidence/pre-update-backup.MxDy2n` listed both the new archive and the
older version snapshot in the dark GTK dialog. It selected the new archive by
its saved local date in a non-UTC time zone. Restore recovered all five stores
and recreated the original audio and artwork byte-for-byte. The displaced
Music level was present in the recovery archive. Recovery from a malformed
current configuration is covered in the later acceptance below.

### Soundboard repeat-playback continuity observation

The combined CachyOS run at `target/evidence/pre-update-installed.4sRRYI`
failed the existing 10 ms RMS check during native repeat playback, after the
first restored playback and its mute check passed. The retained stereo PCM
contains 12 interior gaps at 256-frame boundaries. Eleven span one quantum and
one spans two. The 1 kHz signal after each gap has a phase offset consistent
with one quantum of delay. The capture records the installed playback path
only and cannot identify which PipeWire node introduced the delay.

The final combined run at `target/evidence/pre-update-combined.R7umd4` passed
manual, automatic and pre-update recovery, including repeat playback under the
same PCM checks. The earlier capture still demonstrates an intermittent gap.

## Private Wave Cast realtime comparison — 2026-12-08

The paired CachyOS experiment at `target/evidence/wavecast-rt-ab.y76jf9mf`
used the same installed build, five lanes per direction, 48 kHz audio, a
256-frame quantum and the same vCPU for four runs. The private PipeWire and
Pulse data loops ran under normal scheduling in the controls and confirmed
`SCHED_FIFO` priority 20 in the realtime runs. The two direct lane-0 stereo
taps passed every strict PCM check in all four runs. At the receiver, 20 and
14 of 20 channels failed in the controls, and 20 of 20 failed in each realtime
run. The first CPU0 attempt stopped at the route-freshness guard and was
excluded from this comparison.

The bounded sender logs showed 48 and 46 nonterminal zero runs in the controls
and zero in the realtime runs. In the realtime runs, over 99.99% of the logged
playout-zero frames were receiver-generated. The end counters show that 5,094
and 4,655 captured blocks were withheld before the transport send while the
private peer fixture lacked a current route observation. Its observer treats
all mixer observation errors as an invalid witness. The installed controller
can retain a known route witness in the presence of unrelated graph errors, so
the fixture result does not establish a cause for desktop or physical dropouts.

With `OPENWAVE_WAVECAST_PCM_DIAGNOSTICS=1`, Wave Cast now reports route-gate
intervals with their reason, observed witness age and outcome. Missing and
stale witnesses are distinct from unavailable publication or input lanes. The
post-session log carries each affected send lane's withheld-block count and
sequence boundaries, plus exact cumulative counts when the bounded interval
history rolls over. The route guard, timing and PCM checks are unchanged.

All 16 Wave Cast runtime tests passed. A normal five-lane run at
`target/evidence/wavecast-route-normal.XeVnsY` passed all 20 receive-channel
checks. In the follow-up realtime stress run on one vCPU at
`target/evidence/wavecast-rt-ab.sw58vgkd`, both direct stereo taps again passed
while all receive channels failed. The new trace recorded four stale-witness
intervals per peer. The witness was just over three seconds old at each entry,
and the peers withheld 12,284 and 11,914 blocks before passing audio to the
transport. This identifies the immediate cause of those fixture intervals.
It leaves open why graph observations stalled under that load and whether the
installed controller encounters the same intervals.

## Recovery from damaged configuration — 2026-12-08

OpenWave can now preview and restore a valid archive when it can read the
current settings but their JSON or schema is damaged. The recovery dialog names
the affected files, shows what is saved in the selected archive and waits for
explicit confirmation. After OpenWave stops audio and verifies the preview
still matches the disk, it saves the exact original bytes in a private
`openwave-before-recovery-*` folder with a manifest. Existing Soundboard media
files stay in place. A damaged Soundboard library requires an archive that
includes Soundboard.

The durable restore journal replaces the requested stores and removes a
damaged version marker only after those writes are synced. If interrupted,
the next launch resumes the journal before loading settings or starting audio.
A malformed restore journal, unsafe file type or oversized input still fails
closed. Older restore journals remain readable.

All 775 regular Linux workspace tests passed for this recovery change. The
isolated GTK test verified cancellation and confirmation with malformed bytes.
The installed CachyOS `--case damaged-config-restore` run at
`target/evidence/damaged-config-restore-final.TsNnt7` started with corrupt
sources and version JSON. It verified the raw files and their SHA-256 manifest,
restored the five settings files and both original Soundboard media blobs, and
relaunched with a valid version marker and a live Personal route. The runtime
tests also interrupted recovery around journal publication and marker removal,
and checked that older backups leave Soundboard alone only while it is usable.

## Lower-cost route observations — 2026-12-08

The installed one-lane GTK Wave Cast case at commit `af60cd3` passed in the full
guest affinity and on one vCPU. Diagnostic runs at
`target/evidence/wavecast-ui-ordinary.qvvzpz` and
`target/evidence/wavecast-ui-pinned.SELrQ0` recorded no route-gate interval on
either endpoint. Both passed bidirectional PCM, permission and remote mixer
controls, and disconnect checks. The one-lane case did not reproduce the
five-lane stress result.

The mixer now reads the four required PulseAudio lists in one JSON `pactl list`
call, instead of opening four separate connections. It rejects a response that
omits a required array or supplies invalid or duplicate required fields. The
default-sink query and both surrounding PipeWire server-cookie and node-serial
checks remain. `observed_at` still records the start of sampling. With the
existing Wave Cast diagnostics flag, the mixer retains a bounded sequence of
snapshot, reconciliation and publication timings and emits them at shutdown.
[PulseAudio's batched list implementation](https://raw.githubusercontent.com/pulseaudio/pulseaudio/v16.0/src/utils/pactl.c)

In the paired five-lane realtime runs on one CachyOS vCPU
(`target/evidence/wavecast-rt-ab.wtwk9zgv`), batching reduced the longest
observed in-session snapshot from 2.53 s to 1.65 s. The two peers withheld
15,822 blocks with serial lists and 6,916 with batched lists. All 20 receive
channels still failed the strict PCM checks in both runs. The direct stereo
references passed.

A successful mixer pass now schedules the next poll from the start of its
verified sample, with at least 150 ms idle at the ordinary one-second
interval. Unknown or superseded passes keep the previous retry interval.
The three-second limit on Wave Cast witness age stays the same. In the
follow-up five-lane run (`target/evidence/wavecast-rt-ab.qwbk98z6`), one peer
withheld 806 blocks in three stale intervals and the other withheld none.
Ten out of 20 receive channels passed the strict checks, and both direct
stereo references passed again.

The remaining receive failures were short RMS dropouts. The receiver
recordings place them later than the final logged stale interval, within
the resolution of the buffered recording markers. The graph update alone
does not establish their cause.

The rebuilt installed one-lane GTK case passed again at full affinity
(`target/evidence/wavecast-ui-cadence-ordinary.TOo3U6`) and on one vCPU
(`target/evidence/wavecast-ui-cadence-pinned.e6HBq8`). Both endpoints retained
PCM and PipeWire traces, with no Wave Cast route gates in either run.

## Application appearance

The application settings offer Dark, Follow system and Light. Dark is the
default for new and existing profiles without an appearance preference.
Changes apply live across OpenWave, including the detached compact mixers,
and are saved with the other UI settings. The choice is available in English
and German. The same three modes are available in
[Wave Link 3's personalization settings](https://www.elgato.com/us/en/explorer/products/wave/wave-link-3-0-software-overview/#settings).

The CachyOS GTK test changed all three modes with a detached compact mixer
open. It verified the stored preference, the live palette on both windows
and that the audio routing revision stayed the same. The screenshots are
in `target/evidence/appearance-gtk.jjiXzB`.

## Add a source from its destination mix

Each matrix mix has an Add Source action for sources that have no active-level
send to that mix. Selecting a source starts a 100% send and preserves its other
mixes, including muted sends with a saved level. The chooser rechecks pending
edits when activated. This follows the mix-scoped assignment workflow in
[Elgato's Wave Link 3 overview](https://www.elgato.com/us/en/explorer/products/wave/wave-link-3-0-software-overview/#mixes).

The isolated CachyOS GTK test at `target/evidence/boundaries-integrated.wpDeDl`
checked the selected mix, preservation of existing sends, and a pending edit
that arrives while the chooser is open.

The picker uses native buttons with source names and full-name tooltips. Its
minimum width leaves room for labels independently of the mix-card button.
The GTK regression also checks the allocated width, short labels without
ellipsis, initial focus and activation without a routing change on focus alone.
In the installed smoke at
`target/evidence/mix-source-installed.lTcG1Z/installed`, choosing Music in
Record's menu published continuous stereo PCM at the expected level.
Personal kept its existing 40% send and Record stayed unmonitored.

The mix menu also offers Remove Source for existing sends. It includes muted
sends with a saved level and removes only the chosen mix connection. The
controller compares the displayed send against the current level and mute
state, then cancels the pending edit for that connection after any required
save. The focused GTK and controller tests checked that another mix's send
and its pending edits are preserved.
[Elgato's guide to removing a monitoring route](https://www.elgato.com/us/en/explorer/products/wave/double-audio-detected-in-wave-link/)

In the installed PipeWire smoke at
`target/evidence/source-removal-installed.W8zX4l/installed`, Music reached
Record in stereo after it was added. Removing the send silenced Record while
Personal continued delivering the expected stereo PCM at its original level.

An empty source-by-mix cell also has a direct Add button. It uses the same
send creation as the header picker. The controller checks the effective level
at dispatch so a newly positive send keeps its current level. Existing sends
keep their faders at zero and while muted. If the affected control has
keyboard focus, focus follows the change between the Add button and the fader.
[Wave Link's matrix routing workflow](https://www.elgato.com/us/en/explorer/products/wave/one-click-audio-routing-in-wave-link-with-stream-deck/)

The focused CachyOS GTK regressions passed for the matrix cell and the header
picker. The appearance regression passed in the same build with Dark, Follow
system and Light applied to the open main and compact windows. The native
results and theme captures are in `target/evidence/inline-mix-and-mk2.sksAaW`.
The installed fixture at `target/evidence/inline-mixer-installed.s4ew22/installed`
activated the empty Music-to-Record cell in the dark matrix. Both Record
channels delivered the expected PCM at the new level. The existing mix menu
removed the send, and both Record channels went silent while Personal kept
its original stereo level.
The same build passed the installed Audio Flow fan-out, disconnect, recovery
and recording checks at `target/evidence/inline-mixer-regression.qxVQgq/audio-flow`.

## Monitor directly from a mix

The headphones button on each matrix card selects that mix for listening. The
same action is on the mix master in compact and detached mixers. The highlight
follows the listening selection, and a compact mixer keeps its editing scope.
With a manual output, choosing an unmonitored mix moves the previous mix's
primary listening output and leaves its additional outputs in place. A mix
with its own output keeps that assignment. Smart Switch continues to use its
preferred device. [Wave Link 3 monitoring workflow](https://help.elgato.com/hc/en-us/articles/46941178829585-Wave-Link-3-0-Software-Initial-Setup)

The CachyOS controller tests cover explicit fan-out, automatic output,
preserving a configured destination and a single routing publication. The
GTK test uses a matrix and detached compact mixer to verify the shared selected
state and rejects clicks on controls for removed mixes.

The installed CachyOS run at
`target/evidence/listening-and-probe.biOBty/listen-installed` opened Record
from its matrix card and transferred the same playback device back to Personal.
PCM was silent for the empty Record mix and matched the original stereo level
for Personal. The checks passed both with a manual output and with Smart Switch.
The installed compact-window case also passed in the same staged build.

## MK.2 control change probe

`openwave-probe watch --mk2-controls` takes a read-only sample of the settings,
headphones, monitor and status blocks on supported Wave XLR MK.2 firmware.
It reports changed bytes after a complete sample and omits the identity block
from the output. The ten CachyOS probe tests covered the existing commands,
the new read sequence, firmware checks and incomplete transfers.

The dial mode remains unmapped. A physical comparison can cycle the four dial
modes using short presses while leaving all levels fixed, then check whether one
byte follows both cycles and returns to its starting value. [Elgato's Wave XLR MK.2 controls guide](https://www.elgato.com/us/en/explorer/products/wave/wave-xlr-mk2-give-your-mic-superpowers/)

When an MK.2 poll fails after connecting, the desktop now receives an unknown
device state and hardware commands pause until a successful observation.
Recovery uses the same USB owner and device incarnation. The existing
retirement rule still applies if consecutive polls fail. All seven native
device-worker tests passed in CachyOS, including rejection of a new write during
the fault and successful recovery without reopening the simulated device.

A verified settings write keeps the last independently polled status, meters
and LED values for the same USB device incarnation when its readback omits
those fields. Fresh returned LED data takes precedence. An unavailable or
replacement observation still supersedes the older telemetry. The CachyOS
controller regression covers headphone level, lighting and replacement at the
same USB address using settings blocks decoded with the MK.2 codec.

## Wave Cast timing at the receive boundary

The opt-in PCM trace now keeps the first four and newest 28 events for each
kind and lane. It counts events that rolled out of the retained history.
Receiver fill rows carry the expected packet sequence, queue depth and
replacement reason. Write-stall rows distinguish a later successful flush
from bytes still pending when the connection closes.

The CachyOS single-vCPU run
`target/evidence/wavecast-native-boundaries.dh7pp656` captured PipeWire graph
timestamps and PCM before the receive mix and at the published output.
On the two observed lanes, 40 of 49 published gaps had an equal-length
upstream gap one 256-frame quantum earlier. The app logged replacement blocks
around several of the gaps and zero pending-write stalls. The two lanes also
showed full-quantum upstream gaps without a corresponding replacement run
in the retained app history. The fixture still recorded route suspensions and
failed 16 of 20 strict receive-channel checks under observer load.

With just the native taps and the app trace
(`target/evidence/wavecast-native-callbacks.rmsz5q9u`), all four taps kept
complete PCM and clock ranges. Fourteen strict receive-channel checks failed.
The [PipeWire stream clock](https://docs.pipewire.org/structpw__time.html)
identifies where the audio passed each graph boundary.

One scored 256-frame dropout matched byte for byte before the mix, at the
published source one quantum later, and in the strict recorder. The native
callbacks carried continuous graph ticks. The retained app trace shows no
replacement run or stalled write at that time. Some low-lead observations
rolled out of its history, so playback buffering and native receive scheduling
remain possible upstream causes. On the other observed lane, two later
app-generated replacement runs appeared at both native taps with the same
length.

A prototype checked the already-queued QUIC datagrams before consuming an
empty receiver slot during an ordinary timer wake. The second prototype run
confirmed that this admitted five due packets across both peers. The installed
one-lane GTK case passed, but the prototype's runs failed 20 and 16 of 20 strict
receive-channel checks. The matching fixture with the existing receive policy
failed 14 and 10. Route-gate durations varied between runs. The prototype was
left out of the release. The evidence is in
`target/evidence/wavecast-ready-packet.hrSHwZ` and
`target/evidence/ready-packet-repeat.x9WJTL`.

## Stream restoration when closing the mixer

The CachyOS recording smoke at
`target/evidence/mix-source-installed.1Rk4QH/installed` delivered the expected
stereo PCM and then reported an occupied mixer intake when OpenWave closed.
Its final graph showed the fixture stream still linked to that intake.

The mixer now keeps the stream's original destination until it observes the
restored route. Shutdown retries within a bounded interval and takes a fresh
observation after the last move request. A fresh owner and occupancy check
still protects the intake, including active native links that lack a matching
Pulse stream row. All 69 CachyOS routing tests passed. The added cases cover a
first scan with a missing Pulse row, delayed move confirmation and an occupied
intake after repeated acknowledged moves. They verify that retries keep the
original output even when it differs from the current default.

The rebuilt installed recording smoke at
`target/evidence/source-and-shutdown.Fw8ZuQ/audio-flow-recording` delivered
stereo PCM, detected the client joining and leaving, and closed OpenWave with
the fixture sender still playing.

## Direct PipeWire playback comparison

The private CachyOS fixture compared the existing `pw-cat` playback against a
direct, nonblocking PipeWire stream. Both arms kept the existing Wave Cast
binary, pipe lead, 48 kHz stereo format, latency request and verified target
serials. The wrapper accepted only fixture playback commands and the graph
confirmed both channel links for all ten playback streams.

The first pair failed 4 strict receive-channel checks with `pw-cat` and 8 with
the direct stream. Reversing the order yielded 8 failures for each arm.
The first pair recorded more stale-witness holds on the native arm. The
direct helper also generated underrun zeros of its own. Two of its short zero
tails matched the source-monitor PCM by length and appeared one PipeWire
quantum later at the published mix. The evidence is in
`target/evidence/wavecast-native-playback-ab.ztdu7lqy` and
`target/evidence/wavecast-native-playback-ab.mke58_1o`.

A second fixture kept the audio session on CPU 1 and assigned only the two
mixer observation threads to CPU 2
(`target/evidence/wavecast-native-playback-separated-control.whcasq3w`). That
run with `pw-cat` failed 10 checks with zero withheld blocks. The corresponding
direct run failed 8, with holds on one peer. This reproduced continuity failures
during a run with fresh routes throughout. The direct playback helper remains
an experiment.
[PipeWire's raw playback code](https://raw.githubusercontent.com/PipeWire/pipewire/1.6.12/src/tools/pw-cat.c)
uses buffered reads. The fixture used nonblocking reads directly into the
stream buffer to compare that boundary.

The same CPU-isolated fixture also compared a nominal playback pipe lead of
six blocks (15 ms) and eight blocks (20 ms). Both peer binaries came from
the same copied workspace. The lead constant was the only source difference.
The valid six-block runs failed 10 and 2 of 20 receive-channel checks. The
eight-block runs failed 10, 2 and 0. One additional six-block run had an
incomplete direct reference and was excluded. All four reference channels
passed in the five valid runs. Route holds varied between runs. The default
stays at six blocks while the throughput and latency trade-off is measured.
Evidence is in `target/evidence/wavecast-playback-lead-ab.PEAMb8` and
`target/evidence/wavecast-playback-lead-repeat.Y5hfM9`.

A direct-playback run with full callback traces
(`target/evidence/wavecast-full-callbacks.3zt87nbi`) kept both routes available.
One scored gap of 128 frames matched byte for byte before the mix and at the
published source. About 10.2 ms before the source-monitor gap, the helper
recorded 1,024 bytes in its pipe for a 256-frame stereo quantum. It supplied
128 PCM frames and filled the other 128 with zeros. The zeros reached the
publication one 256-frame quantum after the source monitor. The helper's
callbacks were 4.65 ms apart at that point. The trace shows a partially filled
pipe at a normally serviced callback in this prototype.

A same-source playback-order comparison with stock `pw-cat`
(`target/evidence/wavecast-playout-order-ab.zrzH7R`) tried servicing the
receive pipes before capture and send work. Capture-first runs missed 6 and
2 of 20 receive channel checks. Playback-first missed 10 in its one valid
run. Another playback-first run had an incomplete direct reference and was
excluded. Route holds differed between runs. This comparison leaves the
production order unchanged.

A fixture-only trace of the installed PipeWire 1.6.12 `pw-cat`
(`target/evidence/wavecast-stock-callbacks.6w9fhocg`) retained the existing
blocking read and queue behavior. The two five-lane runs missed 6 and 8 of 20
receive checks. On the observed fifth lane at peer A, 512- and 256-frame gaps
matched byte for byte before the mix and at the publication in the respective
runs. Around those gaps, reads returned all 256 requested frames with at most
one zero frame per read, and buffer submissions were 16.55 and 11.81 ms apart
against a 5.33 ms graph quantum. The second trace also shows about 6.1 ms
between the end of one read and entry into queue submission. The observations
point to callback scheduling or buffer delivery near these two gaps. The cause
of the delayed queue work remains open.
[PipeWire 1.6.12 raw playback source](https://github.com/PipeWire/pipewire/blob/1.6.12/src/tools/pw-cat.c#L1570-L1577)

The installed one-lane GTK case on the same release passed bidirectional PCM,
remote mixer permission and edits, and disconnect in two private audio graphs.
That run is in `target/evidence/inline-mixer-wavecast-ui.M6e0wI/installed`.

## Shared Wave Cast route verification

The standalone peer fixture and the application controller now extract Wave
Cast endpoints from the same known, current mixer observation. An error on
another route can coexist with proven endpoints. Unknown graphs and wrong
revisions cannot supply new endpoints, and each connection still checks the
required identities and sample age before using them.

The rebuilt installed app passed bidirectional single-lane PCM, remote mixer
controls and disconnect with the shared observation path in
`target/evidence/mix-drag-wavecast-ui.IjT0mv/installed`.

The follow-up stock `pw-cat` runs in
`target/evidence/wavecast-stock-callbacks.qx8iafva` each held zero blocks at the
route gate. The original PCM criteria found 14 and 2 receive-channel failures
out of 20. The zero holds reproduce the continuity problem independently of
the fixture's former error handling. The byte-window comparison
could not tie the new instrumented lane's 256-frame gap to both mix taps.

A device-free playback prototype gave both arms a 512-frame ring filled by a
dedicated pipe reader. An alternating CachyOS run changed only the PipeWire
stream's `RT_PROCESS` flag (`target/evidence/wavecast-rt-native-tools.TRyk4J`).
The recorded thread identities confirm that flag moved callbacks off the
helper's main loop. With a 5.33 ms graph quantum, the ordinary runs logged 425
and 357 submission intervals of at least 8 ms. Both RT traces logged zero, with
maximum intervals below 6.65 ms. One RT run is callback evidence only because
its independent direct PCM reference was incomplete. The valid RT run still
failed 18 receive checks with route holds and ring underruns. The ordinary
runs failed 4 and 8. This isolates an improvement in callback timing, while
continuous five-lane PCM still needs work on input availability and route
observation. This comparison uses an experimental helper.
[PipeWire stream callback flags](https://docs.pipewire.org/group__pw__stream.html)

## Reorder mixes in the matrix

The mix title area supports dragging. A copy of the card follows the pointer,
and the highlighted edge marks the insertion point. The marker follows the
text direction. The mix menu also offers keyboard-accessible left and right
actions. The controller persists the selected presentation order.
[Wave Link 3.5 mixer reorder workflow](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)

Native GTK verified the drop marker and committed order with actual pointer
input. The geometry and appearance regressions passed in the same CachyOS
build (`target/evidence/mix-drag-gtk-release.JwLio2`). The installed dark mixer
accepted leftward and rightward pointer moves and restored the final order on
restart. Existing Personal and Record publications retained their PipeWire
identities and delivered continuous stereo during the measured first drag.
See `target/evidence/mix-drag-installed.G7JGG3/installed`.

## StreamController microphone gain for Wave XLR MK.2

The new hardware gain action sends relative commands for the selected serial
and current USB incarnation. The serialized device worker calculates the
next gain from the freshly read settings block, checks Gain Lock and verifies
the resulting gain. A late lock rejects the command and triggers a new read
on the same device owner. StreamController displays the confirmed gain and
the lock state. CachyOS verified the codec, controller, fake USB transport,
device-worker recovery and private Gio-bus tests in
`target/evidence/mix-drag-mk2-dial.8qOFoF`. Physical Deck and USB gain writes
are still outstanding.
[Elgato Wave Control](https://www.elgato.com/us/en/explorer/products/wave/wave-link-plugin-for-stream-deck/)

## Wave Cast capture-pipe timing

The opt-in PCM trace now reports when each capture lane produced a complete
media block, how many polls found no complete block, partial packet bytes,
and how often the capture burst reached its budget. The bounded gap history
keeps the session timer's measured wake lag and the packet sequence for each
retained gap. Diagnostics are emitted when the session ends and contain no
PCM samples. The native Wave Cast tests include startup, partial reads and
the retained timing context for capture gaps.

Four paired five-lane CachyOS runs kept the peer binary, receive path and
graph settings fixed while alternating the capture process's stdout buffering
(`target/evidence/wavecast-capture-stdio.UnWmrt`). The two stock runs recorded
10,370 and 10,048 completed-block gaps of at least 7.5 ms. The two unbuffered
runs recorded 2,566 and 2,303 with similar total block counts. The stock runs
missed 14 and 0 of 20 receive-channel checks. Both unbuffered runs passed all
20. Route holds differed between runs, so these results establish the capture
cadence improvement while leaving broader continuity under load open.

Wave Cast now tries `stdbuf -o0` for raw capture when a bounded `pw-cat --help`
probe confirms the combined invocation. Older `pw-cat` builds and installations
without the wrapper use the usual direct command. The wrapper scopes its
buffering control to stdout capture.
[PipeWire raw capture](https://github.com/PipeWire/pipewire/blob/1.6.12/src/tools/pw-cat.c#L1569-L1604) · [GNU Coreutils stdout buffering](https://manpages.debian.org/trixie/coreutils/stdbuf.1.en.html)

The compiled release selected unbuffered raw capture on all ten send lanes
in the default private test and buffered raw capture when the wrapper was
disabled in the sandbox (`target/evidence/wavecast-capture-production.nUbhWf`).
It recorded 3,605 and 10,362 capture gaps respectively for roughly 53,000
blocks in each run. These trials missed 12 and 6 receive-channel checks.
Failed mixer snapshots removed the route witness in both modes. The capture
improvement and the remaining graph-observation failures can be measured
independently.
The installed one-lane GUI test passed bidirectional PCM, permission changes,
remote mixer edits and disconnect at
`target/evidence/mute-controls-wavecast-ui.wZ9yet/installed`.

## Muted mix cards

The matrix header and compact master card mark muted mixes with OpenWave's
existing channel mute color. The named mute toggle also exposes its native
pressed state. The indicator follows the visible toggle, including while
the next graph observation is pending. The CachyOS GTK regression exercised
both surfaces in Dark and Light and checked a return to the unmuted style.
[Wave Link 3.5 mixer release notes](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)

The staged CachyOS app showed the muted Record card, published silence for
Record, then restored the expected stereo level on unmute. Personal stayed
audible and both PipeWire publications kept their identities throughout.
See `target/evidence/mute-controls-installed.M2KJUo/installed`.

## StreamController microphone mute for Wave XLR MK.2

The dedicated mute action targets the selected serial and current USB
incarnation. It reverses confirmed microphone mute and accounts for previously
accepted mute requests. The existing source-group handover still governs any
unmute. The Deck label changes when the hardware state is confirmed. Physical
Deck input and the actual USB write remain to be verified.
[Elgato Wave Control](https://www.elgato.com/us/en/explorer/products/wave/wave-link-plugin-for-stream-deck/)

The native controller tests checked stale device identities, grouped unmute
handover, and both mismatches between confirmed hardware mute and saved
channel mute. The seven private Gio tests passed in the rebuilt CachyOS
release at `target/evidence/mute-controls-gtk.yNPq2J`.

## Send sliders in the matrix

Each mix menu can hide its inline send sliders. The cells still show the
level and mute state. The percentage button opens the slider for that send.
The option is saved by mix identity. If saving fails, the menu returns to
the stored setting.
[Wave Link 3.5 mixer release notes](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)

The GTK regression opened the slider through the percentage control on a
muted send and checked recovery after a rejected preference update. A
controller test verified persistence without a routing edit. The CachyOS
release passed 807 workspace tests and five focused GTK cases, including
appearance checks. The staged application passed Audio Flow, compact
windows, public StreamController mix actions and bidirectional Wave Cast.
See `target/evidence/mix-faders-clipguard-native.qFeYta`.

The installed dark matrix test opened the hidden send slider by keyboard,
changed a muted send from 40% to 63%, restarted the app and restored the
inline slider through the mix menu. Both the send level and the display
preference survived the restart. See
`target/evidence/matrix-faders-installed.lY4UEG/installed`.

## StreamController Clipguard for Wave XLR MK.2

The Clipguard action uses the selected device serial and active USB
incarnation. The label follows confirmed hardware state. The existing
validated 1.0.15 firmware layout enables the action. Physical Deck input
and a Clipguard write on the actual device remain to be verified.
[Elgato Wave Control](https://www.elgato.com/us/en/explorer/products/wave/wave-link-plugin-for-stream-deck/)

The simulated controller checked stale device identities and consecutive
requests before confirmation. Eight private Gio tests passed in the same
CachyOS run, including the typed Clipguard action and confirmation-only
status.

## Recovery after a PipeWire identity change

Two instrumented runs identified PipeWire nodes disappearing between the
opening and closing graph samples. They included external recorder nodes
and Wave Cast capture and playback streams.
See `target/evidence/wavecast-native-playback-separated-control.m_27onua`
and `target/evidence/wavecast-native-playback-separated-control.k7qrleka`.

The mixer immediately withdraws its route observations after an identity
error and schedules one complete verification after a short idle. If that
verification also fails, it resumes the ordinary polling interval. The
full graph and identity checks apply to every observation.

The routing regression passed all 70 tests. In two private CachyOS runs with
five lanes in each direction, all 20 receive-channel PCM checks passed in
each run. Identity failures were still visible in the traces, including
during teardown. Eight subsequent polls started after 150–151 ms of idle.
One failed retry returned to the one-second idle, as did all 11 comparable
baseline transitions. Four diagnostic baseline runs missed 14, 12, 14 and
0 of 20 checks. In one patched run a slow successful sample still let
route evidence expire. Earlier PCM gaps have also reproduced with fresh
route evidence. Broader timing and physical two-computer validation remain
open.
See `target/evidence/wavecast-snapshot-recovery.i2gNCp` and
`target/evidence/wavecast-native-playback-separated-control.pcprlath`.

A follow-up moved one stock playback process between a shared CPU and a
separate CPU. Three trials had complete direct PCM references. The traced
lane had no queue gap of 8 ms or longer in those three trials. In one
separate-CPU trial both channels of the lane still failed their PCM checks,
and two full playback reads already contained silence. No reported route
hold overlapped that callback window. The fourth trial had an incomplete
direct reference and supplies callback timing only.

On the failing traced lane, the receiver emitted 360 silent frames while
its queue was empty at sequences 4302 through 4304. The same span appeared
in the pre-mix tap, the published mix and the strict recorder. The stock
playback process queued its buffers at the usual cadence during that span.
The reason those datagrams were unavailable at playout remains open.
See `target/evidence/wavecast-stock-consumer-affinity.aeow55zy`.

## Wave Cast packet provenance

Set `OPENWAVE_WAVECAST_PACKET_TRACE=4:4000:1000` on both peers before a
test to record the fifth lane's sequences 4000 through 4999. Lane numbering
starts at zero and the trace accepts up to 8192 consecutive sequences.
It records timestamps and decisions and writes the trace to standard error
when the session ends.

Match a sender's capture and Quinn offer to the other peer's receipt or
concealment by lane and sequence. A successful offer identifies when Quinn
accepted the datagram. The receiver timestamp identifies when the app
processed it. A concealment row includes the receiver's queue depth and
whether its timer skipped the pre-playout drain, found it idle or exhausted
its budget. On separate computers, interpret time differences within each
peer's monotonic clock. The trace contains packet metadata only.
[Quinn datagram API](https://docs.rs/quinn/0.11.12/quinn/struct.Connection.html#method.send_datagram)

Two private one-lane CachyOS trials passed their scored stereo checks. In the
trial with an 85 ms delay increase, nine packets toward the impaired receiver
had matching Quinn offers, concealment decisions and first reads classified
as late. The five-lane run failed four receive-channel checks and revealed
two distinct conditions on the traced lane. One sender discarded packets
while its route evidence was unavailable. The opposite receiver had earlier
rejected a contiguous burst beyond its full initial receive window.
See `target/evidence/wavecast-packet-native-trials.zLwd7m`.

## Source actions from the matrix

Right-click a channel card in the matrix to open its actions. The menu
offers removal with the same confirmation dialog as the card button.
The existing actions button also opens the menu from the keyboard.
[Wave Link 3.5 release notes](https://help.elgato.com/hc/en-us/articles/52924923512977-Elgato-Wave-Link-3-5-Windows-Release-Notes)

The isolated CachyOS GTK test used real X11 pointer input, cancelled the
removal once and then submitted a single command for the confirmed channel.
The staged release passed the focused appearance, matrix fader and mix drag
tests in the same run. See
`target/evidence/wavecast-packet-context-native.0D7l3d`.

The installed app opened the Music card's menu with an X11 secondary click.
Cancel preserved both Music sends. Confirmation removed Music and its sends,
and Voice was still present. See
`target/evidence/wavecast-packet-source-menu.s9L0MO/installed`.

## Wave Cast startup receive window

During the first pre-roll, a full receive window can now advance by one
position when the incoming sequence immediately follows all buffered
packets. This retains the newest contiguous audio during a slow playback
start. The core regression crosses sequence wraparound and checks the
retained audio, duplicates, retired packets and packets beyond the edge.

A private CachyOS comparison withheld one playback reader for about 320 ms
in each arm. The baseline rejected 74 incoming packets at a full receive
window and later concealed sequences 32 through 63. The candidate kept
admitting contiguous packets and reported zero of those startup
concealments. Both arms passed their later scored stereo windows.
See `target/evidence/wavecast-startup-skew.hm7cejdx`.

The traced lane accepted its initial contiguous burst in the candidate's
five-lane run. Six of twenty PCM channel checks still failed
on other lanes. The trace also recorded a route-evidence interruption after
the scored window. See
`target/evidence/wavecast-packet-provenance.8dsnjvhk`.

A second five-lane run traced the second lane and failed two of twenty
scored channel checks. The affected recording contained a 256-frame gap.
This lane's trace also recorded a late packet and a low playback-pipe
level. The cause of the recorded gap remains undetermined.
The installed one-lane GUI smoke verified bidirectional stereo, remote
mixer changes and disconnect with the startup correction. See
`target/evidence/wavecast-startup-final.sj08cJ`.

### Standing receive latency and CPU contention (2026-12-10)

Native CachyOS runs on a 32-thread host passed ten of ten five-lane runs with
no concealment. Adding 32 busy loops at the same niceness reproduced the
failures: three of five runs missed PCM checks. PCM diagnostics showed failing
lanes holding 27–28 of 32 receive slots for the whole run. Latency gained while
the playback pipe started never drained, because sender and receiver run at
the same rate. Each capture burst then exceeded the window, and the rejected
packets later played as silence.

The receiver now tracks the shallowest queue depth over each second of
playout. When that minimum still exceeds the eight-packet pre-roll by four or
more packets, it discards the excess once from the oldest end. The new
`trimmed` lane counter reports these packets.

pw-cat runs its stream and pipe I/O on one ordinary thread. The Wave Cast
engine thread and its pw-cat helpers now request `SCHED_FIFO` priority 10
within `RLIMIT_RTPRIO`, below PipeWire's data loops. If that limit is
unavailable, they fall back to nice −11 within `RLIMIT_NICE`.
`SCHED_RESET_ON_FORK` keeps later children at normal policy. The isolated
smoke now loads `libpipewire-module-rt` and gives its fixture sources and
recorders the same priority when the limit allows it. Without a limit, both
behave as before.

Under the same contention, 20 of 20 runs passed with both changes. With the
trim alone, 9 of 10 passed. Ten uncontended runs also passed and no longer
showed concealment. Evidence is under `target/evidence/wavecast-load-trim.*`,
`wavecast-load-final.*`, `wavecast-load-noprio.*` and `wavecast-idle-trim.*`.

## dBFS meters and application icons — 2026-12-10

Mixer meters now draw on a logarithmic −60..0 dBFS scale instead of linear
peak magnitude, where ordinary speech filled only a few percent of the bar.
The bar rises instantly, falls at 24 dB/s and keeps a peak marker for 1.2 s
before it falls at 36 dB/s. Green, yellow and red zones change at −18 and
−6 dBFS. Matrix rows, mix headers, compact strips and the compact master share
one widget, which only animates while a level is still decaying. App sources
whose stored icon is a generic symbolic placeholder show the installed desktop
application's own icon, found by desktop id, executable or name; a chosen
non-symbolic icon is kept. Ballistics and scaling have unit tests; the
ignored GTK matrix tests pass, except the two that need private X11 tooling.

## Wave Link 3.5 mixer behaviour reference — 2026-12-10

Recorded from Wave Link 3.5.0.5259 for Windows (decompiled view models and
app logic; behaviour facts only, no vendor code). OpenWave follows these
unless noted.

- **Layout.** Channels are rows, mixes are columns; each crossing is a cell
  with its own level, mute and post-fader L/R meter. Channel rows and mix
  headers also meter. Meters are peak-based with a −60 dB floor.
- **Channels.** A channel is one input device or any number of apps. Each
  app belongs to exactly one channel; adding it elsewhere moves it. Apps in
  no channel keep the system default output and are not routed.
- **Creating a channel.** One searchable list, ordered: hardware devices,
  Wave Cast peers, soundboard, active apps, suggested apps (ever active or
  catalogued), installed apps, then apps to transfer from another channel.
  Choosing an app creates a channel named after it immediately. An empty
  channel takes its name and glyph from an icon choice (Music, Browser,
  System, Game, SFX, Voice chat). New channels join no mix; clicking an
  empty cell routes them ("Click empty cell to route channel").
- **Channel row.** Without a chosen icon, a stack of up to three member app
  icons plus "+N"; apps that are not playing are drawn at 30 % opacity. No
  app list in the subtitle; warnings only (device unavailable, hardware
  mute, feedback loop). Context menu: Delete. Effects button always shown.
- **Cells.** Inactive cells keep no persisted level. Removing a cell is a
  hover close button; the "…" menu holds ducking, low-latency monitoring
  and delete. Sliders show by default (`AlwaysShowSliders` per mix).
- **Mix header.** Icon, name, meter, "Listening" when it feeds the main
  output, output count and mute warnings. Master level, mute and outputs
  live in the mix dialog, not in the header. Assigning an output to a mix
  removes it from any other mix. Max 5 mixes; at least 1.
- **First run.** Mixes Personal, Stream and Chat. A "System" app channel
  becomes the system default output and feeds Personal. Wave microphones
  are added automatically and feed Stream and Chat, not Personal.
  OpenWave's defaults remain Personal, Chat and Record, with no System
  channel; a newly found Wave mic feeds every mix except Personal.
- **Limits.** 8 software or non-Wave channels, 4 Wave inputs, unlimited
  apps per channel. Channel Boost is 0–12 dB (XLR Pro hardware mixing).

## Cross-check against Wave Link 3.5 code — 2026-12-10

A pass over the decompiled Wave Link 3.5 mixer, outputs, effects and
device code against OpenWave changed the following to match Wave Link:

- **Listening.** Choosing a listening mix moves the main output device into
  it, in front of the outputs the mix already has. Smart Switch replaces
  only the main device and keeps the mix's other outputs. With no preferred
  device connected it falls back to automatic choice instead of silence.
  Moving the Smart Switch device into another mix moves the listening mix.
  Turning Smart Switch on with an empty list starts it with the current
  device. Smart Switch is managed only from the listening controls, not
  from each mix menu.
- **Sends.** A send is in a mix while it exists, whatever its level. A send
  at 0 % can be removed, keeps its muted route open and is reported by Audio
  Flow as routed. Removing and re-adding a send in one session restores its
  level and mute. Muting a send that is not in the mix does nothing.
- **Channels.** An app belongs to one channel; binding it elsewhere moves
  it. The app pickers offer "Move from another channel". The soundboard
  can be created as a channel. A channel icon picked by the user is kept
  instead of the app icon stack.
- **Meters.** Channel meters are post-fader, and every send has its own
  post-fader meter.
- **Outputs.** Output devices report volume and mute. A mix shows Wave
  Link's four output warnings, and Audio Flow lists muted outputs, muted
  sends and channels in no mix (also when idle). The output picker lists
  free devices first and names the mix that holds a device.
- **Effects.** The FX button is highlighted while any effect processes the
  channel. The VST dialog lists installed VST3 bundles, and duplicate
  effects are numbered "Name (2)".
- **Wave Cast.** Local edits cannot route a received channel back into a
  mix sent to the same peer while a session runs.
- **Compact mixer.** A view of one mix lists only its channels; the
  horizontal compact mixer keeps its own mix choice.

Intentional differences that remain:

- The mix master fader stays in the matrix header as well as Wave Link's
  per-mix controls; Wave Link has it only in the mix dialog.
- Renaming a mix keeps the published PipeWire device name, so OBS and
  Discord setups do not break.
- There is no global "main output device"; clicking the listening mix
  again does not remove its device.
- Faders use wpctl's cubic volume scale (50 % ≈ −18 dB), not Wave Link's
  linear −60…0 dB map.
- No fixed limits of 8 software channels, 4 Wave channels or 5 mixes.
- VST bypass and order changes apply with the Apply button, because each
  change rebuilds the filter chain.
- Ducking and Channel Boost are XLR Pro features in Wave Link and are not
  offered for the Wave XLR MK.2. Voice Focus is proprietary.

Static reading of Wave Link 3.5's `waveapi.dll` and its key table settled
two MK.2 items (details in `docs/protocol.md`):

- High Power Mode is the headphone block's `hiz_enabled` bit, shown without
  inversion. OpenWave's earlier inverse mapping was wrong and is removed.
- Headphone output mute is headphone block byte 1 bit 0. The device sidebar
  now has a switch for it.
- The monitor crossfade stores the microphone's self-monitoring share: raw 0
  is PC only. The Mic/PC label and the double-monitoring check now follow
  this direction.

Still open: Inline Boost Compatibility (its field exists only in a schema that
conflicts with the verified MK.2 layout), and phantom-power mute state. The LED
mute colour (`/mute_background`, LED block offset 3) is now editable. The monitoring options "Linear" (routing byte 1) and "Monitor with
effects" (routing byte 2) are now switches in the headphone group.

### Routing after an unclean exit — 2026-12-10

A killed or crashed OpenWave left its runtime mix and channel sinks in
PipeWire. The next start refused those sinks as unproven and built no routes:
the mixes existed, but no channel reached them and apps stayed on their old
outputs. OpenWave now records the owner token of each runtime sink in
`$XDG_STATE_HOME/openwave/sink-owners` before creating it. A later process
adopts only sinks carrying a recorded token; a same-name sink with another
token stays foreign. SIGTERM, SIGINT and SIGHUP now take the normal shutdown
path, and a failed cleanup no longer blocks the exit indefinitely.

Exclusive channel groups now apply to microphone (device) channels only. A
drop on the middle of a row could previously group an app channel with a
microphone, so unmuting one muted the other. App channels lose such a group
on the next change, and the channel dialog offers the group field only for
microphones.

### Default device lock, hidden channels and in-fader meters — 2026-12-10

**Default device lock.** Wave Link's `AudioDeviceManager` keeps
`LockDefaultOutputDevice`/`LockDefaultInputDevice` with a preferred device for
each direction. When the system default changes while a lock is on and the
preferred device is present, it switches the default back. OpenWave stores the
locked node names as `locked_default_output`/`locked_default_input` in the
preferences and offers them in the settings group. While a lock is set, a
runtime worker compares `pactl get-default-sink/source` every 700 ms and
restores the locked device when it is present. A disconnected locked device
stays selected and takes effect again when it returns. OpenWave's own nodes
cannot be locked.

**Hidden application channels.** On Windows, Wave Link's channels are
ordinary output endpoints that every program lists. OpenWave now creates
application channels with the media class `Audio/Sink/Internal`. pipewire-pulse
lists only `Audio/Sink` nodes, so desktop volume panels and the output pickers
of other programs no longer show the channels. Their ports, monitor ports and
volume stay available to OpenWave. Because Pulse cannot move a stream to a
node it does not list, OpenWave sets the stream's `target.object` metadata and
WirePlumber links it. Pulse reports such a stream with the invalid sink index;
the graph observation reads the channel from the stream's links instead.
Channels created visible by an earlier version are recreated hidden. Mix sinks
stay visible.

**Meters in the faders.** Like Wave Link, the source, send and mix faders now
draw the level inside the fader track instead of in a separate bar. Right-click
on a send offers "Remove from mix" directly.

### Device page sections — 2026-12-11

Wave Link 3.5's `ElgatoDevicePropertiesVisibilityViewModel` splits the device
page into a microphone section, a hardware effects section
(`ShowHardwareEffectsSection`), headphones, self-monitoring options
(`ShowSelfMonitoringOptions`: `MixerMode`, `MixInputsSourceSelect`), a
general section (dial function) and LED sections. The OpenWave sidebar now
follows that split: gain, mute, Clipguard, low cut, phantom power, gain lock
and calibration under Microphone; expander, compressor and Voice Tune under
Hardware Effects, with the dynamics parameters folded under each switch; the
Mic/PC balance with Linear and With-Effects under Self-Monitoring; and the
dial mode under General.

Channel effects with Clipguard on produced no audio at all: the filter chain
named the swh limiter by its file name instead of its LADSPA label
(`fastLookaheadLimiter`), so PipeWire refused the whole filter and the
microphone vanished from every mix, including self-monitoring through the
Personal mix.
