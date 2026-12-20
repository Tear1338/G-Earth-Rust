"""Bounded, rate-limited worker thread so intercept callbacks never block or send directly."""

from __future__ import annotations

import queue
import threading
import time
from typing import Any, Callable


class Outbox:
    def __init__(
        self,
        send_server: Callable[[Any], None],
        send_client: Callable[[Any], None],
        server_delay: float = 0.65,
        maxsize: int = 128,
    ) -> None:
        self._send_server = send_server
        self._send_client = send_client
        self._server_delay = server_delay
        self._queue: queue.Queue[tuple[str, Any]] = queue.Queue(maxsize=maxsize)
        self._stop = threading.Event()
        self._thread: threading.Thread | None = None

    def start(self) -> None:
        if self._thread is not None and self._thread.is_alive():
            return
        self._stop.clear()
        self._thread = threading.Thread(target=self._run, name="__PKG__-outbox", daemon=True)
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        if self._thread is not None:
            self._thread.join(timeout=2.0)

    def send_to_server(self, packet: Any) -> bool:
        return self._enqueue("server", packet)

    def send_to_client(self, packet: Any) -> bool:
        return self._enqueue("client", packet)

    def _enqueue(self, target: str, packet: Any) -> bool:
        try:
            self._queue.put_nowait((target, packet))
            return True
        except queue.Full:
            return False

    def _run(self) -> None:
        last_server = 0.0
        while not self._stop.is_set():
            try:
                target, packet = self._queue.get(timeout=0.1)
            except queue.Empty:
                continue
            if target == "server":
                wait = self._server_delay - (time.monotonic() - last_server)
                if wait > 0 and self._stop.wait(wait):
                    break
                self._send_server(packet)
                last_server = time.monotonic()
            else:
                self._send_client(packet)
