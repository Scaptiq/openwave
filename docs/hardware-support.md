# Hardware support

OpenWave enables exact VID:PID profiles, not a family-wide match on the word “Wave”. All listed USB IDs use Elgato vendor ID `0fd9`. The native authority is [`openwave_core::profiles::PROFILES`](../crates/openwave-core/src/profiles.rs), selected by `profile_for_usb`; unsupported IDs have no production protocol profile.

| Product / variant | PID | Software scope |
|---|---|---|
| Wave XLR | `007d` | Enabled XLR profile: 34-byte config, 10-byte meter, 51-byte device info |
| Wave XLR MK.2 | `00b6` | Enabled vendor-block profile on interface 3; gain, mute, 48 V, low cut, headphones, low impedance and monitor mix |
| Wave:3 | `0070` | Enabled microphone profile: 16-byte config, 8-byte meter, 64-byte device info |
| XLR Dock MK.2 | `00c7` | Enabled three-block vendor protocol; read-only `0103` / `0203` bank detection |
| Any other PID, including `00a6` | Other | Not enabled by these profiles |

“Enabled” means the implementation contains that exact profile, not that every firmware or multi-unit configuration has passed physical acceptance testing. The `00c7` implementation follows [OpenXLR's recorded hardware findings](https://github.com/emaspa/openxlr/blob/03bdae51b47fd01b599230957537474ec66b7cc9/docs/hardware-support.md) and its author's [Dock verification report](https://github.com/emaspa/openxlr/issues/1#issuecomment-5549540393). Those are upstream hardware results, not physical certification of this native backend. OpenWave's checks here use protocol fixtures and an actual device-free GTK surface. No physical `00c7` run was performed.

## Controls

| Control | `007d` profile | `0070` profile | `00b6` / `00c7` profile |
|---|---|---|---|
| Microphone gain | Q8.8 dB, up to 80 dB | Q8.8 dB, up to 40 dB | Integer dB, 0–80 dB |
| Mute | Yes | Yes | Yes |
| Headphone volume | Signed Q8.8 dB | Signed Q8.8 dB | −60 to 0 dB, quarter-dB steps |
| 48 V phantom power | Yes, config byte 6 | No | Yes, settings byte 1 bit 1 |
| Headphone output mode | Low Impedance | No | Wave XLR MK.2 exposes High Power Mode; the Dock remains labeled Low Impedance pending model-specific validation |
| Low cut | Host-side effect | Host-side effect | Wave XLR MK.2 settings byte 1 bit 4 |
| Microphone/PC monitor mix | No | Yes, 0–100% | Yes, 0–200 raw (0 = mic, 200 = PC) |
| Knob mode, firmware/API/serial, meters | Profile-defined | Profile-defined | Wave XLR MK.2 reports its dial mode in LED block byte 60 (firmware 1.0.15); firmware and serial come from its identity block, Dock serial from its descriptor, meters from PCM |

Controls absent from a profile are hidden, not emulated. Profile capabilities also govern ALSA synchronization; ALSA control names/ranges are discovered instead of assuming fixed numeric control IDs. [`openwave_core::protocol`](../crates/openwave-core/src/protocol.rs) validates profile fields and exact identity matches; [`openwave_runtime::device`](../crates/openwave-runtime/src/device.rs) owns USB access and ALSA synchronization.

The Dock's known banks are tested using reads of all three documented blocks. A stall or short block allows trying the other bank; disconnects and timeouts do not. A transient USB I/O read failure is retried once on the same bank, based on upstream streaming observations. If neither bank returns every complete block, connection fails without enabling writes. The chosen bank stays fixed until disconnect. Only explicitly changed blocks are written, preserving unrelated DSP flags and reserved bytes. Dock controls use the vendor protocol directly; OpenWave does not apply the legacy ALSA mirror scales to this UAC2 device.

Wave XLR MK.2 exposes Low Cut, Expander, Voice Tune and Compressor enable switches. On 2026-11-30, settings byte 1 masks `0x10`, `0x20`, `0x40` and `0x80` were each toggled on one physical `00b6` unit running firmware 1.0.15 through Windows WinUSB. Each submitted 38-byte block was read back exactly, and the original block was restored and verified after testing. This verifies USB transport and bit persistence; acoustic behavior, correspondence to the official application's controls, and the Linux native backend still require end-to-end testing.

Voice Tune strength (0–100), Hardware Clipguard, compressor/expander parameters and four-band hardware EQ are implemented for the Wave XLR MK.2. Clipguard, dynamics parameters and EQ require detected firmware 1.0.15 or later in the 1.x family; dynamics and EQ additionally require their observed fields to fit the documented layout. The sidebar exposes each EQ band's enable, filter type, gain, frequency and Q; scenes save and recall all four bands and the master switch. These controls still need local hardware and acoustic validation. Existing OpenWave source effects, including the software Clip Guard limiter, remain host-side PipeWire processing. Firmware/API offsets and vendor meter blocks for `00c7` are not assumed from another model.

**48 V is a real hardware write.** Verify the selected unit, cable and microphone manufacturer's instructions before enabling it. Some microphones and connected equipment must not receive phantom power. Reduce monitoring levels before changing power or connecting equipment. A scene deliberately cannot toggle phantom power. Do not use raw probe writes to bypass these precautions.

## Multiple units and hotplug

- Discovery distinguishes connected units by profile and USB bus/address. The selector displays serial where available, otherwise the runtime USB location. Bus/address can change after replugging and is not a durable serial substitute.
- Wave XLR MK.2 reads its serial from vendor identity block 0. After an ordinary settings write, OpenWave reads back the configuration and verifies the final requested settings. It reports a mismatch without retrying the write or changing other settings to restore the previous snapshot.
- On 2026-12-08, the Linux probe opened a physical Wave XLR MK.2 through CachyOS USB passthrough. Firmware 1.0.15 reported a connected microphone and headphones, 48 kHz, and capture after hardware DSP. The meter block was readable at rest. The test read status, meters and capture tap. Linux writes, level response under a known signal, native app interaction and VST reinsertion remain separate checks.
- On 2026-12-10, `examples/mk2-write-acceptance.rs` drove one physical Wave XLR MK.2 on firmware 1.0.15. The unit was attached natively to CachyOS and the test used the production Linux device worker. Each step changed one setting, checked the worker's readback, and restored the original value. Mute, hardware Clipguard, Low Cut, Expander, Compressor, Voice Tune, headphone level (−1 dB) and monitor mix passed. A fresh poll after the sequence reported every tested field at its original value. That run read the gain lock from the wrong bit. After the correction to byte 2 `0x08`, a second run passed ten steps and left the settings block byte-identical. The added steps were a −1 dB gain turn and toggling the device gain lock. Whether the lock blocks the physical dial is still unverified.
- In a later physical check, the device gain lock was set through byte 2 `0x08` and read back. Turning the dial still moved the gain between 30 and 40 dB. With the lock set or cleared, writing the ALSA `Capture Volume` control also left the vendor gain unchanged. On firmware 1.0.15, the lock flag therefore blocks neither the dial nor the USB audio class volume; Wave Link may only use it to restrict its own controls. During the same capture, settings byte 1 bit `0x01` (mute) toggled. Turning it in headphone mode changed the headphone block, and the monitor-mix block did not change. None of the settings, headphone, monitor or status blocks showed a stable field for the selected dial mode. A later capture found it in LED block `0x0016` byte 60 (`01` gain, `03` headphones, `04` monitor mix); see the protocol reference. The rear touch surface, not the dial, mutes the microphone; the earlier mute toggle came from that surface. Phantom power and the headphone output mode were deliberately not written. Gain writes with the lock released, acoustic behavior and native app interaction remain separate checks.
- `DeviceManager` gives each connection incarnation an independent serialized worker for connection, polling, read-modify-write controls and disconnect. An operation captures its `UnitId`; changing the selection cancels unsent debounced device edits but does not transfer queued work to another unit. Retirement drains that unit's queue before disconnect.
- ALSA pairing uses exact USB VID:PID and bus/device identity, with exact serial evidence where available. Ambiguity must not become “first Elgato card wins”. If identity cannot be established safely, hardware/ALSA synchronization is unavailable rather than aimed at an arbitrary card.
- Known unrelated USB products are filtered before requiring their ALSA bus metadata; damaged unrelated hotplug records do not select or block a valid exact target. Ambiguous or incomplete possible targets still fail closed.
- Temporarily empty/partial ALSA controls are rediscovered on the existing ALSA polling interval without reopening the USB unit. Identity is checked around discovery and before writes; complete controls stop rediscovery, and unknown controls never use guessed numeric IDs.
- The capture manager keeps one pin per Wave input. Adding or removing one input must not tear down the remaining inputs' pins.
- Saved scene hardware entries resolve by exact serial. A legacy model-only entry is eligible only when that model has exactly one connected candidate. A missing or ambiguous device is reported; it is not substituted.

Capture source rows bind to their selected PipeWire node names. Two units of the same model still need distinct source bindings; a sidebar selection is not permission to silently replace another source's hardware identity.

## Reporting an unknown device

Include the USB VID:PID, reported product name, firmware if known, kernel and PipeWire versions, and the symptom. Start with [privacy-reduced diagnostics](troubleshooting.md#diagnostics-and-privacy). Do not add an unverified PID to udev/profile lists just to make the application connect, and do not probe unknown offsets as routine troubleshooting.

The [protocol reference](protocol.md#probe-commands) describes the native probe commands and transport details. Close every vendor-control client before an explicit USB diagnostic read. If several connected units support a command, select the target with `--unit BUS/ADDRESS` using its current `lsusb` location.
