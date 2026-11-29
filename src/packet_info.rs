//! Packet identifiers shared with beta-29's extension IPC.
use crate::packet::{error, Direction, Packet, Result};
use std::collections::HashMap;

fn valid_sulek_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 200
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn win63_fallback_candidates(version: &str) -> Option<(String, String)> {
    let rest = version
        .strip_prefix("OSX63-")
        .or_else(|| version.strip_prefix("MAC63-"))
        .or_else(|| version.strip_prefix("LNX63-"))?;
    let timestamp = rest.split('-').next().filter(|ts| !ts.is_empty())?;
    Some((format!("WIN63-{rest}"), format!("WIN63-{timestamp}-")))
}

fn find_matching_win63_release(bytes: &[u8], prefix: &str) -> Option<String> {
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let list = json.as_array()?;
    for item in list {
        if let Some(ver) = item["version"].as_str() {
            if ver.starts_with(prefix) && valid_sulek_version(ver) {
                return Some(ver.to_owned());
            }
        }
    }
    None
}

pub(crate) fn resolve_sulek_version(
    requested: &str,
    origins: bool,
    discover: impl FnOnce() -> std::io::Result<Vec<u8>>,
) -> std::io::Result<String> {
    if origins {
        let latest = discover().and_then(|bytes| {
            let json: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
            let version = json[0]["version"]
                .as_str()
                .ok_or_else(|| std::io::Error::other("no Origins release found"))?;
            if !valid_sulek_version(version) {
                return Err(std::io::Error::other("invalid Origins release version"));
            }
            Ok(version.to_owned())
        });
        match latest {
            Ok(version) => return Ok(version),
            Err(error) if requested.is_empty() => return Err(error),
            Err(_) => {}
        }
    }
    if valid_sulek_version(requested) {
        Ok(requested.to_owned())
    } else {
        Err(std::io::Error::other("enter a valid hotel version"))
    }
}

// Only the most recently started refresh for a path may publish its result.
// Entries live only while a refresh is in progress.
struct RefreshGuard {
    path: std::path::PathBuf,
    generation: u64,
}
impl RefreshGuard {
    fn active() -> &'static std::sync::Mutex<HashMap<std::path::PathBuf, u64>> {
        static ACTIVE: std::sync::OnceLock<std::sync::Mutex<HashMap<std::path::PathBuf, u64>>> =
            std::sync::OnceLock::new();
        ACTIVE.get_or_init(Default::default)
    }
    fn new(path: &std::path::Path) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let mut active = Self::active().lock().unwrap_or_else(|e| e.into_inner());
        let guard = Self {
            path: path.to_owned(),
            generation: NEXT.fetch_add(1, Ordering::Relaxed),
        };
        active.insert(guard.path.clone(), guard.generation);
        guard
    }
    fn save_if_current(&self, database: &PacketInfoManager) {
        let active = Self::active().lock().unwrap_or_else(|e| e.into_inner());
        if active.get(&self.path) == Some(&self.generation) {
            let _ = database.save_cache(&self.path);
        }
    }
}
impl Drop for RefreshGuard {
    fn drop(&mut self) {
        let mut active = Self::active().lock().unwrap_or_else(|e| e.into_inner());
        if active.get(&self.path) == Some(&self.generation) {
            active.remove(&self.path);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacketInfo {
    pub header: u16,
    pub hash: Option<String>,
    pub name: Option<String>,
    pub structure: Option<String>,
    pub direction: Direction,
    pub source: String,
}
#[derive(Debug, Clone, Default)]
pub struct PacketInfoManager {
    pub version: String,
    entries: Vec<PacketInfo>,
    names: HashMap<(Direction, String), usize>,
    headers: HashMap<(Direction, u16), Vec<usize>>,
}
impl PacketInfoManager {
    /// Read Sulek, Harble, or G-Earth's Unity messages.json schema.
    pub fn from_json(version: impl Into<String>, bytes: &[u8]) -> Result<Self> {
        let json: serde_json::Value =
            serde_json::from_slice(bytes).map_err(|e| error(&e.to_string()))?;
        let sulek = json.get("messages").is_some();
        let root = if sulek { &json["messages"] } else { &json };
        let mut entries = Vec::new();
        for (key, direction) in [
            (
                if sulek { "incoming" } else { "Incoming" },
                Direction::ToClient,
            ),
            (
                if sulek { "outgoing" } else { "Outgoing" },
                Direction::ToServer,
            ),
        ] {
            let list = root[key]
                .as_array()
                .ok_or_else(|| error("packet database is missing direction arrays"))?;
            if entries.len() + list.len() > 65536 {
                return Err(error("too many packet identifiers"));
            }
            for item in list {
                let id_value = &item[if sulek { "id" } else { "Id" }];
                let (id, string_id) = if let Some(id) = id_value.as_u64() {
                    (id, false)
                } else if !sulek {
                    let parsed = id_value
                        .as_str()
                        .and_then(|raw| raw.trim().parse::<u64>().ok())
                        .ok_or_else(|| error("invalid packet identifier"))?;
                    (parsed, true)
                } else {
                    return Err(error("invalid packet identifier"));
                };
                let header =
                    u16::try_from(id).map_err(|_| error("packet identifier exceeds 65535"))?;
                let hash = (!sulek)
                    .then(|| item.get("Hash").and_then(|v| v.as_str()))
                    .flatten()
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .map(str::to_owned);
                let structure = (!sulek)
                    .then(|| item.get("Structure").and_then(|v| v.as_str()))
                    .flatten()
                    .filter(|s| !s.is_empty() && s.len() <= 4096)
                    .map(str::to_owned);
                let harble = !sulek
                    && (string_id || item.get("Hash").is_some() || item.get("Structure").is_some());
                let raw_name = item[if sulek { "name" } else { "Name" }].as_str();
                let name = match raw_name {
                    Some(name) => {
                        let normalized = if sulek {
                            ["MessageComposer", "Composer", "MessageEvent", "Event"]
                                .iter()
                                .find_map(|suffix| name.strip_suffix(suffix))
                                .unwrap_or(name)
                        } else if harble {
                            name.strip_suffix("Composer").unwrap_or(name)
                        } else {
                            name
                        };
                        if normalized.is_empty() || normalized.len() > 4096 {
                            return Err(error("invalid packet name"));
                        }
                        Some(normalized.to_owned())
                    }
                    None if harble => None,
                    None => return Err(error("missing packet name")),
                };
                entries.push(PacketInfo {
                    header,
                    hash,
                    name,
                    structure,
                    direction,
                    source: if sulek {
                        "Sulek".into()
                    } else if harble {
                        "Harble".into()
                    } else {
                        "G-Earth".into()
                    },
                });
            }
        }
        Ok(Self::new(version, entries))
    }
    /// HTTPS lookup on a worker thread; never call this on the UI event loop.
    pub fn fetch_sulek(version: &str, origins: bool) -> std::io::Result<Self> {
        let agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(10))
            .build();
        let cache_dir = crate::settings::Settings::default_path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("packet-identifiers");
        Self::fetch_sulek_using(
            version,
            origins,
            &agent,
            "https://api.sulek.dev",
            &cache_dir,
        )
    }
    /// Fetch metadata on a worker thread, honoring a configured SOCKS proxy.
    pub fn fetch_sulek_for_proxy(
        version: &str,
        origins: bool,
        socks: Option<crate::socks::SocksConfig>,
    ) -> std::io::Result<Self> {
        match socks {
            None => Self::fetch_sulek(version, origins),
            Some(socks) => crate::socks_http::fetch_sulek(socks, version, origins),
        }
    }
    pub(crate) fn fetch_sulek_using(
        version: &str,
        origins: bool,
        agent: &ureq::Agent,
        base_url: &str,
        cache_dir: &std::path::Path,
    ) -> std::io::Result<Self> {
        let requested = version;
        let version = resolve_sulek_version(version, origins, || {
            download_json(
                agent,
                &format!("{base_url}/releases?variant=shockwave-windows"),
            )
        })?;
        let url = if origins {
            format!("{base_url}/releases/shockwave-windows/{version}/messages")
        } else {
            format!("{base_url}/releases/{version}/messages")
        };
        let cache = cache_dir.join(format!(
            "{}-{version}.bin",
            if origins { "SHOCKWAVE" } else { "FLASH" }
        ));
        let mut database =
            Self::load_or_refresh(&cache, &version, std::time::SystemTime::now(), || {
                let primary = download_json(agent, &url).and_then(|bytes| {
                    Self::from_json(&version, &bytes).map_err(std::io::Error::other)
                });
                if origins {
                    return primary;
                }
                if let Ok(db) = &primary {
                    if !db.entries().is_empty() {
                        return primary;
                    }
                }
                if let Some((exact_win63, ts_prefix)) = win63_fallback_candidates(&version) {
                    let exact_url = format!("{base_url}/releases/{exact_win63}/messages");
                    if let Ok(bytes) = download_json(agent, &exact_url) {
                        if let Ok(db) = Self::from_json(&version, &bytes) {
                            if !db.entries().is_empty() {
                                return Ok(db);
                            }
                        }
                    }
                    let list_url = format!("{base_url}/releases?variant=flash-windows");
                    if let Ok(list_bytes) = download_json(agent, &list_url) {
                        if let Some(matched) = find_matching_win63_release(&list_bytes, &ts_prefix)
                        {
                            let matched_url =
                                format!("{base_url}/releases/flash-windows/{matched}/messages");
                            if let Ok(bytes) = download_json(agent, &matched_url) {
                                if let Ok(db) = Self::from_json(&version, &bytes) {
                                    if !db.entries().is_empty() {
                                        return Ok(db);
                                    }
                                }
                            }
                        }
                    }
                }
                primary
            })?;
        // PacketInfoManagerRemote only adopts a provider's version when it
        // returns at least one entry, even if discovery found a newer release.
        if origins && database.entries().is_empty() {
            database.version = requested.to_owned();
        }
        Ok(database)
    }
    pub(crate) fn load_or_refresh(
        path: &std::path::Path,
        version: &str,
        now: std::time::SystemTime,
        fetch: impl FnOnce() -> std::io::Result<Self>,
    ) -> std::io::Result<Self> {
        let cached = Self::load_cache(path, version).ok();
        let fresh = std::fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .map(|modified| {
                now.duration_since(modified)
                    .map_or(true, |age| age < std::time::Duration::from_secs(300))
            })
            .unwrap_or(false);
        if fresh {
            if let Some(database) = cached.as_ref().filter(|db| !db.entries().is_empty()) {
                return Ok(database.clone());
            }
        }
        let refresh = RefreshGuard::new(path);
        match fetch() {
            Ok(database) => {
                refresh.save_if_current(&database);
                Ok(database)
            }
            Err(error) => cached.ok_or(error),
        }
    }
    pub fn load_cache(path: &std::path::Path, version: &str) -> std::io::Result<Self> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(8 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 8 * 1024 * 1024 {
            return Err(std::io::Error::other("packet cache exceeds 8 MiB"));
        }
        let mut packet = Packet::from_bytes(bytes).map_err(std::io::Error::other)?;
        if packet.header() != 1 || packet.read_string().map_err(std::io::Error::other)? != version {
            return Err(std::io::Error::other("packet cache version mismatch"));
        }
        let database = Self::read_from(version, &mut packet).map_err(std::io::Error::other)?;
        if packet.remaining() != 0 {
            return Err(std::io::Error::other("trailing packet cache data"));
        }
        Ok(database)
    }
    pub fn save_cache(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        let mut packet = Packet::new(1);
        packet
            .put_string(&self.version)
            .map_err(std::io::Error::other)?;
        self.append_to(&mut packet).map_err(std::io::Error::other)?;
        if packet.bytes().len() > 8 * 1024 * 1024 {
            return Err(std::io::Error::other("packet cache exceeds 8 MiB"));
        }
        let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|e| std::io::Error::other(e.to_string()))?;
        let suffix = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let temporary = parent.join(format!(".packet-info-{suffix}.tmp"));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            file.write_all(packet.bytes())?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
    pub fn new(version: impl Into<String>, entries: Vec<PacketInfo>) -> Self {
        let mut names = HashMap::new();
        let mut headers: HashMap<(Direction, u16), Vec<usize>> = HashMap::new();
        for (i, e) in entries.iter().enumerate() {
            headers.entry((e.direction, e.header)).or_default().push(i);
            for name in [&e.name, &e.hash].into_iter().flatten() {
                names.entry((e.direction, name.clone())).or_insert(i);
            }
        }
        Self {
            version: version.into(),
            entries,
            names,
            headers,
        }
    }
    pub fn entries(&self) -> &[PacketInfo] {
        &self.entries
    }
    /// Overlay user-defined packet names (e.g. HabboCity custom headers) with top priority.
    /// Existing `"Custom"` entries are replaced so calling this repeatedly is idempotent.
    pub fn with_custom_names(&self, custom: &[(Direction, u16, String)]) -> Self {
        let mut merged = Vec::with_capacity(custom.len() + self.entries.len());
        for (direction, header, name) in custom {
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                continue;
            }
            merged.push(PacketInfo {
                header: *header,
                hash: None,
                name: Some(trimmed.to_owned()),
                structure: None,
                direction: *direction,
                source: "Custom".into(),
            });
        }
        for entry in &self.entries {
            if entry.source != "Custom" {
                merged.push(entry.clone());
            }
        }
        Self::new(self.version.clone(), merged)
    }
    /// Parse custom packet names from either `{ "incoming": { "7701": "Name" }, "outgoing": { ... } }`
    /// or standard Sulek/Harble JSON schemas.
    pub fn parse_custom_names_json(bytes: &[u8]) -> std::io::Result<Vec<(Direction, u16, String)>> {
        if bytes.len() > 2 * 1024 * 1024 {
            return Err(std::io::Error::other(
                "custom packet names file exceeds 2 MiB",
            ));
        }
        let value: serde_json::Value =
            serde_json::from_slice(bytes).map_err(std::io::Error::other)?;
        if value.get("messages").is_some()
            || value
                .get("Incoming")
                .is_some_and(serde_json::Value::is_array)
            || value
                .get("incoming")
                .is_some_and(serde_json::Value::is_array)
        {
            let parsed = Self::from_json("custom", bytes).map_err(std::io::Error::other)?;
            let mut out = Vec::new();
            for entry in parsed.entries() {
                if let Some(name) = &entry.name {
                    out.push((entry.direction, entry.header, name.clone()));
                }
            }
            return Ok(out);
        }
        let obj = value
            .as_object()
            .ok_or_else(|| std::io::Error::other("custom packet names must be a JSON object"))?;
        let mut result = Vec::new();
        for (key, direction) in [
            ("incoming", Direction::ToClient),
            ("Incoming", Direction::ToClient),
            ("outgoing", Direction::ToServer),
            ("Outgoing", Direction::ToServer),
        ] {
            if let Some(map) = obj.get(key).and_then(serde_json::Value::as_object) {
                for (raw_id, raw_name) in map {
                    let header = raw_id.trim().parse::<u16>().map_err(|_| {
                        std::io::Error::other(format!("invalid custom packet header: {raw_id}"))
                    })?;
                    let name = raw_name
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 256)
                        .ok_or_else(|| std::io::Error::other("invalid custom packet name"))?;
                    result.push((direction, header, name.to_owned()));
                }
            }
        }
        result.sort_by(|a, b| (a.0.name(), a.1).cmp(&(b.0.name(), b.1)));
        result.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        Ok(result)
    }
    pub fn load_custom_names(
        path: &std::path::Path,
    ) -> std::io::Result<Vec<(Direction, u16, String)>> {
        use std::io::Read;
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.take(2 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
        Self::parse_custom_names_json(&bytes)
    }
    pub fn save_custom_names(
        path: &std::path::Path,
        entries: &[(Direction, u16, String)],
    ) -> std::io::Result<()> {
        use std::io::Write;
        let mut incoming = serde_json::Map::new();
        let mut outgoing = serde_json::Map::new();
        for (direction, header, name) in entries {
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                continue;
            }
            let target = match direction {
                Direction::ToClient => &mut incoming,
                Direction::ToServer => &mut outgoing,
            };
            target.insert(
                header.to_string(),
                serde_json::Value::String(trimmed.into()),
            );
        }
        let root = serde_json::json!({
            "incoming": incoming,
            "outgoing": outgoing,
        });
        let bytes = serde_json::to_vec_pretty(&root).map_err(std::io::Error::other)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|e| std::io::Error::other(e.to_string()))?;
        let suffix = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let temporary = parent.join(format!(".custom-packets-{suffix}.tmp"));
        let result = (|| {
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }
    pub fn by_name(&self, direction: Direction, name: &str) -> Option<&PacketInfo> {
        self.names
            .get(&(direction, name.to_owned()))
            .map(|i| &self.entries[*i])
    }
    pub fn by_header(
        &self,
        direction: Direction,
        header: u16,
    ) -> impl Iterator<Item = &PacketInfo> {
        self.headers
            .get(&(direction, header))
            .into_iter()
            .flatten()
            .map(|index| &self.entries[*index])
    }
    pub fn append_to(&self, p: &mut Packet) -> Result<()> {
        p.put_i32(
            i32::try_from(self.entries.len()).map_err(|_| error("too many packet identifiers"))?,
        )?;
        for e in &self.entries {
            p.put_i32(i32::from(e.header))?
                .put_string(e.hash.as_deref().unwrap_or("NULL"))?
                .put_string(e.name.as_deref().unwrap_or("NULL"))?
                .put_string(e.structure.as_deref().unwrap_or("NULL"))?
                .put_bool(e.direction == Direction::ToServer)?
                .put_string(&e.source)?;
        }
        Ok(())
    }
    pub fn read_from(version: impl Into<String>, p: &mut Packet) -> Result<Self> {
        let count = p.read_i32()?;
        if count < 0 || count as usize > p.remaining() / 13 {
            return Err(error("invalid packet identifier count"));
        }
        let mut entries = Vec::with_capacity(count as usize);
        for _ in 0..count {
            let header =
                u16::try_from(p.read_i32()?).map_err(|_| error("invalid packet header"))?;
            let optional = |s: String| if s == "NULL" { None } else { Some(s) };
            let hash = optional(p.read_string()?);
            let name = optional(p.read_string()?);
            let structure = optional(p.read_string()?);
            let direction = if p.read_bool()? {
                Direction::ToServer
            } else {
                Direction::ToClient
            };
            let source = p.read_string()?;
            entries.push(PacketInfo {
                header,
                hash,
                name,
                structure,
                direction,
                source,
            });
        }
        Ok(Self::new(version, entries))
    }
    /// Portable tab-separated database: direction, header, name, hash, structure, source.
    pub fn from_tsv(version: impl Into<String>, text: &str) -> Result<Self> {
        let mut entries = Vec::new();
        for line in text
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        {
            let fields: Vec<_> = line.split('\t').collect();
            if fields.len() != 6 {
                return Err(error("packet database requires six tab-separated fields"));
            }
            let optional = |s: &str| {
                if s.is_empty() || s == "NULL" {
                    None
                } else {
                    Some(s.to_owned())
                }
            };
            entries.push(PacketInfo {
                direction: Direction::parse(fields[0])?,
                header: fields[1]
                    .parse()
                    .map_err(|_| error("invalid database header"))?,
                name: optional(fields[2]),
                hash: optional(fields[3]),
                structure: optional(fields[4]),
                source: fields[5].to_owned(),
            });
        }
        Ok(Self::new(version, entries))
    }
}
pub(crate) fn download_json(agent: &ureq::Agent, url: &str) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let response = agent
        .get(url)
        .set("Accept", "application/json")
        .call()
        .map_err(std::io::Error::other)?;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(std::io::Error::other("packet database exceeds 8 MiB"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod cache_refresh_tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[cfg(not(feature = "web"))]
    #[test]
    fn socks_metadata_without_web_uses_proxy_and_never_falls_back() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut greeting = [0; 3];
            stream.read_exact(&mut greeting).unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            stream.write_all(&[5, 0]).unwrap();
            let mut header = [0; 5];
            stream.read_exact(&mut header).unwrap();
            assert_eq!(&header[..4], &[5, 1, 0, 3]);
            let mut target = vec![0; usize::from(header[4]) + 2];
            stream.read_exact(&mut target).unwrap();
            assert_eq!(&target[..target.len() - 2], b"api.sulek.dev");
            assert_eq!(&target[target.len() - 2..], &443u16.to_be_bytes());
            stream.write_all(&[5, 5, 0, 1]).unwrap();
        });
        let proxy = crate::socks::SocksConfig {
            proxy: address.to_string(),
            credentials: None,
        };
        let revision = format!(
            "TEST-{}",
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        assert!(PacketInfoManager::fetch_sulek_for_proxy(&revision, false, Some(proxy)).is_err());
        server.join().unwrap();
    }

    #[test]
    fn origins_discovery_uses_latest_or_falls_back_to_requested_version() {
        let releases = || Ok(br#"[{"version":"LATEST-2"}]"#.to_vec());
        assert_eq!(
            resolve_sulek_version("OLD", true, releases).unwrap(),
            "LATEST-2"
        );
        assert_eq!(
            resolve_sulek_version("", true, releases).unwrap(),
            "LATEST-2"
        );
        assert_eq!(
            resolve_sulek_version("FLASH", false, || panic!("Flash must not query Origins"))
                .unwrap(),
            "FLASH"
        );
        for data in [
            &b"not json"[..],
            &b"[]"[..],
            &b"[{\"version\":\"../invalid\"}]"[..],
        ] {
            assert_eq!(
                resolve_sulek_version("OLD", true, || Ok(data.to_vec())).unwrap(),
                "OLD"
            );
            assert!(resolve_sulek_version("", true, || Ok(data.to_vec())).is_err());
        }
        assert_eq!(
            resolve_sulek_version("OLD", true, || Err(std::io::Error::other("offline"))).unwrap(),
            "OLD"
        );
        assert!(resolve_sulek_version("", true, || Err(std::io::Error::other("offline"))).is_err());
        assert!(
            resolve_sulek_version("../invalid", true, || Err(std::io::Error::other("offline")))
                .is_err()
        );
    }

    #[test]
    fn older_refresh_cannot_replace_newer_refresh_even_after_it_finishes() {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let name = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = std::env::temp_dir().join(format!("gearth-refresh-race-{name}.bin"));
        let database = |id| {
            PacketInfoManager::from_json("REV", format!(r#"{{"messages":{{"incoming":[{{"id":{id},"name":"TestEvent"}}],"outgoing":[]}}}}"#).as_bytes()).unwrap()
        };
        database(1).save_cache(&path).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let old_path = path.clone();
        let worker = std::thread::spawn(move || {
            PacketInfoManager::load_or_refresh(
                &old_path,
                "REV",
                SystemTime::now() + Duration::from_secs(301),
                || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(database(2))
                },
            )
            .unwrap()
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        PacketInfoManager::load_or_refresh(
            &path,
            "REV",
            SystemTime::now() + Duration::from_secs(301),
            || Ok(database(3)),
        )
        .unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().entries()[0].header, 2);
        assert_eq!(
            PacketInfoManager::load_cache(&path, "REV")
                .unwrap()
                .entries()[0]
                .header,
            3
        );
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let old_path = path.clone();
        let worker = std::thread::spawn(move || {
            PacketInfoManager::load_or_refresh(
                &old_path,
                "REV",
                SystemTime::now() + Duration::from_secs(301),
                || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(database(4))
                },
            )
            .unwrap()
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let fallback = PacketInfoManager::load_or_refresh(
            &path,
            "REV",
            SystemTime::now() + Duration::from_secs(301),
            || Err(std::io::Error::other("offline")),
        )
        .unwrap();
        assert_eq!(fallback.entries()[0].header, 3);
        release_tx.send(()).unwrap();
        assert_eq!(worker.join().unwrap().entries()[0].header, 4);
        assert_eq!(
            PacketInfoManager::load_cache(&path, "REV")
                .unwrap()
                .entries()[0]
                .header,
            3
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn refreshes_expired_cache_and_falls_back_only_to_valid_matching_data() {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let name = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = std::env::temp_dir().join(format!("gearth-refresh-{name}.bin"));
        let old = PacketInfoManager::from_json(
            "REV",
            br#"{"messages":{"incoming":[{"id":1,"name":"OldEvent"}],"outgoing":[]}}"#,
        )
        .unwrap();
        let new = PacketInfoManager::from_json(
            "REV",
            br#"{"messages":{"incoming":[{"id":2,"name":"NewEvent"}],"outgoing":[]}}"#,
        )
        .unwrap();
        old.save_cache(&path).unwrap();
        let now = SystemTime::now();
        let loaded =
            PacketInfoManager::load_or_refresh(&path, "REV", now, || panic!("fresh cache fetched"))
                .unwrap();
        assert_eq!(loaded.entries()[0].header, 1);
        let future = now + Duration::from_secs(301);
        let loaded = PacketInfoManager::load_or_refresh(&path, "REV", future, || {
            PacketInfoManager::from_json("REV", b"not json").map_err(std::io::Error::other)
        })
        .unwrap();
        assert_eq!(loaded.entries()[0].header, 1);
        assert_eq!(
            PacketInfoManager::load_cache(&path, "REV")
                .unwrap()
                .entries()[0]
                .header,
            1
        );
        let loaded = PacketInfoManager::load_or_refresh(&path, "REV", future, || {
            Err(std::io::Error::other("offline"))
        })
        .unwrap();
        assert_eq!(loaded.entries()[0].header, 1);
        let loaded =
            PacketInfoManager::load_or_refresh(&path, "REV", future, || Ok(new.clone())).unwrap();
        assert_eq!(loaded.entries()[0].header, 2);
        assert_eq!(
            PacketInfoManager::load_cache(&path, "REV")
                .unwrap()
                .entries()[0]
                .header,
            2
        );
        assert!(
            PacketInfoManager::load_or_refresh(&path, "OTHER", future, || Err(
                std::io::Error::other("offline")
            ))
            .is_err()
        );
        std::fs::write(&path, b"invalid").unwrap();
        assert!(
            PacketInfoManager::load_or_refresh(&path, "REV", future, || Err(
                std::io::Error::other("offline")
            ))
            .is_err()
        );
        std::fs::remove_file(&path).unwrap();
        assert!(
            PacketInfoManager::load_or_refresh(&path, "REV", future, || Err(
                std::io::Error::other("offline")
            ))
            .is_err()
        );
    }

    #[test]
    fn parses_harble_json_with_hashes_structures_string_ids_and_composer_trim() {
        let json = br#"{
            "Incoming": [
                {"Id": "101", "Name": "RoomEntryComposer", "Hash": "abc123", "Structure": "isB"},
                {"Id": 102, "Hash": "onlyhash", "Structure": ""}
            ],
            "Outgoing": [
                {"Id": 205, "Name": "MoveAvatarComposer", "Hash": "def456", "Structure": "ii"}
            ]
        }"#;
        let manager = PacketInfoManager::from_json("REV", json).unwrap();
        assert_eq!(manager.entries().len(), 3);
        let entry = &manager.entries()[0];
        assert_eq!(entry.header, 101);
        assert_eq!(entry.direction, Direction::ToClient);
        assert_eq!(entry.name.as_deref(), Some("RoomEntry"));
        assert_eq!(entry.hash.as_deref(), Some("abc123"));
        assert_eq!(entry.structure.as_deref(), Some("isB"));
        assert_eq!(entry.source, "Harble");
        let hash_only = &manager.entries()[1];
        assert_eq!(hash_only.header, 102);
        assert_eq!(hash_only.name, None);
        assert_eq!(hash_only.hash.as_deref(), Some("onlyhash"));
        assert_eq!(hash_only.structure, None);
        let outgoing = &manager.entries()[2];
        assert_eq!(outgoing.header, 205);
        assert_eq!(outgoing.direction, Direction::ToServer);
        assert_eq!(outgoing.name.as_deref(), Some("MoveAvatar"));
        assert_eq!(outgoing.source, "Harble");
    }

    #[test]
    fn custom_packet_names_overlay_and_roundtrip_json() {
        let base = PacketInfoManager::new(
            "NITRO",
            vec![PacketInfo {
                header: 1314,
                hash: None,
                name: Some("UnitChat".into()),
                structure: None,
                direction: Direction::ToServer,
                source: "Sulek".into(),
            }],
        );
        let custom = vec![
            (Direction::ToServer, 1314, "CityChat".into()),
            (Direction::ToClient, 7701, "CityLinkAck".into()),
        ];
        let overlaid = base.with_custom_names(&custom);
        assert_eq!(
            overlaid
                .by_header(Direction::ToServer, 1314)
                .next()
                .unwrap()
                .name
                .as_deref(),
            Some("CityChat")
        );
        assert_eq!(
            overlaid
                .by_name(Direction::ToClient, "CityLinkAck")
                .unwrap()
                .header,
            7701
        );
        // Re-applying replaces old Custom entries idempotently without duplicating.
        let updated =
            overlaid.with_custom_names(&[(Direction::ToClient, 7705, "CityTicket".into())]);
        assert!(updated
            .by_name(Direction::ToClient, "CityLinkAck")
            .is_none());
        assert_eq!(
            updated
                .by_header(Direction::ToServer, 1314)
                .next()
                .unwrap()
                .name
                .as_deref(),
            Some("UnitChat")
        );

        let dir =
            std::env::temp_dir().join(format!("gearth-custom-packets-{}", std::process::id()));
        let path = dir.join("custom-packets.json");
        PacketInfoManager::save_custom_names(&path, &custom).unwrap();
        let reloaded = PacketInfoManager::load_custom_names(&path).unwrap();
        assert_eq!(reloaded.len(), 2);
        assert!(reloaded.contains(&(Direction::ToServer, 1314, "CityChat".into())));
        assert!(reloaded.contains(&(Direction::ToClient, 7701, "CityLinkAck".into())));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn macos_osx63_win63_fallback_and_empty_cache_skip_work() {
        let (exact, prefix) = win63_fallback_candidates("OSX63-202611201617-999999999").unwrap();
        assert_eq!(exact, "WIN63-202611201617-999999999");
        assert_eq!(prefix, "WIN63-202611201617-");
        assert!(win63_fallback_candidates("WIN63-202611201617-120873662").is_none());

        let list = br#"[{"version":"WIN63-202611201617-120873662"},{"version":"WIN63-202611041140-327405090"}]"#;
        assert_eq!(
            find_matching_win63_release(list, &prefix).as_deref(),
            Some("WIN63-202611201617-120873662")
        );

        let path =
            std::env::temp_dir().join(format!("gearth-empty-cache-{}.bin", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let empty = PacketInfoManager::new("NEW-REV", Vec::new());
        let res = PacketInfoManager::load_or_refresh(&path, "NEW-REV", SystemTime::now(), || {
            Ok(empty.clone())
        })
        .unwrap();
        assert!(res.entries().is_empty());
        // An empty cached database must NOT short-circuit a subsequent fresh lookup.
        let populated = PacketInfoManager::from_json(
            "NEW-REV",
            br#"{"messages":{"incoming":[{"id":42,"name":"ChatEvent"}],"outgoing":[]}}"#,
        )
        .unwrap();
        let refreshed =
            PacketInfoManager::load_or_refresh(&path, "NEW-REV", SystemTime::now(), || {
                Ok(populated.clone())
            })
            .unwrap();
        assert_eq!(refreshed.entries().len(), 1);
        let _ = std::fs::remove_file(&path);
    }
}
