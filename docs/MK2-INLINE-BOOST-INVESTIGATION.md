# MK.2 inline booster compatibility investigation

Status: incomplete; no USB writes or device-setting changes performed.

The official Wave Link 3.1 Windows and 3.5 macOS release notes describe an
inline-booster compatibility setting that disables microphone auto-detection.
It is a separate requirement from phantom power and hardware gain lock.

## Local static evidence (2026-12-04)

Installed package: `Elgato.WaveLink`, version `3.5.0.5259`, x64.
Artifact: `Elgato.WaveLink.AppLogic.dll`, 6,076,568 bytes.
SHA-256: `a66c737c3e255d1cf4358609b4ca3f9879fa589779020dd6cb4b2baeaba85675`.
MVID: `06d390b8-8bfd-488e-babc-b1b4058eb800`.

REA statically classified it as managed CIL plus ReadyToRun, targeting .NET 10.
No assembly or target code was executed. Full member decoding exceeded REA's
64 MiB representation budget; selecting exact types completed without issues.
Tokens below are meaningful only for this artifact identity.

| Observation | Evidence |
|---|---|
| A getter obtains the microphone-detection-disabled session key | `EWLWApi.get_kSessionFieldMicDetectionDisabled`, method `0x0600044d`, contains a call to `0x06000511`. |
| The key is supplied by the native engine | P/Invoke `0x06000511` imports `CSharp_kSessionFieldMicDetectionDisabled_get` from `EWLWAudioEngine`. |
| Generic boolean writes cross the same native boundary | `EWLWWaveDeviceProxy.SetBoolValueForKey`, method `0x06000681`, calls P/Invoke `0x060005b1`, importing `CSharp_EWLWWaveDeviceProxy_SetBoolValueForKey`. |

REA retained member evidence:
`ev_66724855dd72d62b19b3a46d44bda4bacbe5d9df526eedce0c35307796081805`.
Native-boundary evidence:
`ev_5e8a09ccb144deb0b027628c1fbb9748a92b5ee9208247c69f80a8b6a8d945af`.
These are session references; the artifact digest, MVID and selectors above
allow the observations to be reproduced independently of their retention.

## Next evidence required

## Managed caller trace (2026-12-05)

The installed `Elgato.WaveLink.AppLogic.dll` was parsed as metadata and IL
without executing it. `WaveDeviceParameterHandler.GetParameter` and
`SetParameter` expose separate parameters named `IsXLR1DetectionOff` and
`IsXLR2DetectionOff`. Both branches pass the handler's `WaveDeviceType`,
input ID, and parameter-specific boolean through `DeviceSupportService`.
`SetMicDetectionDisabledForHandle` obtains the key with
`DeviceSettingKeys.GetKeyForParameter` and sends it to the generic
`IAudioEngine.SetBoolValueForKey` API. The settings-key table constructs both
parameter names from the common `Input` session namespace and
`kSessionFieldMicDetectionDisabled` (whose native value is
`/mic_detection_disabled`).

This establishes Wave Link's managed model: the same generic session field is
addressed through separately named XLR1/XLR2 parameters, with device type and
input ID supplied to the engine. At that stage it did not show which device
family was selected for the physical Wave XLR MK.2. The later MK.2-specific
mapping follow-up below narrows that managed association, but still does not
show how the engine serializes the parameter to USB. Neither result justifies
assigning an MK.2 register, byte, or bit.

## MK.2 mapping follow-up (2026-12-05)

The same package artifact was independently parsed as PE/CLI metadata and CIL
with `System.Reflection.Metadata`; the assembly was not loaded or executed.
The complete `DeviceSettingKeys` static initializer contains a dedicated
`WaveXLRMK2Mapping`. Before its dictionary is frozen, it adds the key
`IsXLR1DetectionOff` from the common input namespace, the XLR1 segment and
`kSessionFieldMicDetectionDisabled`. `GetKeyForParameter` has a distinct
switch arm that indexes `WaveXLRMK2Mapping`. This ties the input-detection
setting to Wave Link's explicit MK.2 managed mapping, beyond the earlier
generic XLR1/XLR2 caller trace. The same mapping also contains separate
`IsVSTEnabled`, `IsBetterMakerOn` and `BetterMakerKnob` parameters; they are
not interchangeable with microphone detection.

`WaveDeviceParameterHandler.GetParameter` and `SetParameter` route the
detection parameter through `DeviceSupportService.GetMicDetectionDisabledForHandle`
and `SetMicDetectionDisabledForHandle`. Those methods build the selected key
and call generic `IAudioEngine.GetBoolValueForKey` / `SetBoolValueForKey`.
This establishes Wave Link's MK.2 model/key association and boolean API, but
not the native engine's device dispatch, USB request, block, offset, mask,
firmware gate, or the physical effect of the flag. The name
`IsXLR1DetectionOff` describes intent; it is not sufficient wire evidence.

The official [Wave Link 3.2 macOS notes](https://help.elgato.com/hc/en-us/articles/47158983639825-Elgato-Wave-Link-3-2-macOS-Release-Notes)
describe Inline Boost Compatibility as disabling XLR input auto-detection for
the MK.2 and XLR Dock MK.2. The [3.5 macOS notes](https://help.elgato.com/hc/en-us/articles/52925055811601-Elgato-Wave-Link-3-5-macOS-Release-Notes)
list a fix for that setting having no effect on Wave XLR MK.2, XLR Dock MK.2
and Wave XLR Pro. This corroborates the user-visible feature and its device
scope; it does not expose the protocol.

No device settings or USB writes were changed. The next required evidence is a
trace from this managed key through `EWLWAudioEngine`'s selected device path to
the actual MK.2 serialization, or an independently captured and attributed
Wave Link transaction. Until then, OpenWave must not map this option onto a
reserved settings bit or status field.

Native export follow-up: REA identified `EWLWAudioEngine.dll` as x86-64 PE,
SHA-256 `2598f191546ef40e66e76b567bb8b72edd58dc189ca91b7390252b2e9bf4200d`.
Its configured objdump operation was unavailable (`ERR_REA_WINDOWS_NATIVE`).
Independent read-only Python PE-table/byte inspection, not REA disassembly,
found 360 named exports and the following anchors (preferred image base
`0x180000000`; all coordinates below are RVAs):

- `CSharp_kSessionFieldMicDetectionDisabled_get` at `0xcbad` is a relative jump
  to `0x83460`. At target +7, `48 8d 0d 3a 16 1e 00` loads the address
  `0x264aa8`, whose NUL-terminated ASCII content is `/mic_detection_disabled`.
  The getter then tail-jumps through a pointer. This establishes the embedded
  session-key literal, not a hardware register number.
- `CSharp_EWLWWaveDeviceProxy_SetBoolValueForKey` at `0x41f1` jumps to
  `0x810d0`. Independent static disassembly with installed Visual Studio
  `dumpbin` follows its call at `0x81140` through thunk `0x8b16` to
  `0x1509e0`. The wrapper converts the incoming integer to a boolean and
  supplies the string key. The target handles a keyed value and calls
  `0x151bb0` through thunk `0xf3fd`; that helper conditionally dispatches
  through an object's virtual table. This is still a generic parameter path,
  not a direct USB write or proof of a microphone-specific wire field.

The same package also contains `waveapi.dll` (15,737,656 bytes), SHA-256
`3c236a0d7504067e4d070cb31657c0f09db9f8f5ebbd6f17d68950efa79a21f1`.
Read-only PE/string inspection found `/xlr1/mic_detection_disabled` at RVA
`0xd83d18` and `/xlr2/mic_detection_disabled` at `0xd83db8` (image base
`0x180000000`). Its exports include `LWT::SessionAPI::getParam`, `read`,
`write`, and `LWT::SessionAPI::Param::set`. Disassembly shows multiple
references to the literals in parameter-construction code. These are useful
next investigation anchors, but the XLR1/XLR2 names do not establish that
those descriptors apply to the single-input MK.2. Device/version selection
and serialization must be traced before deriving any hardware control.

Bounded disassembly of `waveapi.dll` confirms that both 28-byte strings are
copied into parameter records. For example, the XLR1 path is referenced at
`0x1802a1f1a` and the XLR2 path at `0x1802a4950`; additional references occur
throughout the image. `SessionAPI::getParam`, `read`, and `write` export stubs
at RVAs `0x9f89`, `0xa637`, and `0x8dbe` jump to native bodies. This gives a
more precise session-parameter boundary, but the constructors do not establish
which USB product receives either record or how `write` serializes it. The
native-provider selection still rejects this PE because Ghidra, IDA, and Kuna
are not configured; REA's objdump bridge is unavailable on Windows. The
Wave-Link behavior must not be translated to an MK.2 register or spare flag
without tracing that dispatch and serialization.

Trace the caller of the microphone-detection setter and the corresponding
implementation in the installed `EWLWAudioEngine.dll`. Device-family dispatch,
USB request/block/offset/mask and firmware applicability
are not established by these managed declarations. In particular, a generic
boolean setter does not prove which hardware field it reaches. Do not assign a
spare flag bit or reuse another control based on these names alone.

Once the wire mapping is established, add firmware-scoped decoding and masked
read/modify/write tests before controlled readback and acoustic validation on
the actual MK.2. No native engine source or decompiled implementation is copied
into this repository.
