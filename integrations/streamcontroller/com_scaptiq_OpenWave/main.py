"""OpenWave key and dial actions for StreamController 1.5."""

from collections import Counter

from gi.repository import Adw, Gtk
from src.backend.DeckManagement.InputIdentifier import Input
from src.backend.PluginManager.ActionCore import ActionCore
from src.backend.PluginManager.ActionHolder import ActionHolder
from src.backend.PluginManager.ActionInputSupport import ActionInputSupport
from src.backend.PluginManager.EventAssigner import EventAssigner
from src.backend.PluginManager.PluginBase import PluginBase

from .openwave_bus import APP, OpenWaveBus


def compact(text, width=18):
    text = " ".join(text.split())
    return text if len(text) <= width else text[:width - 1] + "…"


class DeckAction(ActionCore):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.has_configuration = True
        self._displayed = None
        self.add_event_assigner(EventAssigner(
            id="activate", ui_label=self.press_label, callback=self._pressed,
            default_events=[Input.Key.Events.DOWN, Input.Dial.Events.DOWN],
        ))

    @property
    def bus(self):
        return self.plugin_base.bus

    def _target_id(self):
        settings = self.get_settings()
        target = settings.get("id") if isinstance(settings, dict) else None
        return target if isinstance(target, str) else ""

    def _view(self, target):
        online, targets = self.bus.view(self.topic)
        if not online:
            return None, "Offline"
        if targets is None:
            return None, "Unavailable"
        if not target:
            return None, f"Choose {self.target_label.lower()}"
        if target not in targets:
            return None, "Target missing"
        return targets[target], targets[target].status

    def on_ready(self):
        self._displayed = None
        self.on_tick()

    def on_tick(self):
        target, status = self._view(self._target_id())
        label = compact(self.action_name if target is None else target.deck_label or target.name)
        if target is not None and self.topic == "soundboard" and status == "Ready":
            status = self.press_label
        display = label, status
        if display != self._displayed and self.get_is_present():
            self.set_top_label(label, update=False)
            self.set_bottom_label(status)
            self._displayed = display

    def get_config_rows(self):
        row = Adw.ComboRow(title=self.target_label)
        model = Gtk.StringList.new([])
        row.set_model(model)
        ids = []
        token = None
        updating = False
        displayed_choices = None

        def refresh():
            nonlocal updating, displayed_choices, ids
            online, targets = self.bus.view(self.topic)
            selected = self._target_id()
            row.set_subtitle(
                "OpenWave is offline" if not online else
                "Waiting for OpenWave state" if targets is None else
                "Select a target in OpenWave"
            )
            targets = targets or {}
            counts = Counter(item.name for item in targets.values())
            choices = [("", f"Choose {self.target_label.lower()}")]
            if selected and selected not in targets:
                # Keep the saved ID across restarts and prepare for the
                # same target to be reconnected or restored later.
                choices.append((selected, f"Missing target ({selected})"))
            choices.extend(
                (sid, target.name if counts[target.name] == 1 else f"{target.name} ({sid})")
                for sid, target in targets.items()
            )
            if displayed_choices == choices:
                return
            displayed_choices = choices
            updating = True
            try:
                ids = [sid for sid, _ in choices]
                model.splice(0, model.get_n_items(), [name for _, name in choices])
                row.set_selected(ids.index(selected) if selected in ids else 0)
            finally:
                updating = False

        def selected_changed(*_):
            position = row.get_selected()
            if not updating and 0 <= position < len(ids):
                settings = dict(self.get_settings() or {})
                settings["id"] = ids[position]
                self.set_settings(settings)
                self.on_tick()

        def mapped(*_):
            nonlocal token
            if token is None:
                token = self.bus.listen(self.topic, refresh)
            refresh()

        def unmapped(*_):
            nonlocal token
            if token is not None:
                self.bus.unlisten(self.topic, token)
                token = None

        row.connect("notify::selected", selected_changed)
        row.connect("map", mapped)
        row.connect("unmap", unmapped)
        refresh()
        return [row]

    def _submit(self, action, delta=None):
        sid = self._target_id()
        target, _status = self._view(sid)
        if target is None or (action == "play-sound" and not target.playable):
            return
        if not self.bus.submit(action, sid, delta, target.incarnation):
            self.show_error(duration=1)

    def _pressed(self, _data):
        self._submit(self.action)


class LevelMute(DeckAction):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        for key, verb, event, delta in (
            ("increase", "Raise", Input.Dial.Events.TURN_CW, 0.02),
            ("decrease", "Lower", Input.Dial.Events.TURN_CCW, -0.02),
        ):
            self.add_event_assigner(EventAssigner(
                id=key, ui_label=f"{verb} {self.target_label.lower()} level", default_event=event,
                callback=lambda _data, delta=delta: self._submit(self.level_action, delta),
            ))


class Source(LevelMute):
    topic = "control-sources"
    target_label = "Source"
    press_label = "Toggle mute"
    action = "toggle-source-mute"
    level_action = "adjust-source-level"


class Mix(LevelMute):
    topic = "control-mixes"
    target_label = "Mix"
    press_label = "Toggle mix mute"
    action = "toggle-mix-mute"
    level_action = "adjust-mix-level"


class DeviceDial(DeckAction):
    topic = "control-devices"
    target_label = "Wave XLR MK.2"

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        for key, label, event, delta in (
            ("increase", self.raise_label, Input.Dial.Events.TURN_CW, self.step),
            ("decrease", self.press_label, Input.Dial.Events.TURN_CCW, -self.step),
        ):
            self.add_event_assigner(EventAssigner(
                id=key, ui_label=label, default_event=event,
                callback=lambda _data, delta=delta: self._submit(self.action, delta),
            ))

    def _pressed(self, _data):
        self._submit(self.action, -self.step)

    def _view(self, target):
        device, status = super()._view(target)
        if device is None:
            return device, status
        status = self._device_status(device)
        return (device, status) if status is not None else (None, "Unavailable")


class Headphones(DeviceDial):
    press_label = "Lower headphone level"
    raise_label = "Raise headphone level"
    action = "adjust-headphone-level"
    step = 1.0

    def _device_status(self, device):
        return device.status if device.headphone_db is not None else None


class MonitorBlend(DeviceDial):
    press_label = "Blend towards Mic"
    raise_label = "Blend towards PC"
    action = "adjust-monitor-mix"
    step = 2

    def _device_status(self, device):
        blend = device.monitor_mix_raw
        return f"{blend / 2:g}% PC" if blend is not None else None


class MicGain(DeviceDial):
    press_label = "Lower microphone gain"
    raise_label = "Raise microphone gain"
    action = "adjust-mic-gain"
    step = 1

    def _device_status(self, device):
        if device.mic_gain_db is None:
            return None
        return "Gain locked" if device.mic_gain_locked else f"{device.mic_gain_db} dB"


class MicMute(DeckAction):
    topic = "control-devices"
    target_label = "Wave XLR MK.2"
    press_label = "Toggle microphone mute"
    action = "toggle-mic-mute"

    def _view(self, target):
        device, status = super()._view(target)
        if device is None:
            return device, status
        if device.mic_muted is None:
            return None, "Unavailable"
        return device, "Muted" if device.mic_muted else "Unmuted"


class Clipguard(DeckAction):
    topic = "control-devices"
    target_label = "Wave XLR MK.2"
    press_label = "Toggle hardware Clipguard"
    action = "toggle-clipguard"

    def _view(self, target):
        device, status = super()._view(target)
        if device is None:
            return device, status
        if device.hardware_clipguard is None:
            return None, "Unavailable"
        return device, "Clipguard on" if device.hardware_clipguard else "Clipguard off"


class Scene(DeckAction):
    topic = "scenes"
    target_label = "Scene"
    press_label = "Recall"
    action = "apply-scene"


class PlaySound(DeckAction):
    topic = "soundboard"
    target_label = "Sound"
    press_label = "Play"
    action = "play-sound"


class StopSound(DeckAction):
    topic = "soundboard"
    target_label = "Sound"
    press_label = "Stop"
    action = "stop-sound"


class OpenWavePlugin(PluginBase):
    def __init__(self):
        super().__init__()
        self.bus = OpenWaveBus()
        for action, title in (
            (Source, "Source Level & Mute"),
            (Mix, "Mix Level & Mute"),
            (Headphones, "Wave XLR MK.2 Headphone Level"),
            (MonitorBlend, "Wave XLR MK.2 Mic/PC Blend"),
            (MicGain, "Wave XLR MK.2 Microphone Gain"),
            (MicMute, "Wave XLR MK.2 Microphone Mute"),
            (Clipguard, "Wave XLR MK.2 Clipguard"),
            (Scene, "Recall Scene"),
            (PlaySound, "Play Sound"),
            (StopSound, "Stop Sound"),
        ):
            self.add_action_holder(ActionHolder(
                plugin_base=self,
                action_core=action,
                action_id_suffix=action.__name__,
                action_name=title,
                action_support={
                    Input.Key: ActionInputSupport.SUPPORTED,
                    Input.Dial: ActionInputSupport.SUPPORTED,
                    Input.Touchscreen: ActionInputSupport.UNSUPPORTED,
                    Input.TouchKey: ActionInputSupport.UNSUPPORTED,
                    Input.Screen: ActionInputSupport.UNSUPPORTED,
                },
            ))
        self.register()

    def on_uninstall(self):
        self.bus.close()
        super().on_uninstall()
