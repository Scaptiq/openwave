"""Use the running OpenWave app's typed local actions from one Gio client."""

from collections import deque
from dataclasses import dataclass
import json
import threading
import time

from gi.repository import Gio, GLib


APP = "com.github.openwave"
PATH = "/com/github/openwave"
INTERFACE = "org.gtk.Actions"
TIMEOUT_MS = 1500
UPDATE_SECONDS = 1.0
MAX_PENDING = 16
TOPICS = ("control-sources", "control-mixes", "control-devices", "scenes", "soundboard")
KEY_ACTIONS = ("toggle-source-mute", "toggle-mix-mute", "apply-scene", "play-sound", "stop-sound")
DEVICE_ADJUSTMENTS = {
    "adjust-headphone-level": ("headphone_db", 60.0, "(std)"),
    "adjust-monitor-mix": ("monitor_mix_raw", 200, "(sti)"),
    "adjust-mic-gain": ("mic_gain_db", 80, "(sti)"),
}
DEVICE_TOGGLES = {
    "toggle-mic-mute": "mic_muted",
    "toggle-clipguard": "hardware_clipguard",
}


@dataclass(frozen=True)
class Target:
    name: str
    status: str
    playable: bool = True
    incarnation: int | None = None
    deck_label: str | None = None
    headphone_db: float | None = None
    monitor_mix_raw: int | None = None
    mic_gain_db: int | None = None
    mic_gain_locked: bool | None = None
    mic_muted: bool | None = None
    hardware_clipguard: bool | None = None


def decode_targets(topic, value):
    """Reduce published JSON to stable IDs and display data."""
    if not isinstance(value, dict):
        raise ValueError("Invalid OpenWave action state")
    if topic == "scenes":
        return {
            sid: Target(name, "Recall")
            for sid, name in value.items()
            if sid and isinstance(name, str)
        }
    if topic == "control-sources":
        records = value.get("sources")
    elif topic == "control-mixes":
        records = value.get("mixes")
    elif topic == "control-devices":
        records = value.get("devices")
    else:
        if value.get("available") is not True:
            return {}
        records = value.get("sounds")
    if not isinstance(records, list):
        raise ValueError("OpenWave action state is missing its targets")
    playing = set()
    if topic == "soundboard" and isinstance(value.get("progress"), list):
        playing = {
            voice["sound"]
            for voice in value["progress"]
            if isinstance(voice, dict) and isinstance(voice.get("sound"), str)
        }
    targets = {}
    for record in records:
        if not isinstance(record, dict):
            continue
        sid, name = record.get("id"), record.get("name")
        if not isinstance(sid, str) or not sid or not isinstance(name, str):
            continue
        if topic in ("control-sources", "control-mixes"):
            level, muted = record.get("level"), record.get("muted")
            if (type(level) not in (int, float) or not 0 <= level <= 1
                    or type(muted) is not bool):
                continue
            targets[sid] = Target(name, "Muted" if muted else f"{level:.0%}")
        elif topic == "control-devices":
            level = record.get("headphone_db")
            monitor_mix = record.get("monitor_mix_raw")
            gain = record.get("mic_gain_db")
            gain_locked = record.get("mic_gain_locked")
            mic_muted = record.get("mic_muted")
            hardware_clipguard = record.get("hardware_clipguard")
            incarnation = record.get("incarnation")
            serial = sid.partition(":")[2]
            if type(level) not in (int, float) or not -60 <= level <= 0:
                level = None
            if type(monitor_mix) is not int or not 0 <= monitor_mix <= 200:
                monitor_mix = None
            if type(gain_locked) is not bool:
                gain_locked = None
            if gain_locked is None or type(gain) is not int or not 0 <= gain <= 80:
                gain = None
            if type(mic_muted) is not bool:
                mic_muted = None
            if type(hardware_clipguard) is not bool:
                hardware_clipguard = None
            if (type(incarnation) is not int or not 0 <= incarnation < 2**64 or not serial
                    or all(field is None for field in (level, monitor_mix, gain, mic_muted,
                                                       hardware_clipguard))):
                continue
            suffix = serial if len(serial) <= 13 else f"…{serial[-12:]}"
            status = f"{level or 0:g} dB" if level is not None else "Unavailable"
            targets[sid] = Target(name, status, incarnation=incarnation,
                                  deck_label=f"MK.2 {suffix}", headphone_db=level,
                                  monitor_mix_raw=monitor_mix, mic_gain_db=gain,
                                  mic_gain_locked=gain_locked, mic_muted=mic_muted,
                                  hardware_clipguard=hardware_clipguard)
        else:
            playable = value.get("output_available") is True
            if sid == value.get("loading_sound"):
                status = "Loading"
            elif sid in playing:
                status = "Playing"
            elif not playable:
                status = "No output"
            else:
                status = "Ready"
            targets[sid] = Target(name, status, playable)
    return targets


class OpenWaveBus:
    """One bounded command stream and one cache per active read action.

    StreamController can call action hooks from deck threads. The lock protects
    their small queue and the published cache only. All Gio calls and picker
    notification run on the main context. Unique owner addressing and a
    cancellable fence queued work and replies to one OpenWave instance.
    """

    def __init__(self):
        self._lock = threading.Lock()
        self._online = False
        self._cache = {}
        self._last_view = {}
        self._queue = deque()
        self._closed = False
        self._peer = None
        self._watch = None
        self._timer = None
        self._write_pending = False
        self._reading = set()
        self._next_read = {}
        self._listeners = {topic: {} for topic in TOPICS}
        GLib.idle_add(self._start)

    def view(self, topic):
        with self._lock:
            self._last_view[topic] = time.monotonic()
            return self._online, self._cache.get(topic)

    def listen(self, topic, update):
        """Used by GTK config rows on the main context while mapped."""
        token = object()
        self._listeners[topic][token] = update
        return token

    def unlisten(self, topic, token):
        self._listeners[topic].pop(token, None)

    def submit(self, action, target, delta=None, incarnation=None):
        """Queue one user action without optimistic local state."""
        if not isinstance(target, str) or not target or "\x00" in target:
            return False
        device_action = DEVICE_ADJUSTMENTS.get(action)
        device_toggle = DEVICE_TOGGLES.get(action)
        device_field = device_action[0] if device_action else device_toggle
        limit = device_action[1] if device_action else 1.0
        if device_action or action in ("adjust-source-level", "adjust-mix-level"):
            if type(delta) not in (int, float) or not 0 < abs(delta) <= limit:
                return False
        elif (action not in KEY_ACTIONS and device_toggle is None) or delta is not None:
            return False
        if device_field is not None:
            if type(incarnation) is not int or not 0 <= incarnation < 2**64:
                return False
            if device_action is not None and device_action[2] == "(sti)" and type(delta) is not int:
                return False
            if action == "adjust-headphone-level" and delta * 4 % 1 != 0:
                return False
        elif incarnation is not None:
            return False
        now = time.monotonic()
        with self._lock:
            if not self._online or self._closed:
                return False
            if device_field is not None:
                current = (self._cache.get("control-devices") or {}).get(target)
                if current is None or current.incarnation != incarnation:
                    return False
                if getattr(current, device_field) is None:
                    return False
                if action == "adjust-mic-gain" and current.mic_gain_locked is not False:
                    return False
            if delta is not None and self._queue:
                previous = self._queue[-1]
                # Clamp at the target after applying consecutive turns in one
                # direction. Combining reversals would change clamp semantics.
                if (previous[0:2] == (action, target)
                        and previous[4] == incarnation
                        and previous[2] * delta > 0 and previous[3] > now):
                    self._queue[-1] = (
                        action, target, max(-limit, min(limit, previous[2] + delta)),
                        previous[3], incarnation,
                    )
                    return True
            if len(self._queue) >= MAX_PENDING:
                return False
            self._queue.append((action, target, delta, now + 1.0, incarnation))
            return True

    def _start(self):
        if self._closed:
            return GLib.SOURCE_REMOVE
        self._watch = Gio.bus_watch_name(
            Gio.BusType.SESSION, APP, Gio.BusNameWatcherFlags.NONE,
            self._appeared, self._vanished,
        )
        self._timer = GLib.timeout_add(100, self._tick)
        return GLib.SOURCE_REMOVE

    def close(self):
        with self._lock:
            self._closed = True
        GLib.idle_add(self._stop)

    def _stop(self):
        if self._watch is not None:
            Gio.bus_unwatch_name(self._watch)
            self._watch = None
        if self._timer is not None:
            GLib.source_remove(self._timer)
            self._timer = None
        self._replace_peer(None)
        return GLib.SOURCE_REMOVE

    def _notify(self, topic):
        for update in tuple(self._listeners[topic].values()):
            update()

    def _replace_peer(self, peer):
        if self._peer:
            self._peer[2].cancel()
        self._peer = peer
        self._reading.clear()
        self._next_read.clear()
        self._write_pending = False
        with self._lock:
            self._online = peer is not None
            self._cache.clear()
            self._queue.clear()
        for topic in TOPICS:
            self._notify(topic)

    def _appeared(self, connection, _name, owner):
        if not self._closed:
            self._replace_peer((connection, owner, Gio.Cancellable()))

    def _vanished(self, _connection, _name):
        self._replace_peer(None)

    def _call(self, method, parameters, reply_type, finished):
        peer = self._peer
        connection, owner, cancel = peer

        def finish(bus, result, *_):
            try:
                reply = bus.call_finish(result)
            except GLib.Error:
                reply = None
            if self._peer is peer and not self._closed:
                finished(reply)

        connection.call(
            owner, PATH, INTERFACE, method, parameters,
            GLib.VariantType.new(reply_type), Gio.DBusCallFlags.NO_AUTO_START,
            TIMEOUT_MS, cancel, finish, None,
        )

    def _activate(self, action, parameter, finished):
        args = [] if parameter is None else [parameter]
        self._call("Activate", GLib.Variant("(sava{sv})", (action, args, {})), "()", finished)

    def _read(self, topic):
        self._reading.add(topic)

        def finish(reply):
            targets = None
            if reply is not None:
                description = reply.get_child_value(0)
                state = description.get_child_value(2)
                if description.get_child_value(0).get_boolean() and state.n_children() == 1:
                    value = state.get_child_value(0).get_variant()
                    if value.get_type_string() == "s" and value.get_size() <= 8 * 1024 * 1024:
                        try:
                            targets = decode_targets(topic, json.loads(value.get_string()))
                        except (ValueError, RecursionError):
                            pass
            with self._lock:
                previous = self._cache.get(topic)
                self._cache[topic] = targets
            self._reading.discard(topic)
            if targets != previous:
                self._notify(topic)

        def activated(reply):
            if reply is None:
                finish(None)
            else:
                self._call("Describe", GLib.Variant("(s)", (topic,)), "((bgav))", finish)

        self._activate(topic, None, activated)

    def _tick(self):
        if self._closed:
            return GLib.SOURCE_CONTINUE
        if not self._peer:
            return GLib.SOURCE_CONTINUE
        now = time.monotonic()
        command = None
        with self._lock:
            while self._queue and self._queue[0][3] <= now:
                self._queue.popleft()
            if not self._write_pending and self._queue:
                command = self._queue.popleft()
            viewed = self._last_view.copy()
        if command is not None:
            action, target, delta, _expiry, incarnation = command
            if action in DEVICE_ADJUSTMENTS:
                parameter = GLib.Variant(DEVICE_ADJUSTMENTS[action][2], (target, incarnation, delta))
            elif action in DEVICE_TOGGLES:
                parameter = GLib.Variant("(st)", (target, incarnation))
            elif delta is None:
                parameter = GLib.Variant("s", target)
            else:
                parameter = GLib.Variant("(sd)", (target, delta))
            self._write_pending = True

            def written(_reply):
                self._write_pending = False

            self._activate(action, parameter, written)
        for topic in TOPICS:
            if (topic not in self._reading and self._next_read.get(topic, 0) <= now
                    and (self._listeners[topic] or viewed.get(topic, -100) + 3 > now)):
                self._next_read[topic] = now + UPDATE_SECONDS
                self._read(topic)
        return GLib.SOURCE_CONTINUE
