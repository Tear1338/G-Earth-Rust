//! Adapt extended Classic HTML5 Users records per extension.
//!
//! The 121+ Classic HTML5 client reads two strings and a list of collectible
//! integer triples after the moderator flag, followed by badgesRank and another
//! integer. Legacy Flash/beta-29 extension parsers read only badgesRank there,
//! losing alignment after the first Habbo, while native HTML5 extensions such as
//! QX Scripter expect the full Classic HTML5 wire format. Keep the extra bytes
//! out of legacy extension views and restore them for native extensions, the
//! client, and wire logs, preserving edits across mixed extension chains.

use crate::extension::ExtensionInfo;
use crate::packet::{error, Packet, Result};
use std::collections::HashMap;
use std::ops::Range;

/// Room `Users` wire format expected by a connected extension on Classic HTML5.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UsersWireFormat {
    /// Beta-29 / Flash-compatible Habbo record layout (collectible fields omitted).
    Legacy,
    /// Full native Classic HTML5 record layout (collectible fields preserved).
    NativeHtml5,
}

/// Registered extension titles known to parse native Classic HTML5 `Users`
/// packets (collectible fields after `moderator` plus the trailing integer).
const NATIVE_HTML5_USERS_EXTENSIONS: &[&str] = &["QX Scripter"];

/// Resolve the Classic HTML5 `Users` wire format expected by an extension.
pub(crate) fn users_format_for_extension(info: &ExtensionInfo) -> UsersWireFormat {
    let title = info.title.trim();
    if NATIVE_HTML5_USERS_EXTENSIONS
        .iter()
        .any(|known| title.eq_ignore_ascii_case(known))
    {
        UsersWireFormat::NativeHtml5
    } else {
        UsersWireFormat::Legacy
    }
}

struct EntitySpan {
    key: (i32, i32),
    bytes: Range<usize>,
    habbo: Option<(Range<usize>, Range<usize>)>,
}

fn count(packet: &mut Packet) -> Result<usize> {
    let value = packet.read_i32()?;
    if !(0..=65_536).contains(&value) {
        return Err(error("invalid Classic room list count"));
    }
    Ok(value as usize)
}

// Scan raw fields rather than reserializing HEntity, so strings, heights and
// flags remain byte-for-byte identical, including non-UTF-8 server strings.
fn users_spans(source: &Packet, extended: bool) -> Result<Vec<EntitySpan>> {
    let mut packet = source.clone();
    packet.reset();
    let n = count(&mut packet)?;
    let mut entities = Vec::new();
    for _ in 0..n {
        let start = packet.cursor();
        let id = packet.read_i32()?;
        for _ in 0..3 {
            packet.read_short_bytes()?;
        }
        let index = packet.read_i32()?;
        packet.read_i32()?; // x
        packet.read_i32()?; // y
        packet.read_short_bytes()?; // z
        packet.read_i32()?; // direction
        let habbo = match packet.read_i32()? {
            1 => {
                packet.read_short_bytes()?; // gender
                packet.read_i32()?; // group ID
                packet.read_i32()?; // group status
                packet.read_short_bytes()?; // group name
                packet.read_short_bytes()?; // figure extras
                packet.read_i32()?; // achievement score
                packet.read_bool()?; // moderator
                let extra_start = packet.cursor();
                if extended {
                    packet.read_short_bytes()?;
                    packet.read_short_bytes()?; // collectible outfit
                    let collectibles = count(&mut packet)?;
                    for _ in 0..collectibles {
                        for _ in 0..3 {
                            packet.read_i32()?;
                        }
                    }
                }
                let rank_start = packet.cursor();
                packet.read_i32()?; // badgesRank (also present in Flash)
                let tail_start = packet.cursor();
                if extended {
                    packet.read_i32()?;
                }
                Some((extra_start..rank_start, tail_start..packet.cursor()))
            }
            2 => {
                packet.read_i32()?; // pet type
                packet.read_i32()?; // owner ID
                packet.read_short_bytes()?; // owner name
                packet.read_i32()?; // rarity
                for _ in 0..6 {
                    packet.read_bool()?;
                }
                packet.read_i32()?; // level
                packet.read_short_bytes()?; // posture
                None
            }
            3 => None,
            4 => {
                packet.read_short_bytes()?; // gender
                packet.read_i32()?; // owner ID
                packet.read_short_bytes()?; // owner name
                let skills = count(&mut packet)?;
                for _ in 0..skills {
                    packet.read_u16()?;
                }
                None
            }
            _ => return Err(error("unknown Classic room entity type")),
        };
        entities.push(EntitySpan {
            key: (id, index),
            bytes: start..packet.cursor(),
            habbo,
        });
    }
    if packet.cursor() != packet.bytes().len() {
        return Err(error("trailing Classic Users fields"));
    }
    Ok(entities)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CurrentView {
    Legacy,
    Native,
}

type HabboExtras = HashMap<(i32, i32), (Vec<u8>, Vec<u8>)>;

fn extract_legacy_and_extras(packet: &Packet) -> Option<(Packet, HabboExtras)> {
    let spans = users_spans(packet, true).ok()?;
    let mut legacy = Packet::new(packet.header());
    legacy.put_i32(spans.len() as i32).ok()?;
    let mut extras = HashMap::new();
    for span in spans {
        if let Some((prefix, suffix)) = span.habbo {
            legacy
                .append(&packet.bytes()[span.bytes.start..prefix.start])
                .ok()?;
            legacy
                .append(&packet.bytes()[prefix.end..suffix.start])
                .ok()?;
            let extra = (
                packet.bytes()[prefix].to_vec(),
                packet.bytes()[suffix].to_vec(),
            );
            if extras.insert(span.key, extra).is_some() {
                return None;
            }
        } else {
            legacy.append(&packet.bytes()[span.bytes]).ok()?;
        }
    }
    legacy.edited = packet.edited;
    legacy.reset();
    Some((legacy, extras))
}

pub(crate) struct UsersCompatibility {
    header: u16,
    native_snapshot: Packet,
    legacy_snapshot: Packet,
    extras: HabboExtras,
    view: CurrentView,
}

impl UsersCompatibility {
    /// Only translate complete, recognized extended records. Legacy, malformed
    /// and future unknown formats pass through unchanged.
    pub(crate) fn decode(packet: &Packet) -> Option<(Packet, Self)> {
        if users_spans(packet, false).is_ok() {
            return None;
        }
        let (legacy, extras) = extract_legacy_and_extras(packet)?;
        let saved = Self {
            header: packet.header(),
            native_snapshot: packet.clone(),
            legacy_snapshot: legacy.clone(),
            extras,
            view: CurrentView::Legacy,
        };
        Some((legacy, saved))
    }

    /// Adapt `packet` to the wire format expected by the next extension in
    /// registration order, preserving edits from both legacy and native peers.
    pub(crate) fn prepare_for_extension(
        &mut self,
        info: &ExtensionInfo,
        packet: &mut Packet,
    ) -> Result<()> {
        if packet.header() != self.header {
            return Ok(());
        }
        match (self.view, users_format_for_extension(info)) {
            (CurrentView::Legacy, UsersWireFormat::NativeHtml5) => {
                *packet = self.restore_packet(packet)?;
                self.view = CurrentView::Native;
            }
            (CurrentView::Native, UsersWireFormat::Legacy) => {
                if packet.bytes() == self.native_snapshot.bytes() {
                    let edited = packet.edited || self.legacy_snapshot.edited;
                    *packet = self.legacy_snapshot.clone();
                    packet.edited = edited;
                    packet.reset();
                    self.view = CurrentView::Legacy;
                } else if let Some((legacy, extras)) = extract_legacy_and_extras(packet) {
                    self.native_snapshot = packet.clone();
                    self.legacy_snapshot = legacy.clone();
                    self.extras = extras;
                    *packet = legacy;
                    self.view = CurrentView::Legacy;
                }
            }
            (CurrentView::Legacy, UsersWireFormat::Legacy)
            | (CurrentView::Native, UsersWireFormat::NativeHtml5) => {
                packet.reset();
            }
        }
        Ok(())
    }

    /// Finalize the packet after all extensions have run, restoring the real
    /// Classic HTML5 wire format for the client and logger/replay.
    pub(crate) fn finish(self, packet: Packet, blocked: bool) -> Result<Packet> {
        if self.view == CurrentView::Native {
            return Ok(packet);
        }
        if blocked {
            Ok(self.restore_packet(&packet).unwrap_or(packet))
        } else {
            self.restore_packet(&packet)
        }
    }

    #[cfg(test)]
    pub(crate) fn restore(self, packet: Packet) -> Result<Packet> {
        self.restore_packet(&packet)
    }

    fn restore_packet(&self, packet: &Packet) -> Result<Packet> {
        if packet.bytes() == self.legacy_snapshot.bytes() {
            let mut restored = self.native_snapshot.clone();
            restored.edited = packet.edited || self.native_snapshot.edited;
            restored.reset();
            return Ok(restored);
        }
        if packet.header() != self.header {
            // An extension deliberately replaced Users with a different packet.
            return Ok(packet.clone());
        }
        let spans = match users_spans(packet, false) {
            Ok(spans) => spans,
            Err(error) => {
                // Rules or newer extensions may provide a full wire packet.
                return if users_spans(packet, true).is_ok() {
                    Ok(packet.clone())
                } else {
                    Err(error)
                };
            }
        };
        let mut restored = Packet::new(packet.header());
        restored.put_i32(spans.len() as i32)?;
        for span in spans {
            if let Some((prefix, suffix)) = span.habbo {
                // New entities inserted by an extension have no collectibles.
                let (extra, tail) = self
                    .extras
                    .get(&span.key)
                    .map(|(a, b)| (a.as_slice(), b.as_slice()))
                    .unwrap_or((&[0; 8], &[0; 4]));
                restored.append(&packet.bytes()[span.bytes.start..prefix.start])?;
                restored.append(extra)?;
                restored.append(&packet.bytes()[prefix.end..suffix.start])?;
                restored.append(tail)?;
            } else {
                restored.append(&packet.bytes()[span.bytes])?;
            }
        }
        restored.edited = packet.edited || restored.bytes() != self.native_snapshot.bytes();
        restored.reset();
        Ok(restored)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::parsers::entity::{HEntity, HEntityDetails};

    fn test_extension_info(title: &str) -> ExtensionInfo {
        ExtensionInfo {
            title: title.into(),
            author: "test".into(),
            version: "1.0".into(),
            description: String::new(),
            on_click: false,
            file: None,
            cookie: String::new(),
            can_leave: true,
            can_delete: true,
        }
    }

    fn entity(id: i32, kind: i32) -> Packet {
        let mut p = Packet::new(0);
        p.put_i32(id)
            .unwrap()
            .put_string(&format!("user-{id}"))
            .unwrap()
            .put_short_bytes(b"caf\xe9")
            .unwrap()
            .put_string("hd-180-1")
            .unwrap()
            .put_i32(id + 10)
            .unwrap()
            .put_i32(2)
            .unwrap()
            .put_i32(3)
            .unwrap()
            .put_string("1.50")
            .unwrap()
            .put_i32(4)
            .unwrap()
            .put_i32(kind)
            .unwrap();
        match kind {
            1 => {
                p.put_string("M")
                    .unwrap()
                    .put_i32(17)
                    .unwrap()
                    .put_i32(2)
                    .unwrap()
                    .put_string("group")
                    .unwrap()
                    .put_string("")
                    .unwrap()
                    .put_i32(123)
                    .unwrap()
                    .put_bool(false)
                    .unwrap()
                    .put_i32(7)
                    .unwrap();
            }
            2 => {
                p.put_i32(5)
                    .unwrap()
                    .put_i32(1)
                    .unwrap()
                    .put_string("owner")
                    .unwrap()
                    .put_i32(3)
                    .unwrap();
                for flag in [true, false, true, false, true, false] {
                    p.put_bool(flag).unwrap();
                }
                p.put_i32(9).unwrap().put_string("sit").unwrap();
            }
            3 => {}
            4 => {
                p.put_string("F")
                    .unwrap()
                    .put_i32(1)
                    .unwrap()
                    .put_string("owner")
                    .unwrap()
                    .put_i32(2)
                    .unwrap()
                    .put_u16(1)
                    .unwrap()
                    .put_u16(42)
                    .unwrap();
            }
            _ => unreachable!(),
        }
        p
    }

    fn append_modern_habbo(
        modern: &mut Packet,
        record: &Packet,
        extra_str: &str,
        outfit: &str,
        collectibles: &[(i32, i32, i32)],
        extra_int: i32,
    ) {
        let rank = record.bytes().len() - 4;
        modern.append(&record.bytes()[6..rank]).unwrap();
        modern
            .put_string(extra_str)
            .unwrap()
            .put_string(outfit)
            .unwrap()
            .put_i32(collectibles.len() as i32)
            .unwrap();
        for &(a, b, c) in collectibles {
            modern
                .put_i32(a)
                .unwrap()
                .put_i32(b)
                .unwrap()
                .put_i32(c)
                .unwrap();
        }
        modern
            .append(&record.bytes()[rank..])
            .unwrap()
            .put_i32(extra_int)
            .unwrap();
    }

    // Field order independently transcribed from the official 121 Classic JS
    // Users parser: moderator, string, collectibles(string/count/int triples),
    // badgesRank, int. Mix Habbos with all other entity types in one packet.
    pub(crate) fn fixture() -> (Packet, Packet) {
        let mut legacy = Packet::new(2659);
        let mut modern = Packet::new(2659);
        legacy.put_i32(5).unwrap();
        modern.put_i32(5).unwrap();
        for (id, kind) in [(1, 1), (2, 1), (3, 2), (4, 3), (5, 4)] {
            let record = entity(id, kind);
            legacy.append(&record.bytes()[6..]).unwrap();
            if kind == 1 {
                let triples: &[(i32, i32, i32)] = if id == 2 { &[(101, 202, 303)] } else { &[] };
                append_modern_habbo(
                    &mut modern,
                    &record,
                    &format!("extra-{id}"),
                    "collectible-figure",
                    triples,
                    400 + id,
                );
            } else {
                modern.append(&record.bytes()[6..]).unwrap();
            }
        }
        let legacy = Packet::from_bytes(legacy.bytes().to_vec()).unwrap();
        let modern = Packet::from_bytes(modern.bytes().to_vec()).unwrap();
        (legacy, modern)
    }

    /// Build a crowded room `Users` fixture (e.g. 127+ entities) mixing Habbos
    /// with varying collectible counts alongside pets, old bots and bots.
    pub(crate) fn crowded_room_fixture(total: usize) -> (Packet, Packet) {
        let mut legacy = Packet::new(2659);
        let mut modern = Packet::new(2659);
        legacy.put_i32(total as i32).unwrap();
        modern.put_i32(total as i32).unwrap();
        for i in 0..total {
            let id = (i + 1) as i32;
            let kind = match i % 16 {
                13 => 2, // pet
                14 => 3, // old bot
                15 => 4, // bot with skills
                _ => 1,  // habbo
            };
            let record = entity(id, kind);
            legacy.append(&record.bytes()[6..]).unwrap();
            if kind == 1 {
                let mut triples = Vec::new();
                for t in 0..(i % 4) {
                    let base = id * 100 + t as i32;
                    triples.push((base, base + 1, base + 2));
                }
                append_modern_habbo(
                    &mut modern,
                    &record,
                    &format!("ext-{id}"),
                    if i % 3 == 0 { "nft-outfit" } else { "" },
                    &triples,
                    1000 + id,
                );
            } else {
                modern.append(&record.bytes()[6..]).unwrap();
            }
        }
        let legacy = Packet::from_bytes(legacy.bytes().to_vec()).unwrap();
        let modern = Packet::from_bytes(modern.bytes().to_vec()).unwrap();
        (legacy, modern)
    }

    /// Replace collectible fields for a single Habbo inside a native HTML5
    /// `Users` packet, simulating a native HTML5 extension edit.
    pub(crate) fn rewrite_native_collectibles(
        source: &Packet,
        target_id: i32,
        extra_str: &str,
        outfit: &str,
        collectibles: &[(i32, i32, i32)],
        extra_int: i32,
    ) -> Packet {
        let spans = users_spans(source, true).unwrap();
        let mut out = Packet::new(source.header());
        out.put_i32(spans.len() as i32).unwrap();
        for span in spans {
            if span.key.0 == target_id {
                let (prefix, suffix) = span.habbo.expect("target must be a Habbo");
                out.append(&source.bytes()[span.bytes.start..prefix.start])
                    .unwrap();
                out.put_string(extra_str)
                    .unwrap()
                    .put_string(outfit)
                    .unwrap()
                    .put_i32(collectibles.len() as i32)
                    .unwrap();
                for &(a, b, c) in collectibles {
                    out.put_i32(a)
                        .unwrap()
                        .put_i32(b)
                        .unwrap()
                        .put_i32(c)
                        .unwrap();
                }
                out.append(&source.bytes()[prefix.end..suffix.start])
                    .unwrap()
                    .put_i32(extra_int)
                    .unwrap();
            } else {
                out.append(&source.bytes()[span.bytes]).unwrap();
            }
        }
        out.edited = true;
        out.reset();
        out
    }

    #[test]
    fn extension_format_resolution_matches_qx_case_insensitively() {
        for native in [
            "QX Scripter",
            "qx scripter",
            "  QX Scripter  ",
            "Qx ScRiPtEr",
        ] {
            assert_eq!(
                users_format_for_extension(&test_extension_info(native)),
                UsersWireFormat::NativeHtml5,
                "expected native format for {native:?}"
            );
        }
        for legacy in [
            "QX Scripter helper",
            "QX",
            "G-Friends",
            "G-Python",
            "PacketLogger",
            "",
        ] {
            assert_eq!(
                users_format_for_extension(&test_extension_info(legacy)),
                UsersWireFormat::Legacy,
                "expected legacy format for {legacy:?}"
            );
        }
    }

    #[test]
    fn qx_and_legacy_peers_share_edits_in_both_directions() {
        let (legacy, modern) = fixture();
        let (mut current, mut compat) = UsersCompatibility::decode(&modern).unwrap();
        let qx = test_extension_info("QX Scripter");
        let helper = test_extension_info("QX Scripter helper");
        let gpython = test_extension_info("G-Python");

        compat.prepare_for_extension(&helper, &mut current).unwrap();
        assert_eq!(current.bytes(), legacy.bytes());
        assert!(!current.edited);

        compat.prepare_for_extension(&qx, &mut current).unwrap();
        assert_eq!(current.bytes(), modern.bytes());
        assert!(!current.edited);

        // Native collectible edit (changing strings, collectible triples & tail int).
        current = rewrite_native_collectibles(
            &current,
            2,
            "Extra-2-updated",
            "rare-outfit",
            &[(101, 202, 303), (404, 505, 606)],
            9999,
        );
        let after_qx = current.clone();

        compat
            .prepare_for_extension(&gpython, &mut current)
            .unwrap();
        assert_eq!(current.bytes(), legacy.bytes());
        assert!(current.edited);

        // A later legacy edit must reach QX without losing the native collectible edit.
        let mut users = HEntity::parse(&mut current).unwrap();
        users[0].name = "renamed".into();
        current = HEntity::construct(&users, modern.header()).unwrap();
        current.edited = true;

        compat.prepare_for_extension(&qx, &mut current).unwrap();
        assert!(current.bytes().windows(15).any(|w| w == b"Extra-2-updated"));
        assert!(current.bytes().windows(11).any(|w| w == b"rare-outfit"));
        assert_eq!(
            HEntity::parse(&mut current.clone()).unwrap()[0].name,
            "renamed"
        );
        let expected = current.clone();
        assert_ne!(expected.bytes(), after_qx.bytes());

        // Switching back to legacy and finishing must preserve both edits.
        compat
            .prepare_for_extension(&gpython, &mut current)
            .unwrap();
        let finished = compat.finish(current, false).unwrap();
        assert_eq!(finished.bytes(), expected.bytes());
        assert!(finished.edited);
    }

    #[test]
    fn native_removal_of_all_habbos_then_legacy_insertion_restores_html5_fields() {
        let (_, modern) = fixture();
        let (mut current, mut compat) = UsersCompatibility::decode(&modern).unwrap();
        let qx = test_extension_info("QX Scripter");
        let legacy_ext = test_extension_info("LegacyExt");

        // QX strips all Habbos, leaving only the pet (index 2 in fixture).
        compat.prepare_for_extension(&qx, &mut current).unwrap();
        let spans = users_spans(&current, true).unwrap();
        let pet_span = spans.iter().find(|s| s.key.0 == 3).unwrap();
        let mut only_pet = Packet::new(modern.header());
        only_pet
            .put_i32(1)
            .unwrap()
            .append(&current.bytes()[pet_span.bytes.clone()])
            .unwrap();
        only_pet.edited = true;
        current = only_pet;

        // Legacy extension sees the pet-only list and inserts a new legacy Habbo.
        compat
            .prepare_for_extension(&legacy_ext, &mut current)
            .unwrap();
        let mut entities = HEntity::parse(&mut current).unwrap();
        assert_eq!(entities.len(), 1);
        let mut added_habbo = HEntity::parse(&mut fixture().0).unwrap().remove(0);
        added_habbo.id = 777;
        added_habbo.index = 787;
        entities.push(added_habbo);
        current = HEntity::construct(&entities, modern.header()).unwrap();
        current.edited = true;

        // Finalizing for Habbo Classic HTML5 must append empty collectible fields
        // to the newly inserted Habbo so the wire packet is valid extended HTML5.
        let finished = compat.finish(current, false).unwrap();
        assert!(users_spans(&finished, false).is_err());
        let final_spans = users_spans(&finished, true).unwrap();
        assert_eq!(final_spans.len(), 2);
        let (prefix, suffix) = final_spans[1].habbo.as_ref().unwrap();
        assert_eq!(&finished.bytes()[prefix.clone()], &[0; 8]);
        assert_eq!(&finished.bytes()[suffix.clone()], &[0; 4]);
    }

    #[test]
    fn crowded_room_127_avatars_roundtrip_preserves_every_entity() {
        let (legacy, modern) = crowded_room_fixture(127);
        let (translated, compat) = UsersCompatibility::decode(&modern).unwrap();
        assert_eq!(translated.bytes(), legacy.bytes());
        assert!(!translated.edited);

        let legacy_users = HEntity::parse(&mut translated.clone()).unwrap();
        assert_eq!(legacy_users.len(), 127);
        let native_users = HEntity::parse(&mut modern.clone()).unwrap();
        assert_eq!(native_users, legacy_users);

        let restored = compat.finish(translated, false).unwrap();
        assert_eq!(restored.bytes(), modern.bytes());
        assert!(!restored.edited);
    }

    #[test]
    fn extended_users_keeps_every_habbo_pet_and_bot_aligned() {
        let (legacy, modern) = fixture();
        let mut old_reader = modern.clone();
        old_reader.read_i32().unwrap();
        HEntity::read(&mut old_reader).unwrap();
        assert!(
            HEntity::read(&mut old_reader).is_err(),
            "reproduce the old parser failure"
        );
        let (mut translated, saved) = UsersCompatibility::decode(&modern).unwrap();
        assert_eq!(translated.bytes(), legacy.bytes());
        let users = HEntity::parse(&mut translated).unwrap();
        assert_eq!(
            users.iter().map(|u| u.id).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        assert_eq!(users[1].name, "user-2");
        assert_eq!(users[1].motto, "café");
        assert!(matches!(
            users[0].details,
            HEntityDetails::Habbo { unknown: 7, .. }
        ));
        assert!(matches!(users[2].details, HEntityDetails::Pet { .. }));
        assert!(matches!(users[3].details, HEntityDetails::OldBot));
        assert!(matches!(users[4].details, HEntityDetails::Bot { .. }));
        assert_eq!(translated.cursor(), translated.bytes().len());
        assert_eq!(saved.restore(translated).unwrap().bytes(), modern.bytes());
        let mut native = modern.clone();
        assert_eq!(HEntity::parse(&mut native).unwrap(), users);
        assert_eq!(native.remaining(), 0);
        assert_eq!(native.bytes(), modern.bytes());
    }

    #[test]
    fn extension_edits_reordering_and_new_users_preserve_collectibles() {
        let (_, modern) = fixture();
        let (mut translated, saved) = UsersCompatibility::decode(&modern).unwrap();
        let mut users = HEntity::parse(&mut translated).unwrap();
        users.swap(0, 1);
        users[0].name = "renamed user".into();
        users[0].tile.x = 9;
        users.remove(2); // remove pet
        let mut added = users[0].clone();
        added.id = 99;
        added.index = 109;
        users.push(added);
        let edited = HEntity::construct(&users, 2659).unwrap();
        let restored = saved.restore(edited.clone()).unwrap();
        let original_spans = users_spans(&modern, true).unwrap();
        let restored_spans = users_spans(&restored, true).unwrap();
        for span in &restored_spans {
            if let Some((prefix, suffix)) = &span.habbo {
                if let Some(original) = original_spans.iter().find(|s| s.key == span.key) {
                    let (old_prefix, old_suffix) = original.habbo.as_ref().unwrap();
                    assert_eq!(
                        &restored.bytes()[prefix.clone()],
                        &modern.bytes()[old_prefix.clone()]
                    );
                    assert_eq!(
                        &restored.bytes()[suffix.clone()],
                        &modern.bytes()[old_suffix.clone()]
                    );
                } else {
                    assert_eq!(&restored.bytes()[prefix.clone()], &[0; 8]);
                    assert_eq!(&restored.bytes()[suffix.clone()], &[0; 4]);
                }
            }
        }
        let (roundtrip, _) = UsersCompatibility::decode(&restored).unwrap();
        assert_eq!(roundtrip.bytes(), edited.bytes());
    }

    #[test]
    fn single_user_and_full_wire_replacements_are_supported() {
        let (_, modern) = fixture();
        let first = &users_spans(&modern, true).unwrap()[0];
        let mut single = Packet::new(2659);
        single
            .put_i32(1)
            .unwrap()
            .append(&modern.bytes()[first.bytes.clone()])
            .unwrap();
        let single = Packet::from_bytes(single.bytes().to_vec()).unwrap();
        let (legacy, saved) = UsersCompatibility::decode(&single).unwrap();
        assert!(!legacy.edited);
        assert_eq!(HEntity::parse(&mut single.clone()).unwrap().len(), 1);
        assert_eq!(saved.restore(legacy).unwrap().bytes(), single.bytes());
        let (_, saved) = UsersCompatibility::decode(&modern).unwrap();
        assert_eq!(
            saved.restore(single.clone()).unwrap().bytes(),
            single.bytes()
        );
    }

    #[test]
    fn legacy_empty_and_malformed_users_are_not_translated() {
        let (legacy, modern) = fixture();
        assert!(UsersCompatibility::decode(&legacy).is_none());
        let mut empty = Packet::new(2659);
        empty.put_i32(0).unwrap();
        assert!(UsersCompatibility::decode(&empty).is_none());
        // All truncations of the mixed packet must fail closed at the adapter
        // boundary and leave the received bytes available for normal forwarding.
        for end in 6..modern.bytes().len() {
            let mut truncated = Packet::new(2659);
            truncated.append(&modern.bytes()[6..end]).unwrap();
            assert!(
                UsersCompatibility::decode(&truncated).is_none(),
                "end={end}"
            );
        }
        let mut trailing = modern.clone();
        trailing.put_i32(123).unwrap();
        assert!(UsersCompatibility::decode(&trailing).is_none());
        let mut excessive = Packet::new(2659);
        excessive.put_i32(i32::MAX).unwrap();
        assert!(UsersCompatibility::decode(&excessive).is_none());
    }
}
