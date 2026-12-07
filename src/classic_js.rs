//! Habbo Classic HTML5 (`classic-js` / `HabboAirLauncher.browser.js`) asset patching
//! and synchronized RC4 WebSocket interception.
use crate::{
    crypto::Rc4,
    nitro::Decoded,
    packet::{Direction, Packet},
    packet_info::{PacketInfo, PacketInfoManager},
};
use hudsucker::hyper::Uri;
use std::collections::{HashMap, HashSet};
use std::io;

/// WebSocket subprotocol required by official `game-*.habbo.com:30001/websocket` endpoints.
pub const CLASSIC_JS_SUBPROTOCOL: &str = "habbo-classic";

const CONTROL_MAGIC: &[u8; 16] = b"GEARTH_CLJS_RC4\0";
const CONTROL_HEADER_LEN: usize = 16 + 32 + 1;
const CONTROL_OUT_ONLY_LEN: usize = CONTROL_HEADER_LEN + 256;
const CONTROL_BOTH_LEN: usize = CONTROL_HEADER_LEN + 512;

/// Return `true` when the request targets the Habbo Classic JS browser launcher bundle.
pub fn is_classic_js_script(host: &str, path: &str) -> bool {
    if !host.eq_ignore_ascii_case("images.habbo.com") {
        return false;
    }
    let clean = path.split('?').next().unwrap_or(path);
    clean.contains("/habbo-clients/classic-js/") && clean.ends_with("/HabboAirLauncher.browser.js")
}

/// Return `true` when the WebSocket URI targets an official Habbo Classic JS game endpoint.
pub fn is_classic_js_websocket(uri: &Uri) -> bool {
    let Some(host) = uri.host() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    let is_game_host = lower.starts_with("game-") && lower.ends_with(".habbo.com");
    if !is_game_host {
        return false;
    }
    let path = uri.path();
    path == "/websocket" || path.starts_with("/websocket/")
}

/// Hosts routed through the targeted PAC proxy for Habbo Classic HTML5.
/// Only `images.habbo.com` (launcher JS) and official `game-*.habbo.com` WebSocket servers
/// are proxied; login pages and all other browser tabs stay direct.
pub fn classic_js_pac_hosts() -> Vec<String> {
    let mut hosts = vec!["images.habbo.com".to_owned()];
    for hotel in crate::attachment::FLASH_HOTELS {
        hosts.push((*hotel).to_owned());
    }
    hosts
}

/// Encode a 32-byte session token as lowercase hex.
pub fn token_to_hex(token: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in token {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Parse the initial plaintext `ClientHello` (header 4000) EVA_WIRE frame to extract
/// `(version, identifier)` (e.g. `("114_classic-js-a1a5852f502f", "FLASH32")`).
pub fn parse_client_hello(bytes: &[u8]) -> Option<(String, String)> {
    if bytes.len() < 6 {
        return None;
    }
    let frame_len = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
    if !(2..=crate::packet::MAX_FRAME).contains(&frame_len) || 4 + frame_len > bytes.len() {
        return None;
    }
    let mut packet = Packet::from_bytes(bytes[..4 + frame_len].to_vec()).ok()?;
    if packet.header() != 4000 {
        return None;
    }
    let version = packet.read_string().ok()?;
    let identifier = packet
        .read_string()
        .ok()
        .unwrap_or_else(|| "FLASH32".into());
    if version.is_empty() || version.len() > 256 {
        return None;
    }
    Some((version, identifier))
}

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn parse_js_u16(raw: &str) -> Option<u16> {
    if let Ok(v) = raw.parse::<u16>() {
        return Some(v);
    }
    let idx = raw.find(['e', 'E'])?;
    let mantissa: u32 = raw[..idx].parse().ok()?;
    let exp: u32 = raw[idx + 1..].parse().ok()?;
    if exp > 4 {
        return None;
    }
    let val = mantissa.checked_mul(10u32.checked_pow(exp)?)?;
    u16::try_from(val).ok()
}

fn read_ident_at(bytes: &[u8], start: usize) -> Option<(&str, usize)> {
    let mut end = start;
    while end < bytes.len() && is_js_ident_byte(bytes[end]) {
        end += 1;
    }
    if end == start {
        return None;
    }
    std::str::from_utf8(&bytes[start..end])
        .ok()
        .map(|s| (s, end))
}

fn parse_table_entries<'a>(slice: &'a str, prefix: &str) -> Vec<(u16, &'a str)> {
    let mut out = Vec::new();
    let bytes = slice.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = slice[pos..].find(prefix) {
        let num_start = pos + rel + prefix.len();
        let Some(bracket_rel) = slice[num_start..].find("]=") else {
            break;
        };
        let num_raw = &slice[num_start..num_start + bracket_rel];
        let cls_start = num_start + bracket_rel + 2;
        if let (Some(id), Some((cls, next))) =
            (parse_js_u16(num_raw), read_ident_at(bytes, cls_start))
        {
            out.push((id, cls));
            pos = next;
        } else {
            pos = cls_start;
        }
    }
    out
}

type MessageTable<'a> = Vec<(u16, &'a str)>;

fn find_habbo_messages_tables(script: &str) -> Option<(MessageTable<'_>, MessageTable<'_>)> {
    let mut search = 0usize;
    while let Some(rel) = script[search..].find("this.events[") {
        let start = search + rel;
        let window_end = (start + 96 * 1024).min(script.len());
        let window = &script[start..window_end];
        if let Some(cmp_rel) = window.find("this.composers[") {
            let block_end = window[cmp_rel..]
                .find("class ")
                .map(|off| start + cmp_rel + off)
                .unwrap_or(window_end);
            let block = &script[start..block_end];
            let events = parse_table_entries(block, "this.events[");
            let composers = parse_table_entries(block, "this.composers[");
            if events.len() >= 100 && composers.len() >= 100 {
                return Some((events, composers));
            }
        }
        search = start + 12;
    }
    None
}

fn build_class_index(script: &str) -> HashMap<&str, usize> {
    let mut map = HashMap::with_capacity(4096);
    let bytes = script.as_bytes();
    let needle = "=class";
    let mut pos = 0usize;
    while let Some(rel) = script[pos..].find(needle) {
        let eq = pos + rel;
        let after = eq + needle.len();
        if after < bytes.len() && matches!(bytes[after], b'{' | b' ' | b'\t') {
            let mut start = eq;
            while start > 0 && is_js_ident_byte(bytes[start - 1]) {
                start -= 1;
            }
            if start < eq
                && (start == 0
                    || matches!(
                        bytes[start - 1],
                        b',' | b';' | b' ' | b'\t' | b'\n' | b'\r' | b'{' | b'}'
                    ))
            {
                if let Ok(name) = std::str::from_utf8(&bytes[start..eq]) {
                    map.entry(name).or_insert(start);
                }
            }
        }
        pos = after;
    }
    map
}

fn class_body(script: &str, start: usize, max_len: usize) -> &str {
    let bytes = script.as_bytes();
    let limit = (start + max_len).min(bytes.len());
    let Some(open_rel) = script[start..limit].find('{') else {
        return "";
    };
    let mut depth = 0i32;
    let mut in_str: u8 = 0;
    let mut escaped = false;
    let mut i = start + open_rel;
    while i < limit {
        let b = bytes[i];
        if in_str != 0 {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == in_str {
                in_str = 0;
            }
        } else {
            match b {
                b'"' | b'\'' | b'`' => in_str = b,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &script[start..=i];
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    &script[start..limit]
}

fn extract_event_parser_cls(ev_body: &str) -> Option<&str> {
    let sup = ev_body.find("super(")?;
    let rest = &ev_body[sup + 6..];
    let comma = rest.find(',')?;
    let after_comma = rest[comma + 1..].trim_start();
    let (cls, _) = read_ident_at(after_comma.as_bytes(), 0)?;
    Some(cls)
}

fn extract_wired_chain(script: &str) -> Option<([&str; 5], [&str; 6])> {
    let bytes = script.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = script[pos..].find(" instanceof ") {
        let start = pos + rel;
        let window_end = (start + 2048).min(script.len());
        let win = &script[start..window_end];
        let mut cursor = 0usize;
        let mut subs = Vec::with_capacity(5);
        let mut cmps = Vec::with_capacity(6);
        let mut ok = true;
        for step in 0..5 {
            let Some(io_rel) = win[cursor..].find(" instanceof ") else {
                ok = false;
                break;
            };
            if step > 0 && io_rel > 360 {
                ok = false;
                break;
            }
            let sub_start = cursor + io_rel + " instanceof ".len();
            let Some((sub_cls, after_sub)) = read_ident_at(win.as_bytes(), sub_start) else {
                ok = false;
                break;
            };
            if !win[after_sub..].starts_with("?new ") {
                ok = false;
                break;
            }
            let cmp_start = after_sub + "?new ".len();
            let Some((cmp_cls, after_cmp)) = read_ident_at(win.as_bytes(), cmp_start) else {
                ok = false;
                break;
            };
            if win.as_bytes().get(after_cmp) != Some(&b'(') {
                ok = false;
                break;
            }
            subs.push(sub_cls);
            cmps.push(cmp_cls);
            cursor = after_cmp;
        }
        if ok {
            if let Some(else_rel) = win[cursor..].find(":new ") {
                if else_rel < 360 {
                    let cmp_start = cursor + else_rel + ":new ".len();
                    if let Some((last_cmp, after_last)) = read_ident_at(win.as_bytes(), cmp_start) {
                        if win.as_bytes().get(after_last) == Some(&b'(') {
                            cmps.push(last_cmp);
                            return Some((
                                [subs[0], subs[1], subs[2], subs[3], subs[4]],
                                [cmps[0], cmps[1], cmps[2], cmps[3], cmps[4], cmps[5]],
                            ));
                        }
                    }
                }
            }
        }
        pos = start + " instanceof ".len();
        if pos >= bytes.len() {
            break;
        }
    }
    None
}

fn extract_classic_version(
    script: &str,
    composers: &[(u16, &str)],
    cls_index: &HashMap<&str, usize>,
) -> String {
    if let Some(&(_, cls)) = composers.iter().find(|(id, _)| *id == 4000) {
        if let Some(&pos) = cls_index.get(cls) {
            let body = class_body(script, pos, 800);
            if let Some(q1) = body.find('"') {
                let rest = &body[q1 + 1..];
                if let Some(q2) = rest.find('"') {
                    let first = &rest[..q2];
                    if first.contains("classic-js") {
                        return first.to_owned();
                    }
                }
            }
            if let Some(idx) = body.find("classic-js") {
                let start = body[..idx].rfind('"').map(|p| p + 1).unwrap_or(0);
                if let Some(end_rel) = body[idx..].find('"') {
                    return body[start..idx + end_rel].to_owned();
                }
            }
        }
    }
    "classic-js".to_owned()
}

/// Automatically extract Sulek-compatible packet identifiers directly from `HabboAirLauncher.browser.js`.
///
/// Works across `classic-js` revisions without hardcoded packet IDs by fingerprinting parser getters,
/// composer signatures, and contiguous `HabboMessages` blocks so extensions (such as G-Presets)
/// and the Packet Logger receive real names even when Sulek has 0 entries for a `classic-js` build.
pub fn extract_packet_info(script: &str) -> Option<PacketInfoManager> {
    let (events, composers) = find_habbo_messages_tables(script)?;
    let cls_index = build_class_index(script);
    let version = extract_classic_version(script, &composers, &cls_index);

    let mut entries = Vec::with_capacity(1280);
    let mut seen_ids: HashSet<(Direction, u16)> = HashSet::new();
    let mut seen_names: HashSet<(Direction, &'static str)> = HashSet::new();
    let mut add = |direction: Direction, header: u16, name: &'static str| {
        if !seen_ids.contains(&(direction, header)) && !seen_names.contains(&(direction, name)) {
            seen_ids.insert((direction, header));
            seen_names.insert((direction, name));
            entries.push(PacketInfo {
                header,
                hash: None,
                name: Some(name.to_owned()),
                structure: None,
                direction,
                source: "Sulek".into(),
            });
        }
    };

    let get_ev_bodies = |idx: usize| -> (&str, Option<&str>, &str) {
        let Some(&(_, cls)) = events.get(idx) else {
            return ("", None, "");
        };
        let eb = cls_index
            .get(cls)
            .map(|&p| class_body(script, p, 800))
            .unwrap_or("");
        let pcls = extract_event_parser_cls(eb);
        let pb = pcls
            .and_then(|pc| cls_index.get(pc))
            .map(|&p| class_body(script, p, 8192))
            .unwrap_or("");
        (eb, pcls, pb)
    };
    let get_cmp_body = |idx: usize| -> &str {
        composers
            .get(idx)
            .and_then(|(_, cls)| cls_index.get(cls))
            .map(|&p| class_body(script, p, 2048))
            .unwrap_or("")
    };

    let ev_by_cls: HashMap<&str, (usize, u16)> = events
        .iter()
        .enumerate()
        .map(|(i, &(id, cls))| (cls, (i, id)))
        .collect();
    let cmp_by_cls: HashMap<&str, (usize, u16)> = composers
        .iter()
        .enumerate()
        .map(|(i, &(id, cls))| (cls, (i, id)))
        .collect();

    // ---- 0. Anchor-guided exact-delta alignment against full Sulek WIN63 reference tables ----
    // Uses 88 unique unobfuscated event getters + 116 unique normalized composer shapes
    // cross-verified across both `121_classic-js` and `114_classic-js`. Only intervals with
    // identical anchor spans `(js_b - js_a) == (ref_b - ref_a)` are filled, preventing shifted
    // IDs on future builds. Both `121` (current production) and `114` tables are evaluated,
    // applying the higher-coverage table first and using the other for any remaining spans.
    {
        let ev_parsers: Vec<&str> = (0..events.len()).map(|i| get_ev_bodies(i).2).collect();
        let mut ev_anchors: Vec<(usize, &'static str)> = Vec::new();
        for &(getter, sulek_name) in crate::classic_js_table::UNIQUE_EVENT_GETTERS {
            let needle = format!("get {getter}()");
            let mut hit: Option<usize> = None;
            let mut ambiguous = false;
            for (idx, pb) in ev_parsers.iter().enumerate() {
                if pb.contains(&needle) {
                    if hit.is_some() {
                        ambiguous = true;
                        break;
                    }
                    hit = Some(idx);
                }
            }
            if !ambiguous {
                if let Some(idx) = hit {
                    ev_anchors.push((idx, sulek_name));
                    add(Direction::ToClient, events[idx].0, sulek_name);
                }
            }
        }
        let ev_aligned_121 = crate::classic_js_table::align_with_reference(
            events.len(),
            crate::classic_js_table::REF_EVENTS_121,
            &ev_anchors,
        );
        let ev_aligned_114 = crate::classic_js_table::align_with_reference(
            events.len(),
            crate::classic_js_table::REF_EVENTS_114,
            &ev_anchors,
        );
        let (ev_primary, ev_secondary) = if ev_aligned_121.len() >= ev_aligned_114.len() {
            (ev_aligned_121, ev_aligned_114)
        } else {
            (ev_aligned_114, ev_aligned_121)
        };
        for (idx, name) in ev_primary.into_iter().chain(ev_secondary) {
            add(Direction::ToClient, events[idx].0, name);
        }

        let norm_shapes: Vec<Option<String>> = (0..composers.len())
            .map(|i| crate::classic_js_table::normalize_composer_shape(get_cmp_body(i)))
            .collect();
        let mut shape_counts: HashMap<&str, usize> = HashMap::with_capacity(composers.len());
        for sh in norm_shapes.iter().flatten() {
            *shape_counts.entry(sh.as_str()).or_insert(0) += 1;
        }
        let target_shapes: HashMap<&str, &'static str> =
            crate::classic_js_table::UNIQUE_COMPOSER_SHAPES
                .iter()
                .copied()
                .collect();
        let mut cmp_anchors: Vec<(usize, &'static str)> = Vec::new();
        for (idx, opt_sh) in norm_shapes.iter().enumerate() {
            if let Some(sh) = opt_sh {
                if shape_counts.get(sh.as_str()) == Some(&1) {
                    if let Some(&sulek_name) = target_shapes.get(sh.as_str()) {
                        cmp_anchors.push((idx, sulek_name));
                        add(Direction::ToServer, composers[idx].0, sulek_name);
                    }
                }
            }
        }
        let cmp_aligned_121 = crate::classic_js_table::align_with_reference(
            composers.len(),
            crate::classic_js_table::REF_COMPOSERS_121,
            &cmp_anchors,
        );
        let cmp_aligned_114 = crate::classic_js_table::align_with_reference(
            composers.len(),
            crate::classic_js_table::REF_COMPOSERS_114,
            &cmp_anchors,
        );
        let (cmp_primary, cmp_secondary) = if cmp_aligned_121.len() >= cmp_aligned_114.len() {
            (cmp_aligned_121, cmp_aligned_114)
        } else {
            (cmp_aligned_114, cmp_aligned_121)
        };
        for (idx, name) in cmp_primary.into_iter().chain(cmp_secondary) {
            add(Direction::ToServer, composers[idx].0, name);
        }
    }

    // ---- 1. Standalone incoming events by unmistakable parser/event getters ----
    let mut user_object_idx = None;
    let mut avatar_effect_added_idx = None;
    let mut room_settings_idx = None;
    let mut room_ready_idx = None;
    let mut floor_height_idx = None;
    let mut room_property_idx = None;
    let mut room_entry_tile_idx = None;
    let mut habbo_user_badges_idx = None;
    let mut ignored_users_idx = None;
    let mut catalog_index_idx = None;
    let mut messenger_init_idx = None;
    let mut achievement_idx = None;
    for (idx, &(id, _)) in events.iter().enumerate() {
        let (eb, _, pb) = get_ev_bodies(idx);
        if eb.contains("get encryptedPrime()") && eb.contains("get encryptedGenerator()") {
            add(Direction::ToClient, id, "InitDiffieHandshake");
        } else if eb.contains("get encryptedPublicKey()")
            && eb.contains("get serverClientEncryption()")
        {
            add(Direction::ToClient, id, "CompleteDiffieHandshake");
        } else if eb.contains("get clubLevel()")
            && eb.contains("get securityLevel()")
            && eb.contains("get isAmbassador()")
        {
            add(Direction::ToClient, id, "UserRights");
        } else if eb.contains("get suggestedLoginActions()") {
            add(Direction::ToClient, id, "AuthenticationOK");
        } else if pb.contains("get respectTotal()") && pb.contains("get petRespectLeft()") {
            user_object_idx = Some(idx);
            add(Direction::ToClient, id, "UserObject");
        } else if pb.contains("isOpen=!1;") && pb.matches("e.readBoolean()").count() >= 3 {
            add(Direction::ToClient, id, "AvailabilityStatus");
            if let Some(&(next_id, _)) = events.get(idx + 1) {
                if get_ev_bodies(idx + 1).2.contains("=e.") {
                    add(Direction::ToClient, next_id, "InfoHotelClosing");
                }
            }
            if let Some(&(next_id, _)) = events.get(idx + 2) {
                if get_ev_bodies(idx + 2).2.contains("e.readBoolean()") {
                    add(Direction::ToClient, next_id, "InfoHotelClosed");
                }
            }
            if let Some(&(next_id, _)) = events.get(idx + 3) {
                if get_ev_bodies(idx + 3).2.contains("this.isOpen=e.") {
                    add(Direction::ToClient, next_id, "AvailabilityTime");
                }
            }
            if let Some(&(next_id, _)) = events.get(idx + 4) {
                if get_ev_bodies(idx + 4).2.contains("=e.") {
                    add(Direction::ToClient, next_id, "MaintenanceStatus");
                }
            }
        } else if pb.contains("_requestId=-1;get requestId()") {
            add(Direction::ToClient, id, "LatencyPingResponse");
        } else if id == 4000 {
            add(Direction::ToClient, id, "DisconnectReason");
        } else if pb.contains("_type=0;_subType=0;_duration=0;_permanent=!1;")
            && avatar_effect_added_idx.is_none()
        {
            avatar_effect_added_idx = Some(idx);
            add(Direction::ToClient, id, "AvatarEffectAdded");
        } else if pb.contains(".roomId=e.")
            && pb.contains(".name=e.")
            && room_settings_idx.is_none()
        {
            room_settings_idx = Some(idx);
            add(Direction::ToClient, id, "RoomSettingsData");
        } else if pb.matches("e.readBoolean()").count() >= 5 && pb.contains("this._data=new ") {
            add(Direction::ToClient, id, "GetGuestRoomResult");
        } else if pb.contains("get roomType()")
            && pb.contains("get roomId()")
            && room_ready_idx.is_none()
        {
            let (_, _, next_pb) = get_ev_bodies(idx + 1);
            if next_pb.contains("for(let ") {
                room_ready_idx = Some(idx);
                add(Direction::ToClient, id, "RoomReady");
            }
        } else if pb.contains("get fixedWallsHeight()") && floor_height_idx.is_none() {
            floor_height_idx = Some(idx);
            add(Direction::ToClient, id, "FloorHeightMap");
        } else if pb.contains("figure=\"\";gender=\"\";") {
            add(Direction::ToClient, id, "FigureUpdate");
        } else if pb.contains("giverUserId=-1;handItemType=0;") {
            add(Direction::ToClient, id, "HandItemReceived");
        } else if pb.contains("get secondsRemaining()") {
            add(Direction::ToClient, id, "RemainingMutePeriod");
        } else if pb.contains("case\"floor\":")
            && pb.contains("case\"wallpaper\":")
            && pb.contains("case\"landscape\":")
        {
            room_property_idx = Some(idx);
            add(Direction::ToClient, id, "RoomProperty");
        } else if pb.contains("get figure()")
            && pb.contains("get sex()")
            && pb.contains("get customInfo()")
            && pb.contains("get achievementScore()")
        {
            add(Direction::ToClient, id, "UserChange");
        } else if pb.contains("get x()") && pb.contains("get y()") && pb.contains("get dir()") {
            room_entry_tile_idx = Some(idx);
            add(Direction::ToClient, id, "RoomEntryTile");
        } else if pb.contains("get roomId()") && pb.contains("get roomName()") {
            add(Direction::ToClient, id, "FlatCreated");
        } else if pb.contains("get roomId()") && pb.contains("get controllers()") {
            add(Direction::ToClient, id, "FlatControllers");
        } else if pb.contains("userId=-1;selectedBadges=[]") && habbo_user_badges_idx.is_none() {
            habbo_user_badges_idx = Some(idx);
            add(Direction::ToClient, id, "HabboUserBadges");
        } else if pb.contains("get ignoredUsers()") && ignored_users_idx.is_none() {
            ignored_users_idx = Some(idx);
            add(Direction::ToClient, id, "IgnoredUsers");
        } else if pb.contains("userId=0;respectTotal=0;") {
            add(Direction::ToClient, id, "RespectNotification");
        } else if pb.contains("respect=0;") && pb.contains("petData=null;") {
            add(Direction::ToClient, id, "PetRespectNotification");
        } else if pb.contains("get messages()") && pb.contains("for(let ") {
            add(Direction::ToClient, id, "MOTDNotification");
        } else if pb.contains("get type()") && pb.contains("get parameters()") {
            add(Direction::ToClient, id, "NotificationDialog");
        } else if eb.contains("get messageText()") && !pb.contains("get senderName()") {
            add(Direction::ToClient, id, "HabboBroadcast");
        } else if (pb.contains("get balance()") && pb.contains("Number.parseInt("))
            || (pb.contains("=Number.parseInt(e.")
                && !pb.contains("for(let ")
                && !pb.contains("get id()"))
        {
            add(Direction::ToClient, id, "CreditBalance");
        } else if pb.contains("this.productName=") && !pb.contains("this.productDescription=") {
            add(Direction::ToClient, id, "ScrSendUserInfo");
        } else if (eb.contains("get amount()")
            && eb.contains("get change()")
            && eb.contains("get type()"))
            || (pb.contains("get amount()")
                && pb.contains("get change()")
                && pb.contains("get type()"))
        {
            add(Direction::ToClient, id, "HabboActivityPointNotification");
        } else if (eb.contains("get points()") && eb.contains("constructor(e){super(e,"))
            || (pb.contains("get points()") && pb.contains("this._points.set("))
        {
            add(Direction::ToClient, id, "ActivityPoints");
        } else if pb.contains("this.root=new ") && pb.contains("readBoolean()") {
            catalog_index_idx = Some(idx);
            add(Direction::ToClient, id, "CatalogIndex");
        } else if pb.contains("this.newFurniDataHash=") {
            add(Direction::ToClient, id, "CatalogPublished");
        } else if pb.contains("this.productDescription=") && pb.contains("this.productName=") {
            add(Direction::ToClient, id, "VoucherRedeemOk");
        } else if pb.contains("this.furniLimit=") {
            add(Direction::ToClient, id, "BuildersClubSubscriptionStatus");
            if let Some(&(next_id, _)) = events.get(idx + 1) {
                if get_ev_bodies(idx + 1).2.contains("this.furniCount=") {
                    add(Direction::ToClient, next_id, "BuildersClubFurniCount");
                }
            }
            if let Some(&(warn_id, _)) = events.get(idx + 2) {
                let (_, _, wpb) = get_ev_bodies(idx + 2);
                if wpb.contains("get x()") && wpb.contains("get direction()") {
                    add(Direction::ToClient, warn_id, "BuildersClubPlacementWarning");
                }
            }
        } else if pb.contains("case 0:")
            && pb.contains("case 1:")
            && pb.contains("case 2:")
            && pb.contains("case 3:")
            && pb.contains("this.flush()")
        {
            add(Direction::ToClient, id, "WiredMovements");
        } else if pb.contains("get categories()") && messenger_init_idx.is_none() {
            messenger_init_idx = Some(idx);
            add(Direction::ToClient, id, "MessengerInit");
        } else if pb.contains("get req()") && pb.contains("=new ") {
            add(Direction::ToClient, id, "NewFriendRequest");
        } else if pb.contains("get messageText()") && pb.contains("get senderName()") {
            add(Direction::ToClient, id, "NewConsole");
        } else if pb.contains("get friends()") && pb.contains("get others()") {
            add(Direction::ToClient, id, "HabboSearchResult");
        } else if pb.contains("get relationshipStatusMap()") {
            add(Direction::ToClient, id, "UserRelationships");
        } else if pb.contains("get achievement()") && achievement_idx.is_none() {
            achievement_idx = Some(idx);
            add(Direction::ToClient, id, "Achievement");
        }
    }

    // ---- 1a. Handshake / Effects / Badges / RoomSettings / Avatar / Profile / Navigator / Pets&Bots blocks ----
    if let Some(uo) = user_object_idx {
        if uo >= 1 && get_ev_bodies(uo - 1).2.contains("parse(e){return!0}") {
            add(Direction::ToClient, events[uo - 1].0, "Ping");
        }
        if let Some(&(id, _)) = events.get(uo + 1) {
            if get_ev_bodies(uo + 1).2.contains("=\"\"") {
                add(Direction::ToClient, id, "UniqueMachineID");
            }
        }
        if let Some(&(id, _)) = events.get(uo + 2) {
            if get_ev_bodies(uo + 2).2.contains("get errorCode()") {
                add(Direction::ToClient, id, "GenericError");
            }
        }
    }

    if let Some(ae) = avatar_effect_added_idx {
        if ae >= 1 && get_ev_bodies(ae - 1).2.contains("for(let ") {
            add(Direction::ToClient, events[ae - 1].0, "AvatarEffects");
        }
        if let Some(&(id, _)) = events.get(ae + 1) {
            if get_ev_bodies(ae + 1)
                .2
                .contains("_type=0;_duration=0;_permanent=!1;")
            {
                add(Direction::ToClient, id, "AvatarEffectActivated");
            }
        }
        if let Some(&(id, _)) = events.get(ae + 2) {
            if get_ev_bodies(ae + 2).2.contains("get type()") {
                add(Direction::ToClient, id, "AvatarEffectExpired");
            }
        }
        if let Some(&(id, _)) = events.get(ae + 3) {
            if get_ev_bodies(ae + 3).2.contains("get type()") {
                add(Direction::ToClient, id, "AvatarEffectSelected");
            }
        }
        if let Some(&(id, _)) = events.get(ae + 4) {
            add(Direction::ToClient, id, "Badges");
        }
        if let Some(&(id, _)) = events.get(ae + 5) {
            if get_ev_bodies(ae + 5).2.contains("for(let ") {
                add(Direction::ToClient, id, "BadgePointLimits");
            }
        }
        if let Some(&(id, _)) = events.get(ae + 6) {
            if get_ev_bodies(ae + 6).2.contains("=\"\"") {
                add(Direction::ToClient, id, "BadgeReceived");
            }
        }
    }

    if let Some(rs) = room_settings_idx {
        if rs >= 3 && get_ev_bodies(rs - 3).2.contains("parse(e){return!0}") {
            add(Direction::ToClient, events[rs - 3].0, "OpenConnection");
        }
        if rs >= 2 && get_ev_bodies(rs - 2).2.contains("get userName()") {
            add(Direction::ToClient, events[rs - 2].0, "FlatAccessDenied");
        }
        if rs >= 1 && get_ev_bodies(rs - 1).2.contains("get userName()") {
            add(Direction::ToClient, events[rs - 1].0, "FlatAccessible");
        }
        if let Some(&(id, _)) = events.get(rs + 1) {
            if get_ev_bodies(rs + 1).2.contains("parse(e){") {
                add(Direction::ToClient, id, "RoomSettingsSaveError");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 2) {
            if get_ev_bodies(rs + 2).2.contains("get roomId()") {
                add(Direction::ToClient, id, "RoomSettingsSaved");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 3) {
            if get_ev_bodies(rs + 3).2.contains("static ") {
                add(Direction::ToClient, id, "RoomSettingsError");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 5) {
            if get_ev_bodies(rs + 5).2.contains("for(let ") {
                add(Direction::ToClient, id, "FlatControllers");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 6) {
            if get_ev_bodies(rs + 6).2.contains("for(let ") {
                add(Direction::ToClient, id, "BannedUsersFromRoom");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 7) {
            if get_ev_bodies(rs + 7).2.contains("_userId=0;") {
                add(Direction::ToClient, id, "UserUnbannedFromRoom");
            }
        }
        if let Some(&(id, _)) = events.get(rs + 8) {
            if get_ev_bodies(rs + 8).2.contains("e.readBoolean()") {
                add(Direction::ToClient, id, "MuteAllInRoom");
            }
        }
    }

    if let Some(et) = room_entry_tile_idx {
        if et >= 9 && get_ev_bodies(et - 9).2.contains("get location()") {
            add(Direction::ToClient, events[et - 9].0, "PostItPlaced");
        }
        if let Some(&(id, _)) = events.get(et + 1) {
            if get_ev_bodies(et + 1).2.contains("for(let ") {
                add(Direction::ToClient, id, "RoomOccupiedTiles");
            }
        }
        let avatar_actions: &[(usize, &str, &str)] = &[
            (3, "Dance", "get userId()"),
            (4, "Expression", "get userId()"),
            (5, "CarryObject", "get userId()"),
            (6, "AvatarEffect", "get userId()"),
            (7, "Sleep", "e.readBoolean()"),
            (8, "UseObject", "get userId()"),
            (9, "DiceValue", "get value()"),
        ];
        for &(off, name, marker) in avatar_actions {
            if let Some(&(id, _)) = events.get(et + off) {
                let (_, _, pb) = get_ev_bodies(et + off);
                if pb.contains(marker) {
                    add(Direction::ToClient, id, name);
                }
            }
        }
    }

    if let Some(ub) = habbo_user_badges_idx {
        if let Some(&(id, _)) = events.get(ub + 1) {
            if get_ev_bodies(ub + 1).2.contains("=new ") {
                add(Direction::ToClient, id, "ExtendedProfile");
            }
        }
        if let Some(&(id, _)) = events.get(ub + 3) {
            if get_ev_bodies(ub + 3).2.contains("this.data=new ") {
                add(Direction::ToClient, id, "HabboGroupDetails");
            }
        }
    }

    if let Some(ig) = ignored_users_idx {
        if ig >= 1 && get_ev_bodies(ig - 1).0.contains("get result()") {
            add(Direction::ToClient, events[ig - 1].0, "IgnoreResult");
        }
    }

    // Pet & Bot inventory block + UnseenItems anchored by BotInventory (`this._items.dispose()`)
    for idx in 4..events.len().saturating_sub(5) {
        let (_, _, pb) = get_ev_bodies(idx);
        if pb.contains("_items=null;flush(){return this._items&&(this._items.dispose()") {
            if get_ev_bodies(idx - 4).2.contains("flush(){return this.") {
                add(Direction::ToClient, events[idx - 4].0, "PetInventory");
            }
            if get_ev_bodies(idx - 3).2.contains("=!1;") {
                add(
                    Direction::ToClient,
                    events[idx - 3].0,
                    "PetAddedToInventory",
                );
            }
            if get_ev_bodies(idx - 2).2.contains("=0;flush()") {
                add(
                    Direction::ToClient,
                    events[idx - 2].0,
                    "PetRemovedFromInventory",
                );
            }
            if get_ev_bodies(idx - 1).2.contains("e.readBoolean()") {
                add(Direction::ToClient, events[idx - 1].0, "PetReceived");
            }
            add(Direction::ToClient, events[idx].0, "BotInventory");
            if get_ev_bodies(idx + 1).2.contains("=!1;") {
                add(
                    Direction::ToClient,
                    events[idx + 1].0,
                    "BotAddedToInventory",
                );
            }
            if get_ev_bodies(idx + 2).2.contains("=0;flush()") {
                add(
                    Direction::ToClient,
                    events[idx + 2].0,
                    "BotRemovedFromInventory",
                );
            }
            if get_ev_bodies(idx + 3).2.contains("e.readBoolean()") {
                add(Direction::ToClient, events[idx + 3].0, "BotReceived");
            }
            if get_ev_bodies(idx + 5).2.contains("=[];") {
                add(Direction::ToClient, events[idx + 5].0, "UnseenItems");
            }
            break;
        }
    }

    // NewNavigator incoming block (NavigatorMetaData .. NavigatorCollapsedCategories)
    for idx in 0..events.len().saturating_sub(5) {
        let (_, _, pb0) = get_ev_bodies(idx);
        let (_, _, pb1) = get_ev_bodies(idx + 1);
        let (_, _, pb2) = get_ev_bodies(idx + 2);
        let (_, _, pb3) = get_ev_bodies(idx + 3);
        let (_, _, pb4) = get_ev_bodies(idx + 4);
        let (_, _, pb5) = get_ev_bodies(idx + 5);
        if pb0.contains("for(let ")
            && pb0.contains(".push(new ")
            && pb1.contains("=new ")
            && !pb1.contains("for(let ")
            && pb2.contains("for(let ")
            && pb2.contains(".push(new ")
            && pb3.contains("=!1;")
            && pb3.matches("=0;").count() >= 4
            && pb4.contains("for(let ")
            && pb5.contains("for(let ")
        {
            add(Direction::ToClient, events[idx].0, "NavigatorMetaData");
            add(
                Direction::ToClient,
                events[idx + 1].0,
                "NavigatorSearchResultBlocks",
            );
            add(
                Direction::ToClient,
                events[idx + 2].0,
                "NavigatorLiftedRooms",
            );
            add(
                Direction::ToClient,
                events[idx + 3].0,
                "NewNavigatorPreferences",
            );
            add(
                Direction::ToClient,
                events[idx + 4].0,
                "NavigatorSavedSearches",
            );
            add(
                Direction::ToClient,
                events[idx + 5].0,
                "NavigatorCollapsedCategories",
            );
            break;
        }
    }

    // ---- 1b. Catalog & Builders Club incoming block anchored at CatalogIndex ----
    if let Some(ci) = catalog_index_idx {
        let catalog_offsets: &[(usize, &str, &str)] = &[
            (1, "CatalogPage", "parse(e){"),
            (2, "PurchaseError", "this.errorCode="),
            (3, "PurchaseOK", "this.offer=new "),
            (4, "NotEnoughBalance", "readBoolean()"),
            (5, "GiftReceiverNotFound", "parse(e){return!0}"),
            (6, "PurchaseNotAllowed", "this.errorCode="),
            (9, "VoucherRedeemError", "this.errorCode="),
            (10, "GiftWrappingConfiguration", "parse(e){"),
            (14, "HabboClubOffers", "this.offers=[]"),
            (17, "ProductOffer", "offer(){return"),
            (23, "CatalogPageWithEarliestExpiry", "=new "),
        ];
        for &(off, name, marker) in catalog_offsets {
            if let Some(&(id, _)) = events.get(ci + off) {
                let (_, _, pb) = get_ev_bodies(ci + off);
                if pb.contains(marker) {
                    add(Direction::ToClient, id, name);
                }
            }
        }
    }

    // ---- 1c. Messenger incoming block anchored at MessengerInit ----
    if let Some(mi) = messenger_init_idx {
        if let Some(&(id, _)) = events.get(mi + 1) {
            add(Direction::ToClient, id, "FriendListFragment");
        }
        if let Some(&(id, _)) = events.get(mi + 4) {
            add(Direction::ToClient, id, "FriendListUpdate");
        }
        if let Some(&(id, _)) = events.get(mi + 7) {
            add(Direction::ToClient, id, "FriendRequests");
        }
        if let Some(&(id, _)) = events.get(mi + 13) {
            let (_, _, pb) = get_ev_bodies(mi + 13);
            if pb.contains("get messageText()") {
                add(Direction::ToClient, id, "RoomInvite");
            }
        }
    }

    // ---- 1d. Trading incoming block immediately after Achievement ----
    if let Some(ac) = achievement_idx {
        let trading_names = [
            "TradingYouAreNotAllowed",
            "TradingOtherNotAllowed",
            "TradingOpen",
            "TradingAlreadyOpen",
            "TradingNotOpen",
            "TradingNoSuchItem",
            "TradingItemList",
            "TradingAccept",
            "TradingClose",
            "TradingConfirmation",
            "TradingCompleted",
        ];
        if events
            .get(ac + 1)
            .is_some_and(|_| get_ev_bodies(ac + 1).0.contains("constructor(e,r="))
        {
            for (i, &name) in trading_names.iter().enumerate() {
                if let Some(&(id, _)) = events.get(ac + 1 + i) {
                    if get_ev_bodies(ac + 1 + i).0.contains("constructor(e,r=") {
                        add(Direction::ToClient, id, name);
                    }
                }
            }
        }
    }

    // CloseConnection (empty parser registered in RoomSession near "RS_CONNECTED")
    if let Some(rs_pos) = script.find("RS_CONNECTED") {
        let rs_start = rs_pos.saturating_sub(3000);
        let rs_end = (rs_pos + 3000).min(script.len());
        let region = &script[rs_start..rs_end];
        let mut p = 0usize;
        while let Some(rel) = region[p..].find("addMessageEvent(new ") {
            let cstart = p + rel + "addMessageEvent(new ".len();
            if let Some((cls, next)) = read_ident_at(region.as_bytes(), cstart) {
                if let Some(&(idx, id)) = ev_by_cls.get(cls) {
                    let (_, _, pb) = get_ev_bodies(idx);
                    if pb.contains("parse(e){return!0}") {
                        add(Direction::ToClient, id, "CloseConnection");
                        break;
                    }
                }
                p = next;
            } else {
                p = cstart;
            }
        }
    }

    // ---- 2. Contiguous Room / Chat / Furni block anchored at RoomReady ----
    if let Some(rr) = room_ready_idx {
        // Room entry / rights / rating / error events immediately preceding Chat..RoomReady
        if rr >= 15 {
            if get_ev_bodies(rr - 15).2.contains("e.readBoolean()") {
                add(Direction::ToClient, events[rr - 15].0, "RoomRating");
            }
            if get_ev_bodies(rr - 14).2.contains("_data=null;") {
                add(
                    Direction::ToClient,
                    events[rr - 14].0,
                    "FlatControllerAdded",
                );
            }
            if get_ev_bodies(rr - 13).2.contains("_userId=0;") {
                add(
                    Direction::ToClient,
                    events[rr - 13].0,
                    "FlatControllerRemoved",
                );
            }
            if get_ev_bodies(rr - 12).2.contains("static ") {
                add(Direction::ToClient, events[rr - 12].0, "CantConnect");
            }
            if get_ev_bodies(rr - 7).2.contains("get roomId()") {
                add(Direction::ToClient, events[rr - 7].0, "RoomForward");
            }
        }
        // Chat, Whisper, Shout share identical parser with text/gesture/links right before UserTyping/FloodControl/Doorbell
        if rr >= 6 {
            let (_, p_chat, pb_chat) = get_ev_bodies(rr - 6);
            let (_, p_whisp, _) = get_ev_bodies(rr - 5);
            let (_, p_shout, _) = get_ev_bodies(rr - 4);
            if p_chat.is_some()
                && p_chat == p_whisp
                && p_chat == p_shout
                && pb_chat.contains("get text()")
                && pb_chat.contains("get gesture()")
            {
                add(Direction::ToClient, events[rr - 6].0, "Chat");
                add(Direction::ToClient, events[rr - 5].0, "Whisper");
                add(Direction::ToClient, events[rr - 4].0, "Shout");
            }
            let (_, _, pb_typing) = get_ev_bodies(rr - 3);
            if pb_typing.contains("get userId()") && pb_typing.contains("===1") {
                add(Direction::ToClient, events[rr - 3].0, "UserTyping");
            }
            let (_, _, pb_flood) = get_ev_bodies(rr - 2);
            if pb_flood.contains("get seconds()") {
                add(Direction::ToClient, events[rr - 2].0, "FloodControl");
            }
            let (_, _, pb_door) = get_ev_bodies(rr - 1);
            if pb_door.contains("get userName()") {
                add(Direction::ToClient, events[rr - 1].0, "Doorbell");
            }
        }

        // RoomEngine furni & users block immediately after RoomReady
        let checks: &[(usize, &str, &str)] = &[
            (1, "Users", "for(let "),
            (2, "UserRemove", "Number.parseInt("),
            (3, "HeightMap", ""),
            (4, "Objects", "for(let "),
            (5, "UserUpdate", "Number("),
            (6, "Items", "for(let "),
            (7, "ItemDataUpdate", "get itemData()"),
            (8, "ItemAdd", "get data()"),
            (9, "ItemRemove", "readBoolean()"),
            (10, "ItemRemoveMultiple", "readBoolean()"),
            (11, "ItemUpdate", "get data()"),
            (12, "ItemStateUpdate", "get state()"),
            (13, "ObjectDataUpdate", "get state()"),
            (14, "ObjectAdd", "get data()"),
            (15, "ObjectRemove", "get delay()"),
            (16, "ObjectUpdate", "get data()"),
            (17, "ObjectRemoveMultiple", "get ids()"),
            (18, "RoomDimmerPresets", "get category()"),
            (19, "HeightMapUpdate", "readByte()"),
        ];
        for &(offset, name, marker) in checks {
            if let Some(&(id, _)) = events.get(rr + offset) {
                let (_, _, pb) = get_ev_bodies(rr + offset);
                if marker.is_empty() || pb.contains(marker) {
                    add(Direction::ToClient, id, name);
                }
            }
        }
    }

    // ---- 3. Block anchored at FloorHeightMap & RoomProperty ----
    if let Some(fh) = floor_height_idx {
        if let Some(&(id, _)) = events.get(fh + 1) {
            let (_, _, pb) = get_ev_bodies(fh + 1);
            if pb.contains("get owner()") && pb.contains("readBoolean()") {
                add(Direction::ToClient, id, "RoomEntryInfo");
            }
        }
        if let Some(&(id, _)) = events.get(fh + 2) {
            let (_, _, pb) = get_ev_bodies(fh + 2);
            if pb.contains("Math.pow(2,") {
                add(Direction::ToClient, id, "RoomVisualizationSettings");
            }
        }
        if let Some(&(id, _)) = events.get(fh + 3) {
            let (_, _, pb) = get_ev_bodies(fh + 3);
            if pb.contains("for(let ") && pb.contains("Number.isNaN(Number.parseFloat(") {
                add(Direction::ToClient, id, "ObjectsDataUpdate");
            }
        }
        if let Some(&(id, _)) = events.get(fh + 7) {
            let (_, _, pb) = get_ev_bodies(fh + 7);
            if pb.contains("this._items.push(new ") {
                add(Direction::ToClient, id, "ItemsStateUpdate");
            }
        }
        if let Some(&(id, _)) = events.get(fh + 9) {
            let (_, _, pb) = get_ev_bodies(fh + 9);
            if pb.contains("=new ") && !pb.contains("for(let ") {
                add(Direction::ToClient, id, "SlideObjectBundle");
            }
        }
        if let Some(&(id, _)) = events.get(fh + 11) {
            let (_, _, pb) = get_ev_bodies(fh + 11);
            if pb.contains(".remove(") && pb.contains(".add(") {
                add(Direction::ToClient, id, "FurnitureAliases");
            }
        }
    }

    if let Some(rp) = room_property_idx {
        if let Some(&(id, _)) = events.get(rp + 1) {
            add(Direction::ToClient, id, "YouAreController");
        }
        if let Some(&(id, _)) = events.get(rp + 2) {
            add(Direction::ToClient, id, "YouAreNotController");
        }
        if let Some(&(id, _)) = events.get(rp + 3) {
            add(Direction::ToClient, id, "YouAreOwner");
        }
    }

    // ---- 4. Inventory events block (FurniListAddOrUpdate, FurniListRemove, FurniListRemoveMultiple, FurniListInvalidate, FurniList) ----
    for idx in 4..events.len() {
        let (_, _, pb_list) = get_ev_bodies(idx);
        let (_, _, pb_inv) = get_ev_bodies(idx - 1);
        let (_, _, pb_rm_multi) = get_ev_bodies(idx - 2);
        let (_, _, pb_rm) = get_ev_bodies(idx - 3);
        let (_, _, pb_add) = get_ev_bodies(idx - 4);
        if pb_inv.contains("parse(e){return!0}")
            && pb_list.contains("for(let ")
            && pb_list.contains(".add(")
            && pb_rm_multi.contains("for(let ")
            && !pb_rm.contains("for(let ")
            && pb_add.contains("for(let ")
            && pb_add.contains(".push(new ")
        {
            add(
                Direction::ToClient,
                events[idx - 4].0,
                "FurniListAddOrUpdate",
            );
            add(Direction::ToClient, events[idx - 3].0, "FurniListRemove");
            add(
                Direction::ToClient,
                events[idx - 2].0,
                "FurniListRemoveMultiple",
            );
            add(
                Direction::ToClient,
                events[idx - 1].0,
                "FurniListInvalidate",
            );
            add(Direction::ToClient, events[idx].0, "FurniList");
            break;
        }
    }

    // ---- 5. Wired events & composers via 6-way instanceof chain ----
    if let Some((wired_subs, wired_cmps)) = extract_wired_chain(script) {
        let ev_names = [
            "WiredFurniTrigger",
            "WiredFurniAction",
            "WiredFurniCondition",
            "WiredFurniAddon",
            "WiredFurniSelector",
        ];
        let mut cond_ev_idx = None;
        let mut sel_ev_idx = None;
        for (slot, sub_cls) in wired_subs.iter().enumerate() {
            let needle = format!("=new {sub_cls}(e)");
            for (idx, &(id, _)) in events.iter().enumerate() {
                let (_, _, pb) = get_ev_bodies(idx);
                if pb.contains(&needle) {
                    add(Direction::ToClient, id, ev_names[slot]);
                    if slot == 2 {
                        cond_ev_idx = Some(idx);
                    } else if slot == 4 {
                        sel_ev_idx = Some(idx);
                    }
                    break;
                }
            }
        }
        if let Some(sel) = sel_ev_idx {
            if let Some(&(id, _)) = events.get(sel + 1) {
                let (_, _, pb) = get_ev_bodies(sel + 1);
                if pb.contains("=new ") && pb.contains("(e)") {
                    add(Direction::ToClient, id, "WiredFurniVariable");
                }
            }
            // Modern Wired events anchored right after WiredFurniSelector / WiredFurniVariable
            if let Some(&(id, _)) = events.get(sel + 3) {
                if get_ev_bodies(sel + 3).2.contains("=new ") {
                    add(Direction::ToClient, id, "WiredRoomStats");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 4) {
                if get_ev_bodies(sel + 4).2.contains("get errors()") {
                    add(Direction::ToClient, id, "WiredErrorLogs");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 5) {
                if get_ev_bodies(sel + 5).2.contains("=new ") {
                    add(Direction::ToClient, id, "WiredAllVariableHolders");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 6) {
                if get_ev_bodies(sel + 6).2.contains("this._data=new ") {
                    add(Direction::ToClient, id, "WiredVariablesForObject");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 8) {
                if get_ev_bodies(sel + 8).2.contains("=\"\";flush()") {
                    add(Direction::ToClient, id, "WiredRoomSettings");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 9) {
                if get_ev_bodies(sel + 9).2.matches("e.readBoolean()").count() == 2 {
                    add(Direction::ToClient, id, "WiredPermissions");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 10) {
                if get_ev_bodies(sel + 10).2.contains("_hash=0;") {
                    add(Direction::ToClient, id, "WiredAllVariablesHash");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 11) {
                let (_, _, pb) = get_ev_bodies(sel + 11);
                if pb.contains("e.readBoolean()") && pb.contains("for(let ") {
                    add(Direction::ToClient, id, "WiredAllVariablesDiffs");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 32) {
                if get_ev_bodies(sel + 32).2.contains("get logs()") {
                    add(Direction::ToClient, id, "WiredRoomLogs");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 34) {
                if get_ev_bodies(sel + 34).2.contains("parse(e){") {
                    add(Direction::ToClient, id, "WiredOpenContract");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 35) {
                if get_ev_bodies(sel + 35).2.contains("static ") {
                    add(Direction::ToClient, id, "WiredContractUpdateResult");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 36) {
                if get_ev_bodies(sel + 36).2.contains("e.readBoolean()") {
                    add(Direction::ToClient, id, "WiredContractContents");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 44) {
                if get_ev_bodies(sel + 44).2.contains("let r=e.readBoolean()") {
                    add(Direction::ToClient, id, "FurnitureLabelsAndRegions");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 45) {
                if get_ev_bodies(sel + 45).2.contains("for(let ") {
                    add(Direction::ToClient, id, "FurnitureLabelsAndRegionsUpdate");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 46) {
                let (_, _, pb) = get_ev_bodies(sel + 46);
                if pb.contains("=\"0\",") && pb.contains("=!1,") {
                    add(Direction::ToClient, id, "WiredLinkConfiguration");
                }
            }
            if let Some(&(id, _)) = events.get(sel + 50) {
                if get_ev_bodies(sel + 50).2.contains("parse(e){") {
                    add(Direction::ToClient, id, "WiredLinkConfigurationInvalidated");
                }
            }
        }
        if let Some(cond) = cond_ev_idx {
            if let Some(&(id, _)) = events.get(cond + 1) {
                add(Direction::ToClient, id, "Open");
            }
            if let Some(&(id, _)) = events.get(cond + 2) {
                let (_, _, pb) = get_ev_bodies(cond + 2);
                if pb.contains("get reason()") {
                    add(Direction::ToClient, id, "WiredRewardResult");
                }
            }
            if let Some(&(id, _)) = events.get(cond + 3) {
                let (_, _, pb) = get_ev_bodies(cond + 3);
                if pb.contains("for(let ") {
                    add(Direction::ToClient, id, "WiredValidationError");
                }
            }
            if let Some(&(id, _)) = events.get(cond + 4) {
                let (_, _, pb) = get_ev_bodies(cond + 4);
                if pb.contains("parse(e){return!0}") {
                    add(Direction::ToClient, id, "WiredSaveSuccess");
                }
            }
        }

        let cmp_names = [
            "UpdateTrigger",
            "UpdateAction",
            "UpdateCondition",
            "UpdateAddon",
            "UpdateSelector",
            "UpdateVariable",
        ];
        let mut trig_cmp_idx = None;
        let mut update_var_idx = None;
        for (slot, cmp_cls) in wired_cmps.iter().enumerate() {
            if let Some(&(idx, id)) = cmp_by_cls.get(cmp_cls) {
                add(Direction::ToServer, id, cmp_names[slot]);
                if slot == 2 {
                    // In HabboMessages, UpdateCondition(371), UpdateAction(372), UpdateTrigger(373), Open(374), ApplySnapshot(375)
                    // Wait: verify max index of first 3 (Condition/Action/Trigger) so Open is right after!
                    trig_cmp_idx = Some(trig_cmp_idx.map_or(idx, |m: usize| m.max(idx)));
                } else if slot < 2 {
                    trig_cmp_idx = Some(trig_cmp_idx.map_or(idx, |m: usize| m.max(idx)));
                } else if slot == 5 {
                    update_var_idx = Some(idx);
                }
            }
        }
        if let Some(after_wired) = trig_cmp_idx {
            if let Some(&(id, _)) = composers.get(after_wired + 1) {
                let cb = get_cmp_body(after_wired + 1);
                if cb.contains("constructor(e){this._data.push(e)}") {
                    add(Direction::ToServer, id, "Open");
                }
            }
            if let Some(&(id, _)) = composers.get(after_wired + 2) {
                let cb = get_cmp_body(after_wired + 2);
                if cb.contains("constructor(e){this._data.push(e)}") {
                    add(Direction::ToServer, id, "ApplySnapshot");
                }
            }
        }
        if let Some(uv) = update_var_idx {
            if let Some(&(id, _)) = composers.get(uv + 2) {
                if get_cmp_body(uv + 2).contains("getMessageArray(){return[]}") {
                    add(Direction::ToServer, id, "WiredGetRoomStats");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 3) {
                if get_cmp_body(uv + 3).contains("getMessageArray(){return[]}") {
                    add(Direction::ToServer, id, "WiredGetErrorLogs");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 4) {
                if get_cmp_body(uv + 4).contains("constructor(e){this._data.push(e)}") {
                    add(Direction::ToServer, id, "WiredGetAllVariableHolders");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 5) {
                if get_cmp_body(uv + 5).contains("constructor(e,r){this._data.push(e)") {
                    add(Direction::ToServer, id, "WiredGetVariablesForObject");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 6) {
                if get_cmp_body(uv + 6).contains("static ") {
                    add(Direction::ToServer, id, "WiredSetObjectVariableValue");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 7) {
                if get_cmp_body(uv + 7).contains("constructor(e,r,t){") {
                    add(Direction::ToServer, id, "WiredSetRoomSettings");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 9) {
                if get_cmp_body(uv + 9).contains("getMessageArray(){return[]}") {
                    add(Direction::ToServer, id, "WiredClearErrorLogs");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 11) {
                if get_cmp_body(uv + 11).contains("getMessageArray(){return[]}") {
                    add(Direction::ToServer, id, "WiredGetRoomSettings");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 12) {
                if get_cmp_body(uv + 12).contains("getMessageArray(){return[]}") {
                    add(Direction::ToServer, id, "WiredGetAllVariablesHash");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 13) {
                if get_cmp_body(uv + 13).contains("for(let[r,t]of e)") {
                    add(Direction::ToServer, id, "WiredGetAllVariablesDiffs");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 47) {
                if get_cmp_body(uv + 47).contains("constructor(e){this._data.push(e)}") {
                    add(Direction::ToServer, id, "WiredOpenContract");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 48) {
                if get_cmp_body(uv + 48).contains("constructor(e){this._data=e}") {
                    add(Direction::ToServer, id, "WiredUpdateContract");
                }
            }
            if let Some(&(id, _)) = composers.get(uv + 51) {
                if get_cmp_body(uv + 51).contains("constructor(e,r,t){this._array=[e|0,r,t]}") {
                    add(Direction::ToServer, id, "WiredLinkSaveConfiguration");
                }
            }
        }
    }

    // ---- 6. Outgoing composers by exact constructor fingerprints ----
    // Handshake & Auth (CMP[0..7] verified by constructor & call-site signatures)
    if let Some(&(id, _)) = composers.iter().find(|(id, _)| *id == 4000) {
        add(Direction::ToServer, id, "ClientHello");
    }
    if composers.len() >= 8 {
        if get_cmp_body(0).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[0].0, "InitDiffieHandshake");
        }
        if get_cmp_body(1).contains("constructor(e){") {
            add(
                Direction::ToServer,
                composers[1].0,
                "CompleteDiffieHandshake",
            );
        }
        if get_cmp_body(2).contains("constructor(e,r,t){") {
            add(Direction::ToServer, composers[2].0, "ClientVariables");
        }
        if get_cmp_body(3).contains("constructor(e,r,t){") {
            add(Direction::ToServer, composers[3].0, "UniqueID");
        }
        if get_cmp_body(4).contains(",j()]") {
            add(Direction::ToServer, composers[4].0, "SSOTicket");
        }
        if get_cmp_body(5).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[5].0, "Pong");
        }
        if get_cmp_body(6).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[6].0, "InfoRetrieve");
        }
        if get_cmp_body(7).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[7].0, "Disconnect");
        }
    }

    // RequestFurniInventory & RequestFurniInventoryWhenNotInRoom near categorySwitch(
    let mut inv_not_in_room_idx = None;
    let mut cs_search = 0usize;
    while let Some(rel) = script[cs_search..].find("categorySwitch(") {
        let cs_pos = cs_search + rel;
        let start = cs_pos.saturating_sub(240);
        let seg = &script[start..cs_pos];
        let pat = ".connection.send(new ";
        if let Some(p1) = seg.find(pat) {
            let c1_start = p1 + pat.len();
            if let Some((c1, after1)) = read_ident_at(seg.as_bytes(), c1_start) {
                if let Some(p2) = seg[after1..].find(pat) {
                    let c2_start = after1 + p2 + pat.len();
                    if let Some((c2, _)) = read_ident_at(seg.as_bytes(), c2_start) {
                        if let (Some(&(_, id1)), Some(&(idx2, id2))) =
                            (cmp_by_cls.get(c1), cmp_by_cls.get(c2))
                        {
                            add(Direction::ToServer, id1, "RequestFurniInventory");
                            add(
                                Direction::ToServer,
                                id2,
                                "RequestFurniInventoryWhenNotInRoom",
                            );
                            inv_not_in_room_idx = Some(idx2);
                            break;
                        }
                    }
                }
            }
        }
        cs_search = cs_pos + "categorySwitch(".len();
    }

    // Effects & Badges outgoing composers immediately after RequestFurniInventoryWhenNotInRoom
    if let Some(inv) = inv_not_in_room_idx {
        if let Some(&(id, _)) = composers.get(inv + 1) {
            if get_cmp_body(inv + 1).contains("this._type=e") {
                add(Direction::ToServer, id, "AvatarEffectSelected");
            }
        }
        if let Some(&(id, _)) = composers.get(inv + 2) {
            if get_cmp_body(inv + 2).contains("this._type=e") {
                add(Direction::ToServer, id, "AvatarEffectActivated");
            }
        }
        if let Some(&(id, _)) = composers.get(inv + 3) {
            if get_cmp_body(inv + 3).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetBadges");
            }
        }
        if let Some(&(id, _)) = composers.get(inv + 4) {
            if get_cmp_body(inv + 4).contains("=5;") {
                add(Direction::ToServer, id, "SetActivatedBadges");
            }
        }
        if let Some(&(id, _)) = composers.get(inv + 5) {
            if get_cmp_body(inv + 5).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetBadgePointLimits");
            }
        }
    }

    // Scan composers for exact constructor fingerprints
    let mut save_room_settings_idx = None;
    let mut chat_cmp_idx = None;
    let mut move_obj_idx = None;
    let mut dance_idx = None;
    let mut floor_props_idx = None;
    let mut bg_color_idx = None;
    let mut bc_place_room_idx = None;
    let mut add_items_trade_idx = None;
    let mut ext_profile_idx = None;
    for (idx, &(id, _)) in composers.iter().enumerate() {
        let cb = get_cmp_body(idx);
        if cb.contains("this._data.push(e),this._data.push(r?1:0),this._data.push(t?1:0)") {
            add(Direction::ToServer, id, "GetGuestRoom");
        } else if cb.contains(
            "this._array.push(e.roomId),this._array.push(e.name),this._array.push(e.description)",
        ) {
            save_room_settings_idx = Some(idx);
            add(Direction::ToServer, id, "SaveRoomSettings");
            if idx > 0 && get_cmp_body(idx - 1).contains("constructor(e){") {
                add(Direction::ToServer, composers[idx - 1].0, "GetRoomSettings");
            }
        } else if cb.contains("constructor(e,r=0,t=-1){this._text=e") {
            chat_cmp_idx = Some(idx);
            add(Direction::ToServer, id, "Chat");
        } else if cb.contains("this._x=r,this._y=t,this._direction=i") && move_obj_idx.is_none() {
            move_obj_idx = Some(idx);
            add(Direction::ToServer, id, "MoveObject");
        } else if cb.contains("constructor(e){this._style=e}") {
            dance_idx = Some(idx);
            add(Direction::ToServer, id, "Dance");
        } else if cb.contains("constructor(e,r=-1,t=-1,i=-1,s=-1,o=-1,d=-1)") {
            floor_props_idx = Some(idx);
            add(Direction::ToServer, id, "UpdateFloorProperties");
        } else if cb.contains("this._hue=r,") {
            bg_color_idx = Some(idx);
            add(Direction::ToServer, id, "SetRoomBackgroundColorData");
        } else if cb.contains("this._type=r||\"\",this._action=t||\"\"") {
            add(Direction::ToServer, id, "EventLog");
        } else if cb.contains("constructor(e,r,t,i,s,o,d=!1){this._data=[e,r,t,i|0,s|0,o|0,d]}") {
            bc_place_room_idx = Some(idx);
            add(Direction::ToServer, id, "BuildersClubPlaceRoomItem");
        } else if cb.contains("this._data.push(r),this._data.push(e)}") {
            add(Direction::ToServer, id, "UpdateFigureData");
        } else if cb.contains("constructor(e,r=!0){this._data.push(e),this._data.push(r)}") {
            ext_profile_idx = Some(idx);
            add(Direction::ToServer, id, "GetExtendedProfile");
        } else if cb.contains("this._data.push(e.length);for(let r of e)this._data.push(r)")
            && add_items_trade_idx.is_none()
            && idx >= 4
            && get_cmp_body(idx - 4).contains("getMessageArray(){return[]}")
        {
            add_items_trade_idx = Some(idx);
            add(Direction::ToServer, id, "AddItemsToTrade");
        }
    }

    // Room management composers anchored at SaveRoomSettings
    if let Some(rs) = save_room_settings_idx {
        if let Some(&(id, _)) = composers.get(rs + 4) {
            if get_cmp_body(rs + 4).contains("constructor(e){this._array.push(e)}") {
                add(Direction::ToServer, id, "DeleteRoom");
            }
        }
        if let Some(&(id, _)) = composers.get(rs + 5) {
            if get_cmp_body(rs + 5).contains("constructor(e){this._array.push(e)}") {
                add(Direction::ToServer, id, "GetBannedUsersFromRoom");
            }
        }
        if let Some(&(id, _)) = composers.get(rs + 6) {
            if get_cmp_body(rs + 6).contains("constructor(e){this._array.push(e)}") {
                add(Direction::ToServer, id, "GetFlatControllers");
            }
        }
        if let Some(&(id, _)) = composers.get(rs + 18) {
            if get_cmp_body(rs + 18).contains("constructor(e,r,t,i,s,o){") {
                add(Direction::ToServer, id, "CreateFlat");
            }
        }
    }

    // Mannequin & AreaHide composers around SetRoomBackgroundColorData
    if let Some(bg) = bg_color_idx {
        if bg >= 2 && get_cmp_body(bg - 2).contains("constructor(e){") {
            add(
                Direction::ToServer,
                composers[bg - 2].0,
                "SetMannequinFigure",
            );
        }
        if bg >= 1 && get_cmp_body(bg - 1).contains("this._name=r") {
            add(Direction::ToServer, composers[bg - 1].0, "SetMannequinName");
        }
        if let Some(&(id, _)) = composers.get(bg + 2) {
            if get_cmp_body(bg + 2).contains("this._width=i") {
                add(Direction::ToServer, id, "SetAreaHideData");
            }
        }
    }

    // Room moderation, rights, badges & group details anchored before GetExtendedProfile
    if let Some(ep) = ext_profile_idx {
        if ep >= 17 && get_cmp_body(ep - 17).contains("this._userId=e") {
            add(Direction::ToServer, composers[ep - 17].0, "KickUser");
        }
        if ep >= 15 && get_cmp_body(ep - 15).contains("this._userId=e") {
            add(Direction::ToServer, composers[ep - 15].0, "AssignRights");
        }
        if ep >= 14 && get_cmp_body(ep - 14).contains("for(let r of e)this._data.push(r)") {
            add(Direction::ToServer, composers[ep - 14].0, "RemoveRights");
        }
        if ep >= 12 && get_cmp_body(ep - 12).contains("=[e,r]") {
            add(Direction::ToServer, composers[ep - 12].0, "LetUserIn");
        }
        if ep >= 11 && get_cmp_body(ep - 11).contains("constructor(e){this._data.push(e)}") {
            add(Direction::ToServer, composers[ep - 11].0, "RemoveAllRights");
        }
        if ep >= 10 && get_cmp_body(ep - 10).contains("constructor(e,r,t=0){this._userId=e") {
            add(
                Direction::ToServer,
                composers[ep - 10].0,
                "BanUserWithDuration",
            );
        }
        if ep >= 9 && get_cmp_body(ep - 9).contains("constructor(e,r,t=0){this._userId=e") {
            add(Direction::ToServer, composers[ep - 9].0, "MuteUser");
        }
        if ep >= 8 && get_cmp_body(ep - 8).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[ep - 8].0, "MuteAllInRoom");
        }
        if ep >= 7 && get_cmp_body(ep - 7).contains("constructor(e,r=0){this._userId=e") {
            add(
                Direction::ToServer,
                composers[ep - 7].0,
                "UnbanUserFromRoom",
            );
        }
        if ep >= 6 && get_cmp_body(ep - 6).contains("constructor(e){") {
            add(
                Direction::ToServer,
                composers[ep - 6].0,
                "GetSelectedBadges",
            );
        }
        if ep >= 5 && get_cmp_body(ep - 5).contains("getMessageArray()") {
            add(Direction::ToServer, composers[ep - 5].0, "GetIgnoredUsers");
        }
        if ep >= 4 && get_cmp_body(ep - 4).contains("constructor(e,r){") {
            add(
                Direction::ToServer,
                composers[ep - 4].0,
                "GetHabboGroupDetails",
            );
        }
    }

    // Builders Club composers block
    if let Some(bc) = bc_place_room_idx {
        if let Some(&(id, _)) = composers.get(bc + 1) {
            if get_cmp_body(bc + 1).contains("constructor(e,r,t,i,s=!1){this._data=[e,r,t,i,s]}") {
                add(Direction::ToServer, id, "BuildersClubPlaceWallItem");
            }
        }
        if let Some(&(id, _)) = composers.get(bc + 2) {
            if get_cmp_body(bc + 2).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "BuildersClubQueryFurniCount");
            }
        }
    }

    // Catalog composers anchored by `getProductData(e)` right after `this.send(new <GetCatalogPage>(e,r,t))`
    let mut gp_search = 0usize;
    while let Some(rel) = script[gp_search..].find("}getProductData(e){") {
        let gp_pos = gp_search + rel;
        let start = gp_pos.saturating_sub(140);
        let seg = &script[start..gp_pos];
        if let Some(p) = seg.rfind("this.send(new ") {
            let cstart = p + "this.send(new ".len();
            if let Some((cls, _)) = read_ident_at(seg.as_bytes(), cstart) {
                if let Some(&(cp_idx, cp_id)) = cmp_by_cls.get(cls) {
                    add(Direction::ToServer, cp_id, "GetCatalogPage");
                    if cp_idx >= 1 && get_cmp_body(cp_idx - 1).contains("this._data=[e]") {
                        add(
                            Direction::ToServer,
                            composers[cp_idx - 1].0,
                            "GetCatalogIndex",
                        );
                    }
                    if cp_idx >= 6 && get_cmp_body(cp_idx - 6).contains("constructor(e,r,t,i){") {
                        add(
                            Direction::ToServer,
                            composers[cp_idx - 6].0,
                            "PurchaseFromCatalog",
                        );
                    }
                    if cp_idx >= 5
                        && get_cmp_body(cp_idx - 5).contains("constructor(e,r,t,i,s,o,d,c,f){")
                    {
                        add(
                            Direction::ToServer,
                            composers[cp_idx - 5].0,
                            "PurchaseFromCatalogAsGift",
                        );
                    }
                    if cp_idx >= 4
                        && get_cmp_body(cp_idx - 4).contains("getMessageArray(){return[]}")
                    {
                        add(
                            Direction::ToServer,
                            composers[cp_idx - 4].0,
                            "GetGiftWrappingConfiguration",
                        );
                    }
                    if cp_idx >= 3
                        && get_cmp_body(cp_idx - 3).contains("getMessageArray(){return[]}")
                    {
                        add(Direction::ToServer, composers[cp_idx - 3].0, "GetClubGift");
                    }
                    if cp_idx >= 2 && get_cmp_body(cp_idx - 2).contains("constructor(e){") {
                        add(
                            Direction::ToServer,
                            composers[cp_idx - 2].0,
                            "SelectClubGift",
                        );
                    }
                    if let Some(&(id, _)) = composers.get(cp_idx + 1) {
                        if get_cmp_body(cp_idx + 1).contains("constructor(e){") {
                            add(Direction::ToServer, id, "RedeemVoucher");
                        }
                    }
                    if let Some(&(id, _)) = composers.get(cp_idx + 3) {
                        if get_cmp_body(cp_idx + 3).contains("this._data=[e]") {
                            add(Direction::ToServer, id, "GetClubOffers");
                        }
                    }
                    if let Some(&(id, _)) = composers.get(cp_idx + 4) {
                        if get_cmp_body(cp_idx + 4).contains("this._data=[e]") {
                            add(Direction::ToServer, id, "GetProductOffer");
                        }
                    }
                    if let Some(&(id, _)) = composers.get(cp_idx + 5) {
                        if get_cmp_body(cp_idx + 5).contains("getMessageArray(){return[]}") {
                            add(Direction::ToServer, id, "GetBundleDiscountRuleset");
                        }
                    }
                    if let Some(&(id, _)) = composers.get(cp_idx + 16) {
                        if get_cmp_body(cp_idx + 16).contains("constructor(e){") {
                            add(Direction::ToServer, id, "GetCatalogPageWithEarliestExpiry");
                        }
                    }
                    break;
                }
            }
        }
        gp_search = gp_pos + "}getProductData(e){".len();
    }

    // Trading composers block around AddItemsToTrade
    if let Some(tr) = add_items_trade_idx {
        if tr >= 4 && get_cmp_body(tr - 4).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[tr - 4].0, "AcceptTrading");
        }
        if tr >= 3 && get_cmp_body(tr - 3).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[tr - 3].0, "CloseTrading");
        }
        if tr >= 2 && get_cmp_body(tr - 2).contains("constructor(e){") {
            add(Direction::ToServer, composers[tr - 2].0, "OpenTrading");
        }
        if tr >= 1 && get_cmp_body(tr - 1).contains("constructor(e){") {
            add(Direction::ToServer, composers[tr - 1].0, "AddItemToTrade");
        }
        if let Some(&(id, _)) = composers.get(tr + 1) {
            if get_cmp_body(tr + 1).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "ConfirmAcceptTrading");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 2) {
            if get_cmp_body(tr + 2).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "UnacceptTrading");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 3) {
            if get_cmp_body(tr + 3).contains("constructor(e){") {
                add(Direction::ToServer, id, "RemoveItemFromTrade");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 7) {
            if get_cmp_body(tr + 7).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetPetInventory");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 8) {
            if get_cmp_body(tr + 8).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetBotInventory");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 12) {
            if get_cmp_body(tr + 12).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetCreditsInfo");
            }
        }
        if let Some(&(id, _)) = composers.get(tr + 13) {
            if get_cmp_body(tr + 13).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetWardrobe");
            }
        }
    }

    // Messenger composers block (CMP[8..22] verified by constructor signatures)
    if composers.len() >= 23
        && get_cmp_body(8).contains("getMessageArray(){return[]}")
        && get_cmp_body(9).contains("getMessageArray(){return[]}")
        && get_cmp_body(10).contains("this._array=[e,r,t]")
    {
        add(Direction::ToServer, composers[8].0, "MessengerInit");
        add(Direction::ToServer, composers[9].0, "GetFriendRequests");
        add(Direction::ToServer, composers[10].0, "SendMsg");
        add(Direction::ToServer, composers[12].0, "AcceptFriend");
        add(Direction::ToServer, composers[13].0, "DeclineFriend");
        add(Direction::ToServer, composers[14].0, "FollowFriend");
        add(Direction::ToServer, composers[15].0, "RemoveFriend");
        add(Direction::ToServer, composers[16].0, "HabboSearch");
        add(Direction::ToServer, composers[19].0, "RequestFriend");
        add(Direction::ToServer, composers[21].0, "SendRoomInvite");
        add(Direction::ToServer, composers[22].0, "FindNewFriends");
    }

    if let Some(c) = chat_cmp_idx {
        if c >= 1 && get_cmp_body(c - 1).contains("r=\"\",t=-1") {
            add(
                Direction::ToServer,
                composers[c - 1].0,
                "OpenFlatConnection",
            );
        }
        if let Some(&(id, _)) = composers.get(c + 1) {
            if get_cmp_body(c + 1).contains("constructor(e,r=0){this._text=e") {
                add(Direction::ToServer, id, "Shout");
            }
        }
        if let Some(&(id, _)) = composers.get(c + 2) {
            if get_cmp_body(c + 2).contains("this._text=r") {
                add(Direction::ToServer, id, "Whisper");
            }
        }
        if let Some(&(id, _)) = composers.get(c + 3) {
            if get_cmp_body(c + 3).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "StartTyping");
            }
        }
        if let Some(&(id, _)) = composers.get(c + 4) {
            if get_cmp_body(c + 4).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "CancelTyping");
            }
        }
        if let Some(&(id, _)) = composers.get(c + 5) {
            if get_cmp_body(c + 5).contains("constructor(e){") {
                add(Direction::ToServer, id, "Sign");
            }
        }
        if let Some(&(id, _)) = composers.get(c + 6) {
            if get_cmp_body(c + 6).contains("constructor(e){") {
                add(Direction::ToServer, id, "ChangeMotto");
            }
        }
    }

    if let Some(m) = move_obj_idx {
        if m >= 2 && get_cmp_body(m - 2).contains("constructor(e,r=0){") {
            add(Direction::ToServer, composers[m - 2].0, "UseFurniture");
        }
        if m >= 1 && get_cmp_body(m - 1).contains("constructor(e,r,t=!1){") {
            add(Direction::ToServer, composers[m - 1].0, "PickupObject");
        }
        if let Some(&(id, _)) = composers.get(m + 1) {
            if get_cmp_body(m + 1).contains("r.length*2") {
                add(Direction::ToServer, id, "SetObjectData");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 2) {
            if get_cmp_body(m + 2).contains("constructor(e,r){this._x=e,this._y=r}") {
                add(Direction::ToServer, id, "MoveAvatar");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 3) {
            if get_cmp_body(m + 3).contains("this._x=i,this._y=s") {
                add(Direction::ToServer, id, "PlaceObject");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 4) {
            if get_cmp_body(m + 4).contains("constructor(e,r,t){") {
                add(Direction::ToServer, id, "MoveWallItem");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 5) {
            if get_cmp_body(m + 5).contains("this._x=r,this._y=t") {
                add(Direction::ToServer, id, "PlacePet");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 6) {
            if get_cmp_body(m + 6).contains("this._x=r,this._y=t") {
                add(Direction::ToServer, id, "PlaceBot");
            }
        }
        if let Some(&(id, _)) = composers.get(m + 7) {
            add(Direction::ToServer, id, "RemovePetFromFlat");
        }
        if let Some(&(id, _)) = composers.get(m + 8) {
            add(Direction::ToServer, id, "RemoveBotFromFlat");
        }
        if let Some(&(id, _)) = composers.get(m + 9) {
            if get_cmp_body(m + 9).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetRoomEntryData");
            }
        }
    }

    if let Some(fp) = floor_props_idx {
        if fp >= 15 && get_cmp_body(fp - 15).contains("constructor(e){") {
            add(
                Direction::ToServer,
                composers[fp - 15].0,
                "RoomDimmerGetPresets",
            );
        }
        if fp >= 14 && get_cmp_body(fp - 14).contains("constructor(e,r,t,i,s,o){") {
            add(
                Direction::ToServer,
                composers[fp - 14].0,
                "RoomDimmerSavePreset",
            );
        }
        if fp >= 13 && get_cmp_body(fp - 13).contains("constructor(e){") {
            add(
                Direction::ToServer,
                composers[fp - 13].0,
                "RoomDimmerChangeState",
            );
        }
        if fp >= 12 && get_cmp_body(fp - 12).contains("constructor(e,r=0){") {
            add(Direction::ToServer, composers[fp - 12].0, "UseWallItem");
        }
        if fp >= 10 && get_cmp_body(fp - 10).contains("constructor(e,r=\"\",t=\"\")") {
            add(Direction::ToServer, composers[fp - 10].0, "SetItemData");
        }
        if fp >= 9 && get_cmp_body(fp - 9).contains("constructor(e){") {
            add(Direction::ToServer, composers[fp - 9].0, "GetItemData");
        }
        if fp >= 6 && get_cmp_body(fp - 6).contains("getMessageArray(){return[]}") {
            add(Direction::ToServer, composers[fp - 6].0, "Quit");
        }
        if fp >= 5 && get_cmp_body(fp - 5).contains("this._location=r") {
            add(Direction::ToServer, composers[fp - 5].0, "PlacePostIt");
        }
        if fp >= 4 && get_cmp_body(fp - 4).contains("this._location=r") {
            add(
                Direction::ToServer,
                composers[fp - 4].0,
                "AddSpamWallPostIt",
            );
        }
        if let Some(&(id, _)) = composers.get(fp + 1) {
            if get_cmp_body(fp + 1).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetOccupiedTiles");
            }
        }
        if let Some(&(id, _)) = composers.get(fp + 2) {
            if get_cmp_body(fp + 2).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "GetRoomEntryTile");
            }
        }
    }

    if let Some(d) = dance_idx {
        if let Some(&(id, _)) = composers.get(d + 1) {
            if get_cmp_body(d + 1).contains("constructor(e){") {
                add(Direction::ToServer, id, "AvatarExpression");
            }
        }
        if let Some(&(id, _)) = composers.get(d + 2) {
            if get_cmp_body(d + 2).contains("=e|0") {
                add(Direction::ToServer, id, "LookTo");
            }
        }
        if let Some(&(id, _)) = composers.get(d + 3) {
            if get_cmp_body(d + 3).contains("this._userId=e") {
                add(Direction::ToServer, id, "PassCarryItem");
            }
        }
        if let Some(&(id, _)) = composers.get(d + 4) {
            if get_cmp_body(d + 4).contains("getMessageArray(){return[]}") {
                add(Direction::ToServer, id, "DropCarryItem");
            }
        }
        if let Some(&(id, _)) = composers.get(d + 6) {
            add(Direction::ToServer, id, "ChangePosture");
        }
        if let Some(&(id, _)) = composers.get(d + 7) {
            add(Direction::ToServer, id, "CreditFurniRedeem");
        }
        if let Some(&(id, _)) = composers.get(d + 8) {
            add(Direction::ToServer, id, "SpinWheelOfFortune");
        }
        if let Some(&(id, _)) = composers.get(d + 9) {
            add(Direction::ToServer, id, "DiceOff");
        }
        if let Some(&(id, _)) = composers.get(d + 10) {
            add(Direction::ToServer, id, "ThrowDice");
        }
    }

    // IgnoreUser & UnignoreUser via exact method anchors
    for (needle, name) in [
        ("ignoreUser(e){", "IgnoreUser"),
        ("unignoreUser(e){", "UnignoreUser"),
    ] {
        if let Some(pos) = script.find(needle) {
            let end = (pos + 120).min(script.len());
            let seg = &script[pos..end];
            if let Some(p) = seg.find("send(new ") {
                if let Some((cls, _)) = read_ident_at(seg.as_bytes(), p + "send(new ".len()) {
                    if let Some(&(_, id)) = cmp_by_cls.get(cls) {
                        add(Direction::ToServer, id, name);
                    }
                }
            }
        }
    }

    // RespectUser & ReplenishRespect via replenishRespect() anchor
    if let Some(pos) = script.find("replenishRespect(){this.send(new ") {
        let cstart = pos + "replenishRespect(){this.send(new ".len();
        if let Some((cls, _)) = read_ident_at(script.as_bytes(), cstart) {
            if let Some(&(idx, id)) = cmp_by_cls.get(cls) {
                add(Direction::ToServer, id, "ReplenishRespect");
                if idx >= 1 && get_cmp_body(idx - 1).contains("constructor(e){this._data.push(e)}")
                {
                    add(Direction::ToServer, composers[idx - 1].0, "RespectUser");
                }
            }
        }
    }

    // LatencyPingRequest & LatencyPingReport near "latencytest.interval"
    if let Some(pos) = script.find("latencytest.interval") {
        let end = (pos + 2500).min(script.len());
        let seg = &script[pos..end];
        let mut p = 0usize;
        while let Some(rel) = seg[p..].find("new ") {
            let cstart = p + rel + 4;
            if let Some((cls, next)) = read_ident_at(seg.as_bytes(), cstart) {
                if seg.as_bytes().get(next) == Some(&b'(') {
                    if let Some(&(idx, id)) = cmp_by_cls.get(cls) {
                        let cb = get_cmp_body(idx);
                        if cb.contains("constructor(e){this._id=e}") {
                            add(Direction::ToServer, id, "LatencyPingRequest");
                        } else if cb.contains("constructor(e,r,t){") {
                            add(Direction::ToServer, id, "LatencyPingReport");
                        }
                    }
                }
                p = next;
            } else {
                p = cstart;
            }
        }
    }

    // NewNavigator outgoing composers anchored near "savedsearch.add"
    if let Some(pos) = script.find("\"savedsearch.add") {
        let start = pos.saturating_sub(140);
        let seg = &script[start..pos];
        if let Some(p) = seg.rfind("send(new ") {
            if let Some((cls, _)) = read_ident_at(seg.as_bytes(), p + "send(new ".len()) {
                if let Some(&(idx, id)) = cmp_by_cls.get(cls) {
                    if idx >= 1 && get_cmp_body(idx - 1).contains("constructor(e,r){") {
                        add(
                            Direction::ToServer,
                            composers[idx - 1].0,
                            "NewNavigatorSearch",
                        );
                    }
                    add(Direction::ToServer, id, "NavigatorAddSavedSearch");
                    if let Some(&(next_id, _)) = composers.get(idx + 1) {
                        add(Direction::ToServer, next_id, "NavigatorDeleteSavedSearch");
                    }
                    if let Some(&(next_id, _)) = composers.get(idx + 2) {
                        add(
                            Direction::ToServer,
                            next_id,
                            "NavigatorAddCollapsedCategory",
                        );
                    }
                    if let Some(&(next_id, _)) = composers.get(idx + 3) {
                        add(
                            Direction::ToServer,
                            next_id,
                            "NavigatorRemoveCollapsedCategory",
                        );
                    }
                    if let Some(&(next_id, _)) = composers.get(idx + 4) {
                        add(
                            Direction::ToServer,
                            next_id,
                            "NavigatorSetSearchCodeViewMode",
                        );
                    }
                }
            }
        }
    }

    // SetCustomStackingHeight near "custom_stack_height_xml"
    if let Some(sh_pos) = script.find("custom_stack_height_xml") {
        let start = sh_pos.saturating_sub(4000);
        let end = (sh_pos + 6000).min(script.len());
        let seg = &script[start..end];
        let mut p = 0usize;
        while let Some(rel) = seg[p..].find("new ") {
            let cstart = p + rel + 4;
            if let Some((cls, next)) = read_ident_at(seg.as_bytes(), cstart) {
                if seg.as_bytes().get(next) == Some(&b'(') {
                    if let Some(&(idx, id)) = cmp_by_cls.get(cls) {
                        if get_cmp_body(idx).contains("constructor(e,r){this._data=[e,r]}") {
                            add(Direction::ToServer, id, "SetCustomStackingHeight");
                            break;
                        }
                    }
                }
                p = next;
            } else {
                p = cstart;
            }
        }
    }

    if entries.is_empty() {
        return None;
    }

    // Register every remaining valid header from `this.events` and `this.composers` without a name
    // so PacketSafety matches Flash's full Sulek database and never blocks legitimate extension packets.
    for &(id, _) in &events {
        if seen_ids.insert((Direction::ToClient, id)) {
            entries.push(PacketInfo {
                header: id,
                hash: None,
                name: None,
                structure: None,
                direction: Direction::ToClient,
                source: "Sulek".into(),
            });
        }
    }
    for &(id, _) in &composers {
        if seen_ids.insert((Direction::ToServer, id)) {
            entries.push(PacketInfo {
                header: id,
                hash: None,
                name: None,
                structure: None,
                direction: Direction::ToServer,
                source: "Sulek".into(),
            });
        }
    }

    Some(PacketInfoManager::new(version, entries))
}

/// Locate the unique `setEncryption(<p1>,<p2>){` method definition in legacy `classic-js` bundles.
/// Returns `(brace_open_index_after, param1, param2)`.
fn find_set_encryption_definition(source: &str) -> io::Result<(usize, String, String)> {
    let needle = "setEncryption(";
    let bytes = source.as_bytes();
    let mut matches = Vec::new();
    let mut search_from = 0usize;
    while let Some(rel) = source[search_from..].find(needle) {
        let start = search_from + rel;
        let mut cursor = start + needle.len();
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let p1_start = cursor;
        while cursor < bytes.len() && is_js_ident_byte(bytes[cursor]) {
            cursor += 1;
        }
        let p1_end = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if p1_end > p1_start && cursor < bytes.len() && bytes[cursor] == b',' {
            cursor += 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let p2_start = cursor;
            while cursor < bytes.len() && is_js_ident_byte(bytes[cursor]) {
                cursor += 1;
            }
            let p2_end = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if p2_end > p2_start && cursor < bytes.len() && bytes[cursor] == b')' {
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < bytes.len() && bytes[cursor] == b'{' {
                    matches.push((
                        cursor + 1,
                        source[p1_start..p1_end].to_owned(),
                        source[p2_start..p2_end].to_owned(),
                    ));
                }
            }
        }
        search_from = start + needle.len();
    }
    match matches.len() {
        1 => Ok(matches.pop().unwrap()),
        0 => Err(io::Error::other(
            "Classic HTML5 launcher marker is missing: setEncryption(a,b){",
        )),
        _ => Err(io::Error::other(
            "Classic HTML5 launcher marker is ambiguous: setEncryption(a,b){",
        )),
    }
}

/// Read a JS field name (public `_foo` or ES private `#e`) starting at `start`.
fn read_field_at(bytes: &[u8], start: usize) -> Option<(&str, usize)> {
    let mut end = start;
    if end < bytes.len() && bytes[end] == b'#' {
        end += 1;
    }
    let ident_start = end;
    while end < bytes.len() && is_js_ident_byte(bytes[end]) {
        end += 1;
    }
    if end == ident_start {
        return None;
    }
    std::str::from_utf8(&bytes[start..end])
        .ok()
        .map(|s| (s, end))
}

/// Structurally locate the `SocketConnection` encryption setter method and socket field
/// across both legacy (`114..123`, unobfuscated `setEncryption`) and modern (`127..134+`,
/// obfuscated `_r...(e,t){this.#i=e,this.#n=t}` with ES `#private` fields) `classic-js` bundles.
///
/// Returns `(insert_after_open_brace, out_param, in_param, socket_field_opt)`.
fn find_connection_encryption_target(
    source: &str,
) -> io::Result<(usize, String, String, Option<String>)> {
    if source.matches("createSocket(){").count() == 1 {
        let cs_pos = source.find("createSocket(){").unwrap();
        if let Some(cls_rel) = source[..cs_pos].rfind("=class") {
            let conn_body = class_body(source, cls_rel, 24 * 1024);
            if !conn_body.is_empty() {
                let conn_base = cls_rel;
                let conn_bytes = conn_body.as_bytes();

                // Extract socket field from `get connected(){return this.<sock>?.connected`
                let sock_field = conn_body
                    .find("get connected(){return this.")
                    .and_then(|p| {
                        let f_start = p + "get connected(){return this.".len();
                        let (field, after) = read_field_at(conn_bytes, f_start)?;
                        if conn_body[after..].starts_with("?.connected") {
                            Some(field.to_owned())
                        } else {
                            None
                        }
                    });

                // Find `<method>(<p1>,<p2>){this.<f1>=<p1>,this.<f2>=<p2>}` inside Connection class.
                let mut hits: Vec<(usize, String, String)> = Vec::new();
                let mut scan = 0usize;
                while let Some(rel) = conn_body[scan..].find("){this.") {
                    let close_paren = scan + rel;
                    // Walk backwards from `close_paren` to parse `(<p1>,<p2>)`
                    if let Some(open_paren) = conn_body[..close_paren].rfind('(') {
                        let params = &conn_body[open_paren + 1..close_paren];
                        if let Some((p1_raw, p2_raw)) = params.split_once(',') {
                            let p1 = p1_raw.trim();
                            let p2 = p2_raw.trim();
                            let valid_params = !p1.is_empty()
                                && !p2.is_empty()
                                && p1 != p2
                                && p1.bytes().all(is_js_ident_byte)
                                && p2.bytes().all(is_js_ident_byte)
                                && open_paren > 0
                                && is_js_ident_byte(conn_bytes[open_paren - 1]);
                            if valid_params {
                                let brace_open = close_paren + 1; // points to `{`
                                let mut c = brace_open + "{this.".len();
                                if let Some((f1, after_f1)) = read_field_at(conn_bytes, c) {
                                    c = after_f1;
                                    let assign1 = format!("={p1}");
                                    if conn_body[c..].starts_with(&assign1) {
                                        c += assign1.len();
                                        if matches!(conn_bytes.get(c), Some(b',' | b';')) {
                                            c += 1;
                                            if conn_body[c..].starts_with("this.") {
                                                c += "this.".len();
                                                if let Some((f2, after_f2)) =
                                                    read_field_at(conn_bytes, c)
                                                {
                                                    c = after_f2;
                                                    let assign2 = format!("={p2}}}");
                                                    if f1 != f2
                                                        && conn_body[c..].starts_with(&assign2)
                                                    {
                                                        hits.push((
                                                            conn_base + brace_open + 1,
                                                            p1.to_owned(),
                                                            p2.to_owned(),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    scan = close_paren + 7;
                }

                if hits.len() == 1 {
                    let (insert_at, p1, p2) = hits.pop().unwrap();
                    return Ok((insert_at, p1, p2, sock_field));
                }
            }
        }
    }

    let (insert_at, p1, p2) = find_set_encryption_definition(source)?;
    Ok((insert_at, p1, p2, None))
}

fn ws_capture_expr(ws_var: &str, bt_needle: &str, auto_reload_browser: bool) -> String {
    if !auto_reload_browser {
        return format!("(this.__gW={ws_var},{ws_var}{bt_needle})");
    }
    format!(
        "(this.__gW={ws_var},(()=>{{try{{let __gP=globalThis;try{{if(typeof window!==\"undefined\"&&window.parent&&window.parent!==window&&/^https?:/.test(window.parent.location.protocol))__gP=window.parent}}catch{{}}if(__gP.location&&/^https?:/.test(__gP.location.protocol)&&!(typeof location!==\"undefined\"&&/[?&]habbo_air_host=app\\b/.test(location.search))){{let __gO=0;if(globalThis.__gRT){{clearTimeout(globalThis.__gRT);globalThis.__gRT=null}}{ws_var}.addEventListener(\"open\",()=>{{__gO=Date.now()}});{ws_var}.addEventListener(\"close\",__gE=>{{try{{if(__gE&&__gE.code===1000&&(!__gO||Date.now()-__gO<5000))return;const __gN=Date.now(),__gS=__gP.sessionStorage||globalThis.sessionStorage;let __gA=[];try{{__gA=JSON.parse(__gS.getItem(\"__gAutoReloads\")||\"[]\").filter(x=>__gN-x<120000)}}catch{{}}if(__gA.length>=4)return;__gA.push(__gN);try{{__gS.setItem(\"__gAutoReloads\",JSON.stringify(__gA))}}catch{{}}globalThis.__gRT=setTimeout(()=>{{try{{if(globalThis.FlashExternalInterface&&typeof globalThis.FlashExternalInterface.reconnectAfterDisconnect===\"function\"){{globalThis.FlashExternalInterface.reconnectAfterDisconnect();return}}}}catch{{}}__gP.location.reload()}},4000)}}catch{{}}}})}}}}catch{{}}}})(),{ws_var}{bt_needle})"
    )
}

/// Patch `Socket.connect()` to:
/// 1. Expose the live `WebSocket` instance on `this.__gW` (critical on `127_classic-js+`
///    where `Socket` stores its WebSocket in an ES `#private` field invisible to `Object.values`).
/// 2. Remove the client-side `Sec-WebSocket-Protocol: habbo-classic` negotiation requirement
///    without breaking `new WebSocket(url, proto)` on `127_classic-js+` (where passing `null`
///    throws `SyntaxError` and fails `ws.protocol !== proto`).
/// 3. Optionally install a loop-guarded browser auto-reload hook on unexpected WebSocket close.
fn patch_websocket_subprotocol_and_capture(
    source: &str,
    auto_reload_browser: bool,
) -> io::Result<String> {
    let bt_needle = ".binaryType=\"arraybuffer\"";
    if source.matches(bt_needle).count() == 1 {
        let bt_pos = source.find(bt_needle).unwrap();
        let bytes = source.as_bytes();
        let mut ws_start = bt_pos;
        while ws_start > 0 && is_js_ident_byte(bytes[ws_start - 1]) {
            ws_start -= 1;
        }
        let ws_var = &source[ws_start..bt_pos];
        if !ws_var.is_empty() {
            let win_start = ws_start.saturating_sub(260);
            let win_end = (bt_pos + bt_needle.len() + 260).min(source.len());
            let before = &source[win_start..ws_start];
            let after = &source[bt_pos + bt_needle.len()..win_end];

            // Modern `127_classic-js+`: unconditional `let <ws>=new WebSocket(<url>,<proto>)`
            // paired with `if(<ws>.protocol!==<proto>){let ...="WebSocket subprotocol was not negotiated."`
            let modern_new_ws_prefix = format!("{ws_var}=new WebSocket(");
            if let Some(rel_new) = before.rfind(&modern_new_ws_prefix) {
                let args_start_abs = win_start + rel_new + modern_new_ws_prefix.len();
                if let Some(args_close_rel) = source[args_start_abs..ws_start].find(')') {
                    let args_str = &source[args_start_abs..args_start_abs + args_close_rel];
                    if let Some((url_expr, proto_expr)) = args_str.split_once(',') {
                        let url_expr = url_expr.trim();
                        let proto_expr = proto_expr.trim();
                        let proto_check = format!("if({ws_var}.protocol!=={proto_expr}){{");
                        if !url_expr.is_empty()
                            && !proto_expr.is_empty()
                            && !proto_expr.contains(',')
                            && !before[..rel_new].ends_with(':')
                        {
                            if let Some(rel_check) = after.find(&proto_check) {
                                let check_abs = bt_pos + bt_needle.len() + rel_check;
                                let comma_abs = args_start_abs + args_str.find(',').unwrap();
                                let close_paren_abs = args_start_abs + args_close_rel;

                                // Apply 3 non-overlapping edits from right to left so offsets remain exact.
                                let mut out = source.to_owned();
                                out.replace_range(
                                    check_abs..check_abs + proto_check.len(),
                                    "if(!1){",
                                );
                                let bt_full_end = bt_pos + bt_needle.len();
                                let bt_replacement =
                                    ws_capture_expr(ws_var, bt_needle, auto_reload_browser);
                                out.replace_range(ws_start..bt_full_end, &bt_replacement);
                                out.replace_range(comma_abs..close_paren_abs, "");
                                return Ok(out);
                            }
                        }
                    }
                }
            }

            // Legacy `114..123`: ternary `i==null?new WebSocket(t):new WebSocket(t,i)`
            // Still capture `this.__gW=<ws>` and set `="habbo-classic"` -> `=null`.
            let subproto_needle = format!("=\"{CLASSIC_JS_SUBPROTOCOL}\"");
            if source.matches(&subproto_needle).count() == 1 {
                let bt_full_end = bt_pos + bt_needle.len();
                let bt_replacement = ws_capture_expr(ws_var, bt_needle, auto_reload_browser);
                let mut out = String::with_capacity(source.len() + bt_replacement.len());
                out.push_str(&source[..ws_start]);
                out.push_str(&bt_replacement);
                out.push_str(&source[bt_full_end..]);
                return Ok(out.replacen(&subproto_needle, "=null", 1));
            }
        }
    }

    // Minimal fallback (e.g. synthetic unit tests without Socket.connect)
    let subproto_needle = format!("=\"{CLASSIC_JS_SUBPROTOCOL}\"");
    let subproto_count = source.matches(&subproto_needle).count();
    if subproto_count != 1 {
        return Err(io::Error::other(format!(
            "Classic HTML5 subprotocol marker count was {subproto_count}, expected 1"
        )));
    }
    Ok(source.replacen(&subproto_needle, "=null", 1))
}

/// Future-proof `RC4.init(key)` by also exposing the 256-entry S-box array on `this.__gS`
/// so S-box extraction keeps working even if a future build turns RC4 fields into `#private` fields.
fn patch_rc4_init_expose_sbox(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut hits: Vec<(usize, String)> = Vec::new();
    let mut search = 0usize;
    while let Some(rel) = source[search..].find("init(") {
        let start = search + rel;
        let p_start = start + "init(".len();
        let mut c = p_start;
        while c < bytes.len() && is_js_ident_byte(bytes[c]) {
            c += 1;
        }
        if c > p_start && source[c..].starts_with("){") {
            let body_open = c + 1;
            let body = class_body(source, body_open, 1024);
            if body.contains("<256;") && body.contains("%256") && body.contains(".toUint8Array()") {
                // Find the S-box field assigned inside `for(...<256;...)this.<sbox>[this.<i>]=this.<i>`
                if let Some(for_pos) = body.find("<256;") {
                    let after_for = &body[for_pos..];
                    if let Some(close_for) = after_for.find(")this.") {
                        let field_off = for_pos + close_for + ")this.".len();
                        if let Some((sbox_field, after_field)) =
                            read_field_at(body.as_bytes(), field_off)
                        {
                            if body[after_field..].starts_with("[this.") {
                                // Insert `,this.__gS=this.<sbox>` right before the closing `}` of `init`.
                                let insert_at = body_open + body.len() - 1;
                                hits.push((insert_at, sbox_field.to_owned()));
                            }
                        }
                    }
                }
            }
        }
        search = start + 5;
    }
    if hits.len() != 1 {
        return source.to_owned();
    }
    let (insert_at, sbox_field) = hits.pop().unwrap();
    let mut out = String::with_capacity(source.len() + 32);
    out.push_str(&source[..insert_at]);
    out.push_str(&format!(";this.__gS=this.{sbox_field}"));
    out.push_str(&source[insert_at..]);
    out
}

/// Patch `ByteArray.readUTFBytes(e=this.bytesAvailable){return <dec>.decode(<expr>)}` so that
/// valid UTF-8 decodes identically as UTF-8, while raw ISO-8859-1 / Windows-1252 strings sent by
/// legacy Java/G-Earth extensions (`HPacket.appendString`) fall back cleanly to `windows-1252`
/// instead of rendering `` (`U+FFFD`), matching Adobe AIR / Flash `ByteArray.readUTF()`.
fn patch_read_utf_bytes_latin1_fallback(source: &str) -> String {
    let needle = "readUTFBytes(";
    let bytes = source.as_bytes();
    let mut matches: Vec<(usize, usize, String)> = Vec::new();
    let mut search_from = 0usize;

    while let Some(rel) = source[search_from..].find(needle) {
        let start = search_from + rel;
        let mut cursor = start + needle.len();
        let param_start = cursor;
        while cursor < bytes.len() && is_js_ident_byte(bytes[cursor]) {
            cursor += 1;
        }
        let suffix = "=this.bytesAvailable){return ";
        if cursor > param_start && source[cursor..].starts_with(suffix) {
            let body_open = cursor + "=this.bytesAvailable)".len();
            cursor += suffix.len();
            let dec_start = cursor;
            while cursor < bytes.len() && is_js_ident_byte(bytes[cursor]) {
                cursor += 1;
            }
            if cursor > dec_start && source[cursor..].starts_with(".decode(") {
                let expr_start = cursor + ".decode(".len();
                let mut depth = 1usize;
                let mut p = expr_start;
                while p < bytes.len() && depth > 0 {
                    match bytes[p] {
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    }
                    p += 1;
                }
                if depth == 0 && bytes.get(p) == Some(&b'}') {
                    let expr = source[expr_start..p - 1].to_owned();
                    matches.push((body_open, p + 1, expr));
                }
            }
        }
        search_from = start + needle.len();
    }

    if matches.len() != 1 {
        return source.to_owned();
    }
    let (body_open, body_close_after, expr) = matches.pop().unwrap();
    let replacement = format!(
        "{{const __gV={expr};try{{return(globalThis.__gU8??=new TextDecoder(\"utf-8\",{{fatal:!0}})).decode(__gV)}}catch{{return(globalThis.__gL1??=new TextDecoder(\"windows-1252\")).decode(__gV)}}}}"
    );
    let mut out = String::with_capacity(source.len() + replacement.len());
    out.push_str(&source[..body_open]);
    out.push_str(&replacement);
    out.push_str(&source[body_close_after..]);
    out
}

/// Patch `HabboAirLauncher.browser.js` / `HabboAirLauncher.app.js` so that:
/// 1. Client WebSocket does not require the local proxy to echo `Sec-WebSocket-Protocol`
///    (the proxy injects `Sec-WebSocket-Protocol: habbo-classic` upstream instead).
/// 2. `SocketConnection.setEncryption(outCipher, inCipher)` synchronously transmits the
///    initialized 256-byte RC4 S-boxes in-band over the active WebSocket using an
///    authenticated per-session control frame that the proxy strips before forwarding.
/// 3. `ByteArray.readUTFBytes` falls back to `windows-1252` when a string is not valid UTF-8,
///    fixing `` accents in legacy ISO-8859-1 extension packets (e.g. G-Presets whispers).
pub fn patch_launcher_js(source: &str, token_hex: &str) -> io::Result<String> {
    patch_launcher_js_with_options(source, token_hex, false)
}

/// Same as [`patch_launcher_js`], with optional browser auto-reload on unexpected WebSocket close.
pub fn patch_launcher_js_with_options(
    source: &str,
    token_hex: &str,
    auto_reload_browser: bool,
) -> io::Result<String> {
    if token_hex.len() != 64 || !token_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Classic HTML5 session token",
        ));
    }
    let patched_ws = patch_websocket_subprotocol_and_capture(source, auto_reload_browser)?;
    let patched_rc4 = patch_rc4_init_expose_sbox(&patched_ws);

    let (insert_at, out_param, in_param, sock_field) =
        find_connection_encryption_target(&patched_rc4)?;
    let direct_ws_lookup = match sock_field {
        Some(sf) => format!("(this.{sf}&&this.{sf}.__gW)||null"),
        None => "null".to_owned(),
    };
    let hook = format!(
        "try{{const __gS=x=>x&&typeof x===\"object\"?(x.__gS||Object.values(x).find(v=>(Array.isArray(v)||v instanceof Uint8Array)&&v.length===256)):null;const __gO=__gS({out_param}),__gI=__gS({in_param});let __gW={direct_ws_lookup};if(!__gW){{for(const __gV of Object.values(this)){{if(__gV&&typeof __gV===\"object\"){{if(typeof WebSocket!==\"undefined\"&&__gV.__gW instanceof WebSocket){{__gW=__gV.__gW;break}}const __gF=Object.values(__gV).find(x=>typeof WebSocket!==\"undefined\"&&x instanceof WebSocket);if(__gF){{__gW=__gF;break}}}}}}}}if(__gO&&__gW&&__gW.readyState===WebSocket.OPEN){{const __gT=\"{token_hex}\",__gH=__gI?1:0,__gB=new Uint8Array(49+256+(__gH?256:0)),__gM=\"GEARTH_CLJS_RC4\\0\";for(let __gK=0;__gK<16;__gK++)__gB[__gK]=__gM.charCodeAt(__gK);for(let __gK=0;__gK<32;__gK++)__gB[16+__gK]=parseInt(__gT.slice(__gK*2,__gK*2+2),16);__gB[48]=1|(__gH?2:0);for(let __gK=0;__gK<256;__gK++)__gB[49+__gK]=__gO[__gK]&255;if(__gH)for(let __gK=0;__gK<256;__gK++)__gB[305+__gK]=__gI[__gK]&255;__gW.send(__gB)}}}}catch(_e){{}}"
    );

    let mut out = String::with_capacity(patched_rc4.len() + hook.len());
    out.push_str(&patched_rc4[..insert_at]);
    out.push_str(&hook);
    out.push_str(&patched_rc4[insert_at..]);
    Ok(patch_read_utf_bytes_latin1_fallback(&out))
}

/// Synchronized RC4 stream codec for Habbo Classic HTML5 WebSocket connections.
/// Keeps independent read/write ciphers per direction so blocking, replacing, or
/// injecting EVA_WIRE packets never desynchronizes either side's RC4 keystream.
pub struct ClassicJsCrypto {
    token: [u8; 32],
    out_read: Option<Rc4>,
    out_write: Option<Rc4>,
    in_read: Option<Rc4>,
    in_write: Option<Rc4>,
}

impl ClassicJsCrypto {
    pub fn new(token: [u8; 32]) -> Self {
        Self {
            token,
            out_read: None,
            out_write: None,
            in_read: None,
            in_write: None,
        }
    }

    pub fn decode(&mut self, direction: Direction, mut bytes: Vec<u8>) -> io::Result<Decoded> {
        if direction == Direction::ToServer
            && bytes.len() >= CONTROL_OUT_ONLY_LEN
            && &bytes[..16] == CONTROL_MAGIC
            && bytes[16..48] == self.token
        {
            let flags = bytes[48];
            let has_in = (flags & 2) != 0;
            let expected_len = if has_in {
                CONTROL_BOTH_LEN
            } else {
                CONTROL_OUT_ONLY_LEN
            };
            if bytes.len() != expected_len {
                return Err(io::Error::other(
                    "invalid Classic HTML5 RC4 sync control frame length",
                ));
            }
            let out_sbox: [u8; 256] = bytes[49..305]
                .try_into()
                .map_err(|_| io::Error::other("missing Classic HTML5 outgoing RC4 table"))?;
            let out_rc4 = Rc4::from_state(out_sbox, 0, 0).map_err(io::Error::other)?;
            self.out_read = Some(out_rc4.clone());
            self.out_write = Some(out_rc4);
            if has_in {
                let in_sbox: [u8; 256] = bytes[305..561]
                    .try_into()
                    .map_err(|_| io::Error::other("missing Classic HTML5 incoming RC4 table"))?;
                let in_rc4 = Rc4::from_state(in_sbox, 0, 0).map_err(io::Error::other)?;
                self.in_read = Some(in_rc4.clone());
                self.in_write = Some(in_rc4);
            } else {
                self.in_read = None;
                self.in_write = None;
            }
            return Ok(Decoded::Drop);
        }

        match direction {
            Direction::ToServer => {
                if let Some(rc4) = &mut self.out_read {
                    rc4.apply(&mut bytes);
                }
            }
            Direction::ToClient => {
                if let Some(rc4) = &mut self.in_read {
                    rc4.apply(&mut bytes);
                }
            }
        }
        Ok(Decoded::PacketBytes(bytes))
    }

    pub fn encode(&mut self, direction: Direction, mut bytes: Vec<u8>) -> io::Result<Vec<u8>> {
        match direction {
            Direction::ToServer => {
                if let Some(rc4) = &mut self.out_write {
                    rc4.apply(&mut bytes);
                }
            }
            Direction::ToClient => {
                if let Some(rc4) = &mut self.in_write {
                    rc4.apply(&mut bytes);
                }
            }
        }
        Ok(bytes)
    }

    #[cfg(test)]
    pub fn build_control_frame(
        token: [u8; 32],
        out_sbox: [u8; 256],
        in_sbox: Option<[u8; 256]>,
    ) -> Vec<u8> {
        let mut frame = Vec::with_capacity(if in_sbox.is_some() {
            CONTROL_BOTH_LEN
        } else {
            CONTROL_OUT_ONLY_LEN
        });
        frame.extend_from_slice(CONTROL_MAGIC);
        frame.extend_from_slice(&token);
        frame.push(if in_sbox.is_some() { 3 } else { 1 });
        frame.extend_from_slice(&out_sbox);
        if let Some(sbox) = in_sbox {
            frame.extend_from_slice(&sbox);
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_classic_js_script_and_websocket_endpoints() {
        assert!(is_classic_js_script(
            "images.habbo.com",
            "/habbo-clients/classic-js/prod/114_classic-js-a1a5852f502f/habbo-air/HabboAirLauncher.browser.js"
        ));
        assert!(is_classic_js_script(
            "images.habbo.com",
            "/habbo-clients/classic-js/prod/114_classic-js-a1a5852f502f/habbo-air/HabboAirLauncher.browser.js?v=1"
        ));
        assert!(!is_classic_js_script(
            "images.habbo.com",
            "/habbo-clients/classic-js/prod/114_classic-js-a1a5852f502f/habbo-air/launcher-config.json"
        ));
        assert!(!is_classic_js_script(
            "evil.example",
            "/habbo-clients/classic-js/prod/114/habbo-air/HabboAirLauncher.browser.js"
        ));

        let fi: Uri = "wss://game-fi.habbo.com:30001/websocket".parse().unwrap();
        let fr: Uri = "wss://game-fr.habbo.com:30001/websocket?TCP_NODELAY"
            .parse()
            .unwrap();
        let other: Uri = "wss://game-fi.habbo.com.evil.test:30001/websocket"
            .parse()
            .unwrap();
        assert!(is_classic_js_websocket(&fi));
        assert!(is_classic_js_websocket(&fr));
        assert!(!is_classic_js_websocket(&other));
    }

    #[test]
    fn patches_subprotocol_and_set_encryption_hook_cleanly() {
        let sample = r#"class P1{static _x="habbo-classic";}class Conn{setEncryption(e,r){this.o=e,this.i=r}call(){r.setEncryption(c,d)}}class BA{readUTFBytes(e=this.bytesAvailable){return oNe.decode(this.readBytesView(Ije(e,this.bytesAvailable)))}readMultiByte(){}}"#;
        let token = token_to_hex(&[0xab; 32]);
        let patched = patch_launcher_js(sample, &token).unwrap();
        assert!(!patched.contains("\"habbo-classic\""));
        assert!(patched.contains("static _x=null;"));
        assert!(patched.contains("setEncryption(e,r){try{"));
        assert!(patched.contains(&token));
        assert!(patched.contains("r.setEncryption(c,d)"));
        assert!(patched.contains(
            r#"readUTFBytes(e=this.bytesAvailable){const __gV=this.readBytesView(Ije(e,this.bytesAvailable));try{return(globalThis.__gU8??=new TextDecoder("utf-8",{fatal:!0})).decode(__gV)}catch{return(globalThis.__gL1??=new TextDecoder("windows-1252")).decode(__gV)}}readMultiByte(){}"#
        ));
    }

    #[test]
    fn patches_modern_134_private_fields_and_obfuscated_encryption_cleanly() {
        let sample = r#"var kst="habbo-classic",K1=class{#t=null;connect(e,t){let r=this.resolveUrl(e,t);let a=new WebSocket(r,kst);this.#t=a,a.binaryType="arraybuffer",a.addEventListener("open",()=>{if(a.protocol!==kst){let s="WebSocket subprotocol was not negotiated.";a.close(1002,s);return}})}};var $9e=class{_i=0;_j=0;_s=[];init(e){let t=e.toUint8Array(),r=e.length;for(this._i=0;this._i<256;this._i++)this._s[this._i]=this._i;for(this._j=0,this._i=0;this._i<256;this._i++){this._j=(this._j+this._s[this._i]+t[this._i%r])%256}this._i=0,this._j=0}};var u7e=class{#e=null;#i=null;#n=null;createSocket(){this.#e=new K1}_r036aba9259aca2(e,t){this.#i=e,this.#n=t}get connected(){return this.#e?.connected??!1}};var BA=class{readUTFBytes(e=this.bytesAvailable){return eFe.decode(this.readBytesView(AQe(e,this.bytesAvailable)))}};"#;
        let token = token_to_hex(&[0xcd; 32]);
        let patched = patch_launcher_js(sample, &token).unwrap();
        assert!(patched.contains("let a=new WebSocket(r);"));
        assert!(!patched.contains("new WebSocket(r,kst)"));
        assert!(patched.contains("(this.__gW=a,a.binaryType=\"arraybuffer\")"));
        assert!(patched.contains("if(!1){let s=\"WebSocket subprotocol was not negotiated.\""));
        assert!(patched.contains(";this.__gS=this._s}"));
        assert!(patched.contains("_r036aba9259aca2(e,t){try{"));
        assert!(patched.contains("(this.#e&&this.#e.__gW)||null"));
        assert!(patched.contains(&token));
        assert!(patched.contains("windows-1252"));
    }

    #[test]
    fn parses_client_hello_and_synchronizes_bidirectional_rc4() {
        let mut hello = Packet::new(4000);
        hello
            .put_string("114_classic-js-a1a5852f502f")
            .unwrap()
            .put_string("FLASH32")
            .unwrap();
        let (version, ident) = parse_client_hello(hello.bytes()).unwrap();
        assert_eq!(version, "114_classic-js-a1a5852f502f");
        assert_eq!(ident, "FLASH32");

        let token = [0x42; 32];
        let mut crypto = ClassicJsCrypto::new(token);

        // Pre-handshake frames stay plaintext.
        match crypto
            .decode(Direction::ToServer, hello.bytes().to_vec())
            .unwrap()
        {
            Decoded::PacketBytes(raw) => assert_eq!(raw, hello.bytes()),
            _ => panic!("expected plaintext packet bytes"),
        }

        // Synchronize outgoing + incoming RC4 via control frame.
        let mut client_out = Rc4::new(b"shared-dh-secret").unwrap();
        let mut server_out_verify = client_out.clone();
        let mut server_in = Rc4::new(b"shared-dh-secret").unwrap();
        let mut client_in_verify = server_in.clone();
        let control = ClassicJsCrypto::build_control_frame(
            token,
            client_out.state().0,
            Some(server_in.state().0),
        );
        assert!(matches!(
            crypto.decode(Direction::ToServer, control).unwrap(),
            Decoded::Drop
        ));

        // Client sends encrypted packet #1, G-Earth decrypts and re-encrypts it.
        let p1 = Packet::new(1234);
        let mut wire_c2s = p1.bytes().to_vec();
        client_out.apply(&mut wire_c2s);
        let decoded = match crypto.decode(Direction::ToServer, wire_c2s).unwrap() {
            Decoded::PacketBytes(raw) => raw,
            _ => panic!("expected decrypted C2S packet"),
        };
        assert_eq!(decoded, p1.bytes());
        let reencoded = crypto.encode(Direction::ToServer, decoded).unwrap();
        let mut server_seen = reencoded;
        server_out_verify.apply(&mut server_seen);
        assert_eq!(server_seen, p1.bytes());

        // G-Earth injects an extra C2S packet; client stream stays decoupled from server stream!
        let injected = Packet::new(5678);
        let injected_wire = crypto
            .encode(Direction::ToServer, injected.bytes().to_vec())
            .unwrap();
        let mut server_seen_injected = injected_wire;
        server_out_verify.apply(&mut server_seen_injected);
        assert_eq!(server_seen_injected, injected.bytes());

        // Server sends encrypted S2C packet, G-Earth decrypts and re-encrypts it.
        let p2 = Packet::new(2468);
        let mut wire_s2c = p2.bytes().to_vec();
        server_in.apply(&mut wire_s2c);
        let decoded_in = match crypto.decode(Direction::ToClient, wire_s2c).unwrap() {
            Decoded::PacketBytes(raw) => raw,
            _ => panic!("expected decrypted S2C packet"),
        };
        assert_eq!(decoded_in, p2.bytes());
        let reencoded_in = crypto.encode(Direction::ToClient, decoded_in).unwrap();
        let mut client_seen = reencoded_in;
        client_in_verify.apply(&mut client_seen);
        assert_eq!(client_seen, p2.bytes());
    }

    #[test]
    fn parses_js_u16_including_scientific_notation() {
        assert_eq!(parse_js_u16("2088"), Some(2088));
        assert_eq!(parse_js_u16("4e3"), Some(4000));
        assert_eq!(parse_js_u16("2E3"), Some(2000));
        assert_eq!(parse_js_u16("99999"), None);
    }

    #[test]
    fn extracts_packet_info_from_synthetic_classic_js_bundle() {
        if let Ok(path) = std::env::var("GEARTH_TEST_CLASSIC_JS_121") {
            let script = std::fs::read_to_string(path).unwrap();
            let info = extract_packet_info(&script).unwrap();
            for (name, header) in [
                ("RoomReady", 1402),
                ("Users", 2659),
                ("UserRemove", 1415),
                ("UserUpdate", 3894),
            ] {
                assert_eq!(
                    info.by_name(Direction::ToClient, name).map(|p| p.header),
                    Some(header),
                    "{name}"
                );
            }
        }
        let mut script = String::new();
        // Minimal class definitions matching real HabboAirLauncher.browser.js patterns
        script.push_str(
            r#"
,WF=class{getMessageArray(){return["114_classic-js-test","FLASH32"]}}
,Ho=class{constructor(e,r,t){this._data.push(e),this._data.push(r?1:0),this._data.push(t?1:0)}}
,Mh=class{constructor(e,r="",t=-1){this._a=[e,r,t]}}
,gm=class{constructor(e,r=0,t=-1){this._text=e,this._s=r,this._t=t}}
,IV=class{constructor(e,r=0){this._text=e,this._s=r}}
,CV=class{constructor(e,r,t=0){this._u=e,this._text=r,this._s=t}}
,xV=class{getMessageArray(){return[]}}
,yV=class{getMessageArray(){return[]}}
,yo=class{constructor(e,r=0){this._o=e,this._p=r}}
,vm=class{constructor(e,r,t=!1){this._o=e,this._c=r,this._b=t}}
,GI=class{constructor(e,r,t,i){this._o=e,this._x=r,this._y=t,this._direction=i}}
,t3=class{constructor(e,r){this._data.push(e),this._data.push(r.length*2)}}
,kV=class{constructor(e,r){this._x=e,this._y=r}}
,ym=class{constructor(e,r,t,i,s,o){this._o=e,this._x=i,this._y=s}}
,PV=class{constructor(e,r,t){this._data.push(e),this._data.push(t)}}
,K4=class{get roomType(){return""}get roomId(){return 0}}
,fl=class extends g{constructor(e){super(e,K4)}}
,CP=class{parse(e){for(let t=0;t<1;t++){}}}
,yh=class extends g{constructor(e){super(e,CP)}}
,Xue=class{get fixedWallsHeight(){return 0}}
,d6=class extends g{constructor(e){super(e,Xue)}}
,xf=class{parse(e){return this._o=e.readBoolean(),!0}get owner(){return this._o}}
,vn=class extends g{constructor(e){super(e,xf)}}
,wf=class{parse(e){this._a=e.readBoolean(),this._data=new u_(e),this._b=e.readBoolean(),this._c=e.readBoolean(),this._d=e.readBoolean(),this._e=e.readBoolean()}}
,Rd=class extends g{constructor(e){super(e,wf)}}
class HabboMessages{constructor(){
"#,
        );
        // Populate >= 100 events and >= 100 composers to satisfy real-table guard
        for i in 0..105u16 {
            let cls = match i {
                10 => "Rd",
                20 => "fl",
                21 => "yh",
                30 => "d6",
                31 => "vn",
                _ => "DummyEv",
            };
            script.push_str(&format!("this.events[{}]={cls},", 100 + i));
        }
        for i in 0..105u16 {
            let (id_str, cls) = match i {
                5 => ("4e3".to_owned(), "WF"),
                10 => ("2088".to_owned(), "Ho"),
                20 => ("964".to_owned(), "Mh"),
                21 => ("2385".to_owned(), "gm"),
                22 => ("396".to_owned(), "IV"),
                23 => ("766".to_owned(), "CV"),
                24 => ("3839".to_owned(), "xV"),
                25 => ("3776".to_owned(), "yV"),
                30 => ("1036".to_owned(), "yo"),
                31 => ("3808".to_owned(), "vm"),
                32 => ("1120".to_owned(), "GI"),
                33 => ("3088".to_owned(), "t3"),
                34 => ("2431".to_owned(), "kV"),
                35 => ("3318".to_owned(), "ym"),
                36 => ("1520".to_owned(), "PV"),
                _ => ((500 + i).to_string(), "DummyCmp"),
            };
            script.push_str(&format!("this.composers[{id_str}]={cls},"));
        }
        script.push_str("}}");

        let info = extract_packet_info(&script).expect("packet info extracted");
        assert_eq!(info.version, "114_classic-js-test");
        assert_eq!(
            info.by_name(Direction::ToClient, "RoomReady")
                .map(|p| p.header),
            Some(120)
        );
        assert_eq!(
            info.by_name(Direction::ToClient, "Users").map(|p| p.header),
            Some(121)
        );
        assert_eq!(
            info.by_name(Direction::ToClient, "FloorHeightMap")
                .map(|p| p.header),
            Some(130)
        );
        assert_eq!(
            info.by_name(Direction::ToClient, "RoomEntryInfo")
                .map(|p| p.header),
            Some(131)
        );
        assert_eq!(
            info.by_name(Direction::ToClient, "GetGuestRoomResult")
                .map(|p| p.header),
            Some(110)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "ClientHello")
                .map(|p| p.header),
            Some(4000)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "GetGuestRoom")
                .map(|p| p.header),
            Some(2088)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "OpenFlatConnection")
                .map(|p| p.header),
            Some(964)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "Chat").map(|p| p.header),
            Some(2385)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "MoveObject")
                .map(|p| p.header),
            Some(1120)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "MoveAvatar")
                .map(|p| p.header),
            Some(2431)
        );
        assert_eq!(
            info.by_name(Direction::ToServer, "PlaceObject")
                .map(|p| p.header),
            Some(3318)
        );

        if let Ok(real_path) = std::env::var("GEARTH_TEST_CLASSIC_JS") {
            let real_js = std::fs::read_to_string(&real_path).expect("read real classic-js");
            let t0 = std::time::Instant::now();
            let real_info = extract_packet_info(&real_js).expect("extract real classic-js");
            let elapsed = t0.elapsed();
            let named_count = real_info
                .entries()
                .iter()
                .filter(|entry| entry.name.is_some())
                .count();
            eprintln!(
                "Extracted {named_count} named / {} total packets for {} in {:?}",
                real_info.entries().len(),
                real_info.version,
                elapsed
            );
            assert_eq!(real_info.version, "114_classic-js-a1a5852f502f");
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "Users")
                    .map(|p| p.header),
                Some(3091)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "UserRemove")
                    .map(|p| p.header),
                Some(1100)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "RoomReady")
                    .map(|p| p.header),
                Some(922)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "Objects")
                    .map(|p| p.header),
                Some(145)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "Items")
                    .map(|p| p.header),
                Some(876)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "FloorHeightMap")
                    .map(|p| p.header),
                Some(3244)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "RoomEntryInfo")
                    .map(|p| p.header),
                Some(3862)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "GetGuestRoomResult")
                    .map(|p| p.header),
                Some(157)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "FurniList")
                    .map(|p| p.header),
                Some(2399)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredFurniTrigger")
                    .map(|p| p.header),
                Some(315)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredFurniAction")
                    .map(|p| p.header),
                Some(3628)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredFurniCondition")
                    .map(|p| p.header),
                Some(153)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredSaveSuccess")
                    .map(|p| p.header),
                Some(3684)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "GetGuestRoom")
                    .map(|p| p.header),
                Some(2088)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "OpenFlatConnection")
                    .map(|p| p.header),
                Some(964)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "MoveObject")
                    .map(|p| p.header),
                Some(1120)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "PlaceObject")
                    .map(|p| p.header),
                Some(3318)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "PickupObject")
                    .map(|p| p.header),
                Some(3808)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "MoveWallItem")
                    .map(|p| p.header),
                Some(1520)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "RequestFurniInventory")
                    .map(|p| p.header),
                Some(2497)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "Open")
                    .map(|p| p.header),
                Some(3503)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "UpdateTrigger")
                    .map(|p| p.header),
                Some(3967)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "UpdateAction")
                    .map(|p| p.header),
                Some(1374)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "UpdateCondition")
                    .map(|p| p.header),
                Some(3435)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "SetCustomStackingHeight")
                    .map(|p| p.header),
                Some(1413)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "SetAdjacentCustomStackingHeight")
                    .map(|p| p.header),
                Some(3675)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "UseFurniture")
                    .map(|p| p.header),
                Some(751)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "SetRandomState")
                    .map(|p| p.header),
                Some(1036)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "CatalogIndex")
                    .map(|p| p.header),
                Some(44)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "CatalogPage")
                    .map(|p| p.header),
                Some(1750)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "BuildersClubSubscriptionStatus")
                    .map(|p| p.header),
                Some(2769)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "BuildersClubFurniCount")
                    .map(|p| p.header),
                Some(1083)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "GetCatalogIndex")
                    .map(|p| p.header),
                Some(2142)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "GetCatalogPage")
                    .map(|p| p.header),
                Some(2492)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "BuildersClubPlaceRoomItem")
                    .map(|p| p.header),
                Some(2265)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "BuildersClubPlaceWallItem")
                    .map(|p| p.header),
                Some(478)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "ThrowDice")
                    .map(|p| p.header),
                Some(1046)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "DiceOff")
                    .map(|p| p.header),
                Some(2996)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "CreditFurniRedeem")
                    .map(|p| p.header),
                Some(445)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "PresentOpen")
                    .map(|p| p.header),
                Some(3599)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "UpdateFloorProperties")
                    .map(|p| p.header),
                Some(1802)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "SetRoomBackgroundColorData")
                    .map(|p| p.header),
                Some(2394)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "SetAreaHideData")
                    .map(|p| p.header),
                Some(2144)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "Pong")
                    .map(|p| p.header),
                Some(819)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "InfoRetrieve")
                    .map(|p| p.header),
                Some(3588)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "Quit")
                    .map(|p| p.header),
                Some(3310)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "Sign")
                    .map(|p| p.header),
                Some(1647)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "AvatarExpression")
                    .map(|p| p.header),
                Some(2777)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "ChangeMotto")
                    .map(|p| p.header),
                Some(1841)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "KickUser")
                    .map(|p| p.header),
                Some(768)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "AmbassadorAlert")
                    .map(|p| p.header),
                Some(122)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "AssignRights")
                    .map(|p| p.header),
                Some(2644)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "RemoveRights")
                    .map(|p| p.header),
                Some(3483)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "BanUserWithDuration")
                    .map(|p| p.header),
                Some(1545)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "MuteUser")
                    .map(|p| p.header),
                Some(3928)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "GetSelectedBadges")
                    .map(|p| p.header),
                Some(2723)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "LatencyPingRequest")
                    .map(|p| p.header),
                Some(2103)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "Ping")
                    .map(|p| p.header),
                Some(2660)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "LatencyPingResponse")
                    .map(|p| p.header),
                Some(636)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "OpenConnection")
                    .map(|p| p.header),
                Some(3829)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "CloseConnection")
                    .map(|p| p.header),
                Some(1522)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "RoomSettingsData")
                    .map(|p| p.header),
                Some(623)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "CreditBalance")
                    .map(|p| p.header),
                Some(1729)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "HabboBroadcast")
                    .map(|p| p.header),
                Some(268)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "NotificationDialog")
                    .map(|p| p.header),
                Some(2489)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "MOTDNotification")
                    .map(|p| p.header),
                Some(731)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "ExtendedProfile")
                    .map(|p| p.header),
                Some(3230)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "HabboGroupBadges")
                    .map(|p| p.header),
                Some(1905)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "HabboUserBadges")
                    .map(|p| p.header),
                Some(3240)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "NavigatorSearchResultBlocks")
                    .map(|p| p.header),
                Some(2678)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredPermissions")
                    .map(|p| p.header),
                Some(988)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredRoomSettings")
                    .map(|p| p.header),
                Some(1766)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredAllVariablesHash")
                    .map(|p| p.header),
                Some(3542)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredAllVariablesDiffs")
                    .map(|p| p.header),
                Some(46)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredAllVariableHolders")
                    .map(|p| p.header),
                Some(1974)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredVariablesForObject")
                    .map(|p| p.header),
                Some(3440)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredMovements")
                    .map(|p| p.header),
                Some(3756)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "BuildersClubPlacementWarning")
                    .map(|p| p.header),
                Some(2162)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredOpenContract")
                    .map(|p| p.header),
                Some(3122)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredContractContents")
                    .map(|p| p.header),
                Some(1714)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredContractUpdateResult")
                    .map(|p| p.header),
                Some(1681)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "FurnitureLabelsAndRegions")
                    .map(|p| p.header),
                Some(3015)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "FurnitureLabelsAndRegionsUpdate")
                    .map(|p| p.header),
                Some(435)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "VariableFxStatus")
                    .map(|p| p.header),
                Some(396)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToClient, "WiredLinkConfiguration")
                    .map(|p| p.header),
                Some(2498)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredGetRoomSettings")
                    .map(|p| p.header),
                Some(2473)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredSetRoomSettings")
                    .map(|p| p.header),
                Some(1659)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredGetAllVariablesDiffs")
                    .map(|p| p.header),
                Some(2125)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredGetAllVariableHolders")
                    .map(|p| p.header),
                Some(3162)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredGetVariablesForObject")
                    .map(|p| p.header),
                Some(3182)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredSetObjectVariableValue")
                    .map(|p| p.header),
                Some(3925)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredOpenContract")
                    .map(|p| p.header),
                Some(891)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredUpdateContract")
                    .map(|p| p.header),
                Some(3473)
            );
            assert_eq!(
                real_info
                    .by_name(Direction::ToServer, "WiredLinkSaveConfiguration")
                    .map(|p| p.header),
                Some(2653)
            );
            // Cross-category coverage checks (Marketplace, Camera, Forums, Quests, Games, Collectibles, Pets, Bots, Moderation)
            for name in [
                "MarketplaceConfiguration",
                "MarketPlaceOffers",
                "CameraPurchaseOK",
                "ForumsList",
                "Quests",
                "Game2InArenaQueue",
                "CollectibleMintingEnabled",
                "PetInventory",
                "BotInventory",
                "AccountPreferences",
                "JukeboxSongDisks",
                "SlideObjectBundle",
                "Doorbell",
                "FlatAccessDenied",
                "FlatAccessible",
                "ProductOffer",
                "GiftReceiverNotFound",
                "LimitedEditionSoldOut",
                "WiredFurniTransparency",
                "WiredUserVisualizationState",
                "Game2GameDirectoryStatus",
                "Game2WeeklyFriendsLeaderboard",
                "FriendFurniStartConfirmation",
                "SilverBalance",
                "EmeraldBalance",
                "UpdateThread",
                "PostMessage",
                "TradeOpenFailed",
                "NftMarketplaceMakeOfferResult",
                "ShowEnforceRoomCategoryDialog",
                "NoOwnedRoomsAlert",
                "RoomEventCancel",
                "ModeratorCaution",
                "UserNftChatStyles",
            ] {
                assert!(
                    real_info.by_name(Direction::ToClient, name).is_some(),
                    "missing incoming packet {name}"
                );
            }
            for name in [
                "GetMarketplaceOffers",
                "RequestCameraConfiguration",
                "GetForumStats",
                "GetQuests",
                "Game2GameChat",
                "RemoveNftFromTrade",
                "GetPetCommands",
                "PlaceBot",
                "ModMute",
                "SaveWardrobeOutfit",
                "GetCreditsInfo",
                "FollowFriend",
                "RequestFriend",
                "VisitUser",
                "GetItemData",
                "SpinWheelOfFortune",
                "EnterOneWayDoor",
                "GetYoutubeDisplayStatus",
                "SetYoutubeDisplayPlaylist",
                "ControlYoutubeDisplayPlayback",
                "BuildersClubQueryFurniCount",
                "GetDiscordPreferences",
                "SetDiscordPreferences",
                "RecycleItems",
                "RenderRoom",
                "RenderRoomThumbnail",
                "FriendFurniConfirmLock",
                "CancelAllMarketplaceOffers",
                "GetIsBadgeRequestFulfilled",
                "ForwardToRandomCompetitionRoom",
                "PurchaseMintToken",
                "NftStorePurchase",
                "RedeemNftLootBox",
            ] {
                assert!(
                    real_info.by_name(Direction::ToServer, name).is_some(),
                    "missing outgoing packet {name}"
                );
            }
            assert!(named_count >= 1177);
            assert!(real_info.entries().len() >= 1225);
        }
    }

    #[test]
    fn align_with_reference_handles_exact_and_inserted_packets() {
        let ref_table: &[Option<&str>] = &[
            Some("P0"),
            Some("P1"),
            Some("P2"),
            Some("P3"),
            Some("P4"),
            Some("P5"),
            Some("P6"),
            Some("P7"),
        ];

        // Exact match with anchors at (1, "P1") and (5, "P5") aligns prefix, interior, and suffix.
        let exact =
            crate::classic_js_table::align_with_reference(8, ref_table, &[(1, "P1"), (5, "P5")]);
        assert_eq!(
            exact,
            vec![
                (0, "P0"),
                (2, "P2"),
                (3, "P3"),
                (4, "P4"),
                (6, "P6"),
                (7, "P7"),
            ]
        );

        // Simulate a future classic-js build that inserted 2 new packets between P3 and P5
        // (so total length = 10, P0..P3 sit at 0..3, new packets at 4..5, P4..P7 sit at 6..9).
        // Anchors at (1, "P1"), (3, "P3"), (7, "P5"), (9, "P7"):
        // - prefix 0..1 aligns P0
        // - interval (1..3) aligns P2
        // - interval (3..7) has delta 4 != ref delta 2 -> safely skipped (no shifted names!)
        // - interval (7..9) has delta 2 == ref delta 2 -> aligns P6 at index 8!
        let inserted = crate::classic_js_table::align_with_reference(
            10,
            ref_table,
            &[(1, "P1"), (3, "P3"), (7, "P5"), (9, "P7")],
        );
        assert_eq!(inserted, vec![(0, "P0"), (2, "P2"), (8, "P6")]);

        // An out-of-order outlier anchor is discarded by LIS without corrupting neighbors.
        let with_outlier = crate::classic_js_table::align_with_reference(
            8,
            ref_table,
            &[(1, "P1"), (2, "P7"), (5, "P5")],
        );
        assert_eq!(
            with_outlier,
            vec![
                (0, "P0"),
                (2, "P2"),
                (3, "P3"),
                (4, "P4"),
                (6, "P6"),
                (7, "P7"),
            ]
        );
    }

    #[test]
    fn patch_launcher_js_with_options_injects_browser_auto_reload_only_when_enabled() {
        let token = "11".repeat(32);
        let src = r#"var kst="habbo-classic",K1=class{#t=null;connect(e,t){let r=this.resolveUrl(e,t);let a=new WebSocket(r,kst);this.#t=a,a.binaryType="arraybuffer",a.addEventListener("open",()=>{if(a.protocol!==kst){let s="WebSocket subprotocol was not negotiated.";a.close(1002,s);return}})}};var u7e=class{#e=null;#i=null;#n=null;createSocket(){this.#e=new K1}_r036aba9259aca2(e,t){this.#i=e,this.#n=t}get connected(){return this.#e?.connected??!1}};"#;
        let without = patch_launcher_js_with_options(src, &token, false).unwrap();
        assert!(!without.contains("__gAutoReloads"));
        assert!(!without.contains("location.reload()"));
        assert!(without.contains("this.__gW=a"));

        let with = patch_launcher_js_with_options(src, &token, true).unwrap();
        assert!(with.contains("__gAutoReloads"));
        assert!(with.contains("reconnectAfterDisconnect"));
        assert!(with.contains("__gP.location.reload()"));
        assert!(with.contains("habbo_air_host=app"));
        assert!(with.contains("this.__gW=a"));
        assert!(with.contains("new WebSocket(r)"));
        assert!(with.contains("if(!1){"));
    }
}
