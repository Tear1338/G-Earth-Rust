#!/usr/bin/env python3
"""Offline EVA_WIRE packet encoder/decoder, Sulek lookup, and Classic HTML5 map inspector (stdlib only)."""

from __future__ import annotations

import argparse
import json
import re
import struct
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

CACHE_DIR = Path.home() / ".cache" / "gearth-rust-skill"
CACHE_TTL_SECS = 7 * 24 * 3600

# Fallback well-known WIN63 headers for quick offline expression encoding when no --header is given.
DEFAULT_HEADERS: dict[tuple[str, str], int] = {
    ("out", "Chat"): 1314,
    ("out", "Shout"): 2085,
    ("out", "Whisper"): 1543,
    ("out", "MoveAvatar"): 3320,
    ("out", "AvatarExpression"): 2456,
    ("out", "Dance"): 2080,
    ("out", "Sign"): 1975,
    ("out", "OpenFlatConnection"): 2312,
    ("out", "LookTo"): 3301,
    ("in", "Chat"): 1446,
    ("in", "Shout"): 1036,
    ("in", "Whisper"): 2704,
    ("in", "RoomReady"): 2031,
    ("in", "Users"): 374,
    ("in", "UserRemove"): 2661,
    ("in", "UserUpdate"): 1640,
    ("in", "AuthenticationOK"): 2491,
    ("in", "UserObject"): 2725,
    ("in", "CloseConnection"): 122,
    ("in", "MOTDNotification"): 2035,
    ("in", "NotificationDialog"): 1992,
}

TOKEN_RE = re.compile(r"\{([a-zA-Z]+):((?:\"[^\"\\]*(?:\\.[^\"\\]*)*\")|[^}]*)\}")


def _unescape_string(raw: str) -> str:
    if len(raw) >= 2 and raw[0] == '"' and raw[-1] == '"':
        return json.loads(raw)
    return raw


def encode_expression(expr: str, header_override: int | None = None) -> tuple[str, int, bytes]:
    """Encode a G-Earth expression like `{out:Chat}{s:"hi"}{i:0}{i:-1}` into EVA_WIRE bytes."""
    direction = "out"
    header: int | None = header_override
    body = bytearray()

    tokens = list(TOKEN_RE.finditer(expr))
    if not tokens:
        raise ValueError("No valid G-Earth tokens found in expression")

    for match in tokens:
        kind, raw_val = match.group(1), match.group(2).strip()
        if kind in ("out", "in"):
            direction = kind
            if header is None:
                if raw_val.isdigit():
                    header = int(raw_val)
                else:
                    header = DEFAULT_HEADERS.get((kind, raw_val))
                    if header is None:
                        raise ValueError(
                            f"Unknown packet name {kind}:{raw_val}; pass --header <id> or run `sulek {raw_val}`"
                        )
        elif kind == "h":
            header = int(raw_val)
        elif kind == "i":
            body.extend(struct.pack(">i", int(raw_val)))
        elif kind == "u":
            body.extend(struct.pack(">H", int(raw_val)))
        elif kind == "l":
            body.extend(struct.pack(">q", int(raw_val)))
        elif kind == "d":
            body.extend(struct.pack(">d", float(raw_val)))
        elif kind == "f":
            body.extend(struct.pack(">f", float(raw_val)))
        elif kind == "b":
            val = raw_val.lower()
            if val in ("true", "1"):
                body.append(1)
            elif val in ("false", "0"):
                body.append(0)
            else:
                raise ValueError(f"Invalid boolean token: {raw_val}")
        elif kind == "B":
            body.append(int(raw_val) & 0xFF)
        elif kind == "s":
            encoded = _unescape_string(raw_val).encode("utf-8")
            body.extend(struct.pack(">H", len(encoded)))
            body.extend(encoded)
        else:
            raise ValueError(f"Unsupported token type: {{{kind}:...}}")

    if header is None:
        raise ValueError("Expression is missing a header token ({out:Name}, {in:Name}, or {h:id})")

    frame = struct.pack(">IH", 2 + len(body), header) + bytes(body)
    return direction, header, frame


def decode_evawire(raw: bytes, layout: str) -> dict[str, Any]:
    """Decode an EVA_WIRE packet (with 6-byte length+header prefix) using space-separated type codes."""
    if len(raw) < 6:
        raise ValueError(f"EVA_WIRE frame too short ({len(raw)} bytes, need >= 6)")
    length, header = struct.unpack_from(">IH", raw, 0)
    pos = 6
    fields: list[dict[str, Any]] = []
    codes = layout.split() if layout.strip() else []

    for idx, code in enumerate(codes):
        if code == "i":
            val = struct.unpack_from(">i", raw, pos)[0]
            pos += 4
        elif code == "u":
            val = struct.unpack_from(">H", raw, pos)[0]
            pos += 2
        elif code == "l":
            val = struct.unpack_from(">q", raw, pos)[0]
            pos += 8
        elif code == "d":
            val = struct.unpack_from(">d", raw, pos)[0]
            pos += 8
        elif code == "f":
            val = struct.unpack_from(">f", raw, pos)[0]
            pos += 4
        elif code == "b":
            val = raw[pos] != 0
            pos += 1
        elif code == "B":
            val = raw[pos]
            pos += 1
        elif code == "s":
            slen = struct.unpack_from(">H", raw, pos)[0]
            pos += 2
            if pos + slen > len(raw):
                raise ValueError(f"String field #{idx} needs {slen} bytes at offset {pos}, only {len(raw) - pos} left")
            val = raw[pos : pos + slen].decode("utf-8", errors="replace")
            pos += slen
        else:
            raise ValueError(f"Unsupported layout code {code!r} (valid: i u l d f b B s)")
        fields.append({"index": idx, "type": code, "value": val})

    return {
        "declared_length": length,
        "actual_length": len(raw) - 4,
        "header": header,
        "fields": fields,
        "consumed_bytes": pos,
        "remaining_bytes": len(raw) - pos,
        "remaining_hex": raw[pos:].hex(),
    }


def _read_classic_js_source(path: Path) -> str:
    data = path.read_bytes()
    if path.suffix.lower() == ".asar":
        header_size = struct.unpack_from("<I", data, 4)[0]
        json_len = struct.unpack_from("<I", data, 12)[0]
        header = json.loads(data[16 : 16 + json_len].decode("utf-8"))
        base = 8 + header_size

        def find_launcher(node: dict[str, Any]) -> dict[str, Any] | None:
            for k, v in node.get("files", {}).items():
                if "files" in v:
                    hit = find_launcher(v)
                    if hit:
                        return hit
                elif "HabboAirLauncher" in k and k.endswith(".js"):
                    return v
            return None

        entry = find_launcher(header)
        if not entry:
            raise ValueError("HabboAirLauncher*.js not found inside ASAR archive")
        off = base + int(entry["offset"])
        return data[off : off + int(entry["size"])].decode("utf-8")
    return data.decode("utf-8")


def extract_classic_map(path: Path) -> dict[str, list[tuple[int, str]]]:
    """Extract `this.events[id]=Class` and `this.composers[id]=Class` from a classic-js bundle or ASAR."""
    src = _read_classic_js_source(path)

    def parse_num(raw: str) -> int:
        if "e" in raw.lower():
            return int(float(raw))
        return int(raw)

    search = 0
    while True:
        ev_pos = src.find("this.events[", search)
        if ev_pos == -1:
            raise ValueError("Could not find classic-js message table (`this.events[...]` + `this.composers[...]`)")
        window = src[ev_pos : ev_pos + 128 * 1024]
        cmp_rel = window.find("this.composers[")
        if cmp_rel != -1:
            block_end = window.find("class ", cmp_rel)
            block = window[:block_end] if block_end != -1 else window
            events = [
                (parse_num(m.group(1)), m.group(2))
                for m in re.finditer(r"this\.events\[([0-9eE]+)\]=([A-Za-z0-9_$]+)", block)
            ]
            composers = [
                (parse_num(m.group(1)), m.group(2))
                for m in re.finditer(r"this\.composers\[([0-9eE]+)\]=([A-Za-z0-9_$]+)", block)
            ]
            if len(events) >= 100 and len(composers) >= 100:
                return {"events": events, "composers": composers}
        search = ev_pos + 12


def fetch_sulek(query: str, direction_filter: str | None, refresh: bool) -> list[dict[str, Any]]:
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    cache_file = CACHE_DIR / "sulek_latest.json"
    if not refresh and cache_file.is_file() and (time.time() - cache_file.stat().st_mtime) < CACHE_TTL_SECS:
        payload = json.loads(cache_file.read_text("utf-8"))
    else:
        url = "https://api.sulek.dev/releases/latest/messages"
        req = urllib.request.Request(url, headers={"User-Agent": "gearth-rust-skill/1.0"})
        with urllib.request.urlopen(req, timeout=15) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
        cache_file.write_text(json.dumps(payload), "utf-8")

    q = query.lower()
    results: list[dict[str, Any]] = []
    for key, direction in (("incoming", "in"), ("outgoing", "out")):
        if direction_filter and direction_filter != direction:
            continue
        for item in payload.get(key, []):
            name = str(item.get("name") or "")
            if q in name.lower() or q == str(item.get("id", "")):
                results.append(
                    {
                        "direction": direction,
                        "id": item.get("id"),
                        "name": name,
                        "structure": item.get("structure"),
                    }
                )
    return results


def selftest() -> None:
    direction, header, frame = encode_expression('{out:Chat}{s:"Hello!"}{i:0}{i:-1}')
    assert direction == "out" and header == 1314
    decoded = decode_evawire(frame, "s i i")
    assert decoded["header"] == 1314
    assert decoded["remaining_bytes"] == 0
    assert [f["value"] for f in decoded["fields"]] == ["Hello!", 0, -1]

    _, _, bool_frame = encode_expression("{h:42}{b:true}{B:255}{u:1024}{l:9999999999}")
    dec2 = decode_evawire(bool_frame, "b B u l")
    assert [f["value"] for f in dec2["fields"]] == [True, 255, 1024, 9999999999]
    print("OK packet_tool selftest passed")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)

    enc = sub.add_parser("encode", help="Encode a G-Earth expression to EVA_WIRE hex")
    enc.add_argument("expression")
    enc.add_argument("--header", type=int, default=None)

    dec = sub.add_parser("decode", help="Decode EVA_WIRE hex bytes with a field layout")
    dec.add_argument("--hex", required=True)
    dec.add_argument("--layout", default="")

    sul = sub.add_parser("sulek", help="Search packet names/IDs from Sulek")
    sul.add_argument("query")
    sul.add_argument("--dir", choices=["in", "out"], default=None)
    sul.add_argument("--refresh", action="store_true")

    cmap = sub.add_parser("classic-map", help="Inspect classic-js event/composer tables from JS or ASAR")
    cmap.add_argument("path", type=Path)
    cmap.add_argument("--filter", default="")

    sub.add_parser("selftest", help="Run offline unit self-tests")

    args = ap.parse_args(argv)
    if args.cmd == "selftest":
        selftest()
        return 0
    if args.cmd == "encode":
        direction, header, frame = encode_expression(args.expression, args.header)
        print(json.dumps({"direction": direction, "header": header, "length": len(frame), "hex": frame.hex()}, indent=2))
        return 0
    if args.cmd == "decode":
        raw = bytes.fromhex(re.sub(r"\s+", "", args.hex))
        print(json.dumps(decode_evawire(raw, args.layout), indent=2))
        return 0
    if args.cmd == "sulek":
        hits = fetch_sulek(args.query, args.dir, args.refresh)
        print(json.dumps(hits[:40], indent=2))
        return 0
    if args.cmd == "classic-map":
        tables = extract_classic_map(args.path)
        if args.filter:
            f = args.filter.lower()
            tables = {
                k: [(i, c) for i, c in v if f in c.lower() or f == str(i)]
                for k, v in tables.items()
            }
        print(
            json.dumps(
                {
                    "events_count": len(tables["events"]),
                    "composers_count": len(tables["composers"]),
                    "sample_events": tables["events"][:15],
                    "sample_composers": tables["composers"][:15],
                },
                indent=2,
            )
        )
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
