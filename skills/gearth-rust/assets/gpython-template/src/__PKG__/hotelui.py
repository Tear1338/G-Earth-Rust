"""Client-only UI helpers (local whisper bubbles and MOTD popups, zero server traffic)."""

from __future__ import annotations

from typing import Any, Callable


class HotelUI:
    def __init__(self, send_client: Callable[[Any], bool], packet_factory: Callable[..., Any]) -> None:
        self._send_client = send_client
        self._packet_factory = packet_factory

    def whisper(self, text: str, style: int = 34) -> bool:
        return self._send_client(self._packet_factory("Whisper", -1, text, 0, style, 0, -1))

    def popup(self, *lines: str) -> bool:
        body = "\n".join(lines)
        return self._send_client(self._packet_factory("MOTDNotification", 1, body))
