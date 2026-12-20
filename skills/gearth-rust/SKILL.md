---
name: gearth-rust
description: "Complete developer guide and toolkit for G-Earth-Rust (Tear1338/G-Earth-Rust): creating, testing, and debugging Habbo scripts and extensions in G-Python, Rust, Java, or Node across Classic HTML5 (Browser and Electron), Flash, Origins, Unity, Nitro, and HabboCity. Use when writing or fixing a G-Earth-Rust script or extension, decoding or crafting Habbo packets, troubleshooting G-Earth-Rust connection or launch issues, or packaging extensions for a custom store."
compatibility: "Python 3.9+ (stdlib only) for helper scripts; Python 3.11+ with g-python==0.1.6 for G-Python extensions."
metadata:
  author: Tear1338
  version: "1.0.0"
  updated: "2026-12-20"
  repo: "https://github.com/Tear1338/G-Earth-Rust"
---

# G-Earth-Rust Extension & Script Development

Build reliable scripts and extensions for **G-Earth-Rust** (`Tear1338/G-Earth-Rust`), the native
Rust Habbo packet interceptor with built-in Classic HTML5 (Browser + Electron ASAR), Flash,
Origins, Unity WebGL, Nitro, and HabboCity support.

> Unofficial fan project, not affiliated with or endorsed by Sulake Oy.
> Never commit SSO tickets, RC4 keys, session cookies, logs, or un-anonymised player captures.

## Fast decision tree: what to build

1. **Quick experiment / live REPL** -> Use G-Earth-Rust's built-in **G-Python QtConsole**
   (`Extensions` tab -> `G-Python live console`, requires `g-python==0.1.6`).
2. **Quick 1-file automation script** -> Run:
   `python scripts/scaffold.py --title "My Script" --dest ./my-script --single-file`
3. **Production extension (commands, UI, room state, store-ready)** -> Run:
   `python scripts/scaffold.py --title "My Extension" --dest ./my-extension`
4. **Compiled native extension** -> See `references/gearth-rust-runtime.md` for the exact TCP
   extension protocol (default port `9092`, EVA_WIRE framing, cookie handshake).

## Core rules (never skip these)

1. **Always use packet names, never hardcoded header IDs.**
   Habbo header IDs change on every client revision (and Classic HTML5 extracts `1,179+` named
   IDs automatically per build). Resolve names via `PacketInfoManager` / `ext.intercept(..., "Chat")`
   and guard required names on `on_connection_start`.
2. **Never send packets or block inside an intercept callback.**
   G-Earth-Rust waits synchronously on extension intercept responses; slow callbacks stall the
   game socket. Copy the fields you need, return immediately, and push outgoing packets through a
   paced worker thread (`Outbox`).
3. **Respect flood limits and packet safety.**
   - Pace chat/whisper/room actions (`>= 600 ms` between messages, `>= 200 ms` between walks).
   - By default, G-Earth-Rust's **Packet Safety** blocks outgoing headers not yet observed in the
     current session unless **Developer Mode** is enabled (`Extra` tab).
4. **Handle reconnects cleanly.**
   G-Earth-Rust supports **Auto-reconnect** and room/tile restore. Reset per-session room/avatar
   state on `connection_end` and rebuild it on `connection_start` / `RoomReady`. Exit cleanly when
   the extension TCP socket closes.
5. **UTF-8 and bounds-checked parsing.**
   Decode strings as UTF-8 (`errors="replace"` in Python); Classic HTML5 also falls back to
   `windows-1252` on legacy ISO-8859-1 strings. Check buffer length before reading optional fields.

## Bundled helper scripts (stdlib Python 3.9+)

| Script | Purpose |
|---|---|
| `scripts/scaffold.py --title "Room Helper" --dest ./room-helper` | Scaffold a tested G-Python extension from `assets/gpython-template/` (add `--single-file` for a 1-file script) |
| `scripts/fake_gearth.py --run "python -m room_helper -p {port}" --intercept '{out:Chat}{s:"!ping"}{i:0}{i:-1}'` | Offline G-Earth-Rust mock host: verifies handshake, callback latency, packet sends, console logs, and clean exit |
| `scripts/packet_tool.py encode '{out:Chat}{s:"hello"}{i:0}{i:-1}'` | Encode a G-Earth expression into EVA_WIRE hex bytes |
| `scripts/packet_tool.py decode --hex 0000000d0522000568656c6c6f00000000ffffffff --layout "s i i"` | Decode EVA_WIRE hex bytes against a field layout (`i s b B u l d`) |
| `scripts/packet_tool.py sulek Chat` | Look up packet header IDs & structures from Sulek (cached locally) |
| `scripts/packet_tool.py classic-map HabboAirLauncher.browser.js` | Inspect packet header tables directly from a local Classic HTML5 JS bundle or `app.asar` |

Run self-tests for all tools anytime:
- `python scripts/packet_tool.py selftest`
- `python scripts/fake_gearth.py --selftest`
- `python scripts/scaffold.py --selftest`

## Reference map (load only what the task needs)

| Reference | Read when |
|---|---|
| `references/gearth-rust-runtime.md` | Extension host protocol (opcodes `1..98`), config/extension paths per OS, CLI flags (`--connect`, `--theme`), Packet Safety, Developer Mode, Auto-reconnect, themes |
| `references/packets-and-wire.md` | EVA_WIRE vs WEDGIE wire formats, G-Earth expression syntax, common room/chat/avatar packet layouts, Classic HTML5 `Users` compatibility layer |
| `references/gpython-scripts.md` | G-Python API (`0.1.6`), threading & `Outbox` architecture, `PacketGuard`, in-client whispers/bubbles/popups, ready-to-copy script recipes |
| `references/html5-and-clients.md` | Classic HTML5 Browser PAC proxy & Electron `app.asar` patching (`127..134+`), RC4 sync, auto-reload, HabboCity, Unity, Nitro, Flash, Origins |
| `references/store-and-testing.md` | Testing with `fake_gearth.py`, custom GitHub Extension Store layout, `command.txt` formats, Windows/macOS/Linux launch troubleshooting (Java 11+, Python PATH, CA trust) |
| `assets/gpython-template/` | Full tested G-Python extension template (`app.py`, `guard.py`, `outbox.py`, `hotelui.py`, tests) |

## Workflow for creating a new script or extension

1. **Clarify the goal & packets**: Identify the exact trigger packets (`ToServer` / `ToClient`)
   using `references/packets-and-wire.md` or `scripts/packet_tool.py sulek <Name>`.
2. **Scaffold**: Generate the project with `scripts/scaffold.py` (full package or `--single-file`).
3. **Implement safely**:
   - Keep intercept callbacks under `5 ms` (parse -> enqueue work -> return).
   - Send all replies via `Outbox` with pacing (`0.6s+` for chat/whisper, `0.25s+` for walks).
   - Register required packet names in `PacketGuard` so missing mappings warn clearly.
4. **Test offline first**:
   - Run unit tests (`pytest` or `python -m unittest`).
   - Run an end-to-end handshake & intercept simulation with `scripts/fake_gearth.py`.
5. **Test live in G-Earth-Rust**:
   - Launch G-Earth-Rust -> `Extensions` tab -> install permanently or run from terminal with
     `-p 9092` (or whatever port G-Earth-Rust listens on).
   - Verify no errors in the Extension Console and clean exit when closing G-Earth-Rust.

## Definition of done

- [ ] Uses packet **names** (no hardcoded header IDs) with `PacketGuard` check on connect.
- [ ] Intercept callbacks are fast and never call `send_to_server` / `send_to_client` directly.
- [ ] Outgoing actions go through a bounded, rate-limited `Outbox`.
- [ ] Rebuilds state on reconnect and exits cleanly when G-Earth-Rust closes the socket.
- [ ] Tested offline with `scripts/fake_gearth.py` and unit tests pass.
- [ ] No secrets, SSO tickets, or private user data in source files or logs.
