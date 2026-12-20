#!/usr/bin/env python3
"""Offline mock G-Earth-Rust extension host for end-to-end extension testing (stdlib only).

Speaks the exact binary wire protocol implemented in G-Earth-Rust (`src/extension.rs`):
  Host -> Extension: 2 INFO_REQUEST, 3 INTERCEPT, 5 CONNECTION_START, 6 CONNECTION_END, 7 INIT
  Extension -> Host: 1 EXTENSION_INFO, 2 MANIPULATED_PACKET, 3 REQUEST_FLAGS, 4 SEND_MESSAGE, 98 CONSOLE
"""

from __future__ import annotations

import argparse
import shlex
import socket
import struct
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

# Reuse packet_tool for G-Earth expression encoding.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import packet_tool  # noqa: E402

STANDARD_CATALOG: list[tuple[int, str, bool]] = [
    (1314, "Chat", True),
    (2085, "Shout", True),
    (1543, "Whisper", True),
    (3320, "MoveAvatar", True),
    (2456, "AvatarExpression", True),
    (2080, "Dance", True),
    (1975, "Sign", True),
    (2312, "OpenFlatConnection", True),
    (3301, "LookTo", True),
    (1446, "Chat", False),
    (1036, "Shout", False),
    (2704, "Whisper", False),
    (2031, "RoomReady", False),
    (374, "Users", False),
    (2661, "UserRemove", False),
    (1640, "UserUpdate", False),
    (2491, "AuthenticationOK", False),
    (2725, "UserObject", False),
    (122, "CloseConnection", False),
    (2035, "MOTDNotification", False),
    (1992, "NotificationDialog", False),
]


def pack_str(s: str) -> bytes:
    b = s.encode("utf-8")
    return struct.pack(">H", len(b)) + b


def pack_long_str(s: str) -> bytes:
    b = s.encode("latin-1", errors="replace")
    return struct.pack(">I", len(b)) + b


def pack_frame(header: int, payload: bytes = b"") -> bytes:
    return struct.pack(">IH", 2 + len(payload), header) + payload


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("extension closed connection")
        buf.extend(chunk)
    return bytes(buf)


def recv_frame(sock: socket.socket) -> tuple[int, bytes]:
    length = struct.unpack(">I", recv_exact(sock, 4))[0]
    body = recv_exact(sock, length)
    header = struct.unpack(">H", body[:2])[0]
    return header, body[2:]


def read_str(buf: bytes, pos: int) -> tuple[str, int]:
    n = struct.unpack_from(">H", buf, pos)[0]
    pos += 2
    return buf[pos : pos + n].decode("utf-8", errors="replace"), pos + n


def read_long_str(buf: bytes, pos: int) -> tuple[str, int]:
    n = struct.unpack_from(">I", buf, pos)[0]
    pos += 4
    return buf[pos : pos + n].decode("latin-1"), pos + n


def build_init_packet(connected: bool = True, language: str = "en", theme: str = "G-Earth") -> bytes:
    payload = bytearray()
    payload.append(1 if connected else 0)
    payload.extend(pack_str("G-Earth-Rust"))
    payload.extend(pack_str("1.1.30"))
    payload.extend(struct.pack(">i", 2))
    payload.extend(pack_str("language"))
    payload.extend(pack_str(language))
    payload.extend(pack_str("theme"))
    payload.extend(pack_str(theme))
    return pack_frame(7, bytes(payload))


def build_connection_start(host: str = "game-fr.habbo.com", port: int = 30001) -> bytes:
    payload = bytearray()
    payload.extend(pack_str(host))
    payload.extend(struct.pack(">i", port))
    payload.extend(pack_str("134_classic-js-mock"))
    payload.extend(pack_str("FLASH32"))
    payload.extend(pack_str("FLASH"))
    payload.extend(struct.pack(">i", len(STANDARD_CATALOG)))
    for header, name, is_out in STANDARD_CATALOG:
        payload.extend(struct.pack(">i", header))
        payload.extend(pack_str(""))  # hash
        payload.extend(pack_str(name))
        payload.extend(pack_str(""))  # structure
        payload.append(1 if is_out else 0)
        payload.extend(pack_str("Mock"))
    return pack_frame(5, bytes(payload))


def stringify_packet(frame: bytes) -> str:
    # Beta-29 G-Earth Message.stringify() packet field: length-prefixed ISO-8859-1 bytes.
    return frame.decode("latin-1")


def build_intercept_packet(index: int, direction: str, frame: bytes) -> bytes:
    dir_name = "TOSERVER" if direction == "out" else "TOCLIENT"
    text = f"0\t{index}\t{dir_name}\t{stringify_packet(frame)}"
    payload = pack_long_str(text) + struct.pack(">i", 0)
    return pack_frame(3, payload)


def parse_extension_info(payload: bytes) -> dict[str, Any]:
    pos = 0
    title, pos = read_str(payload, pos)
    author, pos = read_str(payload, pos)
    version, pos = read_str(payload, pos)
    description, pos = read_str(payload, pos)
    on_click = payload[pos] != 0
    pos += 1
    has_file = payload[pos] != 0
    pos += 1
    file_name, pos = read_str(payload, pos)
    cookie, pos = read_str(payload, pos)
    can_leave = payload[pos] != 0
    pos += 1
    can_delete = payload[pos] != 0
    return {
        "title": title,
        "author": author,
        "version": version,
        "description": description,
        "on_click": on_click,
        "file": file_name if has_file else None,
        "cookie": cookie,
        "can_leave": can_leave,
        "can_delete": can_delete,
    }


def run_session(
    run_cmd: str | None,
    port: int,
    intercepts: list[str],
    wait_secs: float,
    timeout_secs: float,
    quiet: bool = False,
) -> dict[str, Any]:
    report: dict[str, Any] = {
        "info": None,
        "intercepts": [],
        "sent_packets": [],
        "console": [],
        "slow_callbacks": 0,
        "exit_code": None,
    }

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    actual_port = srv.getsockname()[1]
    srv.listen(1)
    srv.settimeout(timeout_secs)

    proc: subprocess.Popen[str] | None = None
    if run_cmd:
        cmd_str = run_cmd.replace("{port}", str(actual_port)).replace("{cookie}", "mock-cookie")
        if sys.platform == "win32":
            cmd_list = [
                tok[1:-1] if len(tok) >= 2 and tok[0] == tok[-1] == '"' else tok
                for tok in shlex.split(cmd_str, posix=False)
            ]
        else:
            cmd_list = shlex.split(cmd_str, posix=True)
        proc = subprocess.Popen(cmd_list, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    try:
        conn, _ = srv.accept()
        conn.settimeout(timeout_secs)
        with conn:
            # 1. Handshake
            conn.sendall(pack_frame(2))  # INFO_REQUEST
            hdr, payload = recv_frame(conn)
            if hdr != 1:
                raise RuntimeError(f"Expected EXTENSION_INFO (1), got header {hdr}")
            report["info"] = parse_extension_info(payload)
            if not quiet:
                print(f"[HANDSHAKE] {report['info']['title']} v{report['info']['version']} by {report['info']['author']}")

            # 2. INIT + CONNECTION_START
            conn.sendall(build_init_packet(connected=True))
            conn.sendall(build_connection_start())

            # 3. Send intercepts and collect responses
            for idx, expr in enumerate(intercepts, start=1):
                direction, pkt_hdr, frame = packet_tool.encode_expression(expr)
                t0 = time.perf_counter()
                conn.sendall(build_intercept_packet(idx, direction, frame))
                while True:
                    rhdr, rpay = recv_frame(conn)
                    if rhdr == 2:  # MANIPULATED_PACKET
                        elapsed_ms = (time.perf_counter() - t0) * 1000.0
                        msg_text, _ = read_long_str(rpay, 0)
                        blocked = msg_text.startswith("1\t")
                        slow = elapsed_ms > 200.0
                        if slow:
                            report["slow_callbacks"] += 1
                        entry = {
                            "index": idx,
                            "expr": expr,
                            "header": pkt_hdr,
                            "blocked": blocked,
                            "elapsed_ms": round(elapsed_ms, 2),
                            "slow": slow,
                        }
                        report["intercepts"].append(entry)
                        if not quiet:
                            tag = "SLOW " if slow else ""
                            print(f"[INTERCEPT #{idx}] {tag}blocked={blocked} ({elapsed_ms:.1f} ms) {expr}")
                        break
                    _record_async(rhdr, rpay, report, quiet)

            # 4. Drain asynchronous sends / console logs for `wait_secs`
            deadline = time.perf_counter() + wait_secs
            while time.perf_counter() < deadline:
                conn.settimeout(max(0.05, deadline - time.perf_counter()))
                try:
                    rhdr, rpay = recv_frame(conn)
                    _record_async(rhdr, rpay, report, quiet)
                except (socket.timeout, TimeoutError):
                    break
                except EOFError:
                    break

            # 5. Signal disconnect & close cleanly
            try:
                conn.sendall(pack_frame(6))  # CONNECTION_END
            except OSError:
                pass
    finally:
        srv.close()
        if proc is not None:
            try:
                report["exit_code"] = proc.wait(timeout=4.0)
            except subprocess.TimeoutExpired:
                proc.terminate()
                report["exit_code"] = -1
    return report


def _record_async(hdr: int, payload: bytes, report: dict[str, Any], quiet: bool) -> None:
    if hdr == 4:  # SEND_MESSAGE
        direction = "in" if payload[0] == 0 else "out"
        plen = struct.unpack_from(">i", payload, 1)[0]
        raw = payload[5 : 5 + plen]
        pkt_hdr = struct.unpack_from(">H", raw, 4)[0] if len(raw) >= 6 else -1
        report["sent_packets"].append({"direction": direction, "header": pkt_hdr, "hex": raw.hex()})
        if not quiet:
            print(f"[SEND {direction.upper()}] header={pkt_hdr} ({len(raw)} bytes)")
    elif hdr == 98:  # CONSOLE
        text, _ = read_str(payload, 0)
        report["console"].append(text)
        if not quiet:
            print(f"[CONSOLE] {text}")
    elif hdr == 3:  # REQUEST_FLAGS
        pass


def selftest() -> None:
    """Spawn a tiny inline extension client against fake_gearth and verify full lifecycle."""
    mini_ext = (
        "import socket, struct, sys\n"
        "port = int(sys.argv[2])\n"
        "s = socket.create_connection(('127.0.0.1', port), timeout=5)\n"
        "def rx():\n"
        "  n = struct.unpack('>I', s.recv(4))[0]\n"
        "  b = b''\n"
        "  while len(b) < n: b += s.recv(n - len(b))\n"
        "  return struct.unpack('>H', b[:2])[0], b[2:]\n"
        "def pstr(t): b=t.encode(); return struct.pack('>H', len(b))+b\n"
        "def send(h, p=b''): s.sendall(struct.pack('>IH', 2+len(p), h)+p)\n"
        "h, _ = rx(); assert h == 2\n"
        "info = pstr('SelfTest')+pstr('Bot')+pstr('1.0')+pstr('desc')+bytes([0,0])+pstr('')+pstr('mock-cookie')+bytes([1,1])\n"
        "send(1, info)\n"
        "send(98, pstr('[green]Ready'))\n"
        "while True:\n"
        "  try: h, p = rx()\n"
        "  except Exception: break\n"
        "  if h == 3:\n"
        "    n = struct.unpack_from('>I', p, 0)[0]\n"
        "    txt = p[4:4+n].decode('latin-1')\n"
        "    blocked = '1' + txt[1:]\n"
        "    b = blocked.encode('latin-1')\n"
        "    send(2, struct.pack('>I', len(b)) + b + struct.pack('>i', 0))\n"
        "    pkt = struct.pack('>IH', 2, 2704)\n"
        "    send(4, bytes([0]) + struct.pack('>i', len(pkt)) + pkt + struct.pack('>i', 0))\n"
        "  elif h == 6:\n"
        "    break\n"
        "s.close()\n"
    )
    cmd = f'"{sys.executable}" -c {shlex.quote(mini_ext)} -p {{port}}'
    if sys.platform == "win32":
        # Avoid Windows shlex quoting issues by passing through a temp file
        import tempfile

        with tempfile.NamedTemporaryFile("w", suffix=".py", delete=False, encoding="utf-8") as tf:
            tf.write(mini_ext)
            script_path = Path(tf.name)
        try:
            res = run_session(
                f'"{sys.executable}" "{script_path}" -p {{port}}',
                0,
                ['{out:Chat}{s:"!ping"}{i:0}{i:-1}'],
                wait_secs=0.3,
                timeout_secs=5.0,
                quiet=True,
            )
        finally:
            script_path.unlink(missing_ok=True)
    else:
        res = run_session(cmd, 0, ['{out:Chat}{s:"!ping"}{i:0}{i:-1}'], wait_secs=0.3, timeout_secs=5.0, quiet=True)

    assert res["info"]["title"] == "SelfTest"
    assert len(res["intercepts"]) == 1 and res["intercepts"][0]["blocked"] is True
    assert res["slow_callbacks"] == 0
    assert len(res["sent_packets"]) == 1 and res["sent_packets"][0]["header"] == 2704
    assert "[green]Ready" in res["console"]
    assert res["exit_code"] == 0
    print("OK fake_gearth selftest passed")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--run", default=None, help="Command with {port} placeholder to launch the extension")
    ap.add_argument("--port", type=int, default=0, help="TCP port to listen on (0 = ephemeral)")
    ap.add_argument("--intercept", action="append", default=[], help="G-Earth expression to send as intercept")
    ap.add_argument("--wait", type=float, default=0.8, help="Seconds to drain async sends after intercepts")
    ap.add_argument("--timeout", type=float, default=10.0, help="Socket accept/read timeout")
    ap.add_argument("--selftest", action="store_true", help="Run built-in loopback self-test")
    args = ap.parse_args(argv)

    if args.selftest:
        selftest()
        return 0

    res = run_session(args.run, args.port, args.intercept, args.wait, args.timeout)
    if res["slow_callbacks"] > 0:
        print(f"WARNING: {res['slow_callbacks']} slow intercept callback(s) (> 200 ms)", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
