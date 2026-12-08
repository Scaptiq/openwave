# OpenWave for StreamController

Use a key or dial on a Linux Stream Deck to control OpenWave. This add-on
targets the [StreamController 1.5.0-beta.16 input API](https://github.com/StreamController/StreamController/releases/tag/1.5.0-beta.16).
Use an OpenWave build that exposes `control-sources` and `adjust-source-level`.
The Mix Level & Mute action requires `control-mixes`, `adjust-mix-level` and
`toggle-mix-mute`.
The MK.2 device actions also require `control-devices` and their corresponding write action.

1. In StreamController, open its data directory in **Settings → Data Path**.
   Copy [com_scaptiq_OpenWave](com_scaptiq_OpenWave) from this directory into
   the data directory's `plugins/` folder. Keep the directory name as shown.
2. Quit StreamController completely, including its background process, and
   restart it with access to the OpenWave session bus name.
   With the Flatpak build, launch it with:

   ```sh
   flatpak run --talk-name=com.github.openwave com.core447.StreamController
   ```

   For a native StreamController build, launch it as the same desktop user as
   OpenWave.
3. Keep OpenWave running, including if its window is hidden in the tray.
   Add an **OpenWave** action to a key or dial. Select its source, mix, device,
   scene or sound in the action's settings.

| Action | Key or dial press | Dial rotation |
|---|---|---|
| Source Level & Mute | Toggle source mute | Adjust that source's level by 2 percentage points per rotation event |
| Mix Level & Mute | Toggle the selected mix's master mute | Adjust its master level by 2 percentage points per rotation event |
| Wave XLR MK.2 Headphone Level | Lower the selected unit's headphone output by 1 dB | Adjust its headphone output by 1 dB per rotation event |
| Wave XLR MK.2 Mic/PC Blend | Move the selected unit's direct-monitor balance 1 percentage point toward Mic | Turn clockwise toward PC or counterclockwise toward Mic by 1 percentage point |
| Wave XLR MK.2 Microphone Gain | Lower the selected unit's microphone preamp gain by 1 dB | Adjust its microphone preamp gain by 1 dB per rotation event |
| Wave XLR MK.2 Microphone Mute | Toggle the selected unit's microphone mute | |
| Wave XLR MK.2 Clipguard | Toggle the selected unit's hardware Clipguard | |
| Recall Scene | Recall the selected scene | |
| Play Sound | Trigger the selected sound with its saved playback mode | |
| Stop Sound | Stop the selected sound and cancel its pending load | |

Keys and dials show the selected target and report its observed state.
Renaming a source, mix, scene or sound preserves a binding. The mix action
controls the selected mix's master, so other mixes keep their levels. When
OpenWave is offline, actions discard new input and never replay it later. A
binding stays selected if its target is temporarily missing. Sound keys require
an available Soundboard output to start playback.
The device actions bind to the device serial and display its serial suffix on
the deck. Setup shows the full device name and serial. `adjust-headphone-level`
accepts deltas in 0.25 dB steps within ±60 dB. `adjust-monitor-mix` accepts
signed integer steps within ±200. One step is half a percentage point, and the
deck shows the reported PC percentage from 0% (Mic only) to 100% (PC only).
`adjust-mic-gain` accepts signed integer dB steps within ±80 dB. The dial
shows the reported preamp gain and follows the OpenWave and device gain locks.
`toggle-mic-mute` uses OpenWave's device mute control. The key or dial shows
the mute reported by the selected unit.
`toggle-clipguard` uses the selected unit's firmware-reported hardware
Clipguard state. The key or dial shows **Unavailable** when OpenWave cannot
read that state.
The hardware blend leaves mixer output assignments alone. Changing the
selected device in OpenWave does not change a deck binding. When a device
reconnects, queued device commands for its old connection are rejected.

StreamController owns the deck. OpenWave handles audio and device changes
through its ordinary controller. A session bus reply confirms delivery of an
action. Watch the readback or OpenWave's own status for its result.

## Verification

Use a [StreamController FakeDeck](https://streamcontroller.github.io/docs/latest/plugin_dev/key_concepts/)
for a device-free test. Add the source, mix and sound actions. Change a source's
level and mute in OpenWave and verify the updated label. Press the key, check
the mute in OpenWave, then press again. Use a Plus FakeDeck to check both
dial directions. Rename the source and verify the binding still works. For the
mix action, select one of two mixes, then press and turn the dial. Check the
selected mix's master value and confirm the other mix's value stays the same.
Play and stop a longer clip through an assigned Soundboard output. Close
OpenWave, verify that the keys report offline, then reopen it and confirm
that a press made while offline did not run.

The transport test uses Python, PyGObject and an isolated D-Bus daemon. Run
from this directory:

```sh
python3 -B -m unittest discover -s tests -p test_native_bus.py -v
```

This tests the Linux add-on's local control path. Compatibility with the
Elgato Marketplace plugin, physical Wave device controls, output-device
assignment and physical deck verification remain separate work.
