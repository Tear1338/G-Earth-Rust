# G-Python Scripting Guide for G-Earth-Rust

G-Python (`g-python==0.1.6`) is the fastest way to write Habbo scripts and full extensions for
G-Earth-Rust.

## 1. Setup

```bash
python -m pip install g-python==0.1.6
```
(Or use `uv` with the generated `pyproject.toml` from `scripts/scaffold.py`.)

Launch arguments passed by G-Earth-Rust (or manually in a terminal):
```bash
python my_script.py -p 9092
```
`sys.argv` is parsed automatically by `Extension(extension_info, sys.argv)`.

## 2. Golden Threading Architecture

G-Python invokes `intercept(...)` callbacks on its **socket reader thread** while G-Earth-Rust is
waiting for `MANIPULATED_PACKET` before forwarding the frame to Habbo:
- **DO NOT** call `ext.send_to_server(...)`, `ext.send_to_client(...)`, `time.sleep(...)`, or
  blocking HTTP requests inside an intercept callback.
- **DO** parse the fields you need, optionally set `message.is_blocked = True` (e.g. for custom
  `!commands`), enqueue an action onto a bounded `queue.Queue`, and return immediately.
- Run a dedicated daemon worker thread (`Outbox`) that drains the queue with rate limiting
  (`min_interval = 0.65s` for chat/whisper, `0.25s` for movement).

## 3. Minimal Safe Single-File Script

```python
import queue
import sys
import threading
import time
from g_python.gextension import Extension
from g_python.hdirection import Direction
from g_python.hmessage import HMessage
from g_python.hpacket import HPacket

INFO = {
    "title": "Quick Ping",
    "description": "Replies to !ping locally without sending anything to the room",
    "version": "1.0.0",
    "author": "Tear1338",
}

ext = Extension(INFO, sys.argv)
outbox: queue.Queue[tuple[Direction, HPacket]] = queue.Queue(maxsize=64)
stop_event = threading.Event()


def worker() -> None:
    while not stop_event.is_set():
        try:
            direction, pkt = outbox.get(timeout=0.2)
        except queue.Empty:
            continue
        if direction == Direction.TO_SERVER:
            ext.send_to_server(pkt)
        else:
            ext.send_to_client(pkt)
        time.sleep(0.25)


def on_chat(msg: HMessage) -> None:
    text = msg.packet.read_string()
    if text.strip() == "!ping":
        msg.is_blocked = True
        reply = HPacket("Whisper", -1, "[Quick Ping] Pong!", 0, 34, 0, -1)
        try:
            outbox.put_nowait((Direction.TO_CLIENT, reply))
        except queue.Full:
            pass


ext.intercept(Direction.TO_SERVER, on_chat, "Chat")
ext.on_event("connection_start", lambda: ext.write_to_console("Connected!", "green"))
ext.on_event("connection_end", lambda: ext.write_to_console("Disconnected", "orange"))

threading.Thread(target=worker, daemon=True).start()
ext.start()
stop_event.set()
```

## 4. Client-Only Feedback UI (Zero Server Traffic!)

Never spam room chat with debug messages. Send `Direction.TO_CLIENT` packets instead:

1. **Local Whisper Bubble** (clean, non-intrusive, style `34` = Habbo bot/wired bubble):
   ```python
   HPacket("Whisper", -1, "[MyScript] Ready!", 0, 34, 0, -1)
   ```
   Useful bubble styles: `0` = classic white, `1` = red, `2` = blue, `3` = yellow, `34` = dark
   staff/wired bubble.

2. **MOTD Popup Dialog** (multi-line info box):
   ```python
   HPacket("MOTDNotification", 1, "MyScript v1.0\nLine 2\nLine 3")
   ```

3. **Rich Notification Dialog**:
   ```python
   HPacket(
       "NotificationDialog",
       "generic",
       2,
       "title", "MyScript",
       "message", "Operation completed.",
   )
   ```

4. **Extension Console Log** (appears in G-Earth-Rust's Extension Console):
   ```python
   ext.write_to_console("Room entered: #12345", "green")
   ```

## 5. Packet Guard (Fail Loudly on Missing Names)

Always check that the active client revision exposes every packet name your script depends on
when `connection_start` fires (implemented in `assets/gpython-template/src/__PKG__/guard.py`):
- Inspect `ext.packet_infos` (or resolve each name via `HPacket(name)`).
- If any required packet is missing on a new client update, log a clear `[red]` warning in the
  Extension Console instead of silently failing or crashing.

## 6. Common Recipes

### A. Command Handler (`!cmd arg1 arg2`)
- Intercept `Direction.TO_SERVER` on `"Chat"` (and optionally `"Shout"`).
- Check `text.startswith("!")`, set `msg.is_blocked = True` so Habbo never receives the command,
  and dispatch the command to your worker thread.

### B. Room & Avatar Tracker
- On `RoomReady`: `model, room_id = pkt.read("si")`; clear `users = {}`.
- On `Users`: read `count = pkt.read_int()`, loop users (`id`, `name`, `motto`, `figure`,
  `room_index`, `x`, `y`, `z`, `dir`, `entity_type`).
- On `UserRemove`: `idx = int(pkt.read_string())`; pop from `users`.
- On `UserUpdate`: update `(x, y, z)` for each `room_index` in the update list.
- On `CloseConnection` or `connection_end`: clear `users` and `room_id`.

### C. Repeating / Paced Actions
- Never use `while True: send(...)` without `stop_event.wait(delay)`.
- Always respect `stop_event` so disconnecting or stopping the script cancels pending loops
  immediately.
