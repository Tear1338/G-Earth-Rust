"""Entry point wiring App to G-Python and G-Earth-Rust."""

from __future__ import annotations

import sys
from g_python.gextension import Extension
from g_python.hdirection import Direction
from g_python.hmessage import HMessage
from g_python.hpacket import HPacket

from . import __version__
from .app import App
from .hotelui import HotelUI
from .outbox import Outbox

EXTENSION_INFO = {
    "title": "__TITLE__",
    "description": "__DESCRIPTION__",
    "version": __version__,
    "author": "__AUTHOR__",
}


def main() -> None:
    ext = Extension(EXTENSION_INFO, sys.argv)
    outbox = Outbox(ext.send_to_server, ext.send_to_client)
    ui = HotelUI(outbox.send_to_client, HPacket)
    app = App(outbox, ui, ext.write_to_console)

    def on_chat(msg: HMessage) -> None:
        text = msg.packet.read_string()
        if app.handle_outgoing_chat(text):
            msg.is_blocked = True

    def on_room_ready(msg: HMessage) -> None:
        _model = msg.packet.read_string()
        room_id = msg.packet.read_int()
        app.on_room_ready(room_id)

    def on_connect() -> None:
        names = [info.name for info in getattr(ext, "packet_infos", []) if getattr(info, "name", None)]
        app.on_connect(names)

    ext.intercept(Direction.TO_SERVER, on_chat, "Chat")
    ext.intercept(Direction.TO_CLIENT, on_room_ready, "RoomReady")
    ext.intercept(Direction.TO_CLIENT, lambda _m: app.on_close_connection(), "CloseConnection")
    ext.on_event("connection_start", on_connect)
    ext.on_event("connection_end", app.on_disconnect)

    outbox.start()
    try:
        ext.start()
    finally:
        outbox.stop()


if __name__ == "__main__":
    main()
