# Classic HTML5 (`classic-js`) & All G-Earth-Rust Client Modes

G-Earth-Rust natively supports **6 client modes** without requiring external Java patches.

## 1. Habbo Classic HTML5 (`HTML5` mode)

Supports **both** the Browser client (`habbo.fi/hotel`, `habbo.fr/hotel`, etc.) and the native
**Habbo Launcher Electron client** (`HabboClassicClient/app.asar`).

### How G-Earth-Rust intercepts Classic HTML5
1. **Browser (Targeted PAC Proxy)**:
   - Routes only `images.habbo.com` and `game-*.habbo.com` through the local HTTPS proxy; all
     other browser tabs and apps stay direct.
   - Intercepts `/habbo-clients/classic-js/.../HabboAirLauncher.browser.js` and responds with
     `Cache-Control: no-store, no-cache, must-revalidate` so browser reloads never reuse stale
     tokens.
2. **Habbo Launcher (Electron `app.asar`)**:
   - Watches `%APPDATA%\Habbo Launcher\downloads\html\*` (`src/classic_js_asar.rs`), patches
     `habbo-air/HabboAirLauncher.app.js` in place with updated ASAR integrity hashes, and cleanly
     restores the original backup on disconnect/exit.
3. **JS Patch (`src/classic_js.rs`)**:
   - Handles both legacy (`114..123`) and modern (`127..134+`) builds where `setEncryption` is
     obfuscated (e.g. `_r036aba9259aca2`), `Socket`/`Connection` use ES `#private` fields, and
     `new WebSocket(r, kst)` checks `a.protocol !== kst`.
   - Captures `this.__gW` on `Socket.connect()` and injects a per-session authenticated RC4 sync
     control frame (`GEARTH_CLJS_RC4\0` + 32-byte token + outgoing/incoming 256-byte S-boxes)
     which the proxy strips before forwarding to Habbo.
   - Patches `ByteArray.readUTFBytes` with a UTF-8 -> `windows-1252` fallback so accented legacy
     extension whispers never display replacement diamonds.
   - Automatically extracts `this.events[...]` and `this.composers[...]` and aligns **1,179+ named
     WIN63 packets** onto `PacketInfoManager`.
4. **Browser Auto-Reload (when Auto-Reconnect is enabled)**:
   - On unexpected WebSocket close, waits 4 s and calls Habbo's own
     `FlashExternalInterface.reconnectAfterDisconnect()` (which runs
     `window.parent.location.reload()` on the outer `/hotel` page so Habbo mints a fresh
     single-use SSO ticket — never reloading only the inner iframe!).
   - Protected by a `sessionStorage.__gAutoReloads` loop guard (max 4 reloads per 2 minutes) and
     explicitly skipped on Electron (`?habbo_air_host=app` / `file:`).
5. **`Users` Compatibility Layer (`src/classic_js_room.rs`)**:
   - Classic HTML5 appends modern collectible/badge fields to `Users` entries. G-Earth-Rust
     translates incoming `Users` into the classic beta-29 layout for extensions and preserves
     modern fields when extensions edit/forward the packet.

### Inspecting a new Classic HTML5 build
If Habbo pushes a new `classic-js` build and you want to verify packet IDs locally:
```bash
python skills/gearth-rust/scripts/packet_tool.py classic-map "C:\Users\<You>\AppData\Roaming\Habbo Launcher\downloads\html\<build>\HabboClassicClient\app.asar"
```

## 2. Other Supported Client Modes

| Mode | Transport | Packet Info | Notes |
|---|---|---|---|
| **Flash** | TCP (`:30000`) via hosts/Raw IP | Sulek WIN63 | Requires Admin/root for hosts redirect; discovers client RC4 state automatically |
| **Origins** | TCP (`:40001`) via hosts | Sulek Origins (WEDGIE) | Uses `PacketFormat::WedgieIncoming` / `WedgieOutgoing` |
| **Unity WebGL** | Local HTTPS proxy + WASM hooks | `messages.json` / `.tsv` | Patches loader/framework/WASM on the fly |
| **Nitro** | Local HTTPS PAC/system proxy | Sulek `PRODUCTION-201611291003-338511768` | Detects WebSocket by URL or first outgoing packet `4000` |
| **HabboCity** | Local HTTPS PAC proxy (`*.habbocity.fr`) | Nitro + City keys | Supports plain Nitro and City WASM encryption (with optional Nitro Helper) |
