#!/usr/bin/env python3
"""Fake desktop shell for the Linux runtime harness.

Owns `org.kde.StatusNotifierWatcher` and `org.freedesktop.Notifications` on the
session bus, so a real tray icon and real notifications can be observed without
a desktop environment. Needs `python3-dbus` and `python3-gi`.

  fake_desktop.py serve --out state.json
      Runs until SIGTERM. Rewrites state.json after every change:
      {"tray": {"registered": [...], "items": [{service, path, title, icon_name,
       icon_pixmaps, tooltip, menu: [{id, label, enabled, type}]}]},
       "notifications": [{id, app, summary, body, actions, hints, timeout}],
       "actions": [{id, action}], "closed": [{id, reason}]}
  fake_desktop.py invoke [--id N] [--action default]
      Clicks notification N (default: the latest) through the running server:
      ActivationToken, ActionInvoked and NotificationClosed, sent like GNOME
      sends them, only to the connection that sent the notification.
  fake_desktop.py tray-click [--token TOKEN] [--late]
      Left-clicks the first tray item like a panel does: the activation token,
      then Activate. --late sends the token after Activate.
  fake_desktop.py tray-menu --label LABEL [--token TOKEN]
      Clicks the menu row LABEL of the first tray item, with the token first.
  fake_desktop.py refresh
      Asks the running server to re-read every registered tray item now.
"""

import argparse
import json
import os
import signal
import sys
import tempfile

import dbus
import dbus.lowlevel
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

WATCHER = "org.kde.StatusNotifierWatcher"
WATCHER_PATH = "/StatusNotifierWatcher"
NOTIFICATIONS = "org.freedesktop.Notifications"
NOTIFICATIONS_PATH = "/org/freedesktop/Notifications"
CONTROL = "test.arcaneuplink.FakeDesktop"
CONTROL_PATH = "/test/arcaneuplink/FakeDesktop"
ITEM_IFACE = "org.kde.StatusNotifierItem"
MENU_IFACE = "com.canonical.dbusmenu"
PROPS = "org.freedesktop.DBus.Properties"


def plain(value):
    """Converts dbus-python values into JSON-serialisable Python values."""
    if isinstance(value, (dbus.Byte, dbus.Int16, dbus.UInt16, dbus.Int32, dbus.UInt32,
                          dbus.Int64, dbus.UInt64)):
        return int(value)
    if isinstance(value, dbus.Boolean):
        return bool(value)
    if isinstance(value, (dbus.String, dbus.ObjectPath, dbus.Signature)):
        return str(value)
    if isinstance(value, dbus.Double):
        return float(value)
    if isinstance(value, (dbus.Dictionary, dict)):
        return {str(k): plain(v) for k, v in value.items()}
    if isinstance(value, (dbus.Array, dbus.Struct, list, tuple)):
        return [plain(v) for v in value]
    return value


class State:
    """JSON state file, replaced atomically so readers never see a torn write."""

    def __init__(self, path):
        self.path = path
        self.data = {
            "tray": {"registered": [], "items": []},
            "notifications": [],
            "actions": [],
            "closed": [],
        }
        self.flush()

    def flush(self):
        directory = os.path.dirname(os.path.abspath(self.path))
        fd, tmp = tempfile.mkstemp(dir=directory, prefix=".state-")
        with os.fdopen(fd, "w") as handle:
            json.dump(self.data, handle, indent=2, sort_keys=True)
        os.replace(tmp, self.path)


class Watcher(dbus.service.Object):
    def __init__(self, bus, state, on_register):
        super().__init__(bus, WATCHER_PATH)
        self.state = state
        self.on_register = on_register
        self.registered = []

    @dbus.service.method(WATCHER, in_signature="s", sender_keyword="sender")
    def RegisterStatusNotifierItem(self, service, sender=None):
        entry = service if not service.startswith("/") else f"{sender}{service}"
        if entry not in self.registered:
            self.registered.append(entry)
        self.state.data["tray"]["registered"] = list(self.registered)
        self.state.flush()
        self.StatusNotifierItemRegistered(entry)
        GLib.timeout_add(300, self.on_register, entry, sender)

    @dbus.service.method(WATCHER, in_signature="s")
    def RegisterStatusNotifierHost(self, service):
        pass

    @dbus.service.signal(WATCHER, signature="s")
    def StatusNotifierItemRegistered(self, service):
        pass

    @dbus.service.signal(WATCHER, signature="")
    def StatusNotifierHostRegistered(self):
        pass

    @dbus.service.method(PROPS, in_signature="ss", out_signature="v")
    def Get(self, interface, name):
        return self.GetAll(interface)[name]

    @dbus.service.method(PROPS, in_signature="s", out_signature="a{sv}")
    def GetAll(self, interface):
        return {
            "RegisteredStatusNotifierItems": dbus.Array(self.registered, signature="s"),
            "IsStatusNotifierHostRegistered": dbus.Boolean(True),
            "ProtocolVersion": dbus.Int32(0),
        }


class Notifications(dbus.service.Object):
    def __init__(self, bus, state):
        super().__init__(bus, NOTIFICATIONS_PATH)
        self.state = state
        self.next_id = 1
        self.senders = {}

    @dbus.service.method(NOTIFICATIONS, out_signature="as")
    def GetCapabilities(self):
        return ["actions", "body", "body-markup"]

    @dbus.service.method(NOTIFICATIONS, out_signature="ssss")
    def GetServerInformation(self):
        return "fake-desktop", "arcane-uplink-tests", "1.0", "1.2"

    @dbus.service.method(NOTIFICATIONS, in_signature="susssasa{sv}i", out_signature="u",
                         sender_keyword="sender")
    def Notify(self, app, replaces, icon, summary, body, actions, hints, timeout, sender=None):
        replaces = int(replaces)
        nid = replaces or self.next_id
        if not replaces:
            self.next_id += 1
        self.state.data["notifications"].append({
            "id": nid,
            "app": str(app),
            "summary": str(summary),
            "body": str(body),
            "actions": plain(actions),
            "hints": {k: v for k, v in plain(hints).items() if isinstance(v, (str, int, float, bool))},
            "timeout": int(timeout),
        })
        self.senders[nid] = sender
        self.state.flush()
        return dbus.UInt32(nid)

    def click(self, nid, action):
        self._tell(nid, "ActivationToken", "us", f"fake-activation-{nid}")
        self._tell(nid, "ActionInvoked", "us", action)
        self._tell(nid, "NotificationClosed", "uu", dbus.UInt32(2))

    def _tell(self, nid, member, signature, value):
        message = dbus.lowlevel.SignalMessage(NOTIFICATIONS_PATH, NOTIFICATIONS, member)
        message.set_destination(self.senders[nid])
        message.append(dbus.UInt32(nid), value, signature=signature)
        self.connection.send_message(message)

    @dbus.service.method(NOTIFICATIONS, in_signature="u")
    def CloseNotification(self, nid):
        self.state.data["closed"].append({"id": int(nid), "reason": 3})
        self.state.flush()
        self.NotificationClosed(nid, dbus.UInt32(3))

    @dbus.service.signal(NOTIFICATIONS, signature="uu")
    def NotificationClosed(self, nid, reason):
        pass



class Control(dbus.service.Object):
    def __init__(self, bus, state, notifications, refresh):
        super().__init__(bus, CONTROL_PATH)
        self.bus = bus
        self.state = state
        self.notifications = notifications
        self.refresh = refresh

    @dbus.service.method(CONTROL, in_signature="us", out_signature="b")
    def Invoke(self, nid, action):
        known = [n["id"] for n in self.state.data["notifications"]]
        if not known:
            return False
        nid = int(nid) or known[-1]
        self.state.data["actions"].append({"id": nid, "action": str(action)})
        self.state.flush()
        self.notifications.click(nid, str(action))
        return True

    @dbus.service.method(CONTROL)
    def Refresh(self):
        self.refresh()

    @dbus.service.method(CONTROL, in_signature="sb", out_signature="b")
    def TrayClick(self, token, late):
        item = self._tray_item()
        if not item:
            return False
        calls = [("Activate", "ii", (0, 0))]
        if token:
            calls.insert(1 if late else 0, ("ProvideXdgActivationToken", "s", (token,)))
        for member, signature, args in calls:
            self._send(item, item["path"], ITEM_IFACE, member, signature, args)
        return True

    @dbus.service.method(CONTROL, in_signature="ss", out_signature="b")
    def TrayMenu(self, label, token):
        item = self._tray_item() or {}
        rows = [row["id"] for row in item.get("menu", []) if row["label"] == label]
        if not rows:
            return False
        if token:
            self._send(item, item["path"], ITEM_IFACE, "ProvideXdgActivationToken", "s", (token,))
        self._send(item, item["menu_path"], MENU_IFACE, "Event", "isvu",
                   (rows[0], "clicked", dbus.String("", variant_level=1), dbus.UInt32(0)))
        return True

    def _tray_item(self):
        return next(iter(self.state.data["tray"]["items"]), None)

    def _send(self, item, path, interface, member, signature, args):
        """Sends without waiting, so the messages stay in order on one connection."""
        message = dbus.lowlevel.MethodCallMessage(item["service"], path, interface, member)
        message.set_no_reply(True)
        message.append(*args, signature=signature)
        self.bus.send_message(message)


class Introspector:
    """Reads a registered tray item the way a panel would."""

    def __init__(self, bus, state):
        self.bus = bus
        self.state = state

    def read(self, entry, sender):
        service, _, path = entry.partition("/")
        path = "/" + path if path else "/StatusNotifierItem"
        service = service or sender
        item = {"service": service, "path": path}
        try:
            proxy = self.bus.get_object(service, path, introspect=False)
            props = dbus.Interface(proxy, PROPS)
            for name, key in (("Id", "id"), ("Title", "title"), ("Category", "category"),
                              ("Status", "status"), ("IconName", "icon_name")):
                item[key] = self._get(props, name)
            pixmaps = self._get(props, "IconPixmap") or []
            item["icon_pixmaps"] = [
                {"width": p[0], "height": p[1], "bytes": len(p[2]),
                 "opaque_pixels": sum(1 for i in range(0, len(p[2]), 4) if p[2][i] > 0)}
                for p in pixmaps
            ]
            tooltip = self._get(props, "ToolTip")
            if tooltip:
                item["tooltip"] = {"icon_name": tooltip[0], "title": tooltip[2],
                                   "description": tooltip[3]}
            menu_path = self._get(props, "Menu")
            item["menu_path"] = menu_path
            item["menu"] = self._menu(service, menu_path) if menu_path else []
        except dbus.DBusException as error:
            item["error"] = str(error)
        return item

    @staticmethod
    def _get(props, name):
        try:
            return plain(props.Get(ITEM_IFACE, name))
        except dbus.DBusException:
            return None

    def _menu(self, service, path):
        proxy = self.bus.get_object(service, path, introspect=False)
        menu = dbus.Interface(proxy, MENU_IFACE)
        _, layout = menu.GetLayout(0, -1, dbus.Array([], signature="s"))
        rows = []

        def walk(node):
            node_id, props, children = node
            props = plain(props)
            if node_id != 0:
                rows.append({
                    "id": int(node_id),
                    "label": props.get("label", "").replace("_", ""),
                    "enabled": props.get("enabled", True),
                    "type": props.get("type", "standard"),
                })
            for child in children:
                walk(child)

        walk(layout)
        return rows


def serve(out):
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    state = State(out)
    introspector = Introspector(bus, state)
    items = {}

    def refresh_entry(entry, sender):
        items[entry] = introspector.read(entry, sender)
        state.data["tray"]["items"] = list(items.values())
        state.flush()
        return False

    watcher = Watcher(bus, state, refresh_entry)
    notifications = Notifications(bus, state)

    def refresh():
        for entry in list(items):
            refresh_entry(entry, None)

    control = Control(bus, state, notifications, refresh)
    names = [dbus.service.BusName(name, bus, do_not_queue=True)
             for name in (WATCHER, NOTIFICATIONS, CONTROL)]
    watcher.StatusNotifierHostRegistered()
    loop = GLib.MainLoop()
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGTERM, loop.quit)
    GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGINT, loop.quit)
    print("fake-desktop: ready", flush=True)
    loop.run()
    del names, control


def call(method, *args):
    bus = dbus.SessionBus()
    proxy = bus.get_object(CONTROL, CONTROL_PATH)
    return getattr(dbus.Interface(proxy, CONTROL), method)(*args)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    serve_parser = sub.add_parser("serve")
    serve_parser.add_argument("--out", required=True)
    invoke = sub.add_parser("invoke")
    invoke.add_argument("--id", type=int, default=0)
    invoke.add_argument("--action", default="default")
    tray_click = sub.add_parser("tray-click")
    tray_click.add_argument("--token", default="")
    tray_click.add_argument("--late", action="store_true")
    tray_menu = sub.add_parser("tray-menu")
    tray_menu.add_argument("--label", required=True)
    tray_menu.add_argument("--token", default="")
    sub.add_parser("refresh")
    args = parser.parse_args()

    if args.command == "serve":
        serve(args.out)
    elif args.command == "invoke":
        if not call("Invoke", dbus.UInt32(args.id), args.action):
            print("fake-desktop: no notification to invoke", file=sys.stderr)
            return 1
    elif args.command == "tray-click":
        if not call("TrayClick", args.token, args.late):
            print("fake-desktop: no tray item to click", file=sys.stderr)
            return 1
    elif args.command == "tray-menu":
        if not call("TrayMenu", args.label, args.token):
            print(f"fake-desktop: no tray menu row '{args.label}'", file=sys.stderr)
            return 1
    else:
        call("Refresh")
    return 0


if __name__ == "__main__":
    sys.exit(main())
