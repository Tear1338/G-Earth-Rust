#!/usr/bin/env python3
"""Scaffold a ready-to-run G-Python extension or single-file script for G-Earth-Rust (stdlib only)."""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
import tempfile
from pathlib import Path

SKILL_ROOT = Path(__file__).resolve().parents[1]
TEMPLATE_DIR = SKILL_ROOT / "assets" / "gpython-template"

SINGLE_FILE_TEMPLATE = '''#!/usr/bin/env python3
"""__TITLE__ — quick G-Python script for G-Earth-Rust.

Run:
    python __PKG__.py -p 9092
"""

from __future__ import annotations

import queue
import sys
import threading
import time
from g_python.gextension import Extension
from g_python.hdirection import Direction
from g_python.hmessage import HMessage
from g_python.hpacket import HPacket

EXTENSION_INFO = {
    "title": "__TITLE__",
    "description": "__DESCRIPTION__",
    "version": "1.0.0",
    "author": "__AUTHOR__",
}

ext = Extension(EXTENSION_INFO, sys.argv)
outbox: "queue.Queue[tuple[Direction, HPacket]]" = queue.Queue(maxsize=64)
stop_event = threading.Event()


def enqueue(direction: Direction, packet: HPacket) -> None:
    try:
        outbox.put_nowait((direction, packet))
    except queue.Full:
        pass


def whisper_local(text: str, style: int = 34) -> None:
    enqueue(Direction.TO_CLIENT, HPacket("Whisper", -1, text, 0, style, 0, -1))


def worker() -> None:
    while not stop_event.is_set():
        try:
            direction, packet = outbox.get(timeout=0.2)
        except queue.Empty:
            continue
        if direction == Direction.TO_SERVER:
            ext.send_to_server(packet)
            time.sleep(0.65)
        else:
            ext.send_to_client(packet)


def on_chat(msg: HMessage) -> None:
    text = msg.packet.read_string().strip()
    if text == "!ping":
        msg.is_blocked = True
        whisper_local("[__TITLE__] Pong!")


def main() -> None:
    ext.intercept(Direction.TO_SERVER, on_chat, "Chat")
    ext.on_event("connection_start", lambda: ext.write_to_console("[__TITLE__] Connected", "green"))
    ext.on_event("connection_end", lambda: ext.write_to_console("[__TITLE__] Disconnected", "orange"))
    threading.Thread(target=worker, daemon=True).start()
    try:
        ext.start()
    finally:
        stop_event.set()


if __name__ == "__main__":
    main()
'''


def slugify(title: str) -> tuple[str, str]:
    slug = re.sub(r"[^a-z0-9]+", "-", title.lower()).strip("-") or "my-extension"
    pkg = slug.replace("-", "_")
    if pkg[0].isdigit():
        pkg = f"ext_{pkg}"
    return slug, pkg


def render_text(text: str, replacements: dict[str, str]) -> str:
    for k, v in replacements.items():
        text = text.replace(k, v)
    return text


def scaffold_project(
    title: str,
    dest: Path,
    author: str,
    description: str,
    single_file: bool = False,
) -> Path:
    slug, pkg = slugify(title)
    repl = {
        "__TITLE__": title,
        "__SLUG__": slug,
        "__PKG__": pkg,
        "__AUTHOR__": author,
        "__DESCRIPTION__": description,
    }
    dest.mkdir(parents=True, exist_ok=True)

    if single_file:
        out_file = dest / f"{pkg}.py"
        out_file.write_text(render_text(SINGLE_FILE_TEMPLATE, repl), "utf-8")
        return out_file

    for src in sorted(TEMPLATE_DIR.rglob("*")):
        rel = src.relative_to(TEMPLATE_DIR)
        mapped_parts = [render_text(part, repl) for part in rel.parts]
        target = dest.joinpath(*mapped_parts)
        if src.is_dir():
            target.mkdir(parents=True, exist_ok=True)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            content = src.read_text("utf-8")
            target.write_text(render_text(content, repl), "utf-8")
    return dest


def selftest() -> None:
    with tempfile.TemporaryDirectory() as td:
        tmp = Path(td)
        # 1. Full project scaffold + run its unit tests
        proj = scaffold_project("Demo Helper", tmp / "demo-helper", "Tear1338", "Demo extension")
        assert (proj / "src" / "demo_helper" / "app.py").is_file()
        assert (proj / "command.txt").is_file()
        proc = subprocess.run(
            [sys.executable, "-m", "unittest", "discover", "-s", "tests"],
            cwd=proj,
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert proc.returncode == 0, f"template tests failed:\n{proc.stdout}\n{proc.stderr}"

        # 2. Single-file scaffold + compile check
        sf = scaffold_project("Quick Bot", tmp / "quick", "Tear1338", "Quick script", single_file=True)
        assert sf.is_file()
        compile(sf.read_text("utf-8"), str(sf), "exec")
    print("OK scaffold selftest passed")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--title", default="My Extension", help="Human-readable extension title")
    ap.add_argument("--dest", type=Path, default=None, help="Output directory")
    ap.add_argument("--author", default="Tear1338", help="Author name")
    ap.add_argument("--description", default="G-Earth-Rust extension", help="Short description")
    ap.add_argument("--single-file", action="store_true", help="Generate a 1-file quick script instead of a package")
    ap.add_argument("--selftest", action="store_true", help="Run built-in self-test")
    args = ap.parse_args(argv)

    if args.selftest:
        selftest()
        return 0
    if args.dest is None:
        ap.error("--dest is required")

    out = scaffold_project(args.title, args.dest, args.author, args.description, args.single_file)
    print(f"Created {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
