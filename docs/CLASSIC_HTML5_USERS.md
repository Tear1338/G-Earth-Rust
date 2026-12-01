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

`classic_js_room` recognizes complete extended `Users` packets and provides
the legacy layout to the interception pipeline. The adapter restores the
extra fields before forwarding to Habbo and logging the packet, so wire logs
and replay retain the real HTML5 format. Records are matched by user ID and
room index after extension edits; newly inserted Habbos get empty extra
fields. Unchanged packets are restored byte for byte. Blocking still prevents
forwarding. Legacy packets and unknown/malformed layouts pass through unchanged.

The native `HEntity::parse` list parser also accepts this complete extended
layout when the `web` feature is enabled. `HEntity::read` and serialization
retain the beta-29 single-record API.

Regression fixtures include two Habbos (with empty/nonempty collectible lists),
a pet, an old bot and a bot with skills. Tests cover native parsing, extension
edits/removals/reordering, inserted users, single-user packets, truncation,
blocking, raw logging and isolation from other client modes and packet IDs.
Optional `GEARTH_TEST_CLASSIC_JS` (114) and `GEARTH_TEST_CLASSIC_JS_121` tests
verify room packet names against official launcher bundles. These checks do
not replace an end-to-end live hotel test.
