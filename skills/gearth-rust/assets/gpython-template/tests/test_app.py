"""Offline unit tests for __TITLE__ (run with `python -m unittest discover -s tests`)."""

from __future__ import annotations

import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))

from __PKG__.app import App, REQUIRED_PACKETS  # noqa: E402
from __PKG__.hotelui import HotelUI  # noqa: E402
from __PKG__.outbox import Outbox  # noqa: E402


class TestApp(unittest.TestCase):
    def test_ping_command_blocks_and_whispers_locally(self) -> None:
        server_sent: list[tuple] = []
        client_sent: list[tuple] = []
        logs: list[tuple[str, str]] = []

        outbox = Outbox(server_sent.append, client_sent.append, server_delay=0.01)
        ui = HotelUI(outbox.send_to_client, lambda *args: args)
        app = App(outbox, ui, lambda text, color: logs.append((text, color)))
        outbox.start()
        try:
            missing = app.on_connect(list(REQUIRED_PACKETS))
            self.assertEqual(missing, [])
            app.on_room_ready(4242)
            self.assertTrue(app.handle_outgoing_chat("!ping"))
            self.assertFalse(app.handle_outgoing_chat("hello everyone"))
            time.sleep(0.15)
        finally:
            outbox.stop()

        self.assertEqual(server_sent, [])
        self.assertEqual(len(client_sent), 1)
        self.assertEqual(client_sent[0][0], "Whisper")
        self.assertIn("room #4242", client_sent[0][2])

    def test_missing_packets_are_reported(self) -> None:
        logs: list[tuple[str, str]] = []
        outbox = Outbox(lambda _: None, lambda _: None)
        ui = HotelUI(outbox.send_to_client, lambda *args: args)
        app = App(outbox, ui, lambda text, color: logs.append((text, color)))
        missing = app.on_connect(["Chat"])
        self.assertIn("RoomReady", missing)
        self.assertEqual(logs[-1][1], "red")


if __name__ == "__main__":
    unittest.main()
