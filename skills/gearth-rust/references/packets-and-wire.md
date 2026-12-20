# Habbo Packets, Wire Formats & G-Earth Expressions

## 1. Wire Formats

### EVA_WIRE (Classic HTML5, Flash, Unity, Nitro, HabboCity)
All integers are **big-endian**:
```
[u32 length = 2 + len(body)] [u16 header_id] [body bytes...]
```
Field encodings:
- `i` (`int32`): 4 bytes big-endian signed (`>i`)
- `s` (`string`): `u16` byte length (`>H`) + UTF-8 bytes (legacy clients/extensions sometimes emit
  ISO-8859-1 / Windows-1252; decode UTF-8 with fallback)
- `b` (`bool` in G-Earth expression): 1 byte (`0x00` or `0x01`)
- `B` (`byte` in G-Earth expression): 1 raw signed/unsigned byte
- `u` (`uint16` / `short`): 2 bytes big-endian (`>H`)
- `l` (`int64` / `long`): 8 bytes big-endian (`>q`)
- `d` (`float64` / `double`): 8 bytes IEEE-754 big-endian (`>d`)
- `f` (`float32`): 4 bytes IEEE-754 big-endian (`>f`)

Watch out for the `b` notation clash across tools:
- In **G-Earth expressions** (`{b:true}` vs `{B:1}`): `b` = boolean, `B` = raw byte.
- In **Python `struct`**: `b` = signed byte, `?` = boolean.

### WEDGIE (Habbo Origins / Shockwave)
- Base64 2-byte header (each byte offset by `+64`, 12-bit header `0..4095`).
- Variable-length VL64 integers; incoming strings terminated by `0x02`, outgoing strings length-prefixed.
- G-Earth-Rust handles WEDGIE transparently via `PacketFormat::WedgieIncoming` / `WedgieOutgoing`.

## 2. G-Earth Expression Syntax

Used in G-Earth-Rust's **Injection**, **Scheduler**, **Logger**, and `scripts/packet_tool.py`:
```text
{out:Chat}{s:"Hello room!"}{i:0}{i:-1}
{in:Whisper}{i:1}{s:"Local notice from script"}{i:0}{i:34}{i:0}{i:-1}
{h:1314}{s:"Raw numeric header"}{i:0}{i:-1}
```
Tokens:
- Header: `{out:<Name>}`, `{in:<Name>}`, `{h:<id>}`, or `{l:<id>}`
- Fields: `{i:<int32>}`, `{s:"<string>"}`, `{b:true|false}`, `{B:<byte>}`, `{u:<u16>}`,
  `{l:<i64>}`, `{d:<f64>}`, `{f:<f32>}`

## 3. Packet Names & Revision Independence

**Never hardcode header IDs in scripts.** Header IDs shuffle on every build:
- **Classic HTML5 (`classic-js`)**: G-Earth-Rust automatically parses `this.events[...]` and
  `this.composers[...]` from `HabboAirLauncher.browser.js` / `app.asar` and aligns **1,179+ named
  WIN63 packets** against Sulek names at connect time.
- **Flash / Origins / Nitro / Unity**: G-Earth-Rust fetches or loads packet names via Sulek or
  bundled `messages.json` / `.tsv` / `.json` files and sends the complete `PacketInfoManager` to
  every connected extension in `CONNECTION_START` (header `5`).

## 4. Essential Habbo Packets (EVA_WIRE / WIN63 Names)

### Outgoing (`ToServer`)

| Name | Layout | Notes |
|---|---|---|
| `Chat` | `s text, i style_id, i tracking_id` | Standard room speech (`style_id=0`, `tracking_id=-1`) |
| `Shout` | `s text, i style_id` | Bold room shout |
| `Whisper` | `s "TargetUser message", i style_id` | Target username + space + message |
| `MoveAvatar` | `i x, i y` | Walk avatar to tile `(x, y)` |
| `AvatarExpression` | `i expr_id` | `1`=Wave, `2`=BlowKiss, `3`=Laugh, `4`=Cry, `5`=Idle, `6`=Jump, `7`=ThumbsUp |
| `Dance` | `i dance_id` | `0`=Stop, `1`..`4`=Dance styles |
| `Sign` | `i sign_id` | `0`..`17` hand signs |
| `OpenFlatConnection` | `i room_id, s password, i -1` | Enter a room (empty string `""` if no password) |
| `GetGuestRoom` | `i room_id, i enter_room, i forward` | Query room metadata |
| `LookTo` | `i x, i y` | Turn head/body toward tile |
| `UseFurniture` | `i furni_id, i param` | Toggle/use floor furni |
| `UseWallItem` | `i item_id, i param` | Toggle/use wall furni |
| `GetHeightMap` | *(empty)* | Request room geometry |

### Incoming (`ToClient`)

| Name | Layout | Notes |
|---|---|---|
| `AuthenticationOK` | *(empty)* | Login succeeded |
| `UserObject` | `i id, s name, s figure, s gender, s motto, ...` | Own user profile on login |
| `RoomReady` | `s model_name, i room_id` | Entered room |
| `CloseConnection` | *(empty)* | Returned to hotel view |
| `Chat` | `i room_index, s text, i gesture, i style_id, i links_count, [s url, s label, b trusted], i tracking_id` | Room chat bubble |
| `Shout` | Same as `Chat` | Room shout bubble |
| `Whisper` | Same as `Chat` | Room whisper (great for local client-only script messages!) |
| `Users` | `i count, [i id, s name, s motto, s figure, i room_index, i x, i y, s z, i dir, i type, ...]` | Avatars/pets/bots entering room. Note: G-Earth-Rust automatically translates Classic HTML5 `Users` collectible fields so legacy G-Python / Java extensions parse `Users` cleanly! |
| `UserRemove` | `s room_index_str` | Avatar left room (note: string integer!) |
| `UserUpdate` | `i count, [i room_index, i x, i y, s z, i head_dir, i body_dir, s actions]` | Live avatar movement & status (`/mv x,y,z/`, `/sit h/`, `/lay h/`) |
| `MOTDNotification` | `i count, [s message]` | Clean multi-line client-only popup dialog |
| `NotificationDialog` | `s type, i kv_count, [s key, s value]` | Rich popup (`title`, `message`, `image`, `linkUrl`, `linkTitle`) |

## 5. Verifying Unknown / Changed Packets

1. Capture raw hex in G-Earth-Rust's **Packet Logger** (`Inspect packet bytes` -> `Copy hex dump`).
2. Decode offline with `python scripts/packet_tool.py decode --hex <HEX> --layout "<types>"`.
3. Look up the official WIN63/Nitro header and structure with `python scripts/packet_tool.py sulek <Name>`.
4. For Classic HTML5 builds, inspect the JS bundle directly with `python scripts/packet_tool.py classic-map <file>`.
