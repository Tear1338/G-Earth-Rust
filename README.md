<div align="center">

<img src="resources/themes/gearth_logo.png" alt="G-Earth Rust" width="96" />

# G-Earth Rust

**Fast, native Rust desktop**  
Built for **Habbo Classic HTML5 (Browser & Habbo Launcher)**, **Flash**, **Origins**, **Unity WebGL**, **Nitro**, and **HabboCity**, with 100% Sulek WIN63 packet coverage, a Power Packet Logger, targeted PAC proxy, multi-source G-ExtensionStore, and full Flash extension compatibility.

[![Latest Release](https://img.shields.io/github/v/release/Tear1338/G-Earth-Rust?style=flat-square&logo=github&color=2b7a78)](https://github.com/Tear1338/G-Earth-Rust/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/Tear1338/G-Earth-Rust/total?style=flat-square&color=3a86ff)](https://github.com/Tear1338/G-Earth-Rust/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/Tear1338/G-Earth-Rust/ci.yml?branch=main&style=flat-square&label=CI)](https://github.com/Tear1338/G-Earth-Rust/actions)
[![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-555555?style=flat-square)](#download--quick-start)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](LICENSE)

</div>

---

## Community

Want to join the community, get support, or share feedback and extensions? Join us on **Fluxer**!

<a href="https://fluxer.gg/OqH9tI3d">
  <img src="docs/assets/fluxer-logo.png" alt="Join our Fluxer community" width="48" height="48" align="left" />
</a>

**[Join the Fluxer Community](https://fluxer.gg/OqH9tI3d)**  
Discussions, updates, help, and community extensions.

<br clear="left" />

---

## Download & Quick Start

Get up and running in **3 steps**:

1. **Download** the latest package from [**GitHub Releases**](https://github.com/Tear1338/G-Earth-Rust/releases/latest):
   - **Windows**: `G-Earth-Rust-Setup-x64.exe` (installer) or portable `gearth-desktop-windows-x64.exe`
   - **macOS (Universal Apple Silicon + Intel, macOS 11+)**: `G-Earth-Rust-macOS-app.zip` *(unzip and launch `G-Earth Rust.app`; on first launch run `xattr -cr "G-Earth Rust.app"` if Gatekeeper warns)*
   - **Linux**: `G-Earth-Rust-Linux.tar.gz`
2. **Choose your client mode** in the **Connection** tab:
   - **`Classic HTML5`** *(Habbo Browser & Habbo Launcher Electron)* | `Flash` | `Origins` | `Unity` | `Nitro` | `City` *(dedicated mode for `https://habbocity.fr/hotel`)*
3. **Connect**:
   - **Classic HTML5 (Browser)**: install the local public CA certificate once via **Prepare certificate** -> **Install certificate**, keep **Configure system proxy** + **Targeted PAC proxy** enabled, click **Connect**, then reload Habbo (`Ctrl+F5`).
   - **Classic HTML5 (Habbo Launcher / Electron)**: close the Habbo Classic client if open, click **Connect** in G-Earth Rust (it automatically patches and backs up `app.asar` with valid SHA-256 integrity), then launch Habbo Classic from the Habbo Launcher. When you stop or close G-Earth, the original `app.asar` is restored automatically.
   - **Flash / Origins**: click **Connect** (run as Administrator/root for hosts or Raw-IP attachment).
   - **Nitro / City**: install the local CA certificate once, keep **Configure system proxy** + **Targeted PAC proxy** enabled, click **Connect**, then reload your hotel (`Ctrl+F5`).

> **Automatic updates**: G-Earth Rust includes a built-in update checker and one-click updater (with SHA-256 checksum verification) in the **Info** tab.

---

## Habbo Classic HTML5 Support (Browser & Launcher)

G-Earth Rust provides full Flash-grade extension parity on Habbo's new **Classic HTML5** client (`classic-js` / `classic-electron`):

- **100% Sulek WIN63 packet coverage (`1,177 / 1,177` incoming + outgoing, `1,180` named total)**: extracted automatically from the live client bundle in ~150 ms across both `121_classic-js` (current production) and `114_classic-js` builds using anchor-guided exact-delta alignment, so future game updates never produce shifted packet IDs.
- **Browser & Habbo Launcher (`app.asar`)**: works both in desktop browsers (targeted PAC proxy + WebSocket RC4 synchronization) and inside the official **Habbo Launcher Electron app** via pure-Rust `app.asar` patching, SHA-256 integrity recalculation, automatic `app.asar.gearth-backup` restore on stop/exit, and stale backup recovery on startup.
- **Full Flash extension compatibility**:
  - Automatic bidirectional translation of extended `Users` room packets with collectible fields so legacy Flash extensions (G-Presets, room scanners, etc.) parse room avatars without breaking ([technical details](docs/CLASSIC_HTML5_USERS.md)).
  - Automatic `UTF-8` / `Windows-1252` fallback in `ByteArray.readUTFBytes` so accented characters sent by Java/Python extensions (`é`, `è`, `ç`, `à`, `ê`) render cleanly instead of ``.
  - Full `PacketSafety` whitelist support and instant bidirectional RC4 stream synchronization.

---

## Key Features

### Supported Client Modes

| Mode | Protocol / Transport | Highlights |
|---|---|---|
| **Classic HTML5** | `classic-js` (Browser) & `classic-electron` (Launcher) + EvaWire RC4 | 100% Sulek WIN63 packet names (`1,177 / 1,177`), automatic Electron `app.asar` patch & restore, `Users` collectible translation, Windows-1252 accented string fallback, targeted PAC proxy |
| **Flash** | EVA_WIRE + RC4 | Read-only client RC4 memory discovery, auto revision detection, hosts & Raw-IP attachment, macOS/Linux `OSX63` -> `WIN63` Sulek fallback, SOCKS5 |
| **Origins** | WEDGIE + DH / HKDF / ChaCha20 | Bidirectional framing, WEDGIE structure prediction, Sulek Origins packet identifiers |
| **Unity** | WebGL WASM hooks + local TLS | Authenticated local communicator, gzip asset patching, browser reinjection |
| **Nitro** | HTTPS / WSS MITM (`hudsucker`) | Built-in & dynamic `nitro.json` hotels (Hubbe, HabboSK, Hartico, Leet, ...), targeted PAC proxy |
| **City** | HabboCity 2026 EvaWire (`wss://websocket.habbocity.fr`) | Link-control passthrough (`7701-7705`), WebSocket migration, automatic targeted `*.habbocity.fr` PAC proxy |

### Connection Doctor, Profiles & Multi-Instance
- **Built-in Connection Doctor**: checks CA certificate trust, port availability, stale hosts redirects, and proxy configuration with one-click fixes directly in the **Connection** tab.
- **Connection Profiles**: switch between built-in or custom saved hotel presets in one click.
- **Multi-instance ready**: automatically selects free local proxy ports and releases listeners on connect so multiple G-Earth instances can run side by side.
- **Targeted PAC Proxy**: routes **only your game's domains** through the local proxy while Discord, YouTube, and other apps stay `DIRECT`, with crash-safe OS proxy restoration and a live status-bar badge (`PAC Proxy` / `System Proxy` + **Disable proxy** button).

### Power Packet Logger
- **Readable & Classic views**: toggle between decoded field cards with human-readable packet categories/explanations and a side-by-side **Packet Inspector**, or the classic beta-29 monospace view (inline tab or independent OS window).
- **One-click noise suppression & Presets**: filter out pings, keepalives, and HabboCity link frames in one click, hide individual headers from the context menu, and save/load **Filter Presets**.
- **Copy as G-Python / Java**: generate ready-to-paste `g_python` (`HPacket` + `ext.send_to_server/client` + `intercept`) and **G-Earth Java API** snippets from any logged packet.
- **Live Stats & Top Headers**: real-time packets/second with clickable Top Headers chips (left-click to filter, right-click to hide).
- **Custom Packet Names**: name undocumented headers right from the logger, persisted in `custom-packets.json` with JSON import/export and preserved across Sulek catalog refreshes.

### Extensions, Multi-Source Store & Themes
- **Full beta-29 extension IPC (`127.0.0.1:9092`)**: runs `.jar`, `.py`, `.py3`, `.exe`, `.sh`, and `.js` extensions with one-use launch tokens, approval prompts, clean process-tree teardown on uninstall, inactive-row restart/uninstall, and colorized Extension Console.
- **Multi-source G-ExtensionStore**: browse, install, and cleanly uninstall extensions from `sirjonasxx/G-ExtensionStore`, **`Tear1338/G-ExtensionStore`**, or any custom GitHub repository in an independent OS window.
- **Refined UI & Themes**: unified 2-level surface design across `G-Earth`, `G-Earth Dark`, **`Fluxer`** (`#4641D9`), and `Tanji` themes with customizable accent colors (presets + RGB picker) and automatic `HostInfo` theme sync to connected extensions.
- **G-Python shell**: native dependency check and authenticated Jupyter / QtConsole launcher.

### Injection, Rules, Scheduler & Localization
- Typed, named, and lossless hex packet expressions (`{out:Chat}{s:"hello"}{i:0}`), live corruption diagnostics, and saved injection history.
- Ordered **Block / Replace** rules, finite & auto-starting **Scheduler** templates, and cross-OS global hotkeys (`Ctrl+Shift+0-9`).
- Live **Tools** (`Packet / Expression`, `Int` / `UShort` encoders), Notepad, Windows system tray, and complete localization in **9 languages** (`EN`, `FR`, `DE`, `ES`, `FI`, `IT`, `NL`, `PT`, `TR`).

---

## Build from Source & CLI

Install the stable Rust toolchain from [rust-lang.org](https://www.rust-lang.org/tools/install).

```powershell
# Run workspace tests
cargo test --locked --workspace --all-targets

# Launch the desktop application
cargo run --release --features desktop --bin gearth-desktop

# CLI packet encoder
cargo run --release --bin gearth-rust -- encode '{h:123}{i:42}{s:"hello"}'

# CLI loopback TCP relay
cargo run --release --bin gearth-rust -- relay 127.0.0.1:1234 test-server.example:30000
```

Desktop CLI flags: `-c / --connect <flash|html5|classic-js|origins|unity|nitro|city>`, `--host <HOST>`, `--port <PORT>`, `-t / --theme <light|dark|fluxer|tanji|habbo>`, `-d / --debug`.

---

## Agent Skill (AI Script & Extension Toolkit)

This repository bundles an [Agent Skills](https://agentskills.io)-compatible skill ([`skills/gearth-rust`](skills/gearth-rust/SKILL.md)) for **Claude Code, Codex, Gemini CLI, Antigravity, and Cursor**. It teaches coding agents everything about G-Earth-Rust (extension host protocol, Classic HTML5, EVA_WIRE/WEDGIE packets, G-Python threading & `Outbox`, auto-reconnect, custom stores) and includes stdlib Python 3.9+ helper tools (`scaffold.py`, `fake_gearth.py`, `packet_tool.py`) plus a tested G-Python project template.

```bash
python scripts/install_skills.py
python scripts/validate_skills.py
```

Or run the bundled tools directly:

```bash
# Scaffold a full G-Python extension (or add --single-file for a 1-file quick script)
python skills/gearth-rust/scripts/scaffold.py --title "Room Helper" --dest ./room-helper

# Test any extension offline against a mock G-Earth-Rust host
python skills/gearth-rust/scripts/fake_gearth.py --run "python -m room_helper -p {port}" --intercept '{out:Chat}{s:"!ping"}{i:0}{i:-1}'

# Encode/decode packets, query Sulek, or inspect a Classic HTML5 bundle/ASAR
python skills/gearth-rust/scripts/packet_tool.py encode '{out:Chat}{s:"hello"}{i:0}{i:-1}'
python skills/gearth-rust/scripts/packet_tool.py sulek Chat
```

---

## Documentation

| Guide | Description |
|---|---|
| [Classic HTML5 Users Translation](docs/CLASSIC_HTML5_USERS.md) | Bidirectional `Users` collectible field compatibility for legacy Flash extensions |
| [Feature Parity](docs/PARITY.md) | Feature-by-feature status vs. G-Earth 1.5.4-beta-29 |
| [Nitro & City Setup](docs/NITRO.md) | HTTPS proxy, CA certificate, PAC routing, and hotel adapters |
| [Flash / Origins Attachment](docs/ATTACHMENT.md) | Hosts redirection, Raw-IP mapping, and privilege requirements |
| [Unity WebGL](docs/UNITY.md) | Local TLS communicator and WASM asset hooks |
| [G-ExtensionStore](docs/STORE.md) | Store catalog format, custom repositories, and installation |
| [G-Python Console](docs/GPYTHON.md) | Python environment setup and Jupyter/QtConsole integration |
| [Global Hotkeys](docs/HOTKEYS.md) | Scheduler shortcut bindings on Windows, macOS, and Linux |
| [Validation & Benchmarks](docs/VALIDATION.md) | CI matrix, Java 21 differential tests, and [microbenchmarks](docs/PERFORMANCE.md) |

---

## Validation & Security Notes

- GitHub Actions runs unit/integration tests and builds native packages across **Windows, macOS, and Linux**, alongside a **Java 21 compatibility job** comparing Rust wire vectors directly against the pinned upstream beta-29 API JAR.
- Hostname/Raw-IP attachment modifies scoped hosts or loopback/NAT entries and requires elevated privileges. Browser mode modifies OS proxy settings only when explicitly enabled, and root CA installation/removal always requires explicit user action. Classic Electron `app.asar` patching always creates a clean `.gearth-backup` first and restores it automatically on stop, exit, or crash recovery.

## Credits & License

- **Original G-Earth**: **sirjonasxx**.
- **Rust port**: **1desirable1337 / Tear1338**.
- **Encoding layout attribution**: Kepler / Quackster.
- Licensed under the [MIT License](LICENSE).
