# Elgato Wave control protocol

This is an engineering reference for the profiles enabled in OpenWave, derived from reverse engineering rather than a vendor specification. It describes implemented offsets, not a physical-validation certificate. The exact profile table is [`openwave_core::profiles::PROFILES`](../crates/openwave-core/src/profiles.rs); [`openwave_core::protocol`](../crates/openwave-core/src/protocol.rs) validates and encodes supported fields, and [`openwave_runtime::device::VendorDevice`](../crates/openwave-runtime/src/device.rs) owns native USB transfers. See [hardware support](hardware-support.md) for the exact PID scope and cautions.

## Transport and ownership

The legacy `007d` and `0070` configuration protocols use USB Class control transfers on endpoint 0:

| Field | Read | Write |
|---|---|---|
| `bmRequestType` | `0xA1` (class/interface/IN) | `0x21` (class/interface/OUT) |
| `bRequest` | `0x85` | `0x05` |
| `wValue` | Block selector | Block selector |
| `wIndex` | `0x3303` | `0x3303` |

Wave Link's `0x3300` addresses interface 0, owned by Linux's `snd-usb-audio`. The legacy profiles use `0x3303`, retaining the protocol's `0x33` prefix while targeting interface 3. OpenWave does not detach the audio driver for these transfers. The `00c7` Dock uses the separate vendor protocol below; neither dialect is a guarantee that arbitrary transfers cannot disrupt hardware.

Only one process should own vendor transfers to a unit. A competing GUI, diagnostic collector or probe can produce `-EIO`/read failures. Quit OpenWave **including its tray process** before probing or using diagnostics with `--device`. Native vendor-control clients acquire `Lease::vendor_control`; the lease does not make an unrelated third-party client safe to run concurrently. Within the runtime, `DeviceManager` gives each captured `UnitId` a serialized queue for polling and writes. Selection changes cannot retarget queued work, and retirement drains the queue before disconnect. This ownership must not be bypassed by another USB client.

Writes are whole-block read-modify-write operations: read the profile's config, patch a supported field, write the block. Preserve all other bytes. No offset is safe merely because a similarly named product uses it.

## Blocks and encodings

### Applying an accepted MK.2 calibration gain

`VendorDevice::apply_calibration_gain` is the guarded application primitive;
it is selected by the calibration dialog's explicit microphone-gain action. It accepts only the supported
MK.2 firmware, a 0..80 dB candidate and an unmuted input reference. It rereads
the device and refuses changed gain/mute/phantom state or an enabled/unknown
device gain lock. Only byte 0 of settings block 4 changes; the full settings
block is read back and compared before success is returned. Unchanged gain
causes no write. Failed writes, short acknowledgements and readback mismatch
are reported without blind retry or rollback. `DeviceSetting::CalibrationGain` now routes this operation through the existing
incarnation-scoped device queue and completion event. It cannot be encoded by
the ordinary config patcher or combined with other settings; admission rejects
invalid references rather than clamping them. The controller applies its gain-
lock preference even if selection changes. The sidebar can project its pending
gain like an ordinary gain edit. The calibration dialog offers microphone gain separately from software effects
and defaults to keeping the current settings. Gain acceptance submits only this
verified device operation and discards the old measurements. Command completion
waits for the device result; software effects are not saved by this action. No physical gain write was performed for this implementation.

### MK.2 USB capture tap diagnostic

`openwave-probe capture-tap` reads the Wave XLR MK.2 identity and then the
six-byte monitor block (`0x0001`). Decoding is limited to firmware 1.0.15 or
newer in the 1.x family. Byte 4 bits 0..1 select capture before hardware DSP
(`0`), after hardware DSP (`1` or `2`), or an unknown selection (`3`). These
wire facts follow the [pinned OpenXLR measurement notes](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/WaveXlrMk2Device.cs).
The probe makes no writes, omits serials and produces no state on incomplete
reads. Other profiles are rejected before USB access. It does not interpret
the other bits or change the monitor mix.

The normal configuration poll also publishes this firmware-gated observation
as `DeviceState.usb_capture_tap`. The read-only Device status panel shows the
same before-DSP, after-DSP selector, or unknown label; the full opt-in device
diagnostic includes it beside the existing configuration dump. These displays
reuse the monitor block already read for the configuration and add no USB
write option or monitor-source control. Selectors 1 and 2 are not presented as
separate DSP/VST monitor points: that meaning has not been established.

This diagnostic does not establish a raw Auto Gain session: selecting a
PipeWire hardware node alone does not bypass the onboard DSP. Temporary tap
selection still needs serialized ownership, verified restoration on success
and cancellation, and physical audio validation. No user-facing tap setter is exposed.

The runtime has a `VendorDevice::with_raw_capture` transaction used by
calibration for exactly bound MK.2 inputs. It refuses unknown selector 3 and unmeasured
models/firmware, verifies the temporary raw selection before calling the capture
function, and restores after success, error/cancellation or panic. Restoration
reads the block again and changes only the tap bits, retaining monitor movement
and unrelated flags. Failed initial writes also enter restoration because an
acknowledgement failure does not prove that the device stayed unchanged. A
conflicting external tap change is reported rather than overwritten. Failed
restoration suppresses successful capture results; it cannot guarantee recovery
from an unplugged device. The owner must keep the callback bounded and cancellable.
No physical tap writes have been performed as part of this implementation.

`DeviceCaptureClient` submits the bounded capture operation to the existing
incarnation-scoped device queue. The owner performs tap switching, capture and
restoration before processing another setting or poll. Retirement signals the
active capture's cancellation flag; queued captures are cancelled without USB
access. The caller waits for cleanup even after cancellation, and restoration
errors are not replaced with a successful or merely cancelled result. The calibration controller captures the exact serial-matched device incarnation
at session start and passes it through the worker to this queue for each noise
and speech measurement. A changed binding expires the session. An input identified by USB vendor/product IDs as a Wave XLR MK.2 is refused
when no unique serial-matched device owner is available; it cannot silently
fall back to the host-only path. Other inputs retain their existing host capture
path. Missing USB metadata is not evidence that an unbound device has a raw tap. Measurements and restoration errors
return through the calibration worker; cancellation cannot mask a restoration
failure. The session records observed gain, mute and phantom state; changes or
unavailable settings expire it, including changes later reverted. The USB owner
also receives the session input reference with each queued request and rejects a
fresh USB state that differs before any tap write or recording. It reads input
settings immediately before and after each successful capture
and rejects changed or unreadable settings while still restoring the tap. A
muted input cannot start capture. These are endpoint/observation checks, not a
guarantee against a physical knob change and reversal entirely between reads.
No hardware gain lock is temporarily asserted. Onboard DSP proposals and
physical acoustic equivalence remain unverified.

All multibyte fields below are little-endian.

| Block | `wValue` | `007d` length | `0070` length |
|---|---|---|---|
| Config | `0x0000` | 34 bytes | 16 bytes |
| Meter | `0x0001` | 10 bytes | 8 bytes |
| Device info | `0x000A` | 51 bytes | 64 bytes |

The meter begins with two unsigned 32-bit raw levels; their PCM normalization is unverified. Native UI meters use captured PCM instead of treating these vendor integers as linear gain. Device-info API version is at bytes 0–1. XLR-profile firmware is at 6–8 and serial at 27–46; Wave:3 firmware is at 21–23 and serial at 36–47.

### Wave XLR: `0fd9:007d`

| Offset | Type | Field |
|---|---|---|
| 0 | uint16 | Gain: raw / 256 dB; maximum `0x5000` (80 dB) |
| 4 | byte | Mute: `1` muted, `0` live |
| 6 | byte | 48 V phantom: `1` on, `0` off |
| 9 | int16 | Headphone level: raw / 256 dB; zero is unity |
| 14 | byte | Knob mode: `2` selects headphone volume |
| 33 | byte | Low impedance mode: `1` on, `0` off |

This layout does not apply to the `00b6` Wave XLR MK.2 or the `00c7` Dock MK.2 described below.

### Wave:3: `0fd9:0070`

| Offset | Type | Field |
|---|---|---|
| 0 | uint16 | Gain: raw / 256 dB; maximum `0x2800` (40 dB) |
| 4 | byte | Mute: `1` muted, `0` live |
| 7 | int16 | Headphone level: raw / 256 dB |
| 10 | uint16 | Microphone/PC mix: raw / 256 percent; maximum `0x6400` (100%) |
| 12 | byte | Dial mode: `1` gain, `2` headphones, `3` monitor mix |

No phantom or low-impedance offset is defined for Wave:3. All unlisted bytes remain unknown/reserved.

### Wave XLR MK.2 / XLR Dock MK.2: `0fd9:00b6` / `0fd9:00c7`

The Wave XLR MK.2 device gain lock uses settings byte 2 bit `0x08`, exposed only
with the verified 1.0.15-or-newer 1.x layout. Its setter changes only this bit;
older firmware used it for Clipguard and is refused. This follows the pinned
OpenXLR wire observations linked below, which describe blocking USB volume gain
changes. The separate OpenWave gain-lock preference still guards application
edits. The device bit is polled and explicitly controlled, not automatically
asserted at connection. Scenes save an observed lock value and recall it only
when the connected unit reports support; legacy scenes leave it unchanged.
Local physical behavior and interaction with direct vendor gain writes remain
unverified.

The Wave XLR MK.2 uses vendor request `0x01`, `wIndex=0x0203`, and the same documented settings, headphone and monitor blocks as the Dock. The Dock detects between its `0x0103` and `0x0203` banks; the Wave XLR MK.2 uses the fixed bank. OpenWave independently implements these wire facts; no upstream implementation code is included.

Reads use `bmRequestType=0xC1`, writes use `0x41`, and both use `bRequest=0x01`. The `wValue` selects a block; `wIndex` is the bank. Only vendor interface 3 is claimed, without driver detach, alternate-setting changes or device reset.

The 2026-12-08 transport correction makes the real libusb write path use request
`0x01` for both MK.2 models. Previously Wave XLR MK.2 incorrectly fell through
to the legacy request `0x05`. A regression now exercises the setup builder used
by both libusb directions, with literal expectations for all four profiles,
block selectors and both Dock banks. All 32 Linux device transport tests pass;
this does not establish physical MK.2 write/readback or acoustic behavior.

| Block | Selector | Exact length | Implemented fields |
|---|---|---|---|
| Input settings | `0x0004` | 38 bytes | Byte 0: integer gain, 0–80 dB. Byte 1: mute bit 0, phantom bit 1 |
| Headphones | `0x0005` | 2 bytes | Byte 0: attenuation in quarter-dB steps, 0–240 (0 to −60 dB). Byte 1: output mute bit 0, high-impedance mode bit 1 (OpenWave's protocol state names this `low_impedance`) |
| Hardware monitor mix | `0x0001` | 6 bytes | Byte 0: 0–200, PC-only to microphone-only (the microphone's self-monitoring share) |

Connection reads all three blocks at `0x0103`, trying `0x0203` only after a stall or incomplete block. Each bank must answer every exact length; otherwise the handle closes and no writes are enabled. Other errors propagate rather than authorizing another bank. A USB I/O read error gets one retry on the same bank, based on upstream observations during streaming. Writes are never automatically retried. The chosen bank is fixed for the connection and detected afresh after reconnect. Complete-length reads are a necessary admission check, not independent proof of an unknown firmware layout.

Production controls read all three blocks, preserve every unmodified byte/bit, and write only blocks changed by the requested settings. No commit command is sent. A batch spanning blocks is serialized but not hardware-atomic: if a later transfer fails, earlier writes may have succeeded and the next poll observes the actual state.

For Wave XLR MK.2 only, settings byte 1 additionally exposes Low Cut (`0x10`), Expander (`0x20`), Voice Tune (`0x40`) and Compressor (`0x80`). Byte 10 holds Voice Tune strength; writes are limited to 0–100 without changing its enable bit. This wire-field mapping is recorded in [OpenXLR's MK.2 implementation at revision 7f2f512](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/WaveXlrMk2Device.cs). OpenWave independently implements the field and tests preservation of the rest of the block. Strength has not yet been tested on the local physical unit; the four enable bits have passed write/read-back/restoration checks, not acoustic validation.

Wave Link labels the Wave XLR MK.2 headphone option **High Power Mode**. Wave Link 3.5 maps that toggle directly to the device field `/output/headphone1/hiz_enabled`, without inversion: High Power on sets byte 1 bit 1. OpenWave earlier showed the inverse, based on the 3.0.0 release note about an inverted toggle. The 3.5 code supersedes that inference, so OpenWave now shows the bit as stored. The release note describes a fixed Wave Link UI bug, not the wire polarity. This is a mapping from Wave Link's code, not an acoustic measurement.

For MK.2 firmware 1.0.15 and later in the 1.x family, settings byte 2 bits `0x06` hold the limiter mode. Enabling Hardware Clipguard writes mode 0. Disabling it writes mode 2 (hard clip). All other bits, including gain lock (`0x08`), are preserved. An earlier mapping from the pinned OpenXLR source used `0x18` and `0x04`. The Wave Link schema and a physical check below replaced it. Firmware is read from identity block 0 (117 bytes), version bytes 5–7, and cached for the connection. Older, unknown, malformed or different-major firmware does not expose this control. On the local unit, this encoding has passed write, readback and restoration. Its acoustic behavior remains unverified.

#### Headphone and routing blocks in Wave Link 3.5

The same `waveapi.dll` field descriptors give the layout of the 2-byte headphone block (`/output`):

| Byte | Bits | Wave Link field |
|---|---|---|
| 0 | all | `headphone1/volume` |
| 1 | 0 | `headphone1/mute` |
| 1 | 1 | `headphone1/hiz_enabled` (High Power Mode on the MK.2) |
| 1 | 2 | `headphone1/limiter_bypassed` |

Both device schemas that carry a headphone output agree on these bits. OpenWave exposes the output mute for the vendor-block profiles. It preserves the other bits. The limiter bypass bit is documented only.

The 6-byte monitor block `0x0001` is Wave Link's `/routing` block, one byte per field:

| Byte | Wave Link field | Notes |
|---|---|---|
| 0 | `mixer/crossfade` | Microphone/PC monitor balance, 0–200 (`DirectMonitorVolume`). 0 is PC only |
| 1 | `mixer/mode` | `MixerMode` |
| 2 | `mixer_inputs/source_select` | 1 = post-DSP, 2 = post-VST ("include VST effects in direct monitoring") |
| 3 | `hw_outputs/source_select` | Hardware output source |
| 4 | `usb_outputs/source_select` | USB capture tap; bit 2 also carries `usb_outputs/limiter_bypassed` |
| 5 | `ui_mic_meter/source_select` | Microphone meter source |

Wave Link marks the Wave XLR MK.2, XLR Dock MK.2 and Wave:3 MK.2 with `IsMicPcMixInverted`. For them its self-monitoring slider equals the crossfade value, and it treats any value above 0 as active direct monitoring. Raw 0 is therefore PC only and 200 is microphone only. Earlier OpenWave labels assumed the reverse. OpenWave now labels the vendor-block slider this way and warns about double monitoring only above 0. Legacy profiles keep their previous direction. Byte 4 matches the capture-tap selector described above. OpenWave writes byte 0 (monitor balance), byte 1 (Wave Link's "linear" option: mode 0 is linear) and byte 2 ("monitor with effects": 2 post-VST, 1 post-DSP), and preserves the other bytes. A Wave XLR MK.2 on firmware 1.0.15 reported the block as `00 01 02 03 02 00`: PC-only balance, non-linear mode, effects included.

Wave Link reads Inline Boost (`IsXLR1DetectionOff`) from `/input/xlr1/mic_detection_disabled`. Only the `xlr1` schema has this field. It places it at settings-word bit 13, with gain lock at bit 10 and the limiter at bits 11–12. That conflicts with the physically verified MK.2 1.x layout below, so the `xlr1` schema belongs to another firmware or device. OpenWave does not expose Inline Boost until a unit with that layout is identified.

#### Settings-word schema in Wave Link 3.5

Static inspection of `waveapi.dll` from the Wave Link 3.5.0.5259 x64 package
recovered the field descriptors its device layer registers. They describe
bytes 1–2 of the 38-byte input settings block as one little-endian 16-bit word.
For the schema that includes `/mic/phantom_enabled`, the bits are:

| Bit | Mask | Wave Link field |
|---|---|---|
| 0 | byte 1 `0x01` | `mute` |
| 1 | byte 1 `0x02` | `phantom_enabled` |
| 2 | byte 1 `0x04` | `sample_recorder_enabled` |
| 3 | byte 1 `0x08` | `vst_enabled` |
| 4 | byte 1 `0x10` | `lowcut_enabled` |
| 5 | byte 1 `0x20` | `expander_enabled` |
| 6 | byte 1 `0x40` | `bettermaker_enabled` (Voice Tune) |
| 7 | byte 1 `0x80` | `compressor_enabled` |
| 8 | byte 2 `0x01` | `equalizer_enabled` |
| 9–10 | byte 2 `0x06` | `limiter_mode`: `ENABLED`, `BYPASSED` or `HARDCLIP` |
| 11 | byte 2 `0x08` | `gain_lock` |

A second schema without phantom power uses bit 1 for structure-borne low cut,
bit 9 for `gain_lock` and bits 10–11 for `limiter_mode`. Byte 1 agrees with
OpenWave in both schemas. Byte 2 disagreed: OpenWave read gain lock from
`0x04` and Clipguard from `0x18`. The local unit reported byte 2 as `0x05`.
Both Wave Link schemas read that value as gain lock off, while OpenWave read it
as on. Neither schema has a dial-mode field. The `/volume_select` field
(`kSessionFieldVolumeSelect`) appears only in another device family's schema.
A physical check settled the conflict. With byte 2 at `0x05`, turning the
unit's dial changed its gain from 28 to 30 dB, so `0x04` is not a gain lock.
OpenWave now reads and writes gain lock at `0x08`. Hardware Clipguard maps to
limiter mode 0 (`ENABLED`) when on, and mode 2 (`HARDCLIP`) when off. These
values are the mode numbers in Wave Link's limiter enum. Any nonzero mode reads
as Clipguard off. These are field positions only; no vendor code is included.

Wave XLR MK.2 firmware and serial are decoded from its identity block. The Dock serial comes from the USB string descriptor; its firmware/API versions and vendor meter layouts are not mapped. USB `bcdDevice` is not presented as a firmware version. UI metering still uses PCM. Unexposed onboard DSP flags remain unchanged by ordinary controls, and scenes never request phantom power.

OpenWave's native implementation has passed device-free protocol, transport and GTK checks; it has not been physically exercised on a `00c7` unit here. Upstream records hardware verification at `0x0103`, with `0x0203` compatibility owner-reported.

## Engineer-only probe

### MK.2 hardware meter diagnostics

`openwave-probe meters` reads one hardware sample, after a supported identity
read, without writes or serial output. The same production transport gate as
status restricts block `0x0002` to MK.2 firmware 1.0.15 or newer in the 1.x
family and caps transfers at exactly 21 bytes. Incomplete reads produce an
error, not zero levels. This is an engineer-only command using the exclusive
vendor lease. It does not replace PCM meters in the app.

Wire facts come from the pinned
[MK.2 observations](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/Mk2Meters.cs)
and its referenced
[level encoding](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/ProMeters.cs).
No external implementation is imported. Level bytes below 240 represent
negative quarter-dBFS steps; 240 and above mean the measurement floor.
Reduction bytes represent positive quarter-dB attenuation across the full
byte range. Unknown bytes 6, 7 and 14 are ignored.

| Bytes | Meaning |
|---|---|
| 0, 1 | Input left/right before hardware processing |
| 2, 3 | Headphone output left/right |
| 4, 5 | USB capture left/right |
| 8, 9, 10 | Expander reduction, detector level, output level |
| 11, 12, 13 | Compressor reduction, detector level, output level |
| 15, 16 | Processed left/right |
| 17, 18 | After insert left/right |
| 19, 20 | Monitor mix left/right |

Core tests cover independent channels, all byte values, floor/reduction
semantics, reserved-byte independence and invalid lengths. Linux probe and
production-boundary regressions cover model/firmware gating, transfer lengths,
privacy and absence of writes. These passed in Nix source run
[47390092273](https://github.com/Scaptiq/openwave/actions/runs/47390092273)
at `e3c9e6a`. Actual device readback, acoustic correlation and UI dynamics
meters remain outstanding.

The application's existing serialized device worker now reads the same block
on its normal 100 ms poll schedule for supported MK.2 units. This adds no USB
client or thread. Meter observations are separate from configuration and
connection status: a failed meter read clears that observation to unavailable,
keeps controls/status usable, and retries on the next poll. Configuration
writes return no fabricated or stale meter reading. Meter samples are not
stored in scenes. Runtime recovery and model/firmware gating passed in
[Nix source run 47392325938](https://github.com/Scaptiq/openwave/actions/runs/47392325938)
at `b8d5883`; the display-dependent GTK case is compiled but ignored in this
source check and must pass the separate installed Ubuntu runner.
The sidebar now exposes the observations in a read-only Hardware levels
section: six stereo measurement points and expander/compressor reduction,
detector and output. Measurement floor, initial read and failed reads are
distinct; unsupported firmware hides the section and disconnect clears values.
The GTK regression includes recovery and a screenshot at sidebar width.
The full installed Ubuntu run 47392325948 at `b8d5883` passed 19 GTK cases
and 21 strict PCM reports. The screenshot was inspected: all eight rows fit
at sidebar width without overlap, with distinct stereo values and readable
reduction values. Hardware timing/accuracy validation remains outstanding.

The Windows read-only diagnostic accepts `-IncludeMeters` to capture the
same 21-byte sample for comparison with the Linux decoder. Its native helper
also requires a successful supported identity read before allowing block 2.
The JSON retains the raw bytes; it does not claim calibrated acoustic results.
The switch does not enable continuous polling or change the USB capture tap.
PowerShell parsing and native helper compilation passed on 2026-12-04 without
opening a device; actual Windows meter readback remains outstanding.

### MK.2 status block

The pinned [OpenXLR status observations](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/Mk2Status.cs)
describe read-only block `0x0006`, exactly 17 bytes, on Wave XLR MK.2 firmware
1.0.15. `openwave-probe status` now reads identity first and permits this
status read only for the MK.2's 1.0.15-or-newer 1.x firmware layout. It reports
the decoded fields without a serial or any writes. Incorrect transfer lengths
fail without printing misleading connection flags. This uses the probe's
existing exclusive vendor lease; close other vendor clients first. Core decoder
tests pass locally; the read-only transport/CLI regression also passed in the
Linux Nix source build [47384808998](https://github.com/Scaptiq/openwave/actions/runs/47384808998).
That fixture verifies request sequencing and output, not physical hardware.
Follow-up review found that the real `VendorDevice::read_raw` allowlist still
rejected status block 6. The transport now admits that block only after its
own model/firmware check and caps reads at 17 bytes. A production-boundary
regression covers supported MK.2, older/unknown firmware and the unrelated
Dock profile, including refusal before transport access. Linux acceptance of
this correction passed in Nix source run 47385869205; the earlier simulated
probe test alone did not establish a usable hardware path.

The normal serialized device poll now reads supported status blocks as an
independent observation. A failed status read leaves the configuration controls
available and reports unknown telemetry; subsequent polls retry. The sidebar's
read-only Device status section shows microphone/headphone connections, sample
rate and whether settings are being stored. Unsupported devices/firmware hide
the section; disconnect clears its values. Status is not a scene setting, and
the raw detection reading remains confined to diagnostics. Runtime recovery
and GTK rendering regressions passed in source run 47386266776 and the full
installed-app run 47386266749 at `dd06d94` (18 GTK cases, 21 strict PCM reports).
The final contrast/width correction at `22345d7` passed full installed run
47388548376 (18 GTK cases and 21 strict PCM reports) and Nix source run
47388548183. The final screenshot was inspected: all four readings are legible,
with no overlap or unnecessary connection/sample-rate line breaks.

For readback on Windows, `diagnostics/read-mk2-windows.ps1` accepts the optional
`-IncludeStatus` switch together with the explicit MK.2 vendor-interface path.
Its native helper refuses block 6 until a successful supported identity read,
requests exactly 17 bytes, and never submits OUT transfers. The output adds
decoded status without the identity serial. PowerShell parsing and native
helper compilation were checked on 2026-12-04. A subsequent read-only attempt
with both status and meters failed at opening the vendor interface with
Win32 error 5 (access denied). PnP reported the MK.2 vendor interface present
and OK; the session was not elevated and `WavelinkSEService` was running.
These observations do not distinguish permissions from another access
restriction. No interface was opened, no transfer was submitted, and no service
was stopped. On 2026-12-08, the authorized CachyOS probe read status and
idle meters from firmware 1.0.15, including microphone and headphone presence,
48 kHz, and the post-DSP USB capture tap. Physical settings writes and acoustic
validation remain open.

| Bytes | Encoding | Reported meaning |
|---|---|---|
| 0, bit 0 | Boolean | Microphone connected |
| 0, bit 1 | Boolean | Headphones connected |
| 10–13 | Little-endian uint32 | Sample rate in Hz |
| 14, bit 0 | Boolean | Device storing settings |
| 15–16 | Little-endian uint16 | Raw microphone-detection reading |

Remaining bytes and bits are unknown. The detection reading is not an audio
level and must not drive the PCM meters. These external observations do not
establish the local unit's behavior or another model's layout. Implementation
must reject incorrect lengths, retain unavailable status on unsupported
firmware/devices, and report telemetry read failures without substituting
false connection flags. Poll through the existing serialized device owner;
do not add a competing USB client. Verify microphone/headphone changes,
sample-rate reporting, settings-storage transitions and disconnect recovery
before claiming hardware acceptance. This block does not identify the write
mapping for the separate inline-booster compatibility setting.

### MK.2 LED block: implementation evidence

Pinned [external observations](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/src/OpenXLR.Core/Devices/WaveFxLed.cs)
describe a 61-byte block at selector `0x0016`, bank `0x0203`, on MK.2 firmware
1.0.15. Brightness occupies byte 0 (static ring) and byte 2 (moving meter).
Four-byte color slots start at 11 (gain mode), 19 (headphone mode) and 27
(monitor-mix mode), ordered blue, green, red, white. The factory uses the
white channel alone. Brightness below byte value 8 was not measured. These
observations do not establish mute-light control or an off setting.

Wave Link 3.5's `waveapi.dll` field descriptors name the `/leds` fields of
this block (each descriptor packs size << 16 | byte offset):

| Offset | Size | Wave Link field |
|---|---|---|
| 0 | 1 | `indicator_brightness_main` |
| 1 | 1 | `status_brightness` |
| 2 | 1 | `background_brightness` |
| 3 | 4 | `mute_background` (ring color while muted) |
| 7 | 4 | `gain_reduction_value_indicator` |
| 11 | 4 | `gain_value_indicator` |
| 15 | 4 | `gain_meter_background` |
| 19 | 4 | `headphone_value_indicator` |
| 23 | 4 | `headphone_meter_background` |
| 27 | 4 | `mix_value_indicator` |
| 31 | 4 | `mix_background` |
| 35 | 4 | `bettermaker_value_indicator` |
| 39–55 | 4 each | autogain process/success/failure, Voice Tune min/max |
| 59 | 1 | `mute_background_brightness` |

The local unit reported `00 00 ff 00` at offset 3, red in the block's
blue-green-red-white order, which matches the MK.2's red mute ring. OpenWave
now offers the mute color next to the three mode colors.

Byte 60 reports the physical dial mode. On 2026-12-10, one physical `00b6`
unit on firmware 1.0.15 was polled every 50 ms while its dial was pressed
through two full cycles. Byte 60 stepped `01` → `03` → `04` → `01` twice. No
other byte in this block or in blocks `0x0001`, `0x0004`, `0x0005` and
`0x0006` tracked the presses. `01` is gain, `03` headphone volume (the
headphone block moved only while `03` was set) and `04` monitor mix. OpenWave
reads it on each poll and reports other values as unknown. Byte 1 and the
remaining offsets are still unknown. An LED edit writes byte 60 back as
read; whether the firmware honours a written dial mode is untested. A dial
press between that read and write would therefore surface as a readback
mismatch rather than be silently reverted, unless the firmware applies it.

Implementation must preserve the complete raw block, including mixed RGBW
values when unrelated fields change. This needs a separate exact-length
read/modify/write path through the existing device owner: the 38-byte input
configuration path cannot carry this block. Validate every edit before any
write, gate model/firmware, verify readback and retain unrelated bytes.
The core codec now accepts exactly 61 bytes, preserves raw RGBW observations,
and applies only explicitly requested fields. A whole edit batch is validated
before mutation. Brightness edits accept 3..100 percent (wire 8..255); observed
values outside that range remain intact until explicitly edited. Color edits
write RGB with white disabled, except white itself uses the white channel.
Local tests cover all brightness inputs, invalid batches, independent modes,
reserved-byte preservation and exact lengths.

The vendor transport now exposes explicit `read_led`/`apply_led` operations,
restricted to MK.2 1.0.15-or-newer 1.x firmware. Edits validate before I/O,
read the whole block, skip unchanged writes, require a full write acknowledgement
and compare complete readback. Failures do not trigger blind retries or rollback.
Transport regressions passed in Nix source run 47394237935 at `49d1eec`,
including model/firmware refusal, short reads/writes, write failure, readback
mismatch, unchanged-write suppression and preservation of other blocks.

LED edits now use the existing incarnation-scoped controller/device queue.
Debouncing distinguishes ring brightness, meter brightness and each color mode.
Mixed LED/audio batches are refused before I/O, so one operation cannot partly
change audio before an LED failure. Supported devices report LED observations
through normal polling; LED read failure leaves audio controls and other
telemetry usable. Audio configuration and scenes do not synthesize LED state.
The queue integration passed Nix source run
[47395072242](https://github.com/Scaptiq/openwave/actions/runs/47395072242)
at `29af07e`: all five debounce targets, mixed-batch refusal, independent
read-error recovery and transport verification passed. The sidebar now
provides ring/meter brightness controls and native color dialogs for gain,
headphones and monitor-mix modes. Rendering never writes; unavailable readings
disable lighting edits. Out-of-range observed brightness remains unmodified.
Color dialogs capture the unit incarnation and refuse late results after a
selection/reconnection change. Pending LED intents are projected into the UI.
The GTK regression covers read-only rendering, local slider feedback and stale
dialog rejection, and captures the lighting group for visual inspection.
The installed Ubuntu run 47395678428 at `a8fd98b` passed 20 GTK cases and
21 strict PCM reports. The screenshot was inspected: both brightness sliders
and all three color buttons are visible and readable without overlap. The GTK
case tests delayed color-result admission, not physical color accuracy. Nix
source run 47395678608 also passed. No physical LED operation has been performed.
Actual color, brightness,
mode changes and reconnection behavior still require physical acceptance.

### MK.2 hardware equalizer codec

The separate `hardware_eq` core codec implements the four five-byte EQ bands at
offsets 18, 23, 28 and 33 and the master enable at byte 2 bit 0. Band flags retain
their unknown upper nibble; gain uses signed quarter-dB units, frequency uses
little-endian Hz and Q uses signed `round(64 * log10(Q))`. The MK.2 ranges are
±20 dB, 20–20000 Hz and Q 0.1–10. Invalid observed values are rejected and finite
requested values are bounded before encoding. Tests cover all filter types,
unrelated-bit preservation and every supported gain/Q wire pair.

Device commands, scene save/recall and the sidebar's four expandable band editors
use this codec. Writes require detected MK.2 firmware 1.0.15 or later in the 1.x
family and a fully readable, valid EQ layout. The serialized device owner reads
fresh settings and writes a scene's four bands and master switch in one block.
Debounced edits are keyed per band; recall supersedes pending EQ edits for its unit.
No EQ hardware write or acoustic validation has been performed locally. The wire facts come from
[the recorded EQ layout](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/docs/mk2-eq-findings.md);
the codec is independently implemented.

### MK.2 compressor and expander parameters

On verified MK.2 firmware 1.0.15 or later in the 1.x family, OpenWave exposes the following fields in settings block 4. Every observed dynamics field must be within its documented range before parameter edits are admitted. Unknown layouts remain read-only for these parameters. Writes preserve enable flags, Voice Tune, EQ and all unrelated bytes.

| Bytes | Field | Encoding | Range |
|---|---|---|---|
| 3 | Expander threshold | signed byte, dB | -60 to -1 |
| 4 | Expander ratio | unsigned byte / 16 | 1 to 3 |
| 5–6 | Expander attack | uint16 little endian, ms | 1 to 200 |
| 7–8 | Expander release | uint16 little endian, ms | 10 to 1000 |
| 9 | Expander maximum reduction | unsigned byte, dB | 0 to 60 |
| 11 | Compressor threshold | signed byte, dB | -60 to -1 |
| 12 | Compressor ratio | unsigned byte | 1 to 20 |
| 13–14 | Compressor attack | uint16 little endian, ms | 1 to 300 |
| 15–16 | Compressor release | uint16 little endian, ms | 50 to 1000 |
| 17 | Compressor makeup | unsigned byte, dB | 0 to 20 |

Source: [OpenXLR's recorded dynamics layout, revision 7f2f512](https://github.com/emaspa/openxlr/blob/7f2f512b312851a044bd08b6da607b4c218a64bf/docs/wave-xlr-pro-protocol.md#14-compressor-and-expander-on-the-unit-2026-11-01). OpenWave's codec is independently implemented. Upstream measured field writes on Wave:3 MK.2 and observed matching MK.2-family defaults; this is not local Wave XLR MK.2 acoustic verification. Software tests cover wire examples, bounds, unknown firmware/layout rejection and preservation of other fields.

### Probe commands

Use the native [`openwave-probe`](../crates/openwave-runtime/src/probe.rs) executable with dependencies and USB permissions already configured. From a source checkout, first build the sibling executables with `cargo build --locked --workspace --bins`, then use `target/debug/openwave-probe` in place of `openwave-probe` below. The probe automatically selects a device when exactly one connected unit's model matches the command. If several units match, put `--unit BUS/ADDRESS` before the command using the current location shown by `lsusb`. Verify the printed model, VID:PID and location before proceeding. USB locations can change after reconnecting.

Read-oriented commands:

```sh
openwave-probe dump
openwave-probe watch --interval 0.1
openwave-probe --unit 001/007 watch --mk2-controls
```

`dump` reports expected versus returned lengths for config, meter and device-info blocks. `watch` prints changed byte offsets while you move one physical control at a time. Ctrl+C stops it. On supported Wave XLR MK.2 firmware, `watch --mk2-controls` follows changes across the settings, headphones, monitor and status blocks without printing a serial or the starting bytes. Dumps can contain serials. Custom `dump --wvalue 0xN --len N` requests are for protocol research.

For `00c7`, `dump` reads the three blocks above; unknown selectors are rejected and requested reads are capped to the documented lengths. `watch` and explicitly confirmed `poke` operate on the 38-byte input-settings block only. They do not treat the headphone or monitor blocks as legacy meters/device information.

**`poke` writes hardware. Even `poke --noop` sends a full config write.** Its unchanged payload can still trigger firmware side effects; it is not a read-only verification command. The interface is `poke --offset N --byte VALUE`, or `poke --noop` without offset/byte. Both forms prompt for confirmation unless `--yes` is supplied. The config is read after consent, then written and read back for byte-for-byte verification. Do not write unknown offsets, copy byte numbers across profiles, or demonstrate writes by toggling phantom power. Disconnect sensitive equipment and establish the exact target/layout before any controlled write experiment.

A successful unchanged write does not establish that unknown fields are safe or that another PID is compatible. New hardware support requires independently reviewed identity, block and field evidence before enabling writes.
