# OpenWave for StreamController

Use a key or dial on a Linux Stream Deck to control OpenWave. This add-on
targets the [StreamController 1.5.0-beta.16 input API](https://github.com/StreamController/StreamController/releases/tag/1.5.0-beta.16).
Use an OpenWave build that exposes `control-sources` and `adjust-source-level`.
The MK.2 headphone action also requires `control-devices` and `adjust-headphone-level`.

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
   Add an **OpenWave** action to a key or dial. Select its source, device,
   scene or sound in the action's settings.

| Action | Key or dial press | Dial rotation |
|---|---|---|
| Source Level & Mute | Toggle source mute | Adjust that source's level by 2 percentage points per rotation event |
| Wave XLR MK.2 Headphone Level | Lower the selected unit's headphone output by 1 dB | Adjust its headphone output by 1 dB per rotation event |
| Recall Scene | Recall the selected scene | |
| Play Sound | Trigger the selected sound with its saved playback mode | |
| Stop Sound | Stop the selected sound and cancel its pending load | |

Keys and dials show the selected target and report its observed state.
Renaming a source, scene, or sound preserves a binding. When OpenWave is offline,
actions discard new input and never replay it later. A binding stays selected
if its target is temporarily missing. Sound keys require an available
Soundboard output to start playback.
The headphone action binds to the device serial and displays its reported dB
level and serial suffix on the deck. Setup shows the full device name and
serial. The local adjustment action accepts deltas in 0.25 dB steps within
±60 dB. Changing the selected device in OpenWave does not change the binding.
When a device reconnects, previously queued turns expire with its old connection.

StreamController owns the deck. OpenWave handles audio and device changes
through its ordinary controller. A session bus reply confirms delivery of an
action. Watch the readback or OpenWave's own status for its result.

## Verification

Use a [StreamController FakeDeck](https://streamcontroller.github.io/docs/latest/plugin_dev/key_concepts/)
for a device-free test. Add the source and sound actions. Change a source's
level and mute in OpenWave and verify the updated label. Press the key, check
the mute in OpenWave, then press again. Use a Plus FakeDeck to check both
dial directions. Rename the source and verify the binding still works.
Play and stop a longer clip through an assigned Soundboard output. Close
OpenWave, verify that the keys report offline, then reopen it and confirm
that a press made while offline did not run.

The transport test uses Python, PyGObject and an isolated D-Bus daemon. Run
from this directory:

```sh
python3 -B -m unittest discover -s tests -p test_native_bus.py -v
```

This tests the Linux add-on's local control path. Compatibility with the
Elgato Marketplace plugin, physical Wave device controls, mix output controls,
and physical deck verification remain separate work.
