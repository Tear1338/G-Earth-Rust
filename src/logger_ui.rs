//! Beginner-friendly packet logger formatting, field decoding, snippet export, presets, and stats.
use eframe::egui;
use gearth_rust::packet::Direction;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedField {
    pub kind: &'static str,
    pub value: String,
    pub is_string: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacketSnapshot {
    pub direction: Direction,
    pub header: u16,
    pub title: String,
    pub expression: String,
    pub fields: Vec<DecodedField>,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldDiffKind {
    Same,
    Changed,
    Added,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldDiffRow {
    pub index: usize,
    pub kind: FieldDiffKind,
    pub left: Option<DecodedField>,
    pub right: Option<DecodedField>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ByteDiffChunk {
    pub offset: usize,
    pub left: Option<u8>,
    pub right: Option<u8>,
    pub changed: bool,
}

pub fn diff_packet_fields(left: &[DecodedField], right: &[DecodedField]) -> Vec<FieldDiffRow> {
    let max_len = left.len().max(right.len());
    let mut rows = Vec::with_capacity(max_len);
    for idx in 0..max_len {
        let l = left.get(idx).cloned();
        let r = right.get(idx).cloned();
        let kind = match (&l, &r) {
            (Some(a), Some(b)) if a == b => FieldDiffKind::Same,
            (Some(_), Some(_)) => FieldDiffKind::Changed,
            (None, Some(_)) => FieldDiffKind::Added,
            (Some(_), None) => FieldDiffKind::Removed,
            (None, None) => FieldDiffKind::Same,
        };
        rows.push(FieldDiffRow {
            index: idx,
            kind,
            left: l,
            right: r,
        });
    }
    rows
}

pub fn diff_packet_bytes(left: &[u8], right: &[u8], limit: usize) -> Vec<ByteDiffChunk> {
    let len = left.len().max(right.len()).min(limit);
    let mut out = Vec::with_capacity(len);
    for offset in 0..len {
        let l = left.get(offset).copied();
        let r = right.get(offset).copied();
        out.push(ByteDiffChunk {
            offset,
            left: l,
            right: r,
            changed: l != r,
        });
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InjectionFavorite {
    pub name: String,
    pub direction: Direction,
    pub expression: String,
}

pub fn parse_injection_favorites(raw: &str) -> Vec<InjectionFavorite> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(trimmed)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.into_iter().take(128) {
        let Some(name) = item
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80)
        else {
            continue;
        };
        let Some(expression) = item
            .get("expression")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty() && s.len() <= 16384)
        else {
            continue;
        };
        let direction = item
            .get("direction")
            .and_then(|v| v.as_str())
            .and_then(|s| Direction::parse(s).ok())
            .unwrap_or(Direction::ToServer);
        out.push(InjectionFavorite {
            name: name.to_owned(),
            direction,
            expression: expression.to_owned(),
        });
    }
    out
}

pub fn serialize_injection_favorites(favorites: &[InjectionFavorite]) -> String {
    let arr: Vec<serde_json::Value> = favorites
        .iter()
        .map(|f| {
            serde_json::json!({
                "name": f.name,
                "direction": f.direction.name(),
                "expression": f.expression,
            })
        })
        .collect();
    serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
}

pub const BUILDER_FIELD_KINDS: &[&str] =
    &["Header", "String", "Int", "Bool", "Short", "Byte", "Long"];

pub fn format_builder_token(kind: &str, value: &str) -> String {
    let trimmed = value.trim();
    match kind {
        "Header" => format!("{{h:{}}}", if trimmed.is_empty() { "0" } else { trimmed }),
        "String" => format!("{{s:\"{}\"}}", escape_double_quoted(value)),
        "Int" => format!("{{i:{}}}", if trimmed.is_empty() { "0" } else { trimmed }),
        "Bool" => {
            let v = if trimmed.eq_ignore_ascii_case("true") || trimmed == "1" {
                "true"
            } else {
                "false"
            };
            format!("{{b:{v}}}")
        }
        "Short" => format!("{{u:{}}}", if trimmed.is_empty() { "0" } else { trimmed }),
        "Byte" => format!(
            "{{byte:{}}}",
            if trimmed.is_empty() { "0" } else { trimmed }
        ),
        "Long" => format!("{{l:{}}}", if trimmed.is_empty() { "0" } else { trimmed }),
        _ => format!("{{s:\"{}\"}}", escape_double_quoted(value)),
    }
}

/// Detect common high-frequency / noisy keepalive & ping packets (Nitro, Flash, HabboCity).
pub fn is_noisy_packet(direction: Direction, header: u16, names: &str) -> bool {
    // HabboCity link control frames (7701..=7705)
    if (7701..=7705).contains(&header) {
        return true;
    }
    // Common Nitro / PRODUCTION-201611291003-338511768 ping/latency/telemetry headers
    let noisy_id = match direction {
        Direction::ToServer => matches!(header, 295 | 215 | 2596 | 170 | 3457),
        Direction::ToClient => matches!(header, 10 | 3928),
    };
    if noisy_id {
        return true;
    }
    if !names.is_empty() {
        let lower = names.to_ascii_lowercase();
        for token in [
            "ping",
            "pong",
            "latency",
            "keepalive",
            "heartbeat",
            "eventtracker",
            "eventlog",
            "clientpong",
            "clientping",
        ] {
            if lower.contains(token) {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggerFilterPreset {
    pub name: String,
    pub query: String,
    pub hide_noisy: bool,
    pub incoming: bool,
    pub outgoing: bool,
    pub hidden_headers: Vec<(Direction, u16)>,
}

pub fn parse_filter_presets(raw: &str) -> Vec<LoggerFilterPreset> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(trimmed)
    else {
        return Vec::new();
    };
    let mut presets = Vec::new();
    for item in items.into_iter().take(64) {
        let Some(name) = item
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 80)
        else {
            continue;
        };
        let query = item
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned();
        let hide_noisy = item
            .get("hide_noisy")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let incoming = item
            .get("incoming")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let outgoing = item
            .get("outgoing")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let mut hidden_headers = Vec::new();
        if let Some(arr) = item.get("hidden_headers").and_then(|v| v.as_array()) {
            for entry in arr.iter().take(256) {
                let dir = entry
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .and_then(|s| Direction::parse(s).ok());
                let header = entry
                    .get("header")
                    .and_then(|v| v.as_u64())
                    .and_then(|n| u16::try_from(n).ok());
                if let (Some(d), Some(h)) = (dir, header) {
                    if !hidden_headers.contains(&(d, h)) {
                        hidden_headers.push((d, h));
                    }
                }
            }
        }
        presets.push(LoggerFilterPreset {
            name: name.to_owned(),
            query,
            hide_noisy,
            incoming,
            outgoing,
            hidden_headers,
        });
    }
    presets
}

pub fn serialize_filter_presets(presets: &[LoggerFilterPreset]) -> String {
    let arr: Vec<serde_json::Value> = presets
        .iter()
        .map(|p| {
            let hidden: Vec<serde_json::Value> = p
                .hidden_headers
                .iter()
                .map(|(d, h)| serde_json::json!({ "direction": d.name(), "header": h }))
                .collect();
            serde_json::json!({
                "name": p.name,
                "query": p.query,
                "hide_noisy": p.hide_noisy,
                "incoming": p.incoming,
                "outgoing": p.outgoing,
                "hidden_headers": hidden,
            })
        })
        .collect();
    serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
}

pub fn format_hidden_headers_setting(hidden: &HashSet<(Direction, u16)>) -> String {
    let mut sorted: Vec<_> = hidden.iter().copied().collect();
    sorted.sort_by(|a, b| (a.0.name(), a.1).cmp(&(b.0.name(), b.1)));
    let arr: Vec<serde_json::Value> = sorted
        .into_iter()
        .map(|(d, h)| serde_json::json!({ "direction": d.name(), "header": h }))
        .collect();
    serde_json::to_string(&arr).unwrap_or_else(|_| "[]".into())
}

pub fn parse_hidden_headers_setting(raw: &str) -> HashSet<(Direction, u16)> {
    let mut set = HashSet::new();
    let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(raw.trim())
    else {
        return set;
    };
    for entry in items.into_iter().take(512) {
        let dir = entry
            .get("direction")
            .and_then(|v| v.as_str())
            .and_then(|s| Direction::parse(s).ok());
        let header = entry
            .get("header")
            .and_then(|v| v.as_u64())
            .and_then(|n| u16::try_from(n).ok());
        if let (Some(d), Some(h)) = (dir, header) {
            set.insert((d, h));
        }
    }
    set
}

fn python_field_literal(field: &DecodedField) -> String {
    match field.kind {
        "Bool" => {
            if field.value.eq_ignore_ascii_case("true") {
                "True".into()
            } else {
                "False".into()
            }
        }
        _ => field.value.clone(),
    }
}

fn java_field_literal(field: &DecodedField) -> String {
    match field.kind {
        "Byte" => format!("(byte) {}", field.value),
        "Short" => format!("(short) {}", field.value),
        "Long" => format!("{}L", field.value),
        "Float" => format!("{}f", field.value),
        _ => field.value.clone(),
    }
}

fn escape_double_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Generate a ready-to-use G-Python snippet for a logged packet.
pub fn to_gpython_snippet(
    direction: Direction,
    header: u16,
    name: Option<&str>,
    expression: &str,
    fields: &[DecodedField],
) -> String {
    let primary_name = name
        .and_then(|n| n.split(" / ").next())
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let header_arg = match primary_name {
        Some(n) => format!("\"{}\"", escape_double_quoted(n)),
        None => header.to_string(),
    };
    let (send_fn, dir_const, dir_label) = match direction {
        Direction::ToServer => ("send_to_server", "Direction.TO_SERVER", "TOSERVER"),
        Direction::ToClient => ("send_to_client", "Direction.TO_CLIENT", "TOCLIENT"),
    };
    let title = primary_name
        .map(|n| format!("{n} (ID {header})"))
        .unwrap_or_else(|| format!("ID {header}"));
    let mut args = vec![header_arg.clone()];
    for f in fields {
        args.push(python_field_literal(f));
    }
    let build_line = if !fields.is_empty() || !expression.contains("{hex:") {
        format!("packet = HPacket({})", args.join(", "))
    } else {
        format!(
            "packet = HPacket.from_string(\"{}\")",
            escape_double_quoted(expression)
        )
    };
    format!(
        "from g_python.hpacket import HPacket\nfrom g_python.hdirection import Direction\n\n# {title} - {dir_label}\n{build_line}\next.{send_fn}(packet)\n\n# Intercept:\n# def on_packet(message):\n#     packet = message.packet\n# ext.intercept({dir_const}, on_packet, {header_arg})"
    )
}

/// Generate a ready-to-use G-Earth Java API snippet for a logged packet.
pub fn to_java_snippet(
    direction: Direction,
    header: u16,
    name: Option<&str>,
    expression: &str,
    fields: &[DecodedField],
) -> String {
    let primary_name = name
        .and_then(|n| n.split(" / ").next())
        .map(str::trim)
        .filter(|n| !n.is_empty());
    let (send_fn, dir_enum, dir_label) = match direction {
        Direction::ToServer => ("sendToServer", "HMessage.Direction.TOSERVER", "TOSERVER"),
        Direction::ToClient => ("sendToClient", "HMessage.Direction.TOCLIENT", "TOCLIENT"),
    };
    let title = primary_name
        .map(|n| format!("{n} (ID {header})"))
        .unwrap_or_else(|| format!("ID {header}"));
    let build_line = if !fields.is_empty() || !expression.contains("{hex:") {
        let mut args = Vec::new();
        if let Some(n) = primary_name {
            args.push(format!("\"{}\"", escape_double_quoted(n)));
            args.push(dir_enum.to_owned());
        } else {
            args.push(header.to_string());
        }
        for f in fields {
            args.push(java_field_literal(f));
        }
        format!("HPacket packet = new HPacket({});", args.join(", "))
    } else {
        format!(
            "HPacket packet = new HPacket(\"{}\");",
            escape_double_quoted(expression)
        )
    };
    let intercept_target = match primary_name {
        Some(n) => format!("\"{}\"", escape_double_quoted(n)),
        None => header.to_string(),
    };
    format!(
        "// {title} - {dir_label}\n{build_line}\n{send_fn}(packet);\n\n// Intercept:\n// intercept({dir_enum}, {intercept_target}, hMessage -> {{\n//     HPacket p = hMessage.getPacket();\n// }});"
    )
}

/// Lightweight rolling statistics for the Packet Logger (packets/sec + top headers).
#[derive(Default)]
pub struct LoggerStats {
    recent: VecDeque<(Instant, Direction)>,
    counts: HashMap<(Direction, u16), u64>,
    pub total_in: u64,
    pub total_out: u64,
    started_at: Option<Instant>,
}

impl LoggerStats {
    const WINDOW: Duration = Duration::from_secs(5);

    pub fn record(&mut self, direction: Direction, header: u16, now: Instant) {
        if self.started_at.is_none() {
            self.started_at = Some(now);
        }
        self.prune(now);
        if self.recent.len() >= 10_000 {
            self.recent.pop_front();
        }
        self.recent.push_back((now, direction));
        *self.counts.entry((direction, header)).or_insert(0) += 1;
        match direction {
            Direction::ToClient => self.total_in = self.total_in.saturating_add(1),
            Direction::ToServer => self.total_out = self.total_out.saturating_add(1),
        }
    }

    fn prune(&mut self, now: Instant) {
        while self
            .recent
            .front()
            .is_some_and(|(ts, _)| now.saturating_duration_since(*ts) > Self::WINDOW)
        {
            self.recent.pop_front();
        }
    }

    /// Returns `(total_per_sec, incoming_per_sec, outgoing_per_sec)` over the rolling 5s window.
    pub fn rates(&mut self, now: Instant) -> (f64, f64, f64) {
        self.prune(now);
        if self.recent.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        let elapsed = self
            .started_at
            .map(|start| now.saturating_duration_since(start).as_secs_f64())
            .unwrap_or(5.0)
            .clamp(1.0, Self::WINDOW.as_secs_f64());
        let mut inc = 0usize;
        let mut out = 0usize;
        for (_, dir) in &self.recent {
            match dir {
                Direction::ToClient => inc += 1,
                Direction::ToServer => out += 1,
            }
        }
        let total = (inc + out) as f64 / elapsed;
        (total, inc as f64 / elapsed, out as f64 / elapsed)
    }

    pub fn top_headers(&self, limit: usize) -> Vec<(Direction, u16, u64)> {
        let mut items: Vec<_> = self
            .counts
            .iter()
            .map(|(&(dir, header), &count)| (dir, header, count))
            .collect();
        items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
        items.truncate(limit);
        items
    }

    pub fn reset(&mut self) {
        self.recent.clear();
        self.counts.clear();
        self.total_in = 0;
        self.total_out = 0;
        self.started_at = None;
    }
}

/// Extract typed payload fields from a G-Earth structured/predicted expression.
/// Example: `{out:Chat}{s:"hello"}{i:0}{b:true}` -> `[String("hello"), Int("0"), Bool("true")]`.
pub fn parse_expression_fields(expr: &str) -> Vec<DecodedField> {
    let mut fields = Vec::new();
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() && fields.len() < 64 {
        if bytes[i] != b'{' {
            i += 1;
            continue;
        }
        i += 1;
        let start = i;
        let mut in_quotes = false;
        let mut escaped = false;
        while i < bytes.len() {
            let b = bytes[i];
            if in_quotes {
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    in_quotes = false;
                }
            } else if b == b'"' {
                in_quotes = true;
            } else if b == b'}' {
                break;
            }
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'}' {
            break;
        }
        let token = &expr[start..i];
        i += 1;

        if let Some((tag, raw_val)) = token.split_once(':') {
            let tag = tag.trim();
            let val = raw_val.trim();
            match tag {
                "out" | "in" | "h" | "id" => {}
                "s" => fields.push(DecodedField {
                    kind: "Texte",
                    value: val.to_owned(),
                    is_string: true,
                }),
                "i" => fields.push(DecodedField {
                    kind: "Int",
                    value: val.to_owned(),
                    is_string: false,
                }),
                "u" => fields.push(DecodedField {
                    kind: "Short",
                    value: val.to_owned(),
                    is_string: false,
                }),
                "l" => fields.push(DecodedField {
                    kind: "Long",
                    value: val.to_owned(),
                    is_string: false,
                }),
                "b" => {
                    let kind = if val == "true" || val == "false" {
                        "Bool"
                    } else {
                        "Byte"
                    };
                    fields.push(DecodedField {
                        kind,
                        value: val.to_owned(),
                        is_string: false,
                    });
                }
                "B" => fields.push(DecodedField {
                    kind: "Bool",
                    value: val.to_owned(),
                    is_string: false,
                }),
                "d" => fields.push(DecodedField {
                    kind: "Double",
                    value: val.to_owned(),
                    is_string: false,
                }),
                "f" => fields.push(DecodedField {
                    kind: "Float",
                    value: val.to_owned(),
                    is_string: false,
                }),
                _ => {}
            }
        }
    }
    fields
}

/// Format an epoch millisecond timestamp as readable `HH:MM:SS.mmm` (UTC).
pub fn format_clock_time(timestamp_ms: u64) -> String {
    let total_secs = timestamp_ms / 1000;
    let ms = timestamp_ms % 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = (total_secs / 3600) % 24;
    format!("{hours:02}:{mins:02}:{secs:02}.{ms:03}")
}

/// High-level functional category for Readable mode badges and 1-click filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PacketCategory {
    All,
    Chat,
    Movement,
    Room,
    Furni,
    Inventory,
    Friends,
    Trade,
    Catalog,
    Profile,
    System,
    Other,
}

/// Ordered category pills displayed in the Readable mode filter strip.
pub const FILTER_CATEGORIES: [PacketCategory; 12] = [
    PacketCategory::All,
    PacketCategory::Chat,
    PacketCategory::Movement,
    PacketCategory::Room,
    PacketCategory::Furni,
    PacketCategory::Inventory,
    PacketCategory::Friends,
    PacketCategory::Trade,
    PacketCategory::Catalog,
    PacketCategory::Profile,
    PacketCategory::System,
    PacketCategory::Other,
];

impl PacketCategory {
    pub fn label(self, french: bool) -> &'static str {
        match (self, french) {
            (Self::All, true) => "Tous",
            (Self::All, false) => "All",
            (Self::Chat, _) => "Chat",
            (Self::Movement, true) => "Mouvement",
            (Self::Movement, false) => "Move",
            (Self::Room, true) => "Salle",
            (Self::Room, false) => "Room",
            (Self::Furni, true) => "Mobis",
            (Self::Furni, false) => "Furni",
            (Self::Inventory, true) => "Inventaire",
            (Self::Inventory, false) => "Inventory",
            (Self::Friends, true) => "Amis",
            (Self::Friends, false) => "Friends",
            (Self::Trade, true) => "Troc",
            (Self::Trade, false) => "Trade",
            (Self::Catalog, true) => "Boutique",
            (Self::Catalog, false) => "Shop",
            (Self::Profile, true) => "Profil",
            (Self::Profile, false) => "Profile",
            (Self::System, true) => "Système",
            (Self::System, false) => "System",
            (Self::Other, true) => "Autre",
            (Self::Other, false) => "Other",
        }
    }

    pub fn badge_colors(self, dark: bool) -> (egui::Color32, egui::Color32) {
        if dark {
            match self {
                Self::All => (egui::Color32::from_rgb(76, 86, 106), egui::Color32::WHITE),
                Self::Chat => (
                    egui::Color32::from_rgb(28, 108, 72),
                    egui::Color32::from_rgb(225, 250, 236),
                ),
                Self::Movement => (
                    egui::Color32::from_rgb(24, 106, 128),
                    egui::Color32::from_rgb(218, 246, 255),
                ),
                Self::Room => (
                    egui::Color32::from_rgb(92, 68, 148),
                    egui::Color32::from_rgb(236, 228, 255),
                ),
                Self::Furni => (
                    egui::Color32::from_rgb(142, 86, 24),
                    egui::Color32::from_rgb(255, 238, 214),
                ),
                Self::Inventory => (
                    egui::Color32::from_rgb(112, 82, 42),
                    egui::Color32::from_rgb(250, 236, 215),
                ),
                Self::Friends => (
                    egui::Color32::from_rgb(138, 48, 96),
                    egui::Color32::from_rgb(255, 226, 242),
                ),
                Self::Trade => (
                    egui::Color32::from_rgb(132, 102, 18),
                    egui::Color32::from_rgb(255, 244, 204),
                ),
                Self::Catalog => (
                    egui::Color32::from_rgb(38, 86, 148),
                    egui::Color32::from_rgb(222, 238, 255),
                ),
                Self::Profile => (
                    egui::Color32::from_rgb(74, 96, 132),
                    egui::Color32::from_rgb(228, 238, 252),
                ),
                Self::System => (
                    egui::Color32::from_rgb(72, 76, 86),
                    egui::Color32::from_rgb(222, 226, 234),
                ),
                Self::Other => (
                    egui::Color32::from_rgb(64, 66, 74),
                    egui::Color32::from_rgb(206, 210, 218),
                ),
            }
        } else {
            match self {
                Self::All => (
                    egui::Color32::from_rgb(216, 224, 236),
                    egui::Color32::from_rgb(32, 44, 64),
                ),
                Self::Chat => (
                    egui::Color32::from_rgb(212, 242, 224),
                    egui::Color32::from_rgb(16, 94, 52),
                ),
                Self::Movement => (
                    egui::Color32::from_rgb(210, 239, 248),
                    egui::Color32::from_rgb(14, 88, 112),
                ),
                Self::Room => (
                    egui::Color32::from_rgb(232, 222, 252),
                    egui::Color32::from_rgb(78, 44, 142),
                ),
                Self::Furni => (
                    egui::Color32::from_rgb(252, 232, 206),
                    egui::Color32::from_rgb(138, 72, 10),
                ),
                Self::Inventory => (
                    egui::Color32::from_rgb(245, 233, 216),
                    egui::Color32::from_rgb(106, 70, 26),
                ),
                Self::Friends => (
                    egui::Color32::from_rgb(252, 220, 238),
                    egui::Color32::from_rgb(138, 28, 86),
                ),
                Self::Trade => (
                    egui::Color32::from_rgb(252, 241, 198),
                    egui::Color32::from_rgb(122, 86, 6),
                ),
                Self::Catalog => (
                    egui::Color32::from_rgb(218, 234, 254),
                    egui::Color32::from_rgb(20, 72, 146),
                ),
                Self::Profile => (
                    egui::Color32::from_rgb(224, 234, 248),
                    egui::Color32::from_rgb(42, 68, 108),
                ),
                Self::System => (
                    egui::Color32::from_rgb(228, 231, 238),
                    egui::Color32::from_rgb(62, 68, 80),
                ),
                Self::Other => (
                    egui::Color32::from_rgb(234, 236, 240),
                    egui::Color32::from_rgb(82, 86, 96),
                ),
            }
        }
    }
}

/// Human-friendly explanation and known parameter labels for a packet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PacketExplanation {
    pub category: PacketCategory,
    pub description: String,
    pub field_names: &'static [&'static str],
}

struct KnownPacketMeta {
    category: PacketCategory,
    desc_fr: &'static str,
    desc_en: &'static str,
    fields_fr: &'static [&'static str],
    fields_en: &'static [&'static str],
}

fn primary_packet_name(names: &str) -> &str {
    names
        .split("][")
        .next()
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .trim()
}

fn normalize_packet_name(raw: &str) -> String {
    let mut s: String = primary_packet_name(raw)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    for suffix in [
        "messagecomposer",
        "messageevent",
        "composer",
        "event",
        "packet",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            if stripped.len() >= 3 {
                s = stripped.to_owned();
                break;
            }
        }
    }
    s
}

fn humanize_packet_name(raw: &str) -> String {
    let primary = primary_packet_name(raw);
    let trimmed = primary
        .strip_suffix("MessageComposer")
        .or_else(|| primary.strip_suffix("MessageEvent"))
        .or_else(|| primary.strip_suffix("Composer"))
        .or_else(|| primary.strip_suffix("Event"))
        .unwrap_or(primary);
    let mut out = String::with_capacity(trimmed.len() + 6);
    let mut prev_lower = false;
    for ch in trimmed.chars() {
        if ch == '_' || ch == '-' {
            out.push(' ');
            prev_lower = false;
            continue;
        }
        if ch.is_ascii_uppercase() && prev_lower {
            out.push(' ');
        }
        out.push(ch);
        prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    out.trim().to_owned()
}

fn lookup_known_packet(direction: Direction, norm: &str) -> Option<KnownPacketMeta> {
    use PacketCategory::*;
    let m = |category, desc_fr, desc_en, fields_fr, fields_en| {
        Some(KnownPacketMeta {
            category,
            desc_fr,
            desc_en,
            fields_fr,
            fields_en,
        })
    };
    match norm {
        // ---- Chat ----
        "chat" if direction == Direction::ToServer => m(
            Chat,
            "Envoie un message dans le chat de la salle",
            "Sends a chat message in the room",
            &["Message", "Bulle", "Tracking"],
            &["Message", "Style", "Tracking"],
        ),
        "chat" => m(
            Chat,
            "Un joueur parle dans le chat de la salle",
            "A user speaks in room chat",
            &["AvatarIdx", "Message", "Geste", "Bulle"],
            &["AvatarIdx", "Message", "Gesture", "Style"],
        ),
        "shout" if direction == Direction::ToServer => m(
            Chat,
            "Crie un message en gras dans la salle",
            "Shouts a bold message in the room",
            &["Message", "Bulle"],
            &["Message", "Style"],
        ),
        "shout" => m(
            Chat,
            "Un joueur crie un message dans la salle",
            "A user shouts a message in the room",
            &["AvatarIdx", "Message", "Geste", "Bulle"],
            &["AvatarIdx", "Message", "Gesture", "Style"],
        ),
        "whisper" if direction == Direction::ToServer => m(
            Chat,
            "Murmure un message privé à un joueur dans la salle",
            "Whispers a private message to a user in the room",
            &["Destinataire + Message", "Bulle"],
            &["Target + Message", "Style"],
        ),
        "whisper" => m(
            Chat,
            "Un joueur murmure dans la salle",
            "A user whispers in the room",
            &["AvatarIdx", "Message", "Geste", "Bulle"],
            &["AvatarIdx", "Message", "Gesture", "Style"],
        ),
        "starttyping" => m(
            Chat,
            "Affiche la bulle d'écriture au-dessus de ton avatar",
            "Shows the typing bubble above your avatar",
            &[],
            &[],
        ),
        "canceltyping" => m(
            Chat,
            "Retire la bulle d'écriture de ton avatar",
            "Hides the typing bubble from your avatar",
            &[],
            &[],
        ),
        "usertyping" => m(
            Chat,
            "Indique qu'un joueur commence ou arrête d'écrire",
            "Indicates a user started or stopped typing",
            &["AvatarIdx", "Écrit"],
            &["AvatarIdx", "Typing"],
        ),
        "floodcontrol" => m(
            Chat,
            "Délai anti-flood actif avant de pouvoir reparler",
            "Chat flood cooldown active before speaking again",
            &["Secondes"],
            &["Seconds"],
        ),
        "habbobroadcast" | "motdnotification" | "notificationdialog" | "genericalert" => m(
            Chat,
            "Affiche une alerte ou notification de l'hôtel",
            "Displays a hotel alert or notification",
            &["Message"],
            &["Message"],
        ),

        // ---- Movement / Avatar ----
        "moveavatar" => m(
            Movement,
            "Déplace ton avatar vers la case (X, Y)",
            "Walks your avatar to tile (X, Y)",
            &["X", "Y"],
            &["X", "Y"],
        ),
        "lookto" => m(
            Movement,
            "Tourne la tête de ton avatar vers la case (X, Y)",
            "Turns your avatar to face tile (X, Y)",
            &["X", "Y"],
            &["X", "Y"],
        ),
        "dance" => m(
            Movement,
            "Démarre ou arrête une danse",
            "Starts or stops dancing",
            &["DanseId"],
            &["DanceId"],
        ),
        "sign" => m(
            Movement,
            "Affiche une pancarte au-dessus de ton avatar",
            "Holds up a hand sign above your avatar",
            &["PanneauId"],
            &["SignId"],
        ),
        "changeposture" => m(
            Movement,
            "Change la posture de ton avatar (assis / debout)",
            "Changes your avatar posture (sit / stand)",
            &["Posture"],
            &["Posture"],
        ),
        "avatarexpression" | "wave" => m(
            Movement,
            "Joue une expression d'avatar (salut, bisou, rire…)",
            "Plays an avatar expression (wave, kiss, laugh…)",
            &["ActionId"],
            &["ActionId"],
        ),
        "userupdate" => m(
            Movement,
            "Met à jour la position, direction et posture des avatars",
            "Updates avatar positions, directions and stances",
            &["Nombre"],
            &["Count"],
        ),
        "users" => m(
            Movement,
            "Liste des joueurs, bots et animaux présents dans la salle",
            "Lists users, bots and pets present in the room",
            &["Nombre"],
            &["Count"],
        ),
        "userremove" => m(
            Movement,
            "Un joueur ou bot quitte la salle",
            "A user or bot leaves the room",
            &["AvatarIdx"],
            &["AvatarIdx"],
        ),
        "userchange" => m(
            Movement,
            "Met à jour le look, la mission ou le score d'un avatar",
            "Updates an avatar's look, motto or achievement score",
            &["AvatarIdx", "Look", "Genre", "Mission", "Score"],
            &["AvatarIdx", "Figure", "Gender", "Motto", "Score"],
        ),
        "sleep" => m(
            Movement,
            "Active ou désactive l'état inactif (Zzz / AFK) d'un avatar",
            "Updates an avatar's idle (Zzz / AFK) state",
            &["AvatarIdx", "Inactif"],
            &["AvatarIdx", "Idle"],
        ),
        "carryobject" | "passhanditem" | "drophanditem" => m(
            Movement,
            "Prend, passe ou lâche un objet en main (boisson, etc.)",
            "Carries, passes or drops a hand item",
            &["AvatarIdx", "ObjetId"],
            &["AvatarIdx", "ItemId"],
        ),
        "avatareffect" | "avatarselectedeffect" | "avataractivateeffect" | "useeffect" => m(
            Movement,
            "Active ou change l'effet visuel sur un avatar",
            "Activates or changes an avatar effect",
            &["EffetId"],
            &["EffectId"],
        ),
        "respectuser" => m(
            Movement,
            "Envoie un respect à un joueur",
            "Gives respect to a user",
            &["UserId"],
            &["UserId"],
        ),

        // ---- Room ----
        "openflatconnection" => m(
            Room,
            "Entre dans une salle (avec mot de passe optionnel)",
            "Enters a room (with optional password)",
            &["RoomId", "Mot de passe"],
            &["RoomId", "Password"],
        ),
        "getguestroom" => m(
            Room,
            "Demande les informations d'une salle",
            "Requests room information",
            &["RoomId", "Entrer", "Transfert"],
            &["RoomId", "Enter", "Forward"],
        ),
        "getguestroomresult" => m(
            Room,
            "Détails de la salle (nom, propriétaire, visiteurs, tags…)",
            "Detailed room information (name, owner, visitors, tags…)",
            &["Entrer", "RoomId", "Nom"],
            &["Enter", "RoomId", "Name"],
        ),
        "roomready" => m(
            Room,
            "La salle est prête à être chargée par le client",
            "Room is ready for the client to load",
            &["Modèle", "RoomId"],
            &["Model", "RoomId"],
        ),
        "getroomentrydata" => m(
            Room,
            "Demande le plan, les mobis et les joueurs de la salle",
            "Requests room layout, furni and users",
            &[],
            &[],
        ),
        "roomentryinfo" => m(
            Room,
            "Confirme ton entrée dans la salle et tes droits proprio",
            "Confirms room entry and whether you own the room",
            &["RoomId", "Propriétaire"],
            &["RoomId", "IsOwner"],
        ),
        "heightmap" | "floorheightmap" => m(
            Room,
            "Plan et altitudes des cases de la salle",
            "Room floor layout and tile heights",
            &[],
            &[],
        ),
        "roomvisualizationsettings" => m(
            Room,
            "Réglages visuels des murs et sols de la salle",
            "Room wall and floor thickness visualization settings",
            &["Murs cachés", "Épaisseur mur", "Épaisseur sol"],
            &["HideWalls", "WallThickness", "FloorThickness"],
        ),
        "roomproperty" => m(
            Room,
            "Décoration de la salle (papier peint, sol ou paysage)",
            "Room decoration (wallpaper, floor or landscape)",
            &["Type", "Valeur"],
            &["Key", "Value"],
        ),
        "quit" | "desktopview" | "closeroom" => m(
            Room,
            "Quitte la salle et retourne à la vue hôtel",
            "Leaves the room back to hotel view",
            &[],
            &[],
        ),
        "doorbell" | "letuserin" => m(
            Room,
            "Sonnette de salle (demande ou autorisation d'entrée)",
            "Room doorbell (knock or grant entry)",
            &["Pseudo", "Autorisé"],
            &["Username", "Allowed"],
        ),
        "kickuser" | "banuser" | "muteuser" | "muteallinroom" => m(
            Room,
            "Modération de salle (expulser, bannir ou rendre muet)",
            "Room moderation action (kick, ban or mute)",
            &["UserId"],
            &["UserId"],
        ),
        "assignrights"
        | "removerights"
        | "youarecontroller"
        | "youarenotcontroller"
        | "youareowner" => m(
            Room,
            "Gestion des droits d'accréditation dans la salle",
            "Room rights and controller permissions",
            &["Niveau / UserId"],
            &["Level / UserId"],
        ),
        "getroomsettings" | "saveroomsettings" | "roomsettingsdata" | "roomsettingssaved" => m(
            Room,
            "Lecture ou sauvegarde des paramètres de la salle",
            "Reads or saves room settings",
            &["RoomId"],
            &["RoomId"],
        ),
        "roomrating" | "rateflat" => m(
            Room,
            "Note / vote de la salle",
            "Room rating / vote",
            &["Note"],
            &["Score"],
        ),
        "createflat" | "flatcreated" => m(
            Room,
            "Création d'une nouvelle salle",
            "Creates a new room",
            &["Nom", "Description", "Modèle"],
            &["Name", "Description", "Model"],
        ),
        "openwired" | "updatetrigger" | "updateaction" | "updatecondition" | "wiredopen"
        | "wiredsaved" => m(
            Room,
            "Ouverture ou sauvegarde d'un bloc Wired",
            "Opens or saves a Wired block configuration",
            &["MobiId"],
            &["FurniId"],
        ),

        // ---- Furni ----
        "flooritems" | "objects" => m(
            Furni,
            "Liste complète des mobis au sol dans la salle",
            "Full list of floor furniture in the room",
            &[],
            &[],
        ),
        "wallitems" | "items" => m(
            Furni,
            "Liste complète des mobis muraux dans la salle",
            "Full list of wall items in the room",
            &[],
            &[],
        ),
        "objectadd" => m(
            Furni,
            "Un mobi au sol vient d'être posé dans la salle",
            "A floor furni item was placed in the room",
            &["MobiId", "SpriteId", "X", "Y", "Rotation"],
            &["FurniId", "SpriteId", "X", "Y", "Rotation"],
        ),
        "objectupdate" => m(
            Furni,
            "Un mobi au sol est déplacé, tourné ou modifié",
            "A floor furni item was moved, rotated or updated",
            &["MobiId", "SpriteId", "X", "Y", "Rotation"],
            &["FurniId", "SpriteId", "X", "Y", "Rotation"],
        ),
        "objectremove" => m(
            Furni,
            "Un mobi au sol est retiré ou ramassé de la salle",
            "A floor furni item was removed or picked up",
            &["MobiId"],
            &["FurniId"],
        ),
        "objectdataupdate" | "objectsdataupdate" => m(
            Furni,
            "L'état visuel d'un mobi change (allumé, ouvert, valeur…)",
            "A furni item's visual state changes",
            &["MobiId", "État"],
            &["FurniId", "State"],
        ),
        "itemadd" | "itemupdate" | "itemremove" => m(
            Furni,
            "Ajout, déplacement ou retrait d'un mobi mural",
            "Wall item added, updated or removed",
            &["MobiId"],
            &["FurniId"],
        ),
        "placeobject" => m(
            Furni,
            "Pose un mobi de ton inventaire dans la salle",
            "Places a furni item from inventory into the room",
            &["Placement"],
            &["Placement"],
        ),
        "moveobject" => m(
            Furni,
            "Déplace ou tourne un mobi au sol",
            "Moves or rotates a floor furni item",
            &["MobiId", "X", "Y", "Rotation"],
            &["FurniId", "X", "Y", "Rotation"],
        ),
        "movewallitem" => m(
            Furni,
            "Déplace un mobi mural",
            "Moves a wall item",
            &["MobiId", "Position"],
            &["FurniId", "Position"],
        ),
        "pickupobject" => m(
            Furni,
            "Ramasse un mobi dans ton inventaire",
            "Picks up a furni item to your inventory",
            &["Type", "MobiId"],
            &["Type", "FurniId"],
        ),
        "usefurniture" | "toggleflooritem" | "usewallitem" => m(
            Furni,
            "Interagit avec un mobi (double-clic / bascule)",
            "Interacts with / toggles a furni item",
            &["MobiId", "État"],
            &["FurniId", "State"],
        ),
        "throwdice" | "diceoff" => m(
            Furni,
            "Lance ou éteint un dé",
            "Rolls or turns off a dice",
            &["MobiId"],
            &["FurniId"],
        ),
        "spinwheeloffortune" => m(
            Furni,
            "Fait tourner une roue de la fortune",
            "Spins a wheel of fortune",
            &["MobiId"],
            &["FurniId"],
        ),
        "slideobjectbundle" => m(
            Furni,
            "Mouvement sur roller (avatar ou mobi)",
            "Roller slide movement (avatar or furni)",
            &["DeX", "DeY", "VersX", "VersY"],
            &["FromX", "FromY", "ToX", "ToY"],
        ),
        "setobjectdata"
        | "setcustomstackingheight"
        | "setmannequinfigure"
        | "setmannequinname"
        | "openpresent" => m(
            Furni,
            "Action ou configuration spéciale d'un mobi",
            "Special furni action or configuration",
            &["MobiId"],
            &["FurniId"],
        ),

        // ---- Inventory ----
        "requestfurniinventory"
        | "furnilist"
        | "furnilistaddorupdate"
        | "furnilistremove"
        | "furnilistinvalidate" => m(
            Inventory,
            "Charge ou met à jour ton inventaire de mobis",
            "Loads or updates your furni inventory",
            &[],
            &[],
        ),
        "getbadges" | "badges" | "setactivatedbadges" | "getselectedbadges" => m(
            Inventory,
            "Charge ou équipe tes badges",
            "Loads or equips badges",
            &[],
            &[],
        ),
        "unseenitems" | "resetunseenitems" => m(
            Inventory,
            "Notification d'objets nouvellement reçus (pastille rouge)",
            "Newly received unseen items notification",
            &[],
            &[],
        ),
        "getbotinventory" | "botinventory" | "getpetinventory" | "petinventory" => m(
            Inventory,
            "Inventaire des bots ou animaux",
            "Bot or pet inventory",
            &[],
            &[],
        ),

        // ---- Friends / Messenger ----
        "messengerinit" | "friendlistfragment" | "friendlistupdate" => m(
            Friends,
            "Initialise ou met à jour la liste d'amis (en ligne / statut)",
            "Initializes or updates the friend list (online / status)",
            &[],
            &[],
        ),
        "sendmsg" => m(
            Friends,
            "Envoie un message privé (console) à un ami",
            "Sends a private console message to a friend",
            &["AmiId", "Message"],
            &["FriendId", "Message"],
        ),
        "newconsole" => m(
            Friends,
            "Reçoit un message privé (console) d'un ami",
            "Receives a private console message from a friend",
            &["AmiId", "Message", "Depuis(s)"],
            &["FriendId", "Message", "Age(s)"],
        ),
        "followfriend" => m(
            Friends,
            "Rejoint la salle où se trouve un ami",
            "Follows a friend into their room",
            &["AmiId"],
            &["FriendId"],
        ),
        "sendroominvite" | "roominvite" => m(
            Friends,
            "Envoie ou reçoit une invitation dans une salle",
            "Sends or receives a room invite",
            &["AmiId", "Message"],
            &["FriendId", "Message"],
        ),
        "requestfriend" | "acceptfriend" | "declinefriend" | "removefriend"
        | "newfriendrequest" | "friendrequests" | "getfriendrequests" => m(
            Friends,
            "Gestion des demandes d'amis",
            "Friend request management",
            &["Joueur"],
            &["User"],
        ),
        "habbosearch" | "habbosearchresult" => m(
            Friends,
            "Recherche un joueur par pseudo",
            "Searches for a player by username",
            &["Recherche"],
            &["Query"],
        ),

        // ---- Trade ----
        "opentrading" | "tradingopen" => m(
            Trade,
            "Ouvre une session de troc avec un joueur",
            "Opens a trade session with a player",
            &["AvatarIdx"],
            &["AvatarIdx"],
        ),
        "additemtotrade" | "additemstotrade" | "removeitemfromtrade" | "tradingitemlist" => m(
            Trade,
            "Ajoute, retire ou liste les mobis proposés en troc",
            "Adds, removes or lists items in the trade",
            &["MobiId"],
            &["FurniId"],
        ),
        "accepttrading" | "unaccepttrading" | "tradingaccept" => m(
            Trade,
            "Accepte ou retire l'accord sur l'offre de troc",
            "Accepts or unaccepts the trade offer",
            &[],
            &[],
        ),
        "confirmaccepttrading" | "tradingconfirmation" | "tradingcompleted" => m(
            Trade,
            "Confirmation finale et validation du troc",
            "Final trade confirmation and completion",
            &[],
            &[],
        ),
        "closetrading" | "tradingclose" | "tradingnotopen" => m(
            Trade,
            "Ferme ou annule la fenêtre de troc",
            "Closes or cancels the trade window",
            &[],
            &[],
        ),

        // ---- Catalog / Economy ----
        "getcatalogindex" | "catalogindex" => m(
            Catalog,
            "Charge l'arborescence des catégories de la boutique",
            "Loads the catalog category tree",
            &["Mode"],
            &["Mode"],
        ),
        "getcatalogpage" | "catalogpage" => m(
            Catalog,
            "Ouvre une page précise de la boutique",
            "Opens a specific catalog page",
            &["PageId", "OffreId", "Mode"],
            &["PageId", "OfferId", "Mode"],
        ),
        "purchasefromcatalog" => m(
            Catalog,
            "Achète un article dans la boutique",
            "Purchases an item from the catalog",
            &["PageId", "OffreId", "Extra", "Quantité"],
            &["PageId", "OfferId", "Extra", "Amount"],
        ),
        "purchaseok" | "purchaseerror" | "purchasenotallowed" => m(
            Catalog,
            "Résultat de l'achat en boutique",
            "Catalog purchase result",
            &[],
            &[],
        ),
        "creditbalance" | "getcreditsinfo" => m(
            Catalog,
            "Solde de crédits de ton compte",
            "Account credits balance",
            &["Crédits"],
            &["Credits"],
        ),
        "activitypoints" | "habboactivitypointnotification" => m(
            Catalog,
            "Solde de duckets, diamants et points d'activité",
            "Duckets, diamonds and activity points balance",
            &[],
            &[],
        ),
        "scrsenduserinfo" | "clubstatus" | "gethabboclubextendoffer" => m(
            Catalog,
            "Statut d'abonnement Habbo Club (HC)",
            "Habbo Club (HC) membership status",
            &[],
            &[],
        ),

        // ---- Profile / Quests / Achievements ----
        "inforetrieve" | "userobject" => m(
            Profile,
            "Charge ton profil (ID, pseudo, look, mission)",
            "Loads your profile (ID, username, look, motto)",
            &["UserId", "Pseudo", "Look", "Genre", "Mission"],
            &["UserId", "Username", "Figure", "Gender", "Motto"],
        ),
        "getextendedprofile" | "extendedprofile" => m(
            Profile,
            "Ouvre la fiche de profil détaillée d'un joueur",
            "Opens a player's extended profile card",
            &["UserId"],
            &["UserId"],
        ),
        "updatefiguredata" => m(
            Profile,
            "Enregistre le nouveau look de ton avatar",
            "Saves your avatar's new look",
            &["Genre", "Look"],
            &["Gender", "Figure"],
        ),
        "changemotto" => m(
            Profile,
            "Modifie la mission de ton profil",
            "Updates your profile motto",
            &["Mission"],
            &["Motto"],
        ),
        "getwardrobe" | "wardrobe" | "savewardrobeoutfit" => m(
            Profile,
            "Charge ou sauvegarde une tenue dans la garde-robe",
            "Loads or saves a wardrobe outfit",
            &[],
            &[],
        ),
        "getachievements" | "achievements" | "achievement" => m(
            Profile,
            "Progression de tes exploits / succès",
            "Your achievements progress",
            &[],
            &[],
        ),
        "getquests" | "quests" | "quest" => m(
            Profile,
            "Progression de tes quêtes",
            "Your quests progress",
            &[],
            &[],
        ),

        // ---- System / Auth / Handshake / Navigator ----
        "clienthello" => m(
            System,
            "Poignée de main initiale du client (version / build)",
            "Initial client handshake (version / build)",
            &["Version", "Client"],
            &["Version", "Client"],
        ),
        "initdiffiehandshake" | "completediffiehandshake" => m(
            System,
            "Échange de clés Diffie-Hellman (activation du chiffrement RC4)",
            "Diffie-Hellman key exchange (enables RC4 encryption)",
            &[],
            &[],
        ),
        "ssoticket" => m(
            System,
            "Envoie le ticket SSO pour authentifier la session",
            "Sends the SSO ticket to authenticate the session",
            &["Ticket SSO"],
            &["SSO Ticket"],
        ),
        "authenticationok" => m(
            System,
            "Authentification au serveur de jeu réussie",
            "Game server authentication succeeded",
            &[],
            &[],
        ),
        "uniquemachineid" => m(
            System,
            "Envoie l'identifiant machine du client",
            "Sends the client's machine identifier",
            &["MachineId"],
            &["MachineId"],
        ),
        "ping" | "pong" | "latencypingrequest" | "latencypingresponse" | "latencypingreport" => m(
            System,
            "Ping réseau pour maintenir la connexion et mesurer la latence",
            "Network keep-alive and latency ping",
            &["Id"],
            &["Id"],
        ),
        "disconnectreason" | "genericerror" => m(
            System,
            "Erreur serveur ou motif de déconnexion",
            "Server error or disconnect reason",
            &["Code"],
            &["Code"],
        ),
        "availabilitystatus" => m(
            System,
            "État d'ouverture et maintenance de l'hôtel",
            "Hotel availability and maintenance status",
            &["Ouvert", "Maintenance"],
            &["Open", "Maintenance"],
        ),
        "eventtracker" => m(
            System,
            "Statistique / télémétrie envoyée par le client",
            "Client analytics / telemetry event",
            &["Catégorie", "Action", "Label"],
            &["Category", "Action", "Label"],
        ),
        "userrights" => m(
            System,
            "Droits généraux du compte (HC, sécurité, modération)",
            "Account rights (HC level, security, moderation)",
            &["Niveau HC", "Sécurité"],
            &["ClubLevel", "SecurityLevel"],
        ),
        _ => None,
    }
}

fn classify_by_keyword(norm: &str) -> Option<PacketCategory> {
    use PacketCategory::*;
    if norm.is_empty() {
        return None;
    }
    if norm.contains("chat")
        || norm.contains("whisper")
        || norm.contains("shout")
        || norm.contains("typing")
        || norm.contains("flood")
    {
        return Some(Chat);
    }
    if norm.contains("trade") || norm.contains("trading") {
        return Some(Trade);
    }
    if norm.contains("friend") || norm.contains("messenger") || norm.contains("console") {
        return Some(Friends);
    }
    if norm.contains("catalog")
        || norm.contains("purchase")
        || norm.contains("marketplace")
        || norm.contains("credit")
        || norm.contains("club")
        || norm.contains("gift")
    {
        return Some(Catalog);
    }
    if norm.contains("furni")
        || norm.contains("object")
        || norm.contains("wallitem")
        || norm.contains("flooritem")
        || norm.contains("dice")
        || norm.contains("roller")
        || norm.contains("present")
    {
        return Some(Furni);
    }
    if norm.contains("inventory")
        || norm.contains("badge")
        || norm.contains("unseen")
        || norm.contains("petinventory")
        || norm.contains("botinventory")
    {
        return Some(Inventory);
    }
    if norm.contains("room")
        || norm.contains("flat")
        || norm.contains("wired")
        || norm.contains("doorbell")
        || norm.contains("heightmap")
        || norm.contains("rights")
    {
        return Some(Room);
    }
    if norm.contains("avatar")
        || norm.contains("move")
        || norm.contains("walk")
        || norm.contains("dance")
        || norm.contains("lookto")
        || norm.contains("posture")
        || norm.contains("handitem")
        || norm.contains("respect")
    {
        return Some(Movement);
    }
    if norm.contains("profile")
        || norm.contains("motto")
        || norm.contains("figure")
        || norm.contains("wardrobe")
        || norm.contains("quest")
        || norm.contains("achieve")
        || norm.contains("username")
    {
        return Some(Profile);
    }
    if norm.contains("ping")
        || norm.contains("pong")
        || norm.contains("latency")
        || norm.contains("auth")
        || norm.contains("diffie")
        || norm.contains("sso")
        || norm.contains("hello")
        || norm.contains("navigator")
        || norm.contains("track")
        || norm.contains("error")
        || norm.contains("disconnect")
        || norm.contains("availability")
        || norm.contains("machine")
    {
        return Some(System);
    }
    None
}

/// Fast packet category classifier (no field parsing required; safe for filtering thousands of rows).
pub fn classify_packet(direction: Direction, header: u16, names: &str) -> PacketCategory {
    let norm = normalize_packet_name(names);
    if let Some(meta) = lookup_known_packet(direction, &norm) {
        return meta.category;
    }
    if let Some(cat) = classify_by_keyword(&norm) {
        return cat;
    }
    if is_noisy_packet(direction, header, names) {
        return PacketCategory::System;
    }
    PacketCategory::Other
}

/// Produce a human-friendly category, 1-sentence explanation, and known parameter names for any packet.
pub fn explain_packet(
    direction: Direction,
    header: u16,
    names: &str,
    fields: &[DecodedField],
    payload_len: usize,
    skipped: bool,
    french: bool,
) -> PacketExplanation {
    let norm = normalize_packet_name(names);
    if let Some(meta) = lookup_known_packet(direction, &norm) {
        return PacketExplanation {
            category: meta.category,
            description: if french { meta.desc_fr } else { meta.desc_en }.to_owned(),
            field_names: if french {
                meta.fields_fr
            } else {
                meta.fields_en
            },
        };
    }

    if !names.is_empty() {
        let cat = classify_by_keyword(&norm).unwrap_or_else(|| {
            if is_noisy_packet(direction, header, names) {
                PacketCategory::System
            } else {
                PacketCategory::Other
            }
        });
        let readable = humanize_packet_name(names);
        let description = match (direction, french) {
            (Direction::ToServer, true) => format!("Action client : {readable}"),
            (Direction::ToServer, false) => format!("Client action: {readable}"),
            (Direction::ToClient, true) => format!("Événement serveur : {readable}"),
            (Direction::ToClient, false) => format!("Server event: {readable}"),
        };
        return PacketExplanation {
            category: cat,
            description,
            field_names: &[],
        };
    }

    if is_noisy_packet(direction, header, names) {
        return PacketExplanation {
            category: PacketCategory::System,
            description: if french {
                "Ping réseau ou trafic de fond automatique".to_owned()
            } else {
                "Automatic keep-alive or background ping".to_owned()
            },
            field_names: &[],
        };
    }

    // Smart visual heuristics for unnamed packets (e.g. Habbo Classic HTML5 / custom servers).
    let description = if skipped {
        if french {
            format!(
                "Gros paquet binaire ({payload_len} octets — ex: plan de salle, mobis ou inventaire)"
            )
        } else {
            format!("Large binary packet ({payload_len} bytes — e.g. room map, furni or inventory)")
        }
    } else if fields.is_empty() && payload_len <= 2 {
        match (direction, french) {
            (Direction::ToServer, true) => {
                "Signal client sans paramètre (ping ou demande rapide)".to_owned()
            }
            (Direction::ToServer, false) => {
                "Parameterless client signal (ping or quick request)".to_owned()
            }
            (Direction::ToClient, true) => "Notification serveur sans paramètre".to_owned(),
            (Direction::ToClient, false) => "Parameterless server notification".to_owned(),
        }
    } else if fields.len() == 2
        && fields[0].kind == "Int"
        && fields[1].kind == "Int"
        && direction == Direction::ToServer
        && fields[0]
            .value
            .parse::<i32>()
            .is_ok_and(|v| (0..=64).contains(&v))
        && fields[1]
            .value
            .parse::<i32>()
            .is_ok_and(|v| (0..=64).contains(&v))
    {
        if french {
            "2 petits entiers — probablement des coordonnées (X, Y) ou un choix · clique Renommer"
                .to_owned()
        } else {
            "2 small integers — likely tile coordinates (X, Y) or a selection · click Rename"
                .to_owned()
        }
    } else {
        let string_count = fields.iter().filter(|f| f.is_string).count();
        let n = fields.len();
        if string_count > 0 {
            if french {
                format!(
                    "Paquet non nommé · contient du texte ({n} champ(s)) — clique Renommer pour l'identifier"
                )
            } else {
                format!("Unnamed packet · contains text ({n} field(s)) — click Rename to label it")
            }
        } else if n > 0 {
            if french {
                format!(
                    "Paquet non nommé · {n} valeur(s) — clique Renommer pour lui donner un intitulé"
                )
            } else {
                format!("Unnamed packet · {n} value(s) — click Rename to label it")
            }
        } else if french {
            format!("Paquet non nommé ({payload_len} octets) — clique Renommer pour l'identifier")
        } else {
            format!("Unnamed packet ({payload_len} bytes) — click Rename to label it")
        }
    };

    PacketExplanation {
        category: PacketCategory::Other,
        description,
        field_names: &[],
    }
}

/// Human-localized display type for a decoded field.
pub fn friendly_field_kind(kind: &'static str, french: bool) -> &'static str {
    match (kind, french) {
        ("Texte", false) => "Text",
        ("Byte", true) => "Octet",
        (other, _) => other,
    }
}

/// Human-localized display value for a decoded field (`true`/`false` -> `Oui`/`Non` or `Yes`/`No`).
pub fn friendly_field_value(field: &DecodedField, french: bool) -> &str {
    if field.kind == "Bool" {
        return match (field.value.as_str(), french) {
            ("true", true) => "Oui",
            ("false", true) => "Non",
            ("true", false) => "Yes",
            ("false", false) => "No",
            _ => &field.value,
        };
    }
    &field.value
}

/// Produce a one-line preview of decoded fields, injecting known parameter names when available.
pub fn summarize_fields_named(
    fields: &[DecodedField],
    field_names: &[&str],
    empty_label: &str,
    french: bool,
    max_chars: usize,
) -> String {
    if fields.is_empty() {
        return empty_label.to_owned();
    }
    let mut out = String::new();
    for (idx, field) in fields.iter().enumerate() {
        if idx > 0 {
            out.push_str("  ·  ");
        }
        let val = friendly_field_value(field, french);
        if let Some(name) = field_names.get(idx) {
            out.push_str(name);
            out.push('=');
            out.push_str(val);
        } else if field.is_string {
            out.push_str(val);
        } else {
            out.push_str(friendly_field_kind(field.kind, french));
            out.push('=');
            out.push_str(val);
        }
        if out.chars().count() >= max_chars {
            let truncated: String = out.chars().take(max_chars.saturating_sub(1)).collect();
            return format!("{truncated}…");
        }
    }
    out
}

/// Color-coded chip palette `(background, label_color)` by decoded field type.
pub fn field_chip_colors(field: &DecodedField, dark: bool) -> (egui::Color32, egui::Color32) {
    if field.is_string {
        if dark {
            (
                egui::Color32::from_rgb(36, 76, 48),
                egui::Color32::from_rgb(162, 232, 182),
            )
        } else {
            (
                egui::Color32::from_rgb(222, 244, 228),
                egui::Color32::from_rgb(22, 102, 48),
            )
        }
    } else if field.kind == "Bool" {
        if dark {
            (
                egui::Color32::from_rgb(86, 66, 26),
                egui::Color32::from_rgb(248, 214, 134),
            )
        } else {
            (
                egui::Color32::from_rgb(250, 238, 206),
                egui::Color32::from_rgb(126, 84, 10),
            )
        }
    } else if matches!(field.kind, "Int" | "Short" | "Long" | "Double" | "Float") {
        if dark {
            (
                egui::Color32::from_rgb(40, 58, 86),
                egui::Color32::from_rgb(164, 204, 248),
            )
        } else {
            (
                egui::Color32::from_rgb(224, 236, 250),
                egui::Color32::from_rgb(28, 76, 138),
            )
        }
    } else if dark {
        (
            egui::Color32::from_rgb(56, 56, 64),
            egui::Color32::from_rgb(190, 194, 204),
        )
    } else {
        (
            egui::Color32::from_rgb(236, 238, 242),
            egui::Color32::from_rgb(90, 94, 106),
        )
    }
}

/// Fast check whether a lowercase search query matches a packet's category label or known description.
pub fn matches_explanation_search(
    direction: Direction,
    header: u16,
    names: &str,
    query_lower: &str,
    french: bool,
) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let cat = classify_packet(direction, header, names);
    if cat.label(french).to_lowercase().contains(query_lower)
        || cat.label(!french).to_lowercase().contains(query_lower)
    {
        return true;
    }
    let norm = normalize_packet_name(names);
    if let Some(meta) = lookup_known_packet(direction, &norm) {
        let desc = if french { meta.desc_fr } else { meta.desc_en };
        return desc.to_lowercase().contains(query_lower);
    }
    false
}

/// Draw a compact rounded badge pill (e.g. `ID 1234`, `Blocked`).
pub fn badge_pill(ui: &mut egui::Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(egui::Rounding::same(3.0))
        .inner_margin(egui::Margin::symmetric(5.0, 1.0))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).strong().size(11.0));
        });
}

/// Draw a compact rounded badge pill with a crisp vector icon (never relies on missing Unicode glyphs).
pub fn badge_pill_with_icon(
    ui: &mut egui::Ui,
    icon: crate::theme_ui::VectorIcon,
    text: &str,
    bg: egui::Color32,
    fg: egui::Color32,
) {
    egui::Frame::none()
        .fill(bg)
        .rounding(egui::Rounding::same(3.0))
        .inner_margin(egui::Margin::symmetric(5.0, 1.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                crate::theme_ui::draw_vector_icon(ui.painter(), rect, icon, fg);
                ui.label(egui::RichText::new(text).color(fg).strong().size(11.0));
            });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_typed_fields_and_skips_header_tokens() {
        let expr = r#"{out:Chat}{s:"hello \"world\""}{i:42}{b:true}{b:7}{d:3.5}{l:9001}{u:12}"#;
        let fields = parse_expression_fields(expr);
        assert_eq!(fields.len(), 7);
        assert_eq!(fields[0].kind, "Texte");
        assert_eq!(fields[0].value, r#""hello \"world\"""#);
        assert!(fields[0].is_string);
        assert_eq!(fields[1].kind, "Int");
        assert_eq!(fields[1].value, "42");
        assert_eq!(fields[2].kind, "Bool");
        assert_eq!(fields[2].value, "true");
        assert_eq!(fields[3].kind, "Byte");
        assert_eq!(fields[3].value, "7");
        assert_eq!(fields[4].kind, "Double");
        assert_eq!(fields[5].kind, "Long");
        assert_eq!(fields[6].kind, "Short");
    }

    #[test]
    fn summarizes_fields_and_formats_clock_time() {
        let fields = parse_expression_fields(r#"{h:100}{s:"salut"}{i:5}"#);
        assert_eq!(
            summarize_fields_named(&fields, &[], "(empty)", false, 120),
            r#""salut"  ·  Int=5"#
        );
        assert_eq!(
            summarize_fields_named(&[], &[], "(empty)", false, 120),
            "(empty)"
        );
        assert_eq!(format_clock_time(3_661_045), "01:01:01.045");
    }

    #[test]
    fn noisy_packet_detection_covers_pings_and_city_links() {
        assert!(is_noisy_packet(Direction::ToServer, 2596, ""));
        assert!(is_noisy_packet(Direction::ToClient, 3928, ""));
        assert!(is_noisy_packet(Direction::ToClient, 7701, ""));
        assert!(is_noisy_packet(Direction::ToServer, 999, "LatencyPing"));
        assert!(!is_noisy_packet(Direction::ToServer, 1314, "Chat"));
    }

    #[test]
    fn filter_presets_and_hidden_headers_roundtrip() {
        let presets = vec![LoggerFilterPreset {
            name: "Chat only".into(),
            query: "chat".into(),
            hide_noisy: true,
            incoming: true,
            outgoing: false,
            hidden_headers: vec![(Direction::ToClient, 1640), (Direction::ToServer, 2596)],
        }];
        let json = serialize_filter_presets(&presets);
        let parsed = parse_filter_presets(&json);
        assert_eq!(parsed, presets);

        let mut hidden = HashSet::new();
        hidden.insert((Direction::ToClient, 10));
        hidden.insert((Direction::ToServer, 295));
        let encoded = format_hidden_headers_setting(&hidden);
        assert_eq!(parse_hidden_headers_setting(&encoded), hidden);
    }

    #[test]
    fn snippet_generators_emit_valid_gpython_and_java() {
        let fields = parse_expression_fields(r#"{out:Chat}{s:"salut"}{i:0}{b:true}"#);
        let py = to_gpython_snippet(
            Direction::ToServer,
            1314,
            Some("Chat"),
            r#"{out:Chat}{s:"salut"}{i:0}{b:true}"#,
            &fields,
        );
        assert!(py.contains(r#"HPacket("Chat", "salut", 0, True)"#));
        assert!(py.contains("ext.send_to_server(packet)"));
        assert!(py.contains("Direction.TO_SERVER"));

        let java = to_java_snippet(
            Direction::ToServer,
            1314,
            Some("Chat"),
            r#"{out:Chat}{s:"salut"}{i:0}{b:true}"#,
            &fields,
        );
        assert!(
            java.contains(r#"new HPacket("Chat", HMessage.Direction.TOSERVER, "salut", 0, true)"#)
        );
        assert!(java.contains("sendToServer(packet);"));

        let raw_py =
            to_gpython_snippet(Direction::ToClient, 9999, None, "{h:9999}{hex:01 02}", &[]);
        assert!(raw_py.contains(r#"HPacket.from_string("{h:9999}{hex:01 02}")"#));
        assert!(raw_py.contains("ext.send_to_client(packet)"));
    }

    #[test]
    fn logger_stats_tracks_rates_and_top_headers() {
        let mut stats = LoggerStats::default();
        let t0 = Instant::now();
        stats.record(Direction::ToClient, 1640, t0);
        stats.record(Direction::ToClient, 1640, t0);
        stats.record(Direction::ToServer, 1314, t0);
        let (total, inc, out) = stats.rates(t0);
        assert!(total >= 2.9 && inc >= 1.9 && out >= 0.9);
        let top = stats.top_headers(2);
        assert_eq!(
            top,
            vec![
                (Direction::ToClient, 1640, 2),
                (Direction::ToServer, 1314, 1)
            ]
        );
        stats.reset();
        assert!(stats.top_headers(5).is_empty());
    }

    #[test]
    fn diff_and_favorites_and_builder_work() {
        let a = parse_expression_fields(r#"{h:10}{s:"hello"}{i:1}"#);
        let b = parse_expression_fields(r#"{h:10}{s:"world"}{i:1}{b:true}"#);
        let rows = diff_packet_fields(&a, &b);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, FieldDiffKind::Changed);
        assert_eq!(rows[1].kind, FieldDiffKind::Same);
        assert_eq!(rows[2].kind, FieldDiffKind::Added);

        let bdiff = diff_packet_bytes(&[0, 1, 2], &[0, 9, 2, 4], 64);
        assert_eq!(bdiff.len(), 4);
        assert!(!bdiff[0].changed);
        assert!(bdiff[1].changed);
        assert!(!bdiff[2].changed);
        assert!(bdiff[3].changed);

        let favs = vec![InjectionFavorite {
            name: "Say hi".into(),
            direction: Direction::ToServer,
            expression: r#"{out:Chat}{s:"hi"}{i:0}"#.into(),
        }];
        let json = serialize_injection_favorites(&favs);
        assert_eq!(parse_injection_favorites(&json), favs);

        assert_eq!(format_builder_token("Header", "1314"), "{h:1314}");
        assert_eq!(format_builder_token("String", r#"a"b"#), r#"{s:"a\"b"}"#);
        assert_eq!(format_builder_token("Int", "42"), "{i:42}");
        assert_eq!(format_builder_token("Bool", "1"), "{b:true}");
        assert_eq!(format_builder_token("Short", "7"), "{u:7}");
    }

    #[test]
    fn explains_known_packets_with_categories_and_named_fields() {
        let move_fields = parse_expression_fields("{out:MoveAvatar}{i:12}{i:8}");
        let fr = explain_packet(
            Direction::ToServer,
            1532,
            "MoveAvatarMessageComposer",
            &move_fields,
            10,
            false,
            true,
        );
        assert_eq!(fr.category, PacketCategory::Movement);
        assert!(fr.description.contains("case (X, Y)"));
        assert_eq!(fr.field_names, &["X", "Y"]);
        assert_eq!(
            summarize_fields_named(&move_fields, fr.field_names, "(vide)", true, 120),
            "X=12  ·  Y=8"
        );

        let chat_fields = parse_expression_fields(r#"{out:Chat}{s:"salut"}{i:33}{i:0}"#);
        let chat_fr = explain_packet(
            Direction::ToServer,
            1314,
            "Chat",
            &chat_fields,
            18,
            false,
            true,
        );
        assert_eq!(chat_fr.category, PacketCategory::Chat);
        assert_eq!(
            summarize_fields_named(&chat_fields, chat_fr.field_names, "(vide)", true, 120),
            r#"Message="salut"  ·  Bulle=33  ·  Tracking=0"#
        );

        let chat_en = explain_packet(
            Direction::ToClient,
            1446,
            "ChatMessageEvent",
            &[],
            18,
            false,
            false,
        );
        assert_eq!(chat_en.category, PacketCategory::Chat);
        assert!(chat_en.description.contains("speaks"));
        assert_eq!(chat_en.field_names[0], "AvatarIdx");
    }

    #[test]
    fn explains_unknown_packets_and_formats_booleans_humanly() {
        let coords = parse_expression_fields("{h:2088}{i:12}{i:8}");
        let guess = explain_packet(Direction::ToServer, 2088, "", &coords, 10, false, true);
        assert_eq!(guess.category, PacketCategory::Other);
        assert!(guess.description.contains("coordonnées (X, Y)"));

        let empty_sig = explain_packet(Direction::ToServer, 491, "", &[], 2, false, true);
        assert_eq!(empty_sig.category, PacketCategory::Other);
        assert!(empty_sig.description.contains("sans paramètre"));

        let bool_fields = parse_expression_fields("{h:10}{b:true}{b:false}");
        assert_eq!(
            summarize_fields_named(&bool_fields, &["Actif", "Muet"], "(empty)", true, 120),
            "Actif=Oui  ·  Muet=Non"
        );
        assert_eq!(
            summarize_fields_named(&bool_fields, &["Active", "Muted"], "(empty)", false, 120),
            "Active=Yes  ·  Muted=No"
        );

        assert!(matches_explanation_search(
            Direction::ToServer,
            1532,
            "MoveAvatar",
            "déplace",
            true
        ));
        assert!(matches_explanation_search(
            Direction::ToServer,
            1532,
            "MoveAvatar",
            "mouvement",
            true
        ));
        assert_eq!(
            classify_packet(Direction::ToServer, 999, "CustomWiredAction"),
            PacketCategory::Room
        );
    }
}
