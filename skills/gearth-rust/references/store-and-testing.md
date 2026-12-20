# Testing, Custom Store Packaging & Troubleshooting

## 1. Testing Extensions Offline with `fake_gearth.py`

Never test a brand-new script straight on a live hotel before checking the handshake and callback
speed offline. `scripts/fake_gearth.py` implements G-Earth-Rust's exact TCP extension host
protocol (`src/extension.rs`):

```bash
python skills/gearth-rust/scripts/fake_gearth.py \
  --run "python -m my_ext -p {port}" \
  --intercept '{out:Chat}{s:"!ping"}{i:0}{i:-1}' \
  --wait 1.5
```

What `fake_gearth.py` checks automatically:
- Sends `INFO_REQUEST` (2) and validates `EXTENSION_INFO` (1).
- Sends `INIT` (7) with `HostInfo("G-Earth-Rust", ...)` and `CONNECTION_START` (5) with a full
  standard packet catalog (`Chat`, `Shout`, `Whisper`, `MoveAvatar`, `OpenFlatConnection`,
  `RoomReady`, `Users`, `UserUpdate`, `UserRemove`, `AuthenticationOK`, `UserObject`,
  `CloseConnection`, `MOTDNotification`, `NotificationDialog`).
- Sends every `--intercept` expression, measures extension response time (flags `SLOW` if
  `> 200 ms`), reports whether the packet was blocked or modified.
- Logs every `SEND_MESSAGE` (4) and `EXTENSION_CONSOLE_LOG` (98) emitted by the extension.
- Closes the socket cleanly and verifies the extension exits within timeout (no orphan processes).

## 2. Installing Extensions in G-Earth-Rust

### A. Quick terminal run (development)
1. Start G-Earth-Rust (extension server listens on `127.0.0.1:9092`).
2. Run your script: `python -m my_ext -p 9092`.
3. Click **Approve** in G-Earth-Rust's popup.

### B. Permanent install (`Extensions` tab)
Place your extension in `<config-dir>/extensions/` (or use `Extensions` -> `Install` with
**Install permanently** checked). G-Earth-Rust supports:
- `.jar` (Java), `.py` (Python), `.js` / `.mjs` (Node), native `.exe` / binaries, and store
  extension folders containing `command.txt`.
- `command.txt` placeholders substituted by G-Earth-Rust:
  - `{port}`: extension host TCP port
  - `{filename}`: extension filename / folder identifier
  - `{cookie}`: one-time authentication cookie (auto-approves without prompting)

Example `command.txt` for a Python extension:
```text
python -m my_ext -p {port} -f {filename} -c {cookie}
```

## 3. Custom GitHub Extension Store Layout

G-Earth-Rust supports adding custom GitHub Store repositories (`Extensions` -> `Store` ->
`Sources` -> `Add`). Expected repository layout (branch `repo/1.5.3` or `main`):
```text
.auto-generated/extensions.json   # (or extensions.json at repo root)
store/config.json                 # optional (falls back to official config)
store/extensions/<Title>/
  extension.zip                   # archive extracted into extensions/<Title>/
  icon.png                        # optional (square icon)
  screenshot.png                  # optional
```

## 4. Launch & Runtime Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| Java extension fails with `UnsupportedClassVersionError: class file version 55.0 (max 52.0)` | G-Earth-Rust spawned Java 8 (`52.0`) while the `.jar` requires Java 11+ (`55.0`) | Install Java 11+ / 17+, ensure its `bin` folder comes first in `PATH` (`where.exe java` on Windows), or set the runtime path in `Extensions` -> `Install` |
| Python script exits immediately with `ModuleNotFoundError: g_python` | Wrong Python interpreter on `PATH` (venv vs system Python) | Run `python -m pip install g-python==0.1.6` with the exact interpreter shown in G-Earth-Rust, or point `command.txt` at your venv's `python` |
| Classic HTML5 shows black screen on auto-reconnect | Browser served a cached `HabboAirLauncher.browser.js` from an older session | Press `Ctrl+F5` once after updating to `v1.1.29+`; the proxy now sends `Cache-Control: no-store` and reloads `window.parent` (`/hotel`) |
| Browser says certificate untrusted (`NET::ERR_CERT_AUTHORITY_INVALID`) | Local proxy CA not installed in OS trust store | Click **Install CA** in `Connection Doctor` (Firefox users: also enable `security.enterprise_roots.enabled` in `about:config`) |
| Outgoing injected packet is dropped by G-Earth-Rust | **Packet Safety** blocks header IDs not yet observed in this session | Enable **Developer Mode** in the `Extra` tab when injecting unobserved outgoing headers |
| Extension stays running after G-Earth-Rust closes | Script ignored socket EOF or left non-daemon worker threads | Make all worker threads `daemon=True` and signal `stop_event` when `ext.start()` returns |
