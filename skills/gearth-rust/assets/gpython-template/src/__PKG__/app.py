"""Core extension logic (decoupled from g_python so unit tests run offline without Habbo)."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Callable

from .guard import find_missing_packets
from .hotelui import HotelUI
from .outbox import Outbox

REQUIRED_PACKETS = ("Chat", "Whisper", "RoomReady", "CloseConnection")


@dataclass
class SessionState:
    room_id: int | None = None
    users: dict[int, str] = field(default_factory=dict)

    def reset(self) -> None:
        self.room_id = None
        self.users.clear()


class App:
    def __init__(
        self,
        outbox: Outbox,
        ui: HotelUI,
        log: Callable[[str, str], None],
    ) -> None:
        self.outbox = outbox
        self.ui = ui
        self.log = log
        self.state = SessionState()

    def on_connect(self, available_packet_names: list[str]) -> list[str]:
        self.state.reset()
        missing = find_missing_packets(available_packet_names, REQUIRED_PACKETS)
        if missing:
            self.log(f"[__TITLE__] Missing packet names: {', '.join(missing)}", "red")
        else:
            self.log("[__TITLE__] Connected and ready", "green")
        return missing

    def on_disconnect(self) -> None:
        self.state.reset()
        self.log("[__TITLE__] Disconnected", "orange")

    def on_room_ready(self, room_id: int) -> None:
        self.state.room_id = room_id
        self.state.users.clear()

    def on_close_connection(self) -> None:
        self.state.reset()

    def handle_outgoing_chat(self, text: str) -> bool:
        """Handle an outgoing chat message. Return True to block it from reaching Habbo."""
        cmd = text.strip()
        if cmd == "!ping":
            room_info = f" (room #{self.state.room_id})" if self.state.room_id else ""
            self.ui.whisper(f"[__TITLE__] Pong!{room_info}")
            return True
        if cmd == "!help":
            self.ui.popup("__TITLE__ Commands", "!ping - check extension status", "!help - show this help")
            return True
        return False
