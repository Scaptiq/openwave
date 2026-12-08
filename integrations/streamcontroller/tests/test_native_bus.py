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
        self.add_read_action("scenes", lambda: {"gaming": "Gaming"})
        self.add_read_action("soundboard", lambda: {
            "available": True, "output_available": True, "sounds": [
                {"id": "s1", "name": "Air Horn"},
            ],
        })
        for action, signature in (
            ("toggle-source-mute", "s"),
            ("adjust-source-level", "(sd)"),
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
