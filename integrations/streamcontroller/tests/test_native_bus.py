"""Exercise the plugin against an actual Gio action group on a private bus."""

import json
import time
import unittest

from gi.repository import Gio, GLib

from com_scaptiq_OpenWave.openwave_bus import APP, PATH, OpenWaveBus


class DeckTransportTests(unittest.TestCase):
    def wait(self, check):
        deadline = time.monotonic() + 5.0
        context = GLib.MainContext.default()
        while time.monotonic() < deadline:
            while context.pending():
                context.iteration(False)
            if check():
                return
            time.sleep(0.005)
        self.fail("timed out waiting for the local OpenWave action")

    def setUp(self):
        self.test_bus = Gio.TestDBus.new(Gio.TestDBusFlags.NONE)
        self.test_bus.up()
        self.server = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.group = Gio.SimpleActionGroup.new()
        self.requests = []
        self.state = {}
        self.source = {"id": "music", "name": "Music", "level": 0.5, "muted": False}
        self.add_read_action("control-sources", lambda: {"sources": [self.source]})
        self.mixes = [
            {"id": "personal", "name": "Personal Mix", "level": 0.98, "muted": False},
            {"id": "record", "name": "Record Mix", "level": 0.4, "muted": False},
        ]
        self.add_read_action("control-mixes", lambda: {"mixes": self.mixes})
        self.devices = [
            {"id": f"wave_xlr_mk2:{serial}", "name": f"Wave XLR MK.2 — {serial}",
             "incarnation": incarnation, "headphone_db": level}
            for serial, incarnation, level in (
                ("DEVICE-LONG-SERIAL-000000000001", 2, -20),
                ("DEVICE-LONG-SERIAL-000000000002", 4, -12.25),
            )
        ]
        self.devices[0]["monitor_mix_raw"] = 100
        self.devices[1]["monitor_mix_raw"] = 150
        self.devices[0].update(mic_gain_db=28, mic_gain_locked=True, mic_muted=True)
        self.devices[1].update(mic_gain_db=40, mic_gain_locked=False, mic_muted=False)
        self.devices[0]["hardware_clipguard"] = True
        self.devices[1]["hardware_clipguard"] = False
        self.add_read_action("control-devices", lambda: {"devices": self.devices})
        self.add_read_action("scenes", lambda: {"gaming": "Gaming"})
        self.add_read_action("soundboard", lambda: {
            "available": True, "output_available": True, "sounds": [
                {"id": "s1", "name": "Air Horn"},
            ],
        })
        for action, signature in (
            ("toggle-source-mute", "s"),
            ("adjust-source-level", "(sd)"),
            ("toggle-mix-mute", "s"),
            ("adjust-mix-level", "(sd)"),
            ("adjust-headphone-level", "(std)"),
            ("adjust-monitor-mix", "(sti)"),
            ("adjust-mic-gain", "(sti)"),
            ("toggle-mic-mute", "(st)"),
            ("toggle-clipguard", "(st)"),
            ("apply-scene", "s"),
            ("play-sound", "s"),
            ("stop-sound", "s"),
        ):
            entry = Gio.SimpleAction.new(action, GLib.VariantType.new(signature))
            entry.connect("activate", self.act)
            self.group.add_action(entry)
        self.export = self.server.export_action_group(PATH, self.group)
        self.owner = Gio.bus_own_name_on_connection(
            self.server, APP, Gio.BusNameOwnerFlags.DO_NOT_QUEUE, None, None,
        )
        self.client = OpenWaveBus()

    def tearDown(self):
        self.client.close()
        while GLib.MainContext.default().pending():
            GLib.MainContext.default().iteration(False)
        self.server.unexport_action_group(self.export)
        if self.owner:
            Gio.bus_unown_name(self.owner)
        self.server = None
        self.test_bus.down()

    def add_read_action(self, name, snapshot):
        action = Gio.SimpleAction.new_stateful(name, None, GLib.Variant("s", "{}"))
        action.connect("activate", lambda item, _value: item.set_state(
            GLib.Variant("s", json.dumps(snapshot()))
        ))
        self.group.add_action(action)
        self.state[name] = action

    def act(self, action, parameter):
        name, value = action.get_name(), parameter.unpack()
        self.requests.append((name, value))
        if name == "toggle-source-mute":
            self.source["muted"] = not self.source["muted"]
        if name == "adjust-source-level":
            self.source["level"] = self.source["level"] + value[1]
        if name == "toggle-mix-mute":
            for mix in self.mixes:
                if mix["id"] == value:
                    mix["muted"] = not mix["muted"]
        if name == "adjust-mix-level":
            target, delta = value
            for mix in self.mixes:
                if mix["id"] == target:
                    mix["level"] = max(0, min(1, mix["level"] + delta))
        if name == "adjust-headphone-level":
            device, incarnation, delta = value
            for record in self.devices:
                if record["id"] == device and record["incarnation"] == incarnation:
                    record["headphone_db"] = max(-60, min(0, record["headphone_db"] + delta))
        if name == "adjust-monitor-mix":
            device, incarnation, delta = value
            for record in self.devices:
                if record["id"] == device and record["incarnation"] == incarnation:
                    record["monitor_mix_raw"] = max(0, min(200, record["monitor_mix_raw"] + delta))
        if name == "adjust-mic-gain":
            device, incarnation, delta = value
            for record in self.devices:
                if (record["id"] == device and record["incarnation"] == incarnation
                        and record["mic_gain_locked"] is False):
                    record["mic_gain_db"] = max(0, min(80, record["mic_gain_db"] + delta))
        if name == "toggle-mic-mute":
            device, incarnation = value
            for record in self.devices:
                if record["id"] == device and record["incarnation"] == incarnation:
                    record["mic_muted"] = not record["mic_muted"]
        if name == "toggle-clipguard":
            device, incarnation = value
            for record in self.devices:
                if (record["id"] == device and record["incarnation"] == incarnation
                        and type(record["hardware_clipguard"]) is bool):
                    record["hardware_clipguard"] = not record["hardware_clipguard"]

    def source_status(self):
        online, targets = self.client.view("control-sources")
        return targets["music"].status if online and targets and "music" in targets else None

    def test_typed_actions_and_live_state(self):
        self.wait(lambda: self.source_status() == "50%")
        self.assertTrue(self.client.submit("adjust-source-level", "music", 0.02))
        self.assertTrue(self.client.submit("adjust-source-level", "music", 0.02))
        self.wait(lambda: self.source_status() == "54%")
        self.assertTrue(self.client.submit("toggle-source-mute", "music"))
        self.assertTrue(self.client.submit("apply-scene", "gaming"))
        self.assertTrue(self.client.submit("play-sound", "s1"))
        self.assertTrue(self.client.submit("stop-sound", "s1"))
        self.wait(lambda: self.source_status() == "Muted" and len(self.requests) == 5)
        self.assertEqual(self.requests, [
            ("adjust-source-level", ("music", 0.04)),
            ("toggle-source-mute", "music"),
            ("apply-scene", "gaming"),
            ("play-sound", "s1"),
            ("stop-sound", "s1"),
        ])
        self.wait(lambda: self.client.view("scenes")[1] is not None)
        self.wait(lambda: self.client.view("soundboard")[1] is not None)
        self.assertEqual(self.client.view("scenes")[1]["gaming"].name, "Gaming")
        self.assertTrue(self.client.view("soundboard")[1]["s1"].playable)

    def test_mix_master_dial_and_mute_target_only_the_bound_mix(self):
        target = "personal"

        def selected_mix():
            online, mixes = self.client.view("control-mixes")
            return (mixes or {}).get(target) if online else None

        self.wait(lambda: selected_mix() is not None)
        self.assertEqual(selected_mix().status, "98%")
        self.assertFalse(self.client.submit("adjust-mix-level", target, 1.01))
        self.assertFalse(self.client.submit("toggle-mix-mute", target, 0.02))
        self.assertTrue(self.client.submit("adjust-mix-level", target, 0.02))
        self.assertTrue(self.client.submit("adjust-mix-level", target, 0.02))
        self.assertTrue(self.client.submit("adjust-mix-level", target, -0.02))
        self.assertTrue(self.client.submit("toggle-mix-mute", target))
        self.wait(lambda: selected_mix().status == "Muted" and len(self.requests) == 3)
        self.assertEqual(self.requests, [
            ("adjust-mix-level", (target, 0.04)),
            ("adjust-mix-level", (target, -0.02)),
            ("toggle-mix-mute", target),
        ])
        self.assertEqual(self.mixes[0]["level"], 0.98)
        self.assertEqual(self.mixes[1]["level"], 0.4)
        self.assertFalse(self.mixes[1]["muted"])
        self.assertEqual(self.source["level"], 0.5)
        self.assertFalse(self.source["muted"])

        self.mixes[0]["name"] = "Listening Mix"
        self.assertTrue(self.client.submit("toggle-mix-mute", target))
        self.wait(lambda: selected_mix().name == "Listening Mix" and selected_mix().status == "98%")
        self.assertEqual(self.requests[-1], ("toggle-mix-mute", target))

    def test_offline_commands_are_not_replayed(self):
        self.wait(lambda: self.source_status() == "50%")
        Gio.bus_unown_name(self.owner)
        self.owner = None
        self.wait(lambda: not self.client.view("control-sources")[0])
        self.assertFalse(self.client.submit("toggle-source-mute", "music"))
        self.owner = Gio.bus_own_name_on_connection(
            self.server, APP, Gio.BusNameOwnerFlags.DO_NOT_QUEUE, None, None,
        )
        self.wait(lambda: self.source_status() == "50%")
        self.assertEqual(self.requests, [])

    def test_headphone_turns_include_the_current_device_incarnation(self):
        target = self.devices[1]["id"]

        def headphones():
            online, devices = self.client.view("control-devices")
            return (devices or {}).get(target) if online else None

        self.wait(lambda: headphones() is not None)
        self.assertEqual(headphones().status, "-12.25 dB")
        devices = self.client.view("control-devices")[1]
        self.assertEqual(devices[self.devices[0]["id"]].deck_label, "MK.2 …000000000001")
        self.assertEqual(headphones().deck_label, "MK.2 …000000000002")
        self.assertEqual(headphones().name, self.devices[1]["name"])
        self.assertFalse(self.client.submit("adjust-headphone-level", target, 1.0))
        self.assertFalse(self.client.submit("adjust-headphone-level", target, 0.125, 4))
        self.assertTrue(self.client.submit("adjust-headphone-level", target, 0.25, 4))
        self.assertTrue(self.client.submit("adjust-headphone-level", target, 0.25, 4))
        self.wait(lambda: headphones().status == "-11.75 dB")
        self.assertEqual(self.requests, [("adjust-headphone-level", (target, 4, 0.5))])
        self.assertEqual(self.devices[0]["headphone_db"], -20)

        self.devices[1]["incarnation"] = 8
        self.wait(lambda: headphones().incarnation == 8)
        self.assertFalse(self.client.submit("adjust-headphone-level", target, -1.0, 4))
        self.assertTrue(self.client.submit("adjust-headphone-level", target, -1.0, 8))
        self.wait(lambda: headphones().status == "-12.75 dB")
        self.assertEqual(self.requests[-1], ("adjust-headphone-level", (target, 8, -1.0)))
        self.assertEqual(len(self.requests), 2)

    def test_monitor_blend_is_independent_and_uses_integer_steps(self):
        device_a, device_b = self.devices
        device_a["monitor_mix_raw"] = 201
        device_b["headphone_db"] = -63.75
        target_a, target_b = device_a["id"], device_b["id"]

        def targets():
            online, devices = self.client.view("control-devices")
            return (devices or {}) if online else {}

        self.wait(lambda: target_b in targets())
        self.assertIsNone(targets()[target_a].monitor_mix_raw)
        self.assertEqual(targets()[target_a].headphone_db, -20)
        self.assertIsNone(targets()[target_b].headphone_db)
        self.assertEqual(targets()[target_b].monitor_mix_raw, 150)
        self.assertFalse(self.client.submit("adjust-monitor-mix", target_a, 1, 2))
        self.assertFalse(self.client.submit("adjust-headphone-level", target_b, 1.0, 4))
        self.assertFalse(self.client.submit("adjust-monitor-mix", target_b, 1.5, 4))
        self.assertFalse(self.client.submit("adjust-monitor-mix", target_b, 201, 4))
        self.assertTrue(self.client.submit("adjust-monitor-mix", target_b, 1, 4))
        self.assertTrue(self.client.submit("adjust-monitor-mix", target_b, 1, 4))
        self.wait(lambda: targets()[target_b].monitor_mix_raw == 152)
        self.assertEqual(self.requests, [("adjust-monitor-mix", (target_b, 4, 2))])
        self.assertEqual(device_a["headphone_db"], -20)
        self.assertEqual(device_a["monitor_mix_raw"], 201)
        self.assertEqual(device_b["headphone_db"], -63.75)

        device_b["incarnation"] = 8
        self.wait(lambda: targets()[target_b].incarnation == 8)
        self.assertFalse(self.client.submit("adjust-monitor-mix", target_b, -1, 4))
        self.assertTrue(self.client.submit("adjust-monitor-mix", target_b, -200, 8))
        self.wait(lambda: targets()[target_b].monitor_mix_raw == 0)
        self.assertEqual(self.requests[-1], ("adjust-monitor-mix", (target_b, 8, -200)))
        self.assertEqual(len(self.requests), 2)

    def test_microphone_gain_targets_the_unlocked_current_incarnation(self):
        device_a, device_b = self.devices
        target_a, target_b = device_a["id"], device_b["id"]

        def targets():
            online, devices = self.client.view("control-devices")
            return (devices or {}) if online else {}

        self.wait(lambda: target_b in targets())
        self.assertTrue(targets()[target_a].mic_gain_locked)
        self.assertEqual(targets()[target_b].mic_gain_db, 40)
        self.assertFalse(self.client.submit("adjust-mic-gain", target_a, 1, 2))
        self.assertFalse(self.client.submit("adjust-mic-gain", target_b, 1.0, 4))
        self.assertTrue(self.client.submit("adjust-mic-gain", target_b, 1, 4))
        self.assertTrue(self.client.submit("adjust-mic-gain", target_b, 1, 4))
        self.wait(lambda: targets()[target_b].mic_gain_db == 42)
        self.assertEqual(self.requests, [("adjust-mic-gain", (target_b, 4, 2))])
        self.assertEqual(device_a["mic_gain_db"], 28)
        self.assertEqual(device_b["headphone_db"], -12.25)

        device_b.update(incarnation=8, mic_gain_locked=None)
        self.wait(lambda: targets()[target_b].incarnation == 8)
        self.assertIsNone(targets()[target_b].mic_gain_db)
        self.assertFalse(self.client.submit("adjust-mic-gain", target_b, -1, 4))
        self.assertFalse(self.client.submit("adjust-mic-gain", target_b, -1, 8))
        device_b["mic_gain_locked"] = False
        self.wait(lambda: targets()[target_b].mic_gain_locked is False)
        self.assertTrue(self.client.submit("adjust-mic-gain", target_b, -1, 8))
        self.wait(lambda: targets()[target_b].mic_gain_db == 41)
        self.assertEqual(self.requests[-1], ("adjust-mic-gain", (target_b, 8, -1)))

    def test_microphone_mute_uses_the_current_incarnation_and_device_readback(self):
        device_a, device_b = self.devices
        target_a, target_b = device_a["id"], device_b["id"]

        def targets():
            online, devices = self.client.view("control-devices")
            return (devices or {}) if online else {}

        self.wait(lambda: target_b in targets())
        self.assertFalse(targets()[target_b].mic_muted)
        self.assertFalse(self.client.submit("toggle-mic-mute", target_b))
        self.assertFalse(self.client.submit("toggle-mic-mute", target_b, 1, 4))
        self.assertTrue(self.client.submit("toggle-mic-mute", target_b, incarnation=4))
        self.assertFalse(targets()[target_b].mic_muted)
        self.wait(lambda: targets()[target_b].mic_muted is True)
        self.assertEqual(self.requests, [("toggle-mic-mute", (target_b, 4))])
        self.assertTrue(targets()[target_a].mic_muted)

        device_b.update(incarnation=8, mic_muted=None)
        self.wait(lambda: targets()[target_b].incarnation == 8)
        self.assertFalse(self.client.submit("toggle-mic-mute", target_b, incarnation=4))
        self.assertFalse(self.client.submit("toggle-mic-mute", target_b, incarnation=8))
        device_b["mic_muted"] = True
        self.wait(lambda: targets()[target_b].mic_muted is True)
        self.assertTrue(self.client.submit("toggle-mic-mute", target_b, incarnation=8))
        self.wait(lambda: targets()[target_b].mic_muted is False)
        self.assertEqual(self.requests[-1], ("toggle-mic-mute", (target_b, 8)))

    def test_clipguard_requires_a_boolean_readback_for_the_current_incarnation(self):
        device_a, device_b = self.devices
        target_a, target_b = device_a["id"], device_b["id"]

        def targets():
            online, devices = self.client.view("control-devices")
            return (devices or {}) if online else {}

        self.wait(lambda: target_b in targets())
        self.assertIs(targets()[target_b].hardware_clipguard, False)
        self.assertFalse(self.client.submit("toggle-clipguard", target_b))
        self.assertFalse(self.client.submit("toggle-clipguard", target_b, 1, 4))
        self.assertTrue(self.client.submit("toggle-clipguard", target_b, incarnation=4))
        self.assertIs(targets()[target_b].hardware_clipguard, False)
        self.wait(lambda: targets()[target_b].hardware_clipguard is True)
        self.assertEqual(self.requests, [("toggle-clipguard", (target_b, 4))])
        self.assertIs(targets()[target_a].hardware_clipguard, True)

        device_b.update(incarnation=8, hardware_clipguard=1)
        self.wait(lambda: targets()[target_b].incarnation == 8)
        self.assertIsNone(targets()[target_b].hardware_clipguard)
        self.assertFalse(self.client.submit("toggle-clipguard", target_b, incarnation=8))
        device_b["hardware_clipguard"] = True
        self.wait(lambda: targets()[target_b].hardware_clipguard is True)
        self.assertFalse(self.client.submit("toggle-clipguard", target_b, incarnation=4))
        self.assertTrue(self.client.submit("toggle-clipguard", target_b, incarnation=8))
        self.wait(lambda: targets()[target_b].hardware_clipguard is False)
        self.assertEqual(self.requests[-1], ("toggle-clipguard", (target_b, 8)))
