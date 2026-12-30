# Classic HTML5 room users compatibility

The official `121_classic-js-0e1b55ee3578` launcher changes each Habbo record
inside the incoming `Users` packet. Its parser in
`habbo-air/HabboAirLauncher.app.js` reads the following fields after the
moderator boolean:

| Field | Wire encoding |
| --- | --- |
| Extra string | Short length-prefixed string |
| Collectible outfit | Short length-prefixed string |
| Collectibles | Integer count, then three integers per entry |
| Badge rank | Integer |
| Additional field | Integer |

The older 114 client and the beta-29 extension entity parser read only the
badge-rank integer at this position. With the new layout, subsequent room
entities are consequently read at the wrong byte offsets. `UserObject`, which
describes the connected account, is a separate packet and can still work.

`classic_js_room` recognizes complete extended `Users` packets and adapts each
extension's view according to `users_format_for_extension(&ExtensionInfo)`:

- **Legacy extensions** (Java, G-Python, and other beta-29 extensions) receive
  the Flash/beta-29 `Users` layout with the collectible fields omitted.
- **Native HTML5 extensions** (currently titles matching `QX Scripter`,
  case-insensitive trimmed, extensible via `NATIVE_HTML5_USERS_EXTENSIONS`)
  receive the complete native Classic HTML5 `Users` layout with all collectible
  and extra fields intact.

Mixed chains of legacy and native extensions can run simultaneously in any
registration order. Before each peer intercepts the packet,
`UsersCompatibility::prepare_for_extension` transitions between the legacy and
native views while retaining edits from earlier peers (avatar updates,
collectible edits, additions, removals, and reordering). If a native extension
removes all Habbos and a following legacy extension inserts a new Habbo, the
adapter still appends empty HTML5 collectible fields (`&[0; 8]`, `&[0; 4]`) on
restoration. Before forwarding to Habbo and logging the packet, `finish`
restores the native HTML5 wire format so wire logs and replay retain the real
HTML5 layout (including when a valid packet is blocked). Records are matched by
user ID and room index after legacy edits; newly inserted Habbos get empty
extra fields. Unchanged packets are forwarded byte for byte. Blocking still
prevents forwarding and stops downstream extensions. Legacy packets, non-Classic
modes (Flash, Origins, Unity, Nitro, HabboCity), and unknown/malformed layouts
pass through unchanged.

The native `HEntity::parse` list parser also accepts this complete extended
layout when the `web` feature is enabled. `HEntity::read` and serialization
retain the beta-29 single-record API.

Regression fixtures include two Habbos (with empty/nonempty collectible lists),
a pet, an old bot, a bot with skills, and a 127-avatar crowded room. Tests
cover native parsing, QX Scripter alone, legacy alone, QX → legacy, legacy →
QX, simultaneous multi-extension chains, avatar and collectible edits,
additions/removals/reordering (including removing all Habbos before a legacy
insertion), single-user packets, truncation/malformed inputs, rule/extension
blocking, raw HTML5 logging, and isolation from other client modes and packet
IDs. Optional `GEARTH_TEST_CLASSIC_JS` (114) and `GEARTH_TEST_CLASSIC_JS_121`
tests verify room packet names against official launcher bundles. These checks
do not replace an end-to-end live hotel test.
