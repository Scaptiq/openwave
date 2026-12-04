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

Trace the caller of the microphone-detection setter and the corresponding
implementation in the installed `EWLWAudioEngine.dll`. The key's literal value,
device-family dispatch, USB request/block/offset/mask and firmware applicability
are not established by these managed declarations. In particular, a generic
boolean setter does not prove which hardware field it reaches. Do not assign a
spare flag bit or reuse another control based on these names alone.

Once the wire mapping is established, add firmware-scoped decoding and masked
read/modify/write tests before controlled readback and acoustic validation on
the actual MK.2. No native engine source or decompiled implementation is copied
into this repository.
