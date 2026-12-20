# G-Earth-Rust Runtime & Extension Host Protocol

Exact runtime layout, paths, CLI flags, safety controls, and wire protocol for
`Tear1338/G-Earth-Rust`.

## 1. Config, Cache & Extension Paths

Settings file override: set `GEARTH_RUST_CONFIG=/path/to/settings.json`.

| OS | Settings directory | Installed extensions directory |
|---|---|---|
| Windows | `%APPDATA%\G-Earth-Rust\settings.json` | `%APPDATA%\G-Earth-Rust\extensions\` |
| macOS / Linux | `$XDG_CONFIG_HOME/G-Earth-Rust/settings.json` (fallback `~/.config/G-Earth-Rust/settings.json`) | `<config-dir>/extensions/` |

Related files inside `<config-dir>`:
- `settings.json`: schema v1 JSON storing UI preferences, themes, profiles, rules, schedules,
  `auto_reconnect`, `auto_rejoin_room`, custom store repos, custom packet names.
- `nitro.json`: optional custom Nitro hotel WebSocket definitions.
- `proxy_ca/`: generated local MITM CA keypair & public PEM certificate for HTTPS browser modes.

## 2. CLI Flags (`gearth-desktop`)

- `--connect <mode>` / `-c <mode>`: auto-start a mode on launch. Supported values:
  - `flash`
  - `origins` / `shockwave`
  - `html5` / `classic-js` / `classic_js`
  - `unity`
  - `nitro`
  - `city` / `habbocity`
- `--theme <name>`: `light` / `g-earth`, `dark` / `g-earth dark`, `fluxer`, `tanji`, `habbo` / `openclient`.
- `--host <host>` and `--port <port>`: prefill connection endpoint.
- `--debug`: print intercepted packets as lossless expressions to stdout.

## 3. Extension Host TCP Protocol (port `9092` by default)

G-Earth-Rust speaks the exact binary beta-29 extension host protocol over `127.0.0.1:<port>`
(`src/extension.rs` + `src/extension_host.rs`). Every message is framed as EVA_WIRE:
`[u32_be length][u16_be header][payload...]`, where `length = 2 + payload.len()`.

### Host -> Extension packets

| Header | Name | Payload |
|---:|---|---|
| `2` | `INFO_REQUEST` | empty — sent immediately on TCP accept; extension replies with header `1` |
| `3` | `INTERCEPT` | `long_string` (`u32` len + tab-delimited `blocked\tindex\tTOCLIENT/TOSERVER\t<hex/expr>`) + `i32` format (`0` = EvaWire, `1` = WedgieIncoming, `2` = WedgieOutgoing) |
| `4` | `FLAGS_RESPONSE` | `i32` count + `string[]` launch flags |
| `5` | `CONNECTION_START` | `string host`, `i32 port`, `string version`, `string identifier`, `string client_type`, `PacketInfoManager` (`i32` count + entries: `i32 header`, `string hash`, `string name`, `string structure`, `bool is_outgoing`, `string source`) |
| `6` | `CONNECTION_END` | empty |
| `7` | `INIT` | `bool connected`, `HostInfo` (`string "G-Earth-Rust"`, `string version`, `i32 2`, `"language"`, `string lang`, `"theme"`, `string theme`) |
| `8` | `ON_DOUBLE_CLICK` | empty (sent when user clicks the extension's play/open button) |
| `10` | `UPDATE_HOST_INFO` | `HostInfo` (same layout as `INIT`, emitted when language or theme changes) |
| `20` | `PACKET_TO_STRING_RES` | `long_string` expression + `long_string` packet |
| `21` | `STRING_TO_PACKET_RES` | `long_string` serialized packet |

### Extension -> Host packets

| Header | Name | Payload |
|---:|---|---|
| `1` | `EXTENSION_INFO` | `string title`, `string author`, `string version`, `string description`, `bool on_click`, `bool has_file`, `string file`, `string cookie`, `bool can_leave`, `bool can_delete` |
| `2` | `MANIPULATED_PACKET` | `long_string` modified `Message.stringify()` + optional `i32` format |
| `3` | `REQUEST_FLAGS` | empty |
| `4` | `SEND_MESSAGE` | `u8 direction` (`0` = `ToClient`, `1` = `ToServer`), `i32 byte_len`, `bytes[byte_len]`, optional `i32` format |
| `20` | `PACKET_TO_STRING` | `long_string` raw packet + optional `i32` format |
| `21` | `STRING_TO_PACKET` | `utf8_long_string` expression + optional `i32` format |
| `98` | `EXTENSION_CONSOLE_LOG` | `string` text (supports `[color]body`, e.g. `[green]Connected!` or `[red]Error`) |

### Authentication & Approval

- Extensions launched by G-Earth-Rust receive `-p <port> -f <filename> -c <cookie>` (via
  `command.txt` placeholders `{port}`, `{filename}`, `{cookie}`). Matching cookies are
  auto-approved.
- External extensions started manually from a terminal connect to `127.0.0.1:9092` with an empty
  cookie and trigger a one-time approval prompt inside G-Earth-Rust (with an optional "remember"
  checkbox).

## 4. Packet Safety & Developer Mode

- **Packet Safety (default ON)**: outgoing injections from extensions or the Scheduler are only
  forwarded if that header ID has already been observed or validated for the active hotel version.
- **Developer Mode (`Extra` tab)**: unlocks sending arbitrary/unobserved outgoing headers and
  advanced protocol inspection. Inform users in your extension README if your script injects
  packets that may not have been sent yet during the session.

## 5. Auto-Reconnect & Room/Tile Restore

G-Earth-Rust tracks `OpenFlatConnection` (including room password), `RoomReady`, `MoveAvatar`,
and voluntary `CloseConnection` (`src/reconnect.rs`):
- On unexpected disconnect with **Auto-reconnect** enabled:
  - Classic HTML5 browser tabs automatically reload the parent `/hotel` window (via
    `FlashExternalInterface.reconnectAfterDisconnect()` / `window.parent.location.reload()`) with
    a loop guard (max 4 reloads / 2 min).
  - Flash/Origins automatically re-arms attachment after 2 s.
  - Once `AuthenticationOK` / `UserObject` arrives, G-Earth-Rust injects `OpenFlatConnection`
    and then `MoveAvatar(x, y)` after `RoomReady`.
- **What extensions should do**: never assume a single `connection_start` lasts forever. Reset
  room/user caches on `connection_end` and re-read state after the next `connection_start`.

## 6. Built-in G-Python QtConsole

Inside `Extensions` -> `G-Python live console`, G-Earth-Rust can probe, install
(`g-python==0.1.6 qtconsole PyQt5 jupyter-console jupyter-client ipykernel`), and launch up to 4
interactive IPython consoles already connected to the active extension host. Ideal for probing
packets live before writing a standalone script.
