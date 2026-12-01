//! Adapt extended Classic HTML5 Users records to the Flash extension API.
//!
//! The 121 client reads two strings and a list of collectible integer triples
//! after the moderator flag, followed by badgesRank and another integer. Older
//! clients/API parsers read only badgesRank there, losing alignment after the
//! first Habbo. Keep the extra bytes out of the extension view, then restore
//! them before forwarding to the client (including after extension edits).

use crate::packet::{error, Packet, Result};
use std::collections::HashMap;
use std::ops::Range;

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

pub(crate) struct UsersCompatibility {
    original: Packet,
    legacy: Packet,
    extras: HashMap<(i32, i32), (Vec<u8>, Vec<u8>)>,
}

impl UsersCompatibility {
    /// Only translate complete, recognized extended records. Legacy, malformed
    /// and future unknown formats pass through unchanged.
    pub(crate) fn decode(packet: &Packet) -> Option<(Packet, Self)> {
        if users_spans(packet, false).is_ok() {
            return None;
        }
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
        let saved = Self {
            original: packet.clone(),
            legacy: legacy.clone(),
            extras,
        };
        Some((legacy, saved))
    }

    pub(crate) fn restore(self, packet: Packet) -> Result<Packet> {
        if packet.bytes() == self.legacy.bytes() {
            return Ok(self.original);
        }
        if packet.header() != self.original.header() {
            // An extension deliberately replaced Users with a different packet.
            return Ok(packet);
        }
        let spans = match users_spans(&packet, false) {
            Ok(spans) => spans,
            Err(error) => {
                // Rules or newer extensions may provide a full wire packet.
                return if users_spans(&packet, true).is_ok() {
                    Ok(packet)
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
        Ok(restored)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::parsers::entity::{HEntity, HEntityDetails};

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
                let rank = record.bytes().len() - 4;
                modern.append(&record.bytes()[6..rank]).unwrap();
                modern
                    .put_string(&format!("extra-{id}"))
                    .unwrap()
                    .put_string("collectible-figure")
                    .unwrap()
                    .put_i32(id - 1)
                    .unwrap();
                if id == 2 {
                    modern
                        .put_i32(101)
                        .unwrap()
                        .put_i32(202)
                        .unwrap()
                        .put_i32(303)
                        .unwrap();
                }
                modern
                    .append(&record.bytes()[rank..])
                    .unwrap()
                    .put_i32(400 + id)
                    .unwrap();
            } else {
                modern.append(&record.bytes()[6..]).unwrap();
            }
        }
        (legacy, modern)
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
