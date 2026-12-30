//! HTTP/TLS proxy and Nitro WebSocket packet pipeline. No OS proxy/trust changes.
use crate::{
    extension_host::{ConnectionDetails, ExtensionHost},
    nitro::{Decoded, Hotels, Modifier},
    packet::{Direction, FrameDecoder, Message, Packet, PacketFormat},
    packet_info::PacketInfoManager,
    relay::{Event, RelayEventSink},
    rules::Rules,
    web_ca::ProxyIdentity,
};
use hudsucker::{
    futures::{Sink, SinkExt, Stream, StreamExt},
    hyper::{Request, Response, StatusCode, Uri},
    rustls::{self, crypto::aws_lc_rs, pki_types::CertificateDer},
    tokio_tungstenite::{
        tungstenite::{Error as WsError, Message as WsMessage},
        Connector,
    },
    Body, HttpContext, HttpHandler, Proxy, RequestOrResponse, WebSocketContext, WebSocketHandler,
};
use std::{
    collections::HashMap,
    io,
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::sync::{mpsc as asynchronous, oneshot, watch, Notify};
pub const NITRO_REVISION: &str = "PRODUCTION-201611291003-338511768";
/// Fetch Nitro packet names on a worker thread, optionally through SOCKS5.
pub fn fetch_nitro_metadata(
    socks: Option<crate::socks::SocksConfig>,
) -> io::Result<PacketInfoManager> {
    match socks {
        Some(socks) => crate::web_socks::fetch_nitro(socks),
        None => PacketInfoManager::fetch_sulek(NITRO_REVISION, false),
    }
}
const MAX_QUEUED: usize = 32 * 1024 * 1024;
const MAX_NITRO_LOOKUPS: usize = 4;
static ACTIVE_NITRO_LOOKUPS: AtomicUsize = AtomicUsize::new(0);
struct NitroLookupSlot;
impl NitroLookupSlot {
    fn reserve() -> io::Result<Self> {
        let mut count = ACTIVE_NITRO_LOOKUPS.load(Ordering::Acquire);
        loop {
            if count >= MAX_NITRO_LOOKUPS {
                return Err(io::Error::other(
                    "too many Nitro metadata lookups still in progress",
                ));
            }
            match ACTIVE_NITRO_LOOKUPS.compare_exchange_weak(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(Self),
                Err(actual) => count = actual,
            }
        }
    }
}
impl Drop for NitroLookupSlot {
    fn drop(&mut self) {
        ACTIVE_NITRO_LOOKUPS.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone)]
pub struct WebOptions {
    pub unity: Option<crate::unity_assets::UnityAssets>,
    pub detect_nitro: bool,
    pub listen: SocketAddr,
    pub identity_directory: PathBuf,
    pub packet_info: PacketInfoManager,
    /// Route upstream traffic, packet-info fetching and the opted-in City helper through SOCKS5.
    pub upstream_socks: Option<crate::socks::SocksConfig>,
    /// Fetch missing Nitro identifiers from the upstream provider.
    pub fetch_packet_info: bool,
    #[cfg(test)]
    nitro_lookup: Option<Arc<dyn Fn() -> io::Result<PacketInfoManager> + Send + Sync>>,
    pub packet_safety: Option<Arc<Mutex<crate::packet_safety::PacketSafety>>>,
    pub admin_service: Option<Arc<Mutex<crate::admin_service::AdminService>>>,
    pub extensions: Option<Arc<ExtensionHost>>,
    pub extra_roots: Vec<Vec<u8>>,
    pub websocket_urls: Vec<String>,
    pub hotels: Hotels,
    pub city_mode: bool,
    pub classic_js_mode: bool,
    pub classic_js_auto_reload: Arc<AtomicBool>,
    pub classic_js_token: [u8; 32],
    pub allow_city_helper: bool,
    pub city_keys: Option<crate::nitro_city::CityKeys>,
    /// Domains/hosts routed through the proxy by the built-in `/proxy.pac` script.
    pub pac_hosts: Vec<String>,
}
impl WebOptions {
    pub fn new(listen: SocketAddr, identity_directory: PathBuf) -> Self {
        let mut classic_js_token = [0u8; 32];
        let _ = getrandom::fill(&mut classic_js_token);
        Self {
            listen,
            identity_directory,
            unity: None,
            detect_nitro: true,
            packet_info: PacketInfoManager::default(),
            upstream_socks: None,
            fetch_packet_info: true,
            #[cfg(test)]
            nitro_lookup: None,
            packet_safety: None,
            admin_service: None,
            extensions: None,
            extra_roots: Vec::new(),
            websocket_urls: Vec::new(),
            hotels: Hotels::beta29(),
            city_mode: false,
            classic_js_mode: false,
            classic_js_auto_reload: Arc::new(AtomicBool::new(false)),
            classic_js_token,
            allow_city_helper: false,
            city_keys: None,
            pac_hosts: Vec::new(),
        }
    }
}

fn extract_pac_domain(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let host = if trimmed.contains("://") {
        let cleaned = trimmed.trim_end_matches('*');
        cleaned
            .parse::<Uri>()
            .ok()
            .and_then(|u| u.host().map(str::to_owned))
            .or_else(|| {
                let after = cleaned.split("://").nth(1)?;
                let authority = after.split('/').next()?;
                Some(authority.split(':').next()?.to_owned())
            })?
    } else {
        trimmed
            .trim_start_matches("*.")
            .split('/')
            .next()?
            .split(':')
            .next()?
            .to_owned()
    };
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
    {
        return None;
    }
    // Use the registrable root domain (last 2 labels) for multi-subdomain game hosts
    // so both page assets (e.g. habbocity.fr, cdn.habbocity.fr) and websocket subdomains route cleanly.
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 3 && parts.last().is_some_and(|tld| tld.len() >= 2) {
        let root = format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1]);
        Some(root)
    } else {
        Some(host)
    }
}

/// Compute the targeted PAC host list for City or Nitro mode.
pub fn pac_hosts_for_options(
    city_mode: bool,
    hotels: &Hotels,
    websocket_urls: &[String],
) -> Vec<String> {
    if city_mode {
        return vec!["habbocity.fr".into()];
    }
    let mut domains = Vec::new();
    for url in websocket_urls {
        if let Some(d) = extract_pac_domain(url) {
            if !domains.contains(&d) {
                domains.push(d);
            }
        }
    }
    for hotel in &hotels.entries {
        for url in &hotel.websocket_urls {
            if let Some(d) = extract_pac_domain(url) {
                if !domains.contains(&d) {
                    domains.push(d);
                }
            }
        }
    }
    domains
}

/// Generate a standards-compliant PAC script that proxies only `hosts` (and their subdomains)
/// through `address` while keeping all other browser tabs and system apps `DIRECT`.
pub fn generate_pac_script(address: SocketAddr, hosts: &[String]) -> String {
    let proxy = format!("PROXY {address}; DIRECT");
    let mut conditions = Vec::new();
    for raw in hosts {
        let domain = raw
            .trim()
            .trim_start_matches("*.")
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if domain.is_empty()
            || !domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        {
            continue;
        }
        conditions.push(format!(
            "h === \"{domain}\" || shExpMatch(h, \"*.{domain}\")"
        ));
    }
    if conditions.is_empty() {
        return format!("function FindProxyForURL(url, host) {{\n  return \"{proxy}\";\n}}\n");
    }
    format!(
        "function FindProxyForURL(url, host) {{\n  var h = (host || \"\").toLowerCase();\n  if ({}) {{\n    return \"{proxy}\";\n  }}\n  return \"DIRECT\";\n}}\n",
        conditions.join(" ||\n      ")
    )
}
#[derive(Clone, PartialEq, Eq, Hash)]
struct PeerKey {
    client: SocketAddr,
    uri: String,
}
struct Peer {
    key: PeerKey,
    modifier: tokio::sync::Mutex<Modifier>,
    revision: Mutex<String>,
    active: AtomicBool,
    ready: AtomicBool,
    closed: AtomicBool,
    extension_session: Mutex<Option<u64>>,
    schedule_metadata: Mutex<Option<Arc<PacketInfoManager>>>,
    notify: Notify,
    queued: AtomicUsize,
    finished: AtomicUsize,
    senders: [asynchronous::Sender<Packet>; 2],
    receivers: Mutex<[Option<asynchronous::Receiver<Packet>>; 2]>,
    stop: watch::Sender<bool>,
}
impl Peer {
    fn new(key: PeerKey, modifier: Modifier) -> Self {
        let (out, out_rx) = asynchronous::channel(128);
        let (incoming, in_rx) = asynchronous::channel(128);
        let (stop, _) = watch::channel(false);
        Self {
            key,
            modifier: tokio::sync::Mutex::new(modifier),
            revision: Mutex::new(NITRO_REVISION.into()),
            active: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            extension_session: Mutex::new(None),
            schedule_metadata: Mutex::new(None),
            notify: Notify::new(),
            queued: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
            senders: [out, incoming],
            receivers: Mutex::new([Some(out_rx), Some(in_rx)]),
            stop,
        }
    }
    fn revision(&self) -> String {
        self.revision
            .lock()
            .map(|r| r.clone())
            .unwrap_or_else(|_| NITRO_REVISION.into())
    }
    fn enqueue(&self, direction: Direction, packet: Packet) -> io::Result<()> {
        self.enqueue_retaining(direction, packet)
            .map_err(|(error, _)| error)
    }
    fn enqueue_retaining(
        &self,
        direction: Direction,
        packet: Packet,
    ) -> Result<(), (io::Error, Packet)> {
        if !self.active.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return Err((
                io::Error::new(io::ErrorKind::NotConnected, "no active Nitro client"),
                packet,
            ));
        }
        if packet.format() != PacketFormat::EvaWire {
            return Err((
                io::Error::other("Nitro injection requires EVA_WIRE"),
                packet,
            ));
        }
        let bytes = packet.bytes().len();
        if self
            .queued
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(bytes).filter(|n| *n <= MAX_QUEUED)
            })
            .is_err()
        {
            return Err((
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Nitro injection byte budget exceeded",
                ),
                packet,
            ));
        }
        if let Err(error) = self.senders[side(direction)].try_send(packet) {
            self.queued.fetch_sub(bytes, Ordering::AcqRel);
            return Err(match error {
                asynchronous::error::TrySendError::Full(packet) => (
                    io::Error::new(io::ErrorKind::WouldBlock, "Nitro injection queue full"),
                    packet,
                ),
                asynchronous::error::TrySendError::Closed(packet) => (
                    io::Error::new(io::ErrorKind::NotConnected, "Nitro injection queue closed"),
                    packet,
                ),
            });
        }
        Ok(())
    }
}
fn side(direction: Direction) -> usize {
    if direction == Direction::ToServer {
        0
    } else {
        1
    }
}
/// Catalog snapshot bound to one ready Nitro peer.
pub struct NitroScheduleContext {
    peer: Arc<Peer>,
    pub version: String,
    pub packets: Arc<PacketInfoManager>,
}
struct Shared {
    options: WebOptions,
    hartico_key: Mutex<Option<[u8; 24]>>,
    city_keys: Mutex<Option<crate::nitro_city::CityKeys>>,
    classic_js_packet_info: Mutex<Option<PacketInfoManager>>,
    peers: Mutex<HashMap<PeerKey, Arc<Peer>>>,
    active: Mutex<Option<Arc<Peer>>>,
    rules: Mutex<Rules>,
    pipeline: Mutex<()>,
    events: RelayEventSink,
    index: AtomicI32,
    stop: AtomicBool,
}
fn first_evawire_header(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 6 {
        return None;
    }
    let frame_len = u32::from_be_bytes(bytes[..4].try_into().ok()?) as usize;
    if !(2..=crate::packet::MAX_FRAME).contains(&frame_len) || 4 + frame_len > bytes.len() {
        return None;
    }
    Some(u16::from_be_bytes([bytes[4], bytes[5]]))
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum CityActivation {
    None,
    Migrate,
    Replace,
}
impl Shared {
    fn peer(&self, key: PeerKey) -> io::Result<Arc<Peer>> {
        let mut peers = self
            .peers
            .lock()
            .map_err(|_| io::Error::other("web peer lock poisoned"))?;
        if let Some(peer) = peers.get(&key) {
            return Ok(peer.clone());
        }
        if peers.len() >= 128 {
            return Err(io::Error::other("too many pending WebSocket connections"));
        }
        let kind = self
            .options
            .hotels
            .find(&key.uri)
            .map(|h| h.kind.clone())
            .unwrap_or_else(|| {
                if self.options.city_mode
                    && key
                        .uri
                        .parse::<Uri>()
                        .ok()
                        .and_then(|u| u.host().map(crate::nitro::is_habbocity_host))
                        .unwrap_or(false)
                {
                    crate::nitro::HotelKind::HabboCity
                } else {
                    crate::nitro::HotelKind::Plain
                }
            });
        let is_classic_js = self.options.classic_js_mode
            && key
                .uri
                .parse::<Uri>()
                .ok()
                .is_some_and(|u| crate::classic_js::is_classic_js_websocket(&u));
        let modifier = if is_classic_js {
            Modifier::ClassicJs(Box::new(crate::classic_js::ClassicJsCrypto::new(
                self.options.classic_js_token,
            )))
        } else if kind == crate::nitro::HotelKind::Hartico {
            Modifier::Hartico(crate::nitro_assets::Hartico::new(self.hartico_key.lock().map_err(|_|io::Error::other("Hartico asset lock poisoned"))?.ok_or_else(||io::Error::other("Hartico logo key is unavailable; reload the hotel assets before connecting"))?))
        } else if kind == crate::nitro::HotelKind::HabboCity {
            Modifier::HabboCityPending
        } else {
            Modifier::new(&kind)?
        };
        let peer = Arc::new(Peer::new(key.clone(), modifier));
        peers.insert(key, peer.clone());
        Ok(peer)
    }
    fn close(&self, peer: &Peer) {
        if peer.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        peer.stop.send_replace(true);
        peer.notify.notify_waiters();
        if let Ok(mut active) = self.active.lock() {
            if active.as_ref().is_some_and(|p| p.key == peer.key) {
                *active = None;
                if peer.ready.load(Ordering::Acquire) {
                    if let Some(host) = &self.options.extensions {
                        if let Ok(mut session) = peer.extension_session.lock() {
                            if let Some(epoch) = session.take() {
                                host.end_owned_connection(epoch);
                            }
                        }
                    }
                    let _ = self.events.try_send(Event::Disconnected);
                }
            }
        }
    }
    fn finish(&self, peer: &Peer) {
        self.close(peer);
        if peer.finished.fetch_add(1, Ordering::AcqRel) == 1 {
            if let Ok(mut peers) = self.peers.lock() {
                peers.remove(&peer.key);
            }
        }
    }
    fn close_all(&self) {
        let peers = self
            .peers
            .lock()
            .map(|p| p.values().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        for peer in peers {
            self.close(&peer);
        }
    }
    fn active(&self) -> Option<Arc<Peer>> {
        self.active
            .lock()
            .ok()?
            .clone()
            .filter(|p| p.ready.load(Ordering::Acquire) && !p.closed.load(Ordering::Acquire))
    }
    #[cfg(test)]
    async fn activate(self: &Arc<Self>, peer: &Arc<Peer>, uri: &Uri) -> io::Result<()> {
        self.activate_with_migration(peer, uri, CityActivation::None)
            .await
    }
    async fn activate_with_migration(
        self: &Arc<Self>,
        peer: &Arc<Peer>,
        uri: &Uri,
        city_activation: CityActivation,
    ) -> io::Result<()> {
        self.activate_session(peer, uri, city_activation, None)
            .await
    }
    async fn activate_session(
        self: &Arc<Self>,
        peer: &Arc<Peer>,
        uri: &Uri,
        city_activation: CityActivation,
        classic_hello: Option<(String, String)>,
    ) -> io::Result<()> {
        // Bound the control backlog by deferring new sessions until the
        // previous lifecycle has entered the consumer channel. Never hold
        // a peer lock or block a Tokio worker while waiting for the UI.
        let mut replaced_previous: Option<Arc<Peer>> = None;
        let migrated_from: Option<Arc<Peer>> = loop {
            let outcome = {
                let mut active = self
                    .active
                    .lock()
                    .map_err(|_| io::Error::other("web active lock poisoned"))?;
                if peer.closed.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "Nitro connection already closed",
                    ));
                }
                if let Some(previous) = active.as_ref().filter(|p| p.key != peer.key).cloned() {
                    if city_activation == CityActivation::Migrate
                        && previous.ready.load(Ordering::Acquire)
                        && !previous.closed.load(Ordering::Acquire)
                    {
                        *active = Some(peer.clone());
                        peer.active.store(true, Ordering::Release);
                        Some(Some(previous))
                    } else if city_activation == CityActivation::Replace {
                        // A reloaded HabboCity tab opened a fresh WebSocket before the old tab
                        // finished its TCP FIN; supersede the stale peer cleanly.
                        *active = Some(peer.clone());
                        peer.active.store(true, Ordering::Release);
                        replaced_previous = Some(previous);
                        Some(None)
                    } else {
                        return Err(io::Error::other("another Nitro client is already active"));
                    }
                } else if self.events.flush() {
                    *active = Some(peer.clone());
                    peer.active.store(true, Ordering::Release);
                    Some(None)
                } else {
                    None
                }
            };
            if let Some(previous) = outcome {
                break previous;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        if let Some(previous) = replaced_previous {
            // End the superseded peer's extension session and close it; `*active` already
            // points to `peer`, so `close(&previous)` will not emit a spurious Disconnected.
            if let Some(host) = &self.options.extensions {
                if let Ok(mut session) = previous.extension_session.lock() {
                    if let Some(epoch) = session.take() {
                        host.end_owned_connection(epoch);
                    }
                }
            }
            self.close(&previous);
        }
        if let Some(previous) = migrated_from {
            if let Ok(mut prev_session) = previous.extension_session.lock() {
                if let Some(epoch) = prev_session.take() {
                    if let Ok(mut next_session) = peer.extension_session.lock() {
                        *next_session = Some(epoch);
                    }
                }
            }
            if let Ok(prev_meta) = previous.schedule_metadata.lock() {
                if let Ok(mut next_meta) = peer.schedule_metadata.lock() {
                    *next_meta = prev_meta.clone();
                }
            }
            peer.ready.store(true, Ordering::Release);
            peer.notify.notify_waiters();
            let _ = self.events.try_send(Event::Status(
                "HabboCity migrated smoothly to replacement WebSocket link".into(),
            ));
            return Ok(());
        }
        let (expected_revision, client_identifier, client_type, is_classic) =
            if let Some((version, identifier)) = classic_hello {
                let _ = self.events.try_send(Event::Identified {
                    version: version.clone(),
                    identifier: identifier.clone(),
                });
                (version, identifier, "FLASH".to_owned(), true)
            } else {
                (
                    NITRO_REVISION.to_owned(),
                    "HTML5".to_owned(),
                    "NITRO".to_owned(),
                    false,
                )
            };
        if let Ok(mut rev) = peer.revision.lock() {
            *rev = expected_revision.clone();
        }
        let mut database = self.options.packet_info.clone();
        let mut publish_database = false;
        if !database.entries().is_empty() && database.version != expected_revision {
            let _ = self.events.try_send(Event::Status(format!(
                "Ignoring packet identifiers for revision {:?}; expected {:?}",
                database.version, expected_revision
            )));
            database = PacketInfoManager::new(&expected_revision, Vec::new());
            publish_database = true;
        }
        if is_classic && database.entries().is_empty() {
            if let Ok(guard) = self.classic_js_packet_info.lock() {
                if let Some(extracted) = guard.as_ref() {
                    if !extracted.entries().is_empty() {
                        database = PacketInfoManager::new(
                            &expected_revision,
                            extracted.entries().to_vec(),
                        );
                        publish_database = true;
                        let named_count = database
                            .entries()
                            .iter()
                            .filter(|entry| entry.name.is_some())
                            .count();
                        let _ = self.events.try_send(Event::Status(format!(
                            "Classic HTML5 packet identifiers extracted from launcher ({named_count} named / {} total)",
                            database.entries().len()
                        )));
                    }
                }
            }
        }
        if database.entries().is_empty() && self.options.fetch_packet_info {
            let _ = self.events.try_send(Event::Status(if is_classic {
                format!("Loading Classic HTML5 packet identifiers ({expected_revision})...")
            } else {
                "Loading Nitro packet identifiers...".into()
            }));
            let result = match NitroLookupSlot::reserve() {
                Ok(slot) => {
                    #[cfg(test)]
                    let lookup = self.options.nitro_lookup.clone();
                    let socks = self.options.upstream_socks.clone();
                    let rev_for_lookup = expected_revision.clone();
                    let worker = tokio::task::spawn_blocking(move || {
                        let _slot = slot;
                        #[cfg(test)]
                        if let Some(lookup) = lookup {
                            return lookup();
                        }
                        if is_classic {
                            PacketInfoManager::fetch_sulek_for_proxy(&rev_for_lookup, false, socks)
                        } else {
                            fetch_nitro_metadata(socks)
                        }
                    });
                    let mut closed = peer.stop.subscribe();
                    if peer.closed.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
                        return Err(io::Error::new(
                            io::ErrorKind::Interrupted,
                            "Nitro connection stopped",
                        ));
                    }
                    tokio::select! {
                        result = worker => result.map_err(|e| io::Error::other(e.to_string()))?,
                        _ = closed.changed() => return Err(io::Error::new(io::ErrorKind::Interrupted, "Nitro connection stopped")),
                    }
                }
                Err(error) => Err(error),
            };
            match result {
                Ok(info) if !info.entries().is_empty() => {
                    database = info;
                    publish_database = true;
                }
                Ok(_) if is_classic => {}
                Ok(info) => {
                    database = info;
                    publish_database = true;
                }
                Err(e) => {
                    if !is_classic {
                        let _ = self.events.try_send(Event::Status(format!(
                            "Nitro connected without packet names: {e}"
                        )));
                    }
                }
            }
        }
        // Serialize extension initialization with close(), so stopping during a
        // packet-name lookup cannot leave extensions attached to a closed game.
        let _connection = self
            .active
            .lock()
            .map_err(|_| io::Error::other("web active lock poisoned"))?;
        if peer.closed.load(Ordering::Acquire) || self.stop.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Nitro connection stopped",
            ));
        }
        if publish_database {
            let _ = self
                .events
                .try_send(Event::PacketIdentifiers(database.clone()));
        }
        if let Some(safety) = &self.options.packet_safety {
            if let Ok(mut safety) = safety.lock() {
                safety.register_metadata(&expected_revision, &database);
            }
        }
        if let Some(host) = &self.options.extensions {
            let mut session = peer
                .extension_session
                .lock()
                .map_err(|_| io::Error::other("Nitro extension session lock poisoned"))?;
            *session = Some(host.start_owned_connection(ConnectionDetails {
                host: uri.host().unwrap_or("").into(),
                port: uri.port_u16().unwrap_or(
                    if matches!(uri.scheme_str(), Some("https" | "wss")) {
                        443
                    } else {
                        80
                    },
                ),
                version: expected_revision.clone(),
                identifier: client_identifier,
                client_type,
                packets: database.clone(),
            })?);
        }
        if let Some(service) = &self.options.admin_service {
            if let Ok(mut service) = service.lock() {
                service.on_connect();
            }
        }
        *peer
            .schedule_metadata
            .lock()
            .map_err(|_| io::Error::other("Nitro metadata lock poisoned"))? =
            Some(Arc::new(database));
        peer.ready.store(true, Ordering::Release);
        peer.notify.notify_waiters();
        let connected_port =
            uri.port_u16()
                .unwrap_or(if matches!(uri.scheme_str(), Some("https" | "wss")) {
                    443
                } else {
                    80
                });
        let label_prefix = if is_classic { "Classic HTML5" } else { "Nitro" };
        let _ = self.events.try_send(Event::Connected(format!(
            "{label_prefix} {}:{connected_port}",
            uri.host().unwrap_or("")
        )));
        Ok(())
    }
    #[cfg(test)]
    async fn packet(
        self: &Arc<Self>,
        direction: Direction,
        packet: Packet,
        injected: bool,
    ) -> io::Result<Option<Packet>> {
        self.packet_for_revision(direction, packet, injected, NITRO_REVISION.to_owned(), None)
            .await
    }
    async fn received_packet(
        self: &Arc<Self>,
        peer: &Peer,
        direction: Direction,
        packet: Packet,
    ) -> io::Result<Option<Packet>> {
        let revision = peer.revision();
        let is_classic_users = self.options.classic_js_mode
            && direction == Direction::ToClient
            && peer.schedule_metadata.lock().ok().is_some_and(|metadata| {
                metadata.as_ref().is_some_and(|info| {
                    info.version == revision
                        && info
                            .by_name(direction, "Users")
                            .is_some_and(|entry| entry.header == packet.header())
                })
            });
        let (packet, compatibility) = if is_classic_users {
            match crate::classic_js_room::UsersCompatibility::decode(&packet) {
                Some((legacy, saved)) => (legacy, Some(saved)),
                None => (packet, None),
            }
        } else {
            (packet, None)
        };
        self.packet_for_revision(direction, packet, false, revision, compatibility)
            .await
    }
    async fn packet_for_revision(
        self: &Arc<Self>,
        direction: Direction,
        packet: Packet,
        injected: bool,
        revision: String,
        mut compatibility: Option<crate::classic_js_room::UsersCompatibility>,
    ) -> io::Result<Option<Packet>> {
        let state = self.clone();
        tokio::task::spawn_blocking(move || {
            let _serial = state
                .pipeline
                .lock()
                .map_err(|_| io::Error::other("Nitro pipeline lock poisoned"))?;
            let mut message = Message {
                packet,
                direction,
                index: state.index.fetch_add(1, Ordering::Relaxed),
                blocked: false,
            };
            if !injected {
                if let Some(safety) = &state.options.packet_safety {
                    if let Ok(mut safety) = safety.lock() {
                        safety.observe(&revision, direction, message.packet.header());
                    }
                }
                if let Some(service) = &state.options.admin_service {
                    if let Ok(mut service) = service.lock() {
                        service.on_message(&mut message);
                    }
                }
                state
                    .rules
                    .lock()
                    .map_err(|_| io::Error::other("Nitro rule lock poisoned"))?
                    .apply(&mut message);
                if let Some(host) = &state.options.extensions {
                    if let Some(saved) = compatibility.as_mut() {
                        host.intercept_with(&mut message, |info, packet| {
                            saved
                                .prepare_for_extension(info, packet)
                                .map_err(io::Error::other)
                        })?;
                    } else {
                        host.intercept(&mut message)?;
                    }
                }
            }
            if let Some(saved) = compatibility {
                // Keep the client and logger/replay view in the real HTML5 wire format.
                // A blocked packet is never sent, even if an extension truncated it.
                message.packet = saved
                    .finish(message.packet, message.blocked)
                    .map_err(io::Error::other)?;
            }
            let output = if message.blocked {
                None
            } else {
                Some(message.packet.clone())
            };
            let _ = state.events.try_send(Event::Packet(message));
            Ok(output)
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))?
    }
}
#[derive(Clone)]
struct Handler(
    Arc<Shared>,
    u8,
    Option<crate::unity_assets::UnityAsset>,
    Arc<str>,
);
impl Handler {
    async fn handle_asset_request(&mut self, mut request: Request<Body>) -> RequestOrResponse {
        if request.method() == hudsucker::hyper::Method::GET
            && request.uri().path() == "/proxy.pac"
            && matches!(
                request.uri().host(),
                None | Some("127.0.0.1") | Some("localhost") | Some("::1") | Some("[::1]")
            )
        {
            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/x-ns-proxy-autoconfig")
                .header("cache-control", "no-store")
                .body(Body::from(self.3.as_ref().to_owned()))
                .unwrap()
                .into();
        }
        if self.0.options.classic_js_mode
            && request
                .headers()
                .get("upgrade")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
            && crate::classic_js::is_classic_js_websocket(request.uri())
            && !request.headers().contains_key("sec-websocket-protocol")
        {
            request.headers_mut().insert(
                "sec-websocket-protocol",
                crate::classic_js::CLASSIC_JS_SUBPROTOCOL.parse().unwrap(),
            );
        }
        let is_city_wasm = request
            .uri()
            .host()
            .is_some_and(crate::nitro::is_habbocity_host)
            && request.uri().path().ends_with(".wasm");
        let is_classic_js = self.0.options.classic_js_mode
            && crate::classic_js::is_classic_js_script(
                request.uri().host().unwrap_or(""),
                request.uri().path(),
            );
        self.1 = if request.uri().host() == Some("images.hartico.tv")
            && request.uri().path() == "/cosmos/img/logos/logo.png"
        {
            1
        } else if is_city_wasm {
            2
        } else if is_classic_js {
            4
        } else {
            0
        };
        self.2 = self.0.options.unity.as_ref().and_then(|_| {
            crate::unity_assets::UnityAsset::from_url(
                request.uri().host().unwrap_or(""),
                request.uri().path(),
            )
        });
        if self.2.is_some() {
            self.1 = 3;
        }
        if self.1 != 0 {
            for name in [
                "if-none-match",
                "if-modified-since",
                "accept-encoding",
                "cache-control",
                "age",
                "etag",
                "last-modified",
                "date",
                "expires",
            ] {
                request.headers_mut().remove(name);
            }
            request
                .headers_mut()
                .insert("accept-encoding", "identity".parse().unwrap());
        }
        request.into()
    }
    async fn handle_asset_response(&mut self, mut response: Response<Body>) -> Response<Body> {
        // Prevent browsers from upgrading proxied Cloudflare/CDN hosts (e.g. HabboCity) to
        // HTTP/3 (QUIC/UDP), which would bypass the local HTTP/1.1+TLS proxy.
        response.headers_mut().remove("alt-svc");
        if self.1 == 0 || response.status() != StatusCode::OK {
            return response;
        }
        use http_body_util::BodyExt;
        let (mut parts, mut body) = response.into_parts();
        if self.1 == 3 || self.1 == 4 {
            for name in [
                "age",
                "cache-control",
                "etag",
                "if-none-match",
                "if-modified-since",
                "last-modified",
                "date",
                "expires",
            ] {
                parts.headers.remove(name);
            }
            parts
                .headers
                .insert("cache-control", "no-store".parse().unwrap());
            parts
                .headers
                .insert("x-modified-by", "G-Earth-Rust".parse().unwrap());
            if self.1 == 3
                && self
                    .2
                    .as_ref()
                    .is_some_and(|asset| asset.kind == crate::unity_assets::AssetKind::Data)
            {
                return Response::from_parts(parts, body);
            }
        }
        let maximum = if self.1 == 3 {
            crate::unity_wasm::MAX_WASM
        } else if self.1 == 4 {
            32 * 1024 * 1024
        } else {
            16 * 1024 * 1024
        };
        let mut bytes = Vec::new();
        let download_timeout = if self.1 == 3 {
            Duration::from_secs(180)
        } else if self.1 == 4 {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(20)
        };
        let result = tokio::time::timeout(download_timeout, async {
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(io::Error::other)?;
                if let Ok(data) = frame.into_data() {
                    if bytes.len() + data.len() > maximum {
                        return Err(io::Error::other("Browser asset exceeds its size limit"));
                    }
                    bytes.extend_from_slice(&data);
                }
            }
            Ok::<(), io::Error>(())
        })
        .await
        .unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Browser asset download timed out",
            ))
        });
        if let Err(e) = result {
            let _ = self.0.events.try_send(Event::Error(e.to_string()));
            return Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .body(Body::from("Hotel asset could not be read"))
                .unwrap();
        }
        if self.1 == 3 {
            let asset = self.2.clone().unwrap();
            let settings = self.0.options.unity.clone().unwrap();
            let result = tokio::task::spawn_blocking(move || {
                crate::unity_assets::modify(&asset, &bytes, &settings)
            })
            .await
            .map_err(io::Error::other)
            .and_then(|result| result);
            return match result {
                Ok(bytes) => {
                    parts.headers.remove("transfer-encoding");
                    parts.headers.remove("content-md5");
                    parts.headers.remove("digest");
                    parts
                        .headers
                        .insert("content-length", bytes.len().to_string().parse().unwrap());
                    Response::from_parts(parts, Body::from(bytes))
                }
                Err(error) => {
                    let _ = self
                        .0
                        .events
                        .try_send(Event::Error(format!("Unity asset patch failed: {error}")));
                    Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::from(
                            "Unity asset patch failed; see G-Earth Rust status",
                        ))
                        .unwrap()
                }
            };
        }
        if self.1 == 4 {
            let is_gzip = parts
                .headers
                .get("content-encoding")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
            let token_hex = crate::classic_js::token_to_hex(&self.0.options.classic_js_token);
            let auto_reload = self
                .0
                .options
                .classic_js_auto_reload
                .load(Ordering::Acquire);
            let result = tokio::task::spawn_blocking(
                move || -> io::Result<(Vec<u8>, Option<PacketInfoManager>)> {
                    use std::io::Read;
                    let plain = if is_gzip {
                        let mut decoded = Vec::new();
                        flate2::read::GzDecoder::new(&bytes[..])
                            .take(32 * 1024 * 1024 + 1)
                            .read_to_end(&mut decoded)?;
                        if decoded.len() > 32 * 1024 * 1024 {
                            return Err(io::Error::other(
                                "Classic HTML5 launcher exceeds 32 MiB after decompression",
                            ));
                        }
                        decoded
                    } else {
                        bytes
                    };
                    let source = String::from_utf8(plain).map_err(|_| {
                        io::Error::other("Classic HTML5 launcher response was not UTF-8 JavaScript")
                    })?;
                    let extracted = crate::classic_js::extract_packet_info(&source);
                    let patched = crate::classic_js::patch_launcher_js_with_options(
                        &source,
                        &token_hex,
                        auto_reload,
                    )?;
                    Ok((patched.into_bytes(), extracted))
                },
            )
            .await
            .map_err(io::Error::other)
            .and_then(|result| result);
            return match result {
                Ok((patched_bytes, extracted)) => {
                    parts.headers.remove("transfer-encoding");
                    parts.headers.remove("content-encoding");
                    parts.headers.remove("content-md5");
                    parts.headers.remove("digest");
                    parts.headers.remove("cache-control");
                    parts.headers.remove("etag");
                    parts.headers.remove("last-modified");
                    parts.headers.remove("expires");
                    parts.headers.remove("age");
                    parts.headers.insert(
                        "cache-control",
                        "no-store, no-cache, must-revalidate".parse().unwrap(),
                    );
                    parts.headers.insert(
                        "content-length",
                        patched_bytes.len().to_string().parse().unwrap(),
                    );
                    let extracted_count = extracted.as_ref().map_or(0, |info| info.entries().len());
                    let named_count = extracted.as_ref().map_or(0, |info| {
                        info.entries()
                            .iter()
                            .filter(|entry| entry.name.is_some())
                            .count()
                    });
                    if let Some(info) = extracted {
                        if let Ok(mut slot) = self.0.classic_js_packet_info.lock() {
                            *slot = Some(info);
                        }
                    }
                    let _ = self.0.events.try_send(Event::Status(if extracted_count > 0 {
                        format!(
                            "Classic HTML5 launcher patched ({named_count} named / {extracted_count} total packet IDs extracted); waiting for game WebSocket..."
                        )
                    } else {
                        "Classic HTML5 launcher patched; waiting for game WebSocket...".into()
                    }));
                    Response::from_parts(parts, Body::from(patched_bytes))
                }
                Err(error) => {
                    let _ = self.0.events.try_send(Event::Error(format!(
                        "Classic HTML5 launcher patch failed: {error}"
                    )));
                    Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::from(
                            "Classic HTML5 launcher patch failed; see G-Earth Rust status",
                        ))
                        .unwrap()
                }
            };
        }
        if self.1 == 1 {
            match crate::nitro_assets::hartico_key(&bytes) {
                Ok(key) => {
                    if let Ok(mut target) = self.0.hartico_key.lock() {
                        *target = Some(key);
                    }
                }
                Err(e) => {
                    let _ = self
                        .0
                        .events
                        .try_send(Event::Error(format!("Hartico key extraction failed: {e}")));
                }
            }
        }
        if self.1 == 2 {
            if self.0.options.city_mode {
                for name in [
                    "age",
                    "cache-control",
                    "etag",
                    "if-none-match",
                    "if-modified-since",
                    "last-modified",
                    "date",
                    "expires",
                ] {
                    parts.headers.remove(name);
                }
                parts
                    .headers
                    .insert("cache-control", "no-store".parse().unwrap());
            }
            if self.0.options.allow_city_helper {
                let wasm = bytes.clone();
                let socks = self.0.options.upstream_socks.clone();
                match tokio::task::spawn_blocking(move || {
                    if let Some(socks) = socks {
                        crate::web_socks::fetch_city(socks, &wasm)
                    } else {
                        crate::nitro_city::fetch_keys(&wasm)
                    }
                })
                .await
                {
                    Ok(Ok(keys)) => {
                        if let Ok(mut target) = self.0.city_keys.lock() {
                            *target = Some(keys);
                        }
                        let _ = self
                            .0
                            .events
                            .try_send(Event::Status("HabboCity crypto keys extracted".into()));
                    }
                    Ok(Err(e)) => {
                        let _ = self
                            .0
                            .events
                            .try_send(Event::Error(format!("Nitro Helper failed: {e}")));
                    }
                    Err(e) => {
                        let _ = self.0.events.try_send(Event::Error(e.to_string()));
                    }
                }
            } else if self.0.city_keys.lock().is_ok_and(|keys| keys.is_none()) {
                let _=self.0.events.try_send(Event::Status("HabboCity requires imported key data or an explicit Nitro Helper opt-in before reloading".into()));
            }
        }
        Response::from_parts(parts, Body::from(bytes))
    }
}
impl HttpHandler for Handler {
    async fn handle_request(
        &mut self,
        _ctx: &HttpContext,
        request: Request<Body>,
    ) -> RequestOrResponse {
        self.handle_asset_request(request).await
    }
    async fn handle_response(
        &mut self,
        _ctx: &HttpContext,
        response: Response<Body>,
    ) -> Response<Body> {
        self.handle_asset_response(response).await
    }
    async fn should_intercept_connect(
        &mut self,
        _ctx: &HttpContext,
        _request: &Request<Body>,
    ) -> bool {
        !self.0.stop.load(Ordering::Acquire)
    }
}
impl WebSocketHandler for Handler {
    async fn handle_websocket(
        self,
        ctx: WebSocketContext,
        mut stream: impl Stream<Item = Result<WsMessage, WsError>> + Unpin + Send + 'static,
        mut sink: impl Sink<WsMessage, Error = WsError> + Unpin + Send + 'static,
    ) {
        let (direction, key, uri) = match ctx {
            WebSocketContext::ClientToServer { src, dst, .. } => (
                Direction::ToServer,
                PeerKey {
                    client: src,
                    uri: dst.to_string(),
                },
                dst,
            ),
            WebSocketContext::ServerToClient { src, dst, .. } => (
                Direction::ToClient,
                PeerKey {
                    client: dst,
                    uri: src.to_string(),
                },
                src,
            ),
        };
        let peer = match self.0.peer(key) {
            Ok(p) => p,
            Err(e) => {
                let _ = self.0.events.try_send(Event::Error(e.to_string()));
                let _ = sink.close().await;
                return;
            }
        };
        let receiver = peer
            .receivers
            .lock()
            .ok()
            .and_then(|mut r| r[side(direction)].take());
        let Some(mut injections) = receiver else {
            self.0.close(&peer);
            return;
        };
        let mut stopping = peer.stop.subscribe();
        let mut tick = tokio::time::interval(Duration::from_millis(5));
        let mut decoder = FrameDecoder::default();
        let mut decided = false;
        let is_city_host = uri.host().is_some_and(crate::nitro::is_habbocity_host);
        let is_classic_js_ws =
            self.0.options.classic_js_mode && crate::classic_js::is_classic_js_websocket(&uri);
        let result:io::Result<()> = async {
            loop {
                if self.0.stop.load(Ordering::Acquire)||peer.closed.load(Ordering::Acquire){break;}
                tokio::select! {
                    _=stopping.changed()=>break,
                    _=tick.tick(), if direction==Direction::ToServer&&peer.ready.load(Ordering::Acquire)=>{
                        if let Some(host)=&self.0.options.extensions{if let Some(epoch)=*peer.extension_session.lock().map_err(|_|io::Error::other("Nitro extension session lock poisoned"))?{host.forward_owned_injections(epoch,|direction,packet|peer.enqueue_retaining(direction,packet))?;}}
                    },
                    packet=injections.recv()=>{
                        let Some(packet)=packet else{break;};
                        peer.queued.fetch_sub(packet.bytes().len(),Ordering::AcqRel);
                        if let Some(packet)=self.0.packet_for_revision(direction,packet,true,peer.revision(),None).await?{
                            let mut modifier=peer.modifier.lock().await;
                            let bytes=modifier.encode(direction,packet.bytes().to_vec())?;
                            sink.send(WsMessage::Binary(bytes.into())).await.map_err(io::Error::other)?;
                        }
                    },
                    message=stream.next()=>{
                        let Some(message)=message else{break;};let message=message.map_err(io::Error::other)?;
                        if let WsMessage::Binary(bytes)=message {
                            if direction==Direction::ToServer&&!decided {
                                decided=true;
                                if is_classic_js_ws {
                                    let classic_hello = crate::classic_js::parse_client_hello(&bytes)
                                        .or_else(|| Some(("classic-js".into(), "FLASH32".into())));
                                    self.0
                                        .activate_session(
                                            &peer,
                                            &uri,
                                            CityActivation::Replace,
                                            classic_hello,
                                        )
                                        .await?;
                                } else {
                                    let url=uri.to_string();
                                    let normalized_url=crate::nitro::normalize_websocket_url(&url);
                                    let configured=self.0.options.hotels.find(&url).is_some()
                                        ||(self.0.options.city_mode&&is_city_host)
                                        ||self.0.options.websocket_urls.iter().any(|u|{match u.strip_suffix('*'){Some(prefix)=>normalized_url.starts_with(prefix),None=>u==normalized_url.as_ref()}});
                                    let parsed_first_header=first_evawire_header(&bytes);
                                    let hello=parsed_first_header==Some(4000);
                                    let city_link_control=is_city_host&&parsed_first_header.is_some_and(|h|(7701..=7705).contains(&h)||h==2419);
                                    let city_plain=hello||city_link_control;
                                    let city_activation=if !is_city_host {
                                        CityActivation::None
                                    } else if parsed_first_header==Some(7702) {
                                        CityActivation::Migrate
                                    } else {
                                        CityActivation::Replace
                                    };
                                    if self.0.options.detect_nitro&&(configured||hello){
                                        {
                                            let mut modifier=peer.modifier.lock().await;
                                            if matches!(*modifier,Modifier::HabboCityPending){
                                                if city_plain {
                                                    *modifier=Modifier::Plain;
                                                    let _=self.0.events.try_send(Event::Status(format!("HabboCity connected (Nitro EvaWire): {url}")));
                                                } else {
                                                    let keys=self.0.city_keys.lock().map_err(|_|io::Error::other("HabboCity key lock poisoned"))?.clone().ok_or_else(||io::Error::other("HabboCity keys are unavailable; import keys or enable Nitro Helper, then reload (Ctrl+F5) https://habbocity.fr/hotel"))?;
                                                    *modifier=Modifier::HabboCity(Box::new(crate::nitro_city::HabboCity::new(keys)));
                                                    let _=self.0.events.try_send(Event::Status(format!("HabboCity connected (City crypto): {url}")));
                                                }
                                            }
                                        }
                                        self.0.activate_with_migration(&peer,&uri,city_activation).await?;
                                    }
                                }
                            }
                            if peer.active.load(Ordering::Acquire){
                                while !peer.ready.load(Ordering::Acquire)&&!peer.closed.load(Ordering::Acquire){let notified=peer.notify.notified();if peer.ready.load(Ordering::Acquire)||peer.closed.load(Ordering::Acquire){break;}notified.await;}
                                if peer.closed.load(Ordering::Acquire){break;}
                                let decoded = {
                                    let mut modifier = peer.modifier.lock().await;
                                    modifier.decode(direction, bytes.to_vec())?
                                };
                                match decoded {
                                    Decoded::Drop => {
                                        let _ = self.0.events.try_send(Event::Status(
                                            "Classic HTML5 RC4 encryption synchronized".into(),
                                        ));
                                    }
                                    Decoded::Bypass(bytes) => {
                                        sink.send(WsMessage::Binary(bytes.into()))
                                            .await
                                            .map_err(io::Error::other)?;
                                    }
                                    Decoded::PacketBytes(bytes) => {
                                        for chunk in bytes.chunks(65536) {
                                            decoder.push(chunk).map_err(io::Error::other)?;
                                            while let Some(packet) =
                                                decoder.next_packet().map_err(io::Error::other)?
                                            {
                                                let outgoing = if is_city_host
                                                    && (7701..=7705).contains(&packet.header())
                                                {
                                                    Some(packet)
                                                } else {
                                                    self.0
                                                        .received_packet(
                                                            &peer,
                                                            direction,
                                                            packet,
                                                        )
                                                        .await?
                                                };
                                                if let Some(packet) = outgoing {
                                                    let mut modifier = peer.modifier.lock().await;
                                                    let bytes = modifier.encode(
                                                        direction,
                                                        packet.bytes().to_vec(),
                                                    )?;
                                                    sink.send(WsMessage::Binary(bytes.into()))
                                                        .await
                                                        .map_err(io::Error::other)?;
                                                }
                                            }
                                        }
                                    }
                                }
                            }else{sink.send(WsMessage::Binary(bytes)).await.map_err(io::Error::other)?;}
                        }else{let close=message.is_close();sink.send(message).await.map_err(io::Error::other)?;if close{break;}}
                    },
                }
            }Ok(())
        }.await;
        if let Err(e) = result {
            if !self.0.stop.load(Ordering::Acquire) && !peer.closed.load(Ordering::Acquire) {
                let _ = self.0.events.try_send(Event::Error(e.to_string()));
            }
        }
        self.0.finish(&peer);
        let _ = sink.close().await;
    }
}
pub struct WebProxy {
    state: Arc<Shared>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<JoinHandle<()>>,
    pub address: SocketAddr,
    pub pac_url: String,
    pub certificate_path: PathBuf,
    pub certificate_der: Vec<u8>,
}
impl WebProxy {
    pub fn start(options: WebOptions) -> io::Result<(Self, Receiver<Event>)> {
        if !options.listen.ip().is_loopback() {
            return Err(io::Error::other("HTTP proxy must bind loopback"));
        }
        let identity = ProxyIdentity::ensure(&options.identity_directory)?;
        let ca = identity.authority()?;
        let listener = TcpListener::bind(options.listen)?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let (events, receiver) = mpsc::sync_channel(2048);
        let pac_script: Arc<str> = Arc::from(generate_pac_script(address, &options.pac_hosts));
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() % 1_000_000)
            .unwrap_or(1);
        let pac_url = format!("http://{address}/proxy.pac?v={nonce}");
        let state = Arc::new(Shared {
            city_keys: Mutex::new(options.city_keys.clone()),
            classic_js_packet_info: Mutex::new(None),
            options,
            hartico_key: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let actor = state.clone();
        let (stop, shutdown) = oneshot::channel();
        let (ready, started) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let electron_session: Option<
                Arc<Mutex<crate::classic_js_asar::ClassicElectronSession>>,
            > = actor.options.classic_js_mode.then(|| {
                let token_hex = crate::classic_js::token_to_hex(&actor.options.classic_js_token);
                Arc::new(Mutex::new(
                    crate::classic_js_asar::ClassicElectronSession::new(token_hex),
                ))
            });
            let result = (|| -> io::Result<()> {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()?;
                let result=runtime.block_on(async{
            let provider=aws_lc_rs::default_provider();let _=provider.clone().install_default();let mut roots=rustls::RootCertStore::empty();roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());for der in &actor.options.extra_roots{roots.add(CertificateDer::from(der.clone())).map_err(io::Error::other)?;}
            let tls=rustls::ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions().map_err(io::Error::other)?.with_root_certificates(roots).with_no_client_auth();
            let connector=hyper_rustls::HttpsConnectorBuilder::new().with_tls_config(tls.clone()).https_or_http().enable_http1().wrap_connector(crate::socks_http::OutboundConnector::new(actor.options.upstream_socks.clone()));let listener=tokio::net::TcpListener::from_std(listener)?;
            let mut builder=Proxy::builder().with_listener(listener).with_ca(ca).with_http_connector(connector).with_websocket_connector(Connector::Rustls(Arc::new(tls))).with_http_handler(Handler(actor.clone(),0,None,pac_script.clone())).with_websocket_handler(Handler(actor.clone(),0,None,pac_script.clone()));
            if let Some(socks)=actor.options.upstream_socks.clone(){builder=builder.with_upstream_dialer(crate::web_socks::dialer(socks));}
            let proxy=builder.build().map_err(io::Error::other)?;
            let flush_actor=actor.clone(); tokio::spawn(async move { while !flush_actor.stop.load(Ordering::Acquire) { flush_actor.events.flush(); tokio::time::sleep(Duration::from_millis(5)).await; } });
            if let Some(electron) = electron_session.clone() {
                let el_actor = actor.clone();
                tokio::spawn(async move {
                    let mut warned_locked = false;
                    loop {
                        if el_actor.stop.load(Ordering::Acquire) {
                            break;
                        }
                        let el_ref = electron.clone();
                        let report = tokio::task::spawn_blocking(move || {
                            el_ref.lock().ok().map(|mut guard| guard.sync())
                        })
                        .await
                        .ok()
                        .flatten();
                        if let Some(report) = report {
                            if let Some(info) = report.packet_info {
                                let extracted_count = info.entries().len();
                                let named_count = info
                                    .entries()
                                    .iter()
                                    .filter(|entry| entry.name.is_some())
                                    .count();
                                if let Ok(mut slot) = el_actor.classic_js_packet_info.lock() {
                                    if slot.is_none() {
                                        *slot = Some(info);
                                    }
                                }
                                let _ = el_actor.events.try_send(Event::Status(format!(
                                    "Classic HTML5 Launcher ready ({named_count} named / {extracted_count} total packet IDs extracted); launch Habbo Classic from Habbo Launcher or browser"
                                )));
                            } else if !report.newly_patched.is_empty() {
                                let _ = el_actor.events.try_send(Event::Status(
                                    "Classic HTML5 Launcher patched; launch Habbo Classic from Habbo Launcher or browser".into(),
                                ));
                            }
                            if !report.locked.is_empty() && !warned_locked {
                                warned_locked = true;
                                let _ = el_actor.events.try_send(Event::Status(
                                    "Classic HTML5 Launcher is already open — close Habbo Classic and relaunch it from Habbo Launcher so G-Earth can attach".into(),
                                ));
                            } else if report.locked.is_empty() {
                                warned_locked = false;
                            }
                        }
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                });
            }
            let _=ready.send(());let _=actor.events.try_send(Event::Listening(address));tokio::select!{result=proxy.start()=>result.map_err(io::Error::other),_=shutdown=>Ok(())}
        });
                runtime.shutdown_timeout(Duration::from_secs(1));
                result
            })();
            if let Some(electron) = electron_session {
                if let Ok(mut guard) = electron.lock() {
                    guard.restore_all();
                }
            }
            if let Err(e) = result {
                let _ = actor.events.try_send(Event::Error(e.to_string()));
            }
            actor.close_all();
            // On an unexpected proxy exit, retain final lifecycle events until
            // they reach the consumer. Explicit stop still cancels promptly.
            while !actor.stop.load(Ordering::Acquire) && !actor.events.flush() {
                thread::sleep(Duration::from_millis(5));
            }
        });
        let mut proxy = Self {
            state,
            stop: Some(stop),
            worker: Some(worker),
            address,
            pac_url,
            certificate_path: identity.certificate_path,
            certificate_der: identity.certificate_der,
        };
        if started.recv_timeout(Duration::from_secs(5)).is_err() {
            proxy.stop();
            return Err(io::Error::other(
                "HTTP proxy initialization failed; check TLS configuration",
            ));
        }
        Ok((proxy, receiver))
    }
    pub fn connected(&self) -> bool {
        self.state.active().is_some()
    }
    pub fn schedule_context(&self) -> Option<NitroScheduleContext> {
        let peer = self.state.active()?;
        let version = peer.revision();
        let packets = peer.schedule_metadata.lock().ok()?.as_ref()?.clone();
        Some(NitroScheduleContext {
            peer,
            version,
            packets,
        })
    }
    pub fn inject_for_session(
        &self,
        context: &NitroScheduleContext,
        direction: Direction,
        packet: Packet,
    ) -> io::Result<()> {
        let active = self
            .state
            .active
            .lock()
            .map_err(|_| io::Error::other("Nitro active lock poisoned"))?;
        let peer = active
            .as_ref()
            .filter(|peer| Arc::ptr_eq(peer, &context.peer) && peer.ready.load(Ordering::Acquire))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "Nitro session changed"))?;
        let metadata = peer
            .schedule_metadata
            .lock()
            .map_err(|_| io::Error::other("Nitro metadata lock poisoned"))?;
        if !metadata
            .as_ref()
            .is_some_and(|packets| Arc::ptr_eq(packets, &context.packets))
        {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "Nitro metadata changed",
            ));
        }
        peer.enqueue(direction, packet)
    }
    pub fn update_schedule_metadata(&self, packets: PacketInfoManager) -> bool {
        if packets.version != NITRO_REVISION {
            return false;
        }
        let Ok(active) = self.state.active.lock() else {
            return false;
        };
        let Some(peer) = active.as_ref().filter(|peer| {
            peer.ready.load(Ordering::Acquire) && !peer.closed.load(Ordering::Acquire)
        }) else {
            return false;
        };
        let Ok(mut metadata) = peer.schedule_metadata.lock() else {
            return false;
        };
        if metadata.is_none() {
            return false;
        }
        *metadata = Some(Arc::new(packets));
        true
    }
    pub fn inject(&self, direction: Direction, packet: Packet) -> io::Result<()> {
        self.state
            .active()
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotConnected, "no Nitro client connected")
            })?
            .enqueue(direction, packet)
    }
    pub fn set_rules(&self, rules: Rules) -> io::Result<()> {
        *self
            .state
            .rules
            .lock()
            .map_err(|_| io::Error::other("Nitro rule lock poisoned"))? = rules;
        Ok(())
    }
    pub fn stop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        self.state.close_all();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl Drop for WebProxy {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod classic_room_tests {
    use super::*;
    use crate::extension::{self, ExtensionInfo};
    use crate::extension_host::HostEvent;
    use crate::packet::{read_frame, write_frame};
    use crate::parsers::entity::HEntity;
    use crate::rules::{Action, Rule};

    fn test_state_and_peer(
        classic: bool,
        name: &str,
        revision: &str,
        metadata_revision: &str,
        host: Option<Arc<ExtensionHost>>,
    ) -> (Arc<Shared>, Peer, mpsc::Receiver<Event>) {
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.classic_js_mode = classic;
        options.extensions = host;
        let (sender, receiver) = mpsc::sync_channel(32);
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(sender),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = Peer::new(
            PeerKey {
                client: "127.0.0.1:1234".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::Plain,
        );
        *peer.revision.lock().unwrap() = revision.into();
        *peer.schedule_metadata.lock().unwrap() = Some(Arc::new(PacketInfoManager::new(
            metadata_revision,
            vec![crate::packet_info::PacketInfo {
                header: 2659,
                direction: Direction::ToClient,
                name: Some(name.into()),
                hash: None,
                structure: None,
                source: "fixture".into(),
            }],
        )));
        (state, peer, receiver)
    }

    // Spawn a real TCP extension peer speaking the beta-29 wire protocol.
    // `handle` runs on every intercepted Message, returning the manipulated Message.
    fn spawn_peer(
        host: &ExtensionHost,
        events: &mpsc::Receiver<HostEvent>,
        title: &str,
        expected_packets: usize,
        mut handle: impl FnMut(Message) -> Message + Send + 'static,
    ) -> std::thread::JoinHandle<Vec<Packet>> {
        let mut stream = std::net::TcpStream::connect(host.address).unwrap();
        let timeout = std::time::Duration::from_secs(5);
        stream.set_read_timeout(Some(timeout)).unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 2);
        let info = ExtensionInfo {
            title: title.into(),
            author: "test".into(),
            version: "1".into(),
            description: String::new(),
            on_click: false,
            file: None,
            cookie: String::new(),
            can_leave: true,
            can_delete: true,
        };
        write_frame(&mut stream, &extension::info_response(&info).unwrap()).unwrap();
        let HostEvent::Pending { id, .. } = events.recv_timeout(timeout).unwrap() else {
            panic!("expected pending extension");
        };
        host.approve(id).unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 7);
        assert!(matches!(
            events.recv_timeout(timeout),
            Ok(HostEvent::Connected { .. })
        ));
        std::thread::spawn(move || {
            let mut observed = Vec::with_capacity(expected_packets);
            for _ in 0..expected_packets {
                let mut frame = read_frame(&mut stream).unwrap();
                assert_eq!(frame.header(), 3);
                let message = Message::parse(&frame.read_long_string().unwrap()).unwrap();
                observed.push(message.packet.clone());
                let updated = handle(message);
                write_frame(&mut stream, &extension::manipulated(&updated).unwrap()).unwrap();
            }
            observed
        })
    }

    #[test]
    fn classic_users_pipeline_preserves_wire_logs_and_extension_edits() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "121_classic-js-0e1b55ee3578";
        let (legacy, modern) = crate::classic_js_room::tests::fixture();
        for (classic, name, metadata_revision, direction) in [
            (true, "Users", revision, Direction::ToClient),
            (false, "Users", revision, Direction::ToClient),
            (true, "OtherPacket", revision, Direction::ToClient),
            (true, "Users", "older-build", Direction::ToClient),
            (true, "Users", revision, Direction::ToServer),
        ] {
            let adapted = classic
                && name == "Users"
                && metadata_revision == revision
                && direction == Direction::ToClient;
            let (host, peers) = if adapted {
                let (host, events) =
                    ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
                let qx = spawn_peer(&host, &events, "QX Scripter", 2, |m| m);
                let old = spawn_peer(&host, &events, "legacy", 2, |m| m);
                (Some(host), Some((qx, old)))
            } else {
                (None, None)
            };
            let (state, peer, receiver) =
                test_state_and_peer(classic, name, revision, metadata_revision, host);
            let output = runtime
                .block_on(state.received_packet(&peer, direction, modern.clone()))
                .unwrap()
                .unwrap();
            assert_eq!(output.bytes(), modern.bytes());
            assert!(!output.edited);
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected logged packet")
            };
            assert_eq!(logged.packet.bytes(), modern.bytes());
            let Some((qx, old)) = peers else {
                continue;
            };

            let mut edited = HEntity::parse(&mut legacy.clone()).unwrap();
            edited[1].name = "renamed".into();
            let replacement = HEntity::construct(&edited, 2659).unwrap();
            state.rules.lock().unwrap().entries.push(Rule {
                enabled: true,
                direction,
                header: 2659,
                action: Action::Replace(replacement.clone()),
            });
            let output = runtime
                .block_on(state.received_packet(&peer, direction, modern.clone()))
                .unwrap()
                .unwrap();
            let (normalized, _) =
                crate::classic_js_room::UsersCompatibility::decode(&output).unwrap();
            assert_eq!(normalized.bytes(), replacement.bytes());
            let native = qx.join().unwrap();
            let compatible = old.join().unwrap();
            assert_eq!(native[0].bytes(), modern.bytes());
            assert_eq!(native[1].bytes(), output.bytes());
            assert_eq!(compatible[0].bytes(), legacy.bytes());
            assert_eq!(compatible[1].bytes(), replacement.bytes());
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected edited log")
            };
            assert_eq!(logged.packet.bytes(), output.bytes());

            state.rules.lock().unwrap().entries[0].action = Action::Block;
            assert!(runtime
                .block_on(state.received_packet(&peer, direction, modern.clone()))
                .unwrap()
                .is_none());
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected blocked log")
            };
            assert!(logged.blocked);
            // Even when blocked by a rule, logger retains the real HTML5 wire bytes.
            assert_eq!(logged.packet.bytes(), modern.bytes());
        }
    }

    #[test]
    fn classic_users_single_qx_and_single_legacy_extensions() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "147_classic-js-fixture";
        let (legacy, modern) = crate::classic_js_room::tests::fixture();

        // 1. QX Scripter alone: receives native HTML5, unmodified bytes forwarded & logged.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let qx = spawn_peer(&host, &events, "QX Scripter", 1, |m| m);
            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap()
                .unwrap();
            assert_eq!(out.bytes(), modern.bytes());
            assert!(!out.edited);
            assert_eq!(qx.join().unwrap()[0].bytes(), modern.bytes());
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected logged packet");
            };
            assert_eq!(logged.packet.bytes(), modern.bytes());
        }

        // 2. Legacy extension alone: receives legacy, client & logger receive native HTML5.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let old = spawn_peer(&host, &events, "G-Friends", 1, |m| m);
            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap()
                .unwrap();
            assert_eq!(out.bytes(), modern.bytes());
            assert!(!out.edited);
            assert_eq!(old.join().unwrap()[0].bytes(), legacy.bytes());
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected logged packet");
            };
            assert_eq!(logged.packet.bytes(), modern.bytes());
        }
    }

    #[test]
    fn classic_users_legacy_then_qx_and_simultaneous_multi_extension_edits() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "147_classic-js-fixture";
        let (legacy, modern) = crate::classic_js_room::tests::fixture();

        // 1. Legacy -> QX: legacy renames user 1 & removes pet; QX sees native
        //    with renamed user 1 + original collectibles for user 1 & user 2,
        //    then edits user 2's collectibles and forwards to client.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let legacy_peer = spawn_peer(&host, &events, "G-Python", 1, |mut m| {
                let mut entities = HEntity::parse(&mut m.packet.clone()).unwrap();
                entities[0].name = "legacy-renamed".into();
                entities.retain(|e| e.id != 3); // remove pet
                m.packet = HEntity::construct(&entities, m.packet.header()).unwrap();
                m.packet.edited = true;
                m
            });
            let qx_peer = spawn_peer(&host, &events, "QX Scripter", 1, |mut m| {
                m.packet = crate::classic_js_room::tests::rewrite_native_collectibles(
                    &m.packet,
                    2,
                    "qx-extra",
                    "qx-outfit",
                    &[(7, 8, 9), (10, 11, 12)],
                    777,
                );
                m
            });
            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap()
                .unwrap();

            assert_eq!(legacy_peer.join().unwrap()[0].bytes(), legacy.bytes());
            let qx_seen = &qx_peer.join().unwrap()[0];
            assert!(qx_seen.bytes().windows(7).any(|w| w == b"extra-2"));
            let qx_entities = HEntity::parse(&mut qx_seen.clone()).unwrap();
            assert_eq!(qx_entities.len(), 4);
            assert_eq!(qx_entities[0].name, "legacy-renamed");

            // Final output must retain BOTH legacy edit and QX collectible edit.
            assert!(out.bytes().windows(8).any(|w| w == b"qx-extra"));
            assert!(out.bytes().windows(9).any(|w| w == b"qx-outfit"));
            let final_entities = HEntity::parse(&mut out.clone()).unwrap();
            assert_eq!(
                final_entities.iter().map(|e| e.id).collect::<Vec<_>>(),
                [1, 2, 4, 5]
            );
            assert_eq!(final_entities[0].name, "legacy-renamed");
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected logged packet");
            };
            assert_eq!(logged.packet.bytes(), out.bytes());
        }

        // 2. Simultaneous 4-peer chain: Legacy A -> QX A -> Legacy B -> QX B
        //    Tests avatar edits, collectible edits, reordering, and insertion.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let legacy_a = spawn_peer(&host, &events, "LegacyA", 1, |mut m| {
                let mut entities = HEntity::parse(&mut m.packet.clone()).unwrap();
                entities[0].name = "from-legacy-a".into();
                m.packet = HEntity::construct(&entities, m.packet.header()).unwrap();
                m.packet.edited = true;
                m
            });
            let qx_a = spawn_peer(&host, &events, "QX Scripter", 1, |mut m| {
                m.packet = crate::classic_js_room::tests::rewrite_native_collectibles(
                    &m.packet,
                    1,
                    "qx-a-extra",
                    "qx-a-outfit",
                    &[(11, 22, 33)],
                    888,
                );
                m
            });
            let legacy_b = spawn_peer(&host, &events, "LegacyB", 1, |mut m| {
                let mut entities = HEntity::parse(&mut m.packet.clone()).unwrap();
                entities.swap(0, 1);
                let mut added = entities[0].clone();
                added.id = 500;
                added.index = 510;
                added.name = "inserted-by-legacy-b".into();
                entities.push(added);
                m.packet = HEntity::construct(&entities, m.packet.header()).unwrap();
                m.packet.edited = true;
                m
            });
            let qx_b = spawn_peer(&host, &events, "qx scripter", 1, |m| m);

            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap()
                .unwrap();

            assert_eq!(legacy_a.join().unwrap()[0].bytes(), legacy.bytes());
            let qx_a_seen = qx_a.join().unwrap().remove(0);
            assert!(crate::classic_js_room::UsersCompatibility::decode(&qx_a_seen).is_some());
            let legacy_b_seen = legacy_b.join().unwrap().remove(0);
            assert!(crate::classic_js_room::UsersCompatibility::decode(&legacy_b_seen).is_none());
            let qx_b_seen = qx_b.join().unwrap().remove(0);
            assert_eq!(qx_b_seen.bytes(), out.bytes());

            // Verify all edits survived: LegacyA rename, QXA collectibles,
            // LegacyB swap + inserted Habbo with empty HTML5 collectible tail.
            assert!(out.bytes().windows(10).any(|w| w == b"qx-a-extra"));
            assert!(out.bytes().windows(11).any(|w| w == b"qx-a-outfit"));
            let final_entities = HEntity::parse(&mut out.clone()).unwrap();
            assert_eq!(
                final_entities.iter().map(|e| e.id).collect::<Vec<_>>(),
                [2, 1, 3, 4, 5, 500]
            );
            assert_eq!(final_entities[1].name, "from-legacy-a");
            assert_eq!(final_entities[5].name, "inserted-by-legacy-b");
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected logged packet");
            };
            assert_eq!(logged.packet.bytes(), out.bytes());
        }
    }

    #[test]
    fn classic_users_blocking_by_qx_and_legacy_extensions() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "147_classic-js-fixture";
        let (_, modern) = crate::classic_js_room::tests::fixture();

        // 1. Blocked by QX Scripter: subsequent legacy extension must NOT receive it.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let qx = spawn_peer(&host, &events, "QX Scripter", 1, |mut m| {
                m.blocked = true;
                m
            });
            let _legacy = spawn_peer(&host, &events, "LegacyNeverCalled", 0, |m| m);
            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap();
            assert!(out.is_none());
            assert_eq!(qx.join().unwrap()[0].bytes(), modern.bytes());
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected blocked log");
            };
            assert!(logged.blocked);
            assert_eq!(logged.packet.bytes(), modern.bytes());
        }

        // 2. Blocked by legacy extension (even if truncated): QX must NOT receive it,
        //    and pipeline succeeds without crashing.
        {
            let (host, events) =
                ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
            let legacy = spawn_peer(&host, &events, "LegacyBlocker", 1, |mut m| {
                m.blocked = true;
                m.packet = Packet::new(m.packet.header());
                m
            });
            let _qx = spawn_peer(&host, &events, "QX Scripter", 0, |m| m);
            let (state, peer, receiver) =
                test_state_and_peer(true, "Users", revision, revision, Some(host));
            let out = runtime
                .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
                .unwrap();
            assert!(out.is_none());
            assert_eq!(legacy.join().unwrap().len(), 1);
            let Event::Packet(logged) = receiver.try_recv().unwrap() else {
                panic!("expected blocked log");
            };
            assert!(logged.blocked);
        }
    }

    #[test]
    fn classic_users_malformed_packets_pass_through_unchanged() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "147_classic-js-fixture";
        let (_, modern) = crate::classic_js_room::tests::fixture();
        let mut truncated = Packet::new(2659);
        truncated.append(&modern.bytes()[6..40]).unwrap();
        let truncated = Packet::from_bytes(truncated.bytes().to_vec()).unwrap();

        let (host, events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let qx = spawn_peer(&host, &events, "QX Scripter", 1, |m| m);
        let old = spawn_peer(&host, &events, "LegacyExt", 1, |m| m);
        let (state, peer, receiver) =
            test_state_and_peer(true, "Users", revision, revision, Some(host));

        let out = runtime
            .block_on(state.received_packet(&peer, Direction::ToClient, truncated.clone()))
            .unwrap()
            .unwrap();
        assert_eq!(out.bytes(), truncated.bytes());
        assert_eq!(qx.join().unwrap()[0].bytes(), truncated.bytes());
        assert_eq!(old.join().unwrap()[0].bytes(), truncated.bytes());
        let Event::Packet(logged) = receiver.try_recv().unwrap() else {
            panic!("expected logged packet");
        };
        assert_eq!(logged.packet.bytes(), truncated.bytes());
    }

    #[test]
    fn classic_users_127_avatars_room_with_qx_and_legacy_extensions() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let revision = "147_classic-js-fixture";
        let (legacy, modern) = crate::classic_js_room::tests::crowded_room_fixture(127);

        let (host, events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let qx = spawn_peer(&host, &events, "QX Scripter", 1, |m| m);
        let old = spawn_peer(&host, &events, "G-Friends", 1, |m| m);
        let (state, peer, receiver) =
            test_state_and_peer(true, "Users", revision, revision, Some(host));

        let out = runtime
            .block_on(state.received_packet(&peer, Direction::ToClient, modern.clone()))
            .unwrap()
            .unwrap();

        assert_eq!(out.bytes(), modern.bytes());
        assert!(!out.edited);
        let qx_packet = qx.join().unwrap().remove(0);
        let old_packet = old.join().unwrap().remove(0);
        assert_eq!(qx_packet.bytes(), modern.bytes());
        assert_eq!(old_packet.bytes(), legacy.bytes());
        assert_eq!(HEntity::parse(&mut qx_packet.clone()).unwrap().len(), 127);
        assert_eq!(HEntity::parse(&mut old_packet.clone()).unwrap().len(), 127);
        let Event::Packet(logged) = receiver.try_recv().unwrap() else {
            panic!("expected logged packet");
        };
        assert_eq!(logged.packet.bytes(), modern.bytes());
    }
}

#[cfg(test)]
mod unity_http_tests {
    use super::*;
    use crate::unity_assets::UnityAssets;
    use std::io::{Read, Write};
    struct Directory(PathBuf);
    impl Drop for Directory {
        fn drop(&mut self) {
            for file in ["ca/gearth-proxy-cert.pem", "ca/gearth-proxy-key.pem"] {
                let _ = std::fs::remove_file(self.0.join(file));
            }
            let _ = std::fs::remove_dir(self.0.join("ca"));
            let _ = std::fs::remove_dir(&self.0);
        }
    }
    #[test]
    fn proxy_asset_handler_preserves_gzip_and_updates_headers_without_changing_system_settings() {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let directory = Directory(std::env::temp_dir().join(format!(
                "gearth-unity-http-{}",
                random
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )));
        std::fs::create_dir(&directory.0).unwrap();
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), directory.0.join("ca"));
        options.unity = Some(UnityAssets {
            websocket_port: 12345,
            token: "a".repeat(64),
            cache_directory: directory.0.join("unused"),
        });
        options.detect_nitro = false;
        let (mut proxy, _) = WebProxy::start(options).unwrap();
        let mut handler = Handler(proxy.state.clone(), 0, None, Arc::from(""));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async{
            use http_body_util::BodyExt;
            let url="https://images.habbo.com/habbo-webgl-clients/TEST-1/WebGL/habbo2020-global-prod/StreamingAssets/Version.txt";let request=Request::builder().uri(url).header("if-none-match","old-tag").header("accept-encoding","gzip, br").body(Body::empty()).unwrap();let RequestOrResponse::Request(request)=handler.handle_asset_request(request).await else{panic!("asset request was not forwarded")};assert!(!request.headers().contains_key("if-none-match"));assert_eq!(request.headers()["accept-encoding"],"identity");
            let mut encoder=flate2::write::GzEncoder::new(Vec::new(),flate2::Compression::fast());encoder.write_all(b"fixture-version").unwrap();let bytes=encoder.finish().unwrap();let response=Response::builder().header("etag","old-tag").header("last-modified","old-date").header("content-encoding","gzip").header("content-length",bytes.len()).body(Body::from(bytes)).unwrap();let response=handler.handle_asset_response(response).await;assert_eq!(response.status(),StatusCode::OK);assert_eq!(response.headers()["cache-control"],"no-store");assert_eq!(response.headers()["x-modified-by"],"G-Earth-Rust");assert_eq!(response.headers()["content-encoding"],"gzip");assert!(!response.headers().contains_key("etag"));assert!(!response.headers().contains_key("last-modified"));let length=response.headers()["content-length"].to_str().unwrap().parse::<usize>().unwrap();let bytes=response.into_body().collect().await.unwrap().to_bytes();assert_eq!(bytes.len(),length);let mut text=String::new();flate2::read::GzDecoder::new(bytes.as_ref()).read_to_string(&mut text).unwrap();assert_eq!(text,"fixture-version - G-Earth Rust");
            let data_url=url.replace("StreamingAssets/Version.txt","Build/habbo2020-global-prod.data.gz");let request=Request::builder().uri(data_url).body(Body::empty()).unwrap();let _=handler.handle_asset_request(request).await;let response=Response::builder().header("etag","data-tag").body(Body::from("original-data")).unwrap();let response=handler.handle_asset_response(response).await;assert!(!response.headers().contains_key("etag"));assert_eq!(response.into_body().collect().await.unwrap().to_bytes(),"original-data");
            let request=Request::builder().uri(url).body(Body::empty()).unwrap();let _=handler.handle_asset_request(request).await;let response=Response::builder().status(404).header("etag","error-tag").body(Body::from("not found")).unwrap();let response=handler.handle_asset_response(response).await;assert_eq!(response.status(),StatusCode::NOT_FOUND);assert_eq!(response.headers()["etag"],"error-tag");
        });
        proxy.stop();
    }
}

#[cfg(test)]
mod injection_queue_tests {
    use super::*;
    #[test]
    fn full_outgoing_queue_does_not_block_incoming_schedule() {
        use crate::scheduler::Scheduler;
        use std::time::{Instant, SystemTime};
        let peer = Peer::new(
            PeerKey {
                client: "127.0.0.1:1234".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        );
        peer.active.store(true, Ordering::Release);
        for _ in 0..128 {
            peer.enqueue(Direction::ToServer, Packet::new(1)).unwrap();
        }
        let mut incoming = peer.receivers.lock().unwrap()[side(Direction::ToClient)]
            .take()
            .unwrap();
        let mut outgoing = peer.receivers.lock().unwrap()[side(Direction::ToServer)]
            .take()
            .unwrap();
        let now = Instant::now();
        let wall = SystemTime::now();
        let mut scheduler = Scheduler::default();
        scheduler
            .add(
                Packet::new(777),
                Direction::ToServer,
                Duration::from_secs(1),
                Some(1),
                now,
            )
            .unwrap();
        scheduler
            .add(
                Packet::new(778),
                Direction::ToClient,
                Duration::from_secs(1),
                Some(1),
                now,
            )
            .unwrap();
        let error = scheduler
            .dispatch_with_wall_clock(now, wall, |direction, packet| {
                peer.enqueue(direction, packet.clone())
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(incoming.try_recv().unwrap().header(), 778);
        assert_eq!(scheduler.jobs.len(), 1);
        assert_eq!(scheduler.jobs[0].packet.header(), 777);
        let first = outgoing.try_recv().unwrap();
        peer.queued.fetch_sub(first.bytes().len(), Ordering::AcqRel);
        scheduler
            .dispatch_with_wall_clock(now, wall, |direction, packet| {
                peer.enqueue(direction, packet.clone())
            })
            .unwrap();
        assert!(scheduler.jobs.is_empty());
        for _ in 0..127 {
            outgoing.try_recv().unwrap();
        }
        assert_eq!(outgoing.try_recv().unwrap().header(), 777);
    }

    #[test]
    fn full_and_closed_queues_return_the_original_packet_and_restore_budget() {
        let peer = Peer::new(
            PeerKey {
                client: "127.0.0.1:1234".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        );
        peer.active.store(true, Ordering::Release);
        let mut receiver = peer.receivers.lock().unwrap()[side(Direction::ToClient)]
            .take()
            .unwrap();
        for header in 0..128 {
            peer.enqueue(Direction::ToClient, Packet::new(header))
                .unwrap();
        }
        let queued_bytes = peer.queued.load(Ordering::Acquire);
        let packet = Packet::new(500);
        let address = packet.bytes().as_ptr();
        let (error, packet) = peer
            .enqueue_retaining(Direction::ToClient, packet)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(packet.bytes().as_ptr(), address);
        assert_eq!(peer.queued.load(Ordering::Acquire), queued_bytes);
        let first = receiver.try_recv().unwrap();
        peer.queued.fetch_sub(first.bytes().len(), Ordering::AcqRel);
        peer.enqueue_retaining(Direction::ToClient, packet).unwrap();
        while let Ok(packet) = receiver.try_recv() {
            peer.queued
                .fetch_sub(packet.bytes().len(), Ordering::AcqRel);
        }
        drop(receiver);
        let (error, _) = peer
            .enqueue_retaining(Direction::ToClient, Packet::new(501))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotConnected);
        assert_eq!(peer.queued.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::{
        extension::{self, ExtensionInfo},
        extension_host::HostEvent,
        packet::{read_frame, write_frame},
    };
    use std::net::TcpStream;

    static NITRO_LOOKUP_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn city_helper_never_uploads_without_session_opt_in_with_socks() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.upstream_socks = Some(crate::socks::SocksConfig {
            proxy: listener.local_addr().unwrap().to_string(),
            credentials: None,
        });
        assert!(!options.allow_city_helper);
        let (events, receiver) = mpsc::sync_channel(16);
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut handler = Handler(state, 2, None, Arc::from(""));
            let response = Response::builder()
                .status(200)
                .body(Body::from(b"\0asm\x01\0\0\0".to_vec()))
                .unwrap();
            assert_eq!(
                handler.handle_asset_response(response).await.status(),
                StatusCode::OK
            );
        });
        assert!(receiver.try_iter().any(|event| matches!(event, Event::Status(text) if text.contains("explicit Nitro Helper opt-in"))));
        assert_eq!(
            listener.accept().err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn city_mode_peer_starts_pending_and_intercepts_habbocity_wasm() {
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.city_mode = true;
        options.fetch_packet_info = false;
        let (events, _receiver) = mpsc::sync_channel(16);
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let key = PeerKey {
            client: "127.0.0.1:50000".parse().unwrap(),
            uri: "wss://habblet.habbocity.fr/".into(),
        };
        // Does not fail eagerly when city_keys are absent (allows plain Nitro 4000 / 7701 auto-detection).
        let peer = state.peer(key).unwrap();
        assert!(matches!(
            *peer.modifier.blocking_lock(),
            Modifier::HabboCityPending
        ));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let mut handler = Handler(state.clone(), 0, None, Arc::from(""));
            let req = Request::builder()
                .uri("https://habbocity.fr/assets/city_crypto_v2.wasm")
                .body(Body::empty())
                .unwrap();
            let _ = handler.handle_asset_request(req).await;
            assert_eq!(handler.1, 2);

            // Simulate HabboCity Link 1 activation, seamless Link 2 (header 7702) migration,
            // and fresh hotel reload replacement (header 7701) while old link is still open.
            let uri: Uri = "wss://websocket.habbocity.fr:443/websocket/"
                .parse()
                .unwrap();
            state
                .activate_with_migration(&peer, &uri, CityActivation::Replace)
                .await
                .unwrap();
            let peer2 = state
                .peer(PeerKey {
                    client: "127.0.0.1:50001".parse().unwrap(),
                    uri: "wss://websocket.habbocity.fr:443/websocket/".into(),
                })
                .unwrap();
            state
                .activate_with_migration(&peer2, &uri, CityActivation::Migrate)
                .await
                .unwrap();
            assert!(peer2.ready.load(Ordering::Acquire));
            // Closing Link 1 after migration must NOT disconnect active Link 2.
            state.finish(&peer);
            assert!(state.active().is_some_and(|a| a.key == peer2.key));

            // A fresh reload (7701) supersedes peer2 cleanly instead of failing.
            let peer3 = state
                .peer(PeerKey {
                    client: "127.0.0.1:50002".parse().unwrap(),
                    uri: "wss://websocket.habbocity.fr:443/websocket/".into(),
                })
                .unwrap();
            state
                .activate_with_migration(&peer3, &uri, CityActivation::Replace)
                .await
                .unwrap();
            assert!(peer2.closed.load(Ordering::Acquire));
            assert!(state.active().is_some_and(|a| a.key == peer3.key));

            // Coalesced EvaWire frames (e.g. 7701 + 2419 in one WS binary message) still extract 7701.
            let mut coalesced = Packet::new(7701);
            coalesced.put_i32(0).unwrap();
            let mut combined = coalesced.bytes().to_vec();
            combined.extend_from_slice(Packet::new(2419).bytes());
            assert_eq!(first_evawire_header(&combined), Some(7701));
            assert_eq!(first_evawire_header(&[0, 0, 0, 1, 0x1E]), None);

            // Verify PAC script generation and live /proxy.pac HTTP handler.
            let pac_hosts = pac_hosts_for_options(true, &Hotels::beta29(), &[]);
            assert_eq!(pac_hosts, vec!["habbocity.fr".to_owned()]);
            let pac = generate_pac_script("127.0.0.1:1234".parse().unwrap(), &pac_hosts);
            assert!(pac.contains(r#"h === "habbocity.fr" || shExpMatch(h, "*.habbocity.fr")"#));
            assert!(pac.contains(r#"PROXY 127.0.0.1:1234; DIRECT"#));
            assert!(pac.contains(r#"return "DIRECT";"#));

            let mut pac_handler = Handler(state.clone(), 0, None, Arc::from(pac.as_str()));
            let pac_req = Request::builder()
                .method(hudsucker::hyper::Method::GET)
                .uri("/proxy.pac?v=42")
                .body(Body::empty())
                .unwrap();
            match pac_handler.handle_asset_request(pac_req).await {
                RequestOrResponse::Response(resp) => {
                    assert_eq!(resp.status(), StatusCode::OK);
                    assert_eq!(
                        resp.headers()
                            .get("content-type")
                            .and_then(|v| v.to_str().ok()),
                        Some("application/x-ns-proxy-autoconfig")
                    );
                }
                RequestOrResponse::Request(_) => panic!("expected /proxy.pac response"),
            }
        });
    }

    #[test]
    fn nitro_fetches_metadata_without_extension_host_and_handles_failure() {
        let _test_lock = NITRO_LOOKUP_TEST_LOCK.lock().unwrap();
        use crate::{packet_info::PacketInfo, packet_safety::PacketSafety};
        for succeed in [true, false] {
            let safety = Arc::new(Mutex::new(PacketSafety::default()));
            let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
            options.packet_safety = Some(safety.clone());
            options.nitro_lookup = Some(Arc::new(move || {
                if !succeed {
                    return Err(io::Error::other("fixture offline"));
                }
                Ok(PacketInfoManager::new(
                    NITRO_REVISION,
                    vec![PacketInfo {
                        header: 900,
                        name: Some("Known".into()),
                        hash: None,
                        structure: None,
                        direction: Direction::ToServer,
                        source: "fixture".into(),
                    }],
                ))
            }));
            let (events, receiver) = mpsc::sync_channel(16);
            let state = Arc::new(Shared {
                options,
                hartico_key: Mutex::new(None),
                city_keys: Mutex::new(None),
                classic_js_packet_info: Mutex::new(None),
                peers: Mutex::new(HashMap::new()),
                active: Mutex::new(None),
                rules: Mutex::new(Rules::default()),
                pipeline: Mutex::new(()),
                events: RelayEventSink::new(events),
                index: AtomicI32::new(0),
                stop: AtomicBool::new(false),
            });
            let peer = Arc::new(Peer::new(
                PeerKey {
                    client: "127.0.0.1:1234".parse().unwrap(),
                    uri: "ws://fixture".into(),
                },
                Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
            ));
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(state.activate(&peer, &"ws://fixture".parse().unwrap()))
                .unwrap();
            assert!(peer.ready.load(Ordering::Acquire));
            assert_eq!(
                safety
                    .lock()
                    .unwrap()
                    .is_safe(Some(NITRO_REVISION), Direction::ToServer, 900),
                succeed
            );
            let events: Vec<_> = receiver.try_iter().collect();
            if succeed {
                assert!(events.iter().any(
                    |event| matches!(event, Event::PacketIdentifiers(db) if db.entries().len() == 1)
                ));
            } else {
                assert!(events.iter().any(
                    |event| matches!(event, Event::Status(text) if text.contains("fixture offline"))
                ));
            }
            state.close(&peer);
        }
    }

    #[test]
    fn closing_nitro_peer_cancels_wait_for_stalled_metadata_without_starting_session() {
        let _test_lock = NITRO_LOOKUP_TEST_LOCK.lock().unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let (host, _) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), Vec::new()).unwrap();
        let epoch = host
            .start_owned_connection(ConnectionDetails {
                host: "old".into(),
                port: 1,
                version: "OLD".into(),
                identifier: String::new(),
                client_type: "FLASH".into(),
                packets: PacketInfoManager::default(),
            })
            .unwrap();
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.extensions = Some(host.clone());
        options.nitro_lookup = Some(Arc::new(move || {
            started_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            finished_tx.send(()).unwrap();
            Ok(PacketInfoManager::default())
        }));
        let (events, receiver) = mpsc::sync_channel(16);
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1234".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let task_state = state.clone();
            let task_peer = peer.clone();
            let task = tokio::spawn(async move {
                task_state
                    .activate(&task_peer, &"ws://fixture".parse().unwrap())
                    .await
            });
            started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            state.close(&peer);
            let result = tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert!(!peer.ready.load(Ordering::Acquire));
            release_tx.send(()).unwrap();
            finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        assert!(!receiver
            .try_iter()
            .any(|event| matches!(event, Event::Connected(_) | Event::PacketIdentifiers(_))));
        assert!(host.end_owned_connection(epoch));
        host.stop();
    }

    #[test]
    fn nitro_proxy_stop_returns_while_metadata_provider_is_stalled() {
        let _test_lock = NITRO_LOOKUP_TEST_LOCK.lock().unwrap();
        use hudsucker::tokio_tungstenite::{
            accept_async, client_async, tungstenite::Message as WsMessage,
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                for file in ["ca/gearth-proxy-cert.pem", "ca/gearth-proxy-key.pem"] {
                    let _ = std::fs::remove_file(self.0.join(file));
                }
                let _ = std::fs::remove_dir(self.0.join("ca"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let directory = Directory(std::env::temp_dir().join(format!(
            "gearth-nitro-stop-{:032x}",
            u128::from_ne_bytes(random)
        )));
        std::fs::create_dir(&directory.0).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), directory.0.join("ca"));
        options.nitro_lookup = Some(Arc::new(move || {
            started_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
            finished_tx.send(()).unwrap();
            Ok(PacketInfoManager::default())
        }));
        let (mut proxy, _) = WebProxy::start(options).unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let remote = listener.local_addr().unwrap();
            let upstream = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = accept_async(stream).await.unwrap();
                let _ = socket.next().await;
            });
            let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
            stream
                .write_all(
                    format!("CONNECT {remote} HTTP/1.1\r\nHost: {remote}\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
            let mut response = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !response.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).await.unwrap();
                    response.push(byte[0]);
                    assert!(response.len() < 8192);
                }
            })
            .await
            .unwrap();
            assert!(String::from_utf8(response)
                .unwrap()
                .starts_with("HTTP/1.1 200"));
            let (mut client, _) = client_async(format!("ws://{remote}/game"), stream)
                .await
                .unwrap();
            let mut hello = Packet::new(4000);
            hello.put_i32(0).unwrap();
            client
                .send(WsMessage::Binary(hello.bytes().to_vec().into()))
                .await
                .unwrap();
            started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let start = std::time::Instant::now();
            proxy.stop();
            assert!(start.elapsed() < Duration::from_secs(3));
            assert!(!proxy.connected());
            release_tx.send(()).unwrap();
            finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            drop(client);
            tokio::time::timeout(Duration::from_secs(5), upstream)
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[test]
    fn cancelled_nitro_lookup_cannot_replace_new_extension_metadata() {
        use crate::packet_info::PacketInfo;
        let _test_lock = NITRO_LOOKUP_TEST_LOCK.lock().unwrap();
        let (host, host_events) =
            ExtensionHost::start("127.0.0.1:0".parse().unwrap(), Vec::new()).unwrap();
        let mut extension_peer = TcpStream::connect(host.address).unwrap();
        extension_peer
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 2);
        let info = ExtensionInfo {
            title: "fixture".into(),
            author: "test".into(),
            version: "1".into(),
            description: String::new(),
            on_click: false,
            file: None,
            cookie: String::new(),
            can_leave: true,
            can_delete: true,
        };
        write_frame(
            &mut extension_peer,
            &extension::info_response(&info).unwrap(),
        )
        .unwrap();
        let id = match host_events.recv_timeout(Duration::from_secs(3)).unwrap() {
            HostEvent::Pending { id, .. } => id,
            event => panic!("{event:?}"),
        };
        host.approve(id).unwrap();
        assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 7);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, finished_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let calls = AtomicUsize::new(0);
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let cache = std::env::temp_dir().join(format!(
            "gearth-nitro-race-{:032x}.bin",
            u128::from_ne_bytes(random)
        ));
        let worker_cache = cache.clone();
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.extensions = Some(host.clone());
        options.nitro_lookup = Some(Arc::new(move || {
            let index = calls.fetch_add(1, Ordering::AcqRel);
            let result = PacketInfoManager::load_or_refresh(
                &worker_cache,
                NITRO_REVISION,
                std::time::SystemTime::now() + Duration::from_secs(301),
                || {
                    if index == 0 {
                        started_tx.send(()).unwrap();
                        release_rx.lock().unwrap().recv().unwrap();
                    }
                    let header = if index == 0 { 901 } else { 902 };
                    Ok(PacketInfoManager::new(
                        NITRO_REVISION,
                        vec![PacketInfo {
                            header,
                            name: Some("Known".into()),
                            hash: None,
                            structure: None,
                            direction: Direction::ToServer,
                            source: "fixture".into(),
                        }],
                    ))
                },
            );
            if index == 0 {
                finished_tx.send(()).unwrap();
            }
            result
        }));
        let (events, receiver) = mpsc::sync_channel(32);
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = |port| {
            Arc::new(Peer::new(
                PeerKey {
                    client: format!("127.0.0.1:{port}").parse().unwrap(),
                    uri: "ws://fixture".into(),
                },
                Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
            ))
        };
        let old = peer(1234);
        let new = peer(1235);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let old_state = state.clone(); let old_peer = old.clone();
            let task = tokio::spawn(async move { old_state.activate(&old_peer, &"ws://fixture".parse().unwrap()).await });
            started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            state.close(&old);
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap_err().kind(), io::ErrorKind::Interrupted);
            state.activate(&new, &"ws://fixture".parse().unwrap()).await.unwrap();
            let mut start = read_frame(&mut extension_peer).unwrap();
            assert_eq!(start.header(), 5);
            start.read_string().unwrap(); start.read_i32().unwrap();
            let version = start.read_string().unwrap(); start.read_string().unwrap(); start.read_string().unwrap();
            let metadata = PacketInfoManager::read_from(version, &mut start).unwrap();
            assert_eq!(metadata.entries()[0].header, 902);
            release_tx.send(()).unwrap();
            finished_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(PacketInfoManager::load_cache(&cache, NITRO_REVISION).unwrap().entries()[0].header, 902);
            write_frame(&mut extension_peer, &Packet::new(3)).unwrap();
            assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 4);
            let events: Vec<_> = receiver.try_iter().collect();
            assert_eq!(events.iter().filter(|event| matches!(event, Event::Connected(_))).count(), 1);
            assert!(events.iter().any(|event| matches!(event, Event::PacketIdentifiers(db) if db.entries().first().is_some_and(|entry| entry.header == 902))));
            assert!(!events.iter().any(|event| matches!(event, Event::PacketIdentifiers(db) if db.entries().first().is_some_and(|entry| entry.header == 901))));
            state.close(&new);
            assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 6);
        });
        drop(extension_peer);
        host.stop();
        std::fs::remove_file(cache).unwrap();
    }

    #[test]
    fn nitro_metadata_https_success_failure_and_cancel_use_local_trusted_server() {
        use crate::{packet_info::download_json, packet_safety::PacketSafety};
        use hudsucker::{
            certificate_authority::CertificateAuthority,
            rustls::{self, crypto::aws_lc_rs, pki_types::CertificateDer},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _test_lock = NITRO_LOOKUP_TEST_LOCK.lock().unwrap();
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                for file in [
                    "ca/gearth-proxy-cert.pem",
                    "ca/gearth-proxy-key.pem",
                    "cache_success.bin",
                    "cache_failure.bin",
                    "cache_stall.bin",
                    "race.bin",
                    "SHOCKWAVE-LATEST.bin",
                    "SHOCKWAVE-OLD.bin",
                    "SHOCKWAVE-EMPTY.bin",
                ] {
                    let _ = std::fs::remove_file(self.0.join(file));
                }
                let _ = std::fs::remove_dir(self.0.join("ca"));
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let directory = Directory(std::env::temp_dir().join(format!(
            "gearth-nitro-https-{:032x}",
            u128::from_ne_bytes(random)
        )));
        std::fs::create_dir(&directory.0).unwrap();
        let identity = ProxyIdentity::ensure(&directory.0.join("ca")).unwrap();
        let authority = identity.authority().unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(identity.certificate_der))
            .unwrap();
        let tls =
            rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
        let agent = ureq::AgentBuilder::new()
            .tls_config(Arc::new(tls))
            .try_proxy_from_env(false)
            .timeout(Duration::from_secs(5))
            .build();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            for mode in ["success", "failure", "malformed", "truncated", "oversized", "stall", "cache_success", "cache_failure", "cache_stall"] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = format!("localhost:{}", listener.local_addr().unwrap().port());
                let server_config = authority.gen_server_config(&address.parse().unwrap()).await;
                let (request_tx, request_rx) = mpsc::channel();
                let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
                let server = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let mut tls = tokio_rustls::TlsAcceptor::from(server_config).accept(stream).await.unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        let mut byte = [0]; tls.read_exact(&mut byte).await.unwrap(); request.push(byte[0]); assert!(request.len() < 8192);
                    }
                    assert!(request.starts_with(b"GET /fixture HTTP/1.1\r\n"));
                    request_tx.send(()).unwrap();
                    if matches!(mode, "stall" | "cache_stall") { release_rx.await.unwrap(); }
                    let body = match mode {
                        "failure" | "cache_failure" => "offline".to_string(),
                        "malformed" | "truncated" => "{".to_string(),
                        "oversized" => "x".repeat(8 * 1024 * 1024 + 1),
                        _ => r#"{"messages":{"incoming":[],"outgoing":[{"id":900,"name":"KnownComposer"}]}}"#.to_string(),
                    };
                    let status = if matches!(mode, "failure" | "cache_failure") { "503 Service Unavailable" } else { "200 OK" };
                    let length = if mode == "truncated" { body.len() + 100 } else { body.len() };
                    let headers = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
                    let _ = tls.write_all(headers.as_bytes()).await;
                    let _ = tls.write_all(body.as_bytes()).await;
                    let _ = tls.shutdown().await;
                });
                let url = format!("https://{address}/fixture");
                let agent = agent.clone();
                let cache = mode.starts_with("cache_").then(|| directory.0.join(format!("{mode}.bin")));
                if let Some(path) = &cache {
                    let old = PacketInfoManager::from_json(NITRO_REVISION, br#"{"messages":{"incoming":[],"outgoing":[{"id":899,"name":"OldComposer"}]}}"#).unwrap();
                    old.save_cache(path).unwrap();
                }
                let cache_for_worker = cache.clone();
                let (done_tx, done_rx) = mpsc::channel();
                let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
                let extension_fixture = if !matches!(mode, "success" | "stall" | "cache_success" | "cache_failure" | "cache_stall") {
                    let (host, host_events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), Vec::new()).unwrap();
                    let mut peer = TcpStream::connect(host.address).unwrap();
                    peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                    assert_eq!(read_frame(&mut peer).unwrap().header(), 2);
                    let info = ExtensionInfo { title: "fixture".into(), author: "test".into(), version: "1".into(), description: String::new(), on_click: false, file: None, cookie: String::new(), can_leave: true, can_delete: true };
                    write_frame(&mut peer, &extension::info_response(&info).unwrap()).unwrap();
                    let id = match host_events.recv_timeout(Duration::from_secs(3)).unwrap() { HostEvent::Pending { id, .. } => id, event => panic!("{event:?}") };
                    host.approve(id).unwrap();
                    assert_eq!(read_frame(&mut peer).unwrap().header(), 7);
                    options.extensions = Some(host.clone());
                    Some((host, peer))
                } else { None };
                let safety = Arc::new(Mutex::new(PacketSafety::default()));
                options.packet_safety = Some(safety.clone());
                options.nitro_lookup = Some(Arc::new(move || {
                    let fetch = || download_json(&agent, &url).and_then(|bytes| PacketInfoManager::from_json(NITRO_REVISION, &bytes).map_err(io::Error::other));
                    let result = if let Some(path) = &cache_for_worker {
                        PacketInfoManager::load_or_refresh(path, NITRO_REVISION, std::time::SystemTime::now() + Duration::from_secs(301), fetch)
                    } else { fetch() };
                    let _ = done_tx.send(result.as_ref().err().map(ToString::to_string));
                    result
                }));
                let (events, receiver) = mpsc::sync_channel(16);
                let state = Arc::new(Shared { options, hartico_key: Mutex::new(None), city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None), peers: Mutex::new(HashMap::new()), active: Mutex::new(None), rules: Mutex::new(Rules::default()), pipeline: Mutex::new(()), events: RelayEventSink::new(events), index: AtomicI32::new(0), stop: AtomicBool::new(false) });
                let peer = Arc::new(Peer::new(PeerKey { client: "127.0.0.1:1234".parse().unwrap(), uri: "ws://fixture".into() }, Modifier::new(&crate::nitro::HotelKind::Plain).unwrap()));
                let worker_state = state.clone(); let worker_peer = peer.clone();
                let task = tokio::spawn(async move { worker_state.activate(&worker_peer, &"ws://fixture".parse().unwrap()).await });
                request_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                if matches!(mode, "stall" | "cache_stall") {
                    state.close(&peer);
                    assert_eq!(tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap_err().kind(), io::ErrorKind::Interrupted);
                    release_tx.send(()).unwrap();
                } else {
                    tokio::time::timeout(Duration::from_secs(15), task).await.unwrap().unwrap().unwrap();
                    assert!(peer.ready.load(Ordering::Acquire));
                    assert_eq!(safety.lock().unwrap().is_safe(Some(NITRO_REVISION), Direction::ToServer, 900), matches!(mode, "success" | "cache_success"));
                    assert_eq!(safety.lock().unwrap().is_safe(Some(NITRO_REVISION), Direction::ToServer, 899), mode == "cache_failure");
                    if let Some((_, mut extension_peer)) = extension_fixture {
                        let mut start = read_frame(&mut extension_peer).unwrap();
                        assert_eq!(start.header(), 5);
                        start.read_string().unwrap(); start.read_i32().unwrap();
                        let version = start.read_string().unwrap(); start.read_string().unwrap(); start.read_string().unwrap();
                        assert!(PacketInfoManager::read_from(version, &mut start).unwrap().entries().is_empty());
                        let packet = Packet::new(77);
                        let pipeline = state.clone();
                        let forward = tokio::spawn(async move { pipeline.packet(Direction::ToServer, packet, false).await });
                        let mut intercepted = read_frame(&mut extension_peer).unwrap();
                        assert_eq!(intercepted.header(), 3);
                        let message = Message::parse(&intercepted.read_long_string().unwrap()).unwrap();
                        write_frame(&mut extension_peer, &extension::manipulated(&message).unwrap()).unwrap();
                        assert_eq!(forward.await.unwrap().unwrap().unwrap().header(), 77);
                        state.close(&peer);
                        assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 6);
                    }
                }
                let error = done_rx.recv_timeout(Duration::from_secs(15)).unwrap();
                match mode {
                    "success" | "stall" | "cache_success" | "cache_failure" | "cache_stall" => assert!(error.is_none(), "{error:?}"),
                    "failure" => assert!(error.unwrap().contains("503")),
                    "oversized" => assert!(error.unwrap().contains("8 MiB")),
                    "malformed" | "truncated" => assert!(error.is_some(), "{mode} unexpectedly succeeded"),
                    _ => unreachable!(),
                }
                tokio::time::timeout(Duration::from_secs(15), server).await.unwrap().unwrap();
                if matches!(mode, "stall" | "cache_stall") { assert!(!receiver.try_iter().any(|event| matches!(event, Event::PacketIdentifiers(_) | Event::Connected(_)))); }
                if let Some(path) = cache {
                    let cached = PacketInfoManager::load_cache(&path, NITRO_REVISION).unwrap();
                    assert_eq!(cached.entries()[0].header, if mode == "cache_failure" { 899 } else { 900 });
                }
                state.close(&peer);
            }
            // Exercise the actual Origins discovery and metadata sequence over
            // the same locally trusted HTTPS transport, with an isolated cache.
            for mode in ["latest", "fallback", "empty"] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = format!("localhost:{}", listener.local_addr().unwrap().port());
                let server_config = authority.gen_server_config(&address.parse().unwrap()).await;
                let expected = match mode { "latest" => "LATEST", "empty" => "EMPTY", _ => "OLD" };
                let server = tokio::spawn(async move {
                    for index in 0..2 {
                        let (stream, _) = listener.accept().await.unwrap();
                        let mut tls = tokio_rustls::TlsAcceptor::from(server_config.clone()).accept(stream).await.unwrap();
                        let mut request = Vec::new();
                        while !request.ends_with(b"\r\n\r\n") {
                            let mut byte = [0]; tls.read_exact(&mut byte).await.unwrap(); request.push(byte[0]); assert!(request.len() < 8192);
                        }
                        let expected_path = if index == 0 { "/releases?variant=shockwave-windows".to_owned() } else { format!("/releases/shockwave-windows/{expected}/messages") };
                        assert!(request.starts_with(format!("GET {expected_path} HTTP/1.1\r\n").as_bytes()));
                        let status = if index == 0 && mode == "fallback" { "503 Service Unavailable" } else { "200 OK" };
                        let body = if index == 0 { format!(r#"[{{"version":"{expected}"}}]"#) } else if mode == "empty" { r#"{"messages":{"incoming":[],"outgoing":[]}}"#.to_owned() } else { r#"{"messages":{"incoming":[],"outgoing":[{"id":900,"name":"KnownComposer"}]}}"#.to_owned() };
                        let headers = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        tls.write_all(headers.as_bytes()).await.unwrap(); tls.write_all(body.as_bytes()).await.unwrap();
                        // The client can close after reading the complete response, before close_notify.
                        let _ = tls.shutdown().await;
                    }
                });
                let agent = agent.clone();
                let base_url = format!("https://{address}");
                let cache_dir = directory.0.clone();
                let database = tokio::task::spawn_blocking(move || PacketInfoManager::fetch_sulek_using("OLD", true, &agent, &base_url, &cache_dir)).await.unwrap().unwrap();
                assert_eq!(database.version, if mode == "empty" { "OLD" } else { expected });
                assert_eq!(database.entries().len(), usize::from(mode != "empty"));
                let saved = PacketInfoManager::load_cache(&directory.0.join(format!("SHOCKWAVE-{expected}.bin")), expected).unwrap();
                assert_eq!(saved.entries().len(), database.entries().len());
                tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
            }
            // Keep the first HTTPS response pending while a replacement session
            // receives a second response and writes the same cache file.
            let cache = directory.0.join("race.bin");
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("localhost:{}", listener.local_addr().unwrap().port());
            let server_config = authority.gen_server_config(&address.parse().unwrap()).await;
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let mut release_rx = Some(release_rx);
                let mut tasks = Vec::new();
                for index in 0..2 {
                    let (stream, _) = listener.accept().await.unwrap();
                    let config = server_config.clone();
                    let started = started_tx.clone();
                    let release = if index == 0 { release_rx.take() } else { None };
                    tasks.push(tokio::spawn(async move {
                        let mut tls = tokio_rustls::TlsAcceptor::from(config).accept(stream).await.unwrap();
                        let mut request = Vec::new();
                        while !request.ends_with(b"\r\n\r\n") {
                            let mut byte = [0];
                            tls.read_exact(&mut byte).await.unwrap();
                            request.push(byte[0]);
                            assert!(request.len() < 8192);
                        }
                        started.send(index).unwrap();
                        if let Some(release) = release { release.await.unwrap(); }
                        let id = if index == 0 { 901 } else { 902 };
                        let body = format!(r#"{{"messages":{{"incoming":[],"outgoing":[{{"id":{id},"name":"KnownComposer"}}]}}}}"#);
                        let headers = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                        tls.write_all(headers.as_bytes()).await.unwrap();
                        tls.write_all(body.as_bytes()).await.unwrap();
                        tls.shutdown().await.unwrap();
                    }));
                }
                for task in tasks { task.await.unwrap(); }
            });
            let (host, host_events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), Vec::new()).unwrap();
            let mut extension_peer = TcpStream::connect(host.address).unwrap();
            extension_peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 2);
            let info = ExtensionInfo { title: "fixture".into(), author: "test".into(), version: "1".into(), description: String::new(), on_click: false, file: None, cookie: String::new(), can_leave: true, can_delete: true };
            write_frame(&mut extension_peer, &extension::info_response(&info).unwrap()).unwrap();
            let id = match host_events.recv_timeout(Duration::from_secs(3)).unwrap() { HostEvent::Pending { id, .. } => id, event => panic!("{event:?}") };
            host.approve(id).unwrap();
            assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 7);
            let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
            options.extensions = Some(host.clone());
            let url = format!("https://{address}/fixture");
            let worker_cache = cache.clone();
            let (finished_tx, finished_rx) = mpsc::channel();
            let agent = agent.clone();
            options.nitro_lookup = Some(Arc::new(move || {
                let result = PacketInfoManager::load_or_refresh(&worker_cache, NITRO_REVISION, std::time::SystemTime::now() + Duration::from_secs(301), || {
                    download_json(&agent, &url).and_then(|bytes| PacketInfoManager::from_json(NITRO_REVISION, &bytes).map_err(io::Error::other))
                });
                finished_tx.send(result.as_ref().map(|db| db.entries()[0].header).unwrap_or(0)).unwrap();
                result
            }));
            let (events, receiver) = mpsc::sync_channel(32);
            let state = Arc::new(Shared { options, hartico_key: Mutex::new(None), city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None), peers: Mutex::new(HashMap::new()), active: Mutex::new(None), rules: Mutex::new(Rules::default()), pipeline: Mutex::new(()), events: RelayEventSink::new(events), index: AtomicI32::new(0), stop: AtomicBool::new(false) });
            let peer = |port| Arc::new(Peer::new(PeerKey { client: format!("127.0.0.1:{port}").parse().unwrap(), uri: "ws://fixture".into() }, Modifier::new(&crate::nitro::HotelKind::Plain).unwrap()));
            let old = peer(1234); let new = peer(1235);
            let old_state = state.clone(); let old_peer = old.clone();
            let old_task = tokio::spawn(async move { old_state.activate(&old_peer, &"ws://fixture".parse().unwrap()).await });
            assert_eq!(started_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 0);
            state.close(&old);
            assert_eq!(tokio::time::timeout(Duration::from_secs(2), old_task).await.unwrap().unwrap().unwrap_err().kind(), io::ErrorKind::Interrupted);
            state.activate(&new, &"ws://fixture".parse().unwrap()).await.unwrap();
            assert_eq!(started_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 1);
            assert_eq!(finished_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 902);
            let mut start = read_frame(&mut extension_peer).unwrap();
            assert_eq!(start.header(), 5);
            start.read_string().unwrap(); start.read_i32().unwrap();
            let version = start.read_string().unwrap(); start.read_string().unwrap(); start.read_string().unwrap();
            assert_eq!(PacketInfoManager::read_from(version, &mut start).unwrap().entries()[0].header, 902);
            release_tx.send(()).unwrap();
            assert_eq!(finished_rx.recv_timeout(Duration::from_secs(3)).unwrap(), 901);
            assert_eq!(PacketInfoManager::load_cache(&cache, NITRO_REVISION).unwrap().entries()[0].header, 902);
            assert!(!receiver.try_iter().any(|event| matches!(event, Event::PacketIdentifiers(db) if db.entries().first().is_some_and(|entry| entry.header == 901))));
            state.close(&new);
            assert_eq!(read_frame(&mut extension_peer).unwrap().header(), 6);
            host.stop();
            tokio::time::timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
        });
        let test_directory = directory.0.clone();
        drop(directory);
        assert!(
            !test_directory.exists(),
            "HTTPS fixture left temporary files"
        );
    }

    #[test]
    fn nitro_discards_metadata_from_another_revision_without_extension_host() {
        use crate::{packet_info::PacketInfo, packet_safety::PacketSafety};
        for original in ["OLD", ""] {
            let safety = Arc::new(Mutex::new(PacketSafety::default()));
            let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
            options.packet_safety = Some(safety.clone());
            options.fetch_packet_info = false;
            options.packet_info = PacketInfoManager::new(
                original,
                vec![PacketInfo {
                    header: 777,
                    name: Some("OldPacket".into()),
                    hash: None,
                    structure: None,
                    direction: Direction::ToServer,
                    source: "fixture".into(),
                }],
            );
            let (events, receiver) = mpsc::sync_channel(16);
            let state = Arc::new(Shared {
                options,
                hartico_key: Mutex::new(None),
                city_keys: Mutex::new(None),
                classic_js_packet_info: Mutex::new(None),
                peers: Mutex::new(HashMap::new()),
                active: Mutex::new(None),
                rules: Mutex::new(Rules::default()),
                pipeline: Mutex::new(()),
                events: RelayEventSink::new(events),
                index: AtomicI32::new(0),
                stop: AtomicBool::new(false),
            });
            let peer = Arc::new(Peer::new(
                PeerKey {
                    client: "127.0.0.1:1234".parse().unwrap(),
                    uri: "ws://fixture".into(),
                },
                Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
            ));
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(state.activate(&peer, &"ws://fixture".parse().unwrap()))
                .unwrap();
            assert!(peer.ready.load(Ordering::Acquire));
            assert!(!safety.lock().unwrap().is_safe(
                Some(NITRO_REVISION),
                Direction::ToServer,
                777
            ));
            assert!(receiver.try_iter().any(|event| matches!(event, Event::PacketIdentifiers(db) if db.version == NITRO_REVISION && db.entries().is_empty())));
            state.close(&peer);
        }
    }

    #[test]
    fn closing_an_uninitialized_peer_does_not_disconnect_extensions() {
        let (host, host_events) =
            ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let epoch = host
            .start_owned_connection(ConnectionDetails {
                host: "fixture".into(),
                port: 1,
                version: "test".into(),
                identifier: "test".into(),
                client_type: "FLASH".into(),
                packets: PacketInfoManager::default(),
            })
            .unwrap();
        let mut stream = TcpStream::connect(host.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 2);
        let info = ExtensionInfo {
            title: "fixture".into(),
            author: "test".into(),
            version: "1".into(),
            description: String::new(),
            on_click: false,
            file: None,
            cookie: String::new(),
            can_leave: true,
            can_delete: true,
        };
        write_frame(&mut stream, &extension::info_response(&info).unwrap()).unwrap();
        let HostEvent::Pending { id, .. } =
            host_events.recv_timeout(Duration::from_secs(3)).unwrap()
        else {
            panic!("extension not pending")
        };
        host.approve(id).unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 7);
        assert_eq!(read_frame(&mut stream).unwrap().header(), 5);

        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.extensions = Some(host.clone());
        let (events, receiver) = mpsc::sync_channel(8);
        let state = Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        };
        let peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1234".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        *state.active.lock().unwrap() = Some(peer.clone());
        state.close(&peer);
        assert!(receiver.try_recv().is_err());
        write_frame(&mut stream, &Packet::new(3)).unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 4);

        let ready_peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1235".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        ready_peer.ready.store(true, Ordering::Release);
        *ready_peer.extension_session.lock().unwrap() = Some(epoch);
        *state.active.lock().unwrap() = Some(ready_peer.clone());
        state.close(&ready_peer);
        assert!(matches!(receiver.try_recv(), Ok(Event::Disconnected)));
        assert_eq!(read_frame(&mut stream).unwrap().header(), 6);
        drop(stream);
        host.stop();
    }
    #[test]
    fn saturated_nitro_preserves_catalog_before_lifecycle() {
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.fetch_packet_info = false;
        options.packet_info = PacketInfoManager::new(
            "OLD",
            vec![crate::packet_info::PacketInfo {
                header: 444,
                direction: Direction::ToServer,
                name: Some("Example".into()),
                hash: None,
                structure: None,
                source: "fixture".into(),
            }],
        );
        let (sender, receiver) = mpsc::sync_channel(1);
        let events = RelayEventSink::new(sender);
        events.try_send(Event::Status("older".into())).unwrap();
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events,
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1001".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(state.activate(&peer, &"ws://fixture".parse().unwrap()))
            .unwrap();
        state.close(&peer);
        assert!(matches!(receiver.try_recv(), Ok(Event::Status(_))));
        let mut delivered = Vec::new();
        while !state.events.flush() {
            delivered.push(receiver.try_recv().unwrap());
        }
        delivered.extend(receiver.try_iter());
        assert!(
            matches!(&delivered[0], Event::PacketIdentifiers(info) if info.version == NITRO_REVISION && info.entries().is_empty())
        );
        assert!(matches!(delivered[1], Event::Connected(_)));
        assert!(matches!(delivered[2], Event::Disconnected));
    }
    #[test]
    fn nitro_activation_waits_for_previous_lifecycle_and_can_be_cancelled() {
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.fetch_packet_info = false;
        let (sender, receiver) = mpsc::sync_channel(1);
        let events = RelayEventSink::new(sender);
        events.try_send(Event::Status("older".into())).unwrap();
        events.try_send(Event::Disconnected).unwrap();
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events,
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1001".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let task_state = state.clone();
            let task_peer = peer.clone();
            let task = tokio::spawn(async move {
                task_state
                    .activate(&task_peer, &"ws://fixture".parse().unwrap())
                    .await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(!task.is_finished());
            assert!(state.active().is_none());
            assert!(matches!(receiver.try_recv(), Ok(Event::Status(_))));
            tokio::time::timeout(Duration::from_secs(2), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(matches!(receiver.try_recv(), Ok(Event::Disconnected)));
            state.close(&peer);
        });

        let (sender, _receiver) = mpsc::sync_channel(1);
        let events = RelayEventSink::new(sender);
        events.try_send(Event::Status("older".into())).unwrap();
        events.try_send(Event::Disconnected).unwrap();
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.fetch_packet_info = false;
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events,
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let peer = Arc::new(Peer::new(
            PeerKey {
                client: "127.0.0.1:1002".parse().unwrap(),
                uri: "ws://fixture".into(),
            },
            Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
        ));
        runtime.block_on(async {
            let task_state = state.clone();
            let task_peer = peer.clone();
            let task = tokio::spawn(async move {
                task_state
                    .activate(&task_peer, &"ws://fixture".parse().unwrap())
                    .await
            });
            tokio::time::sleep(Duration::from_millis(20)).await;
            peer.closed.store(true, Ordering::Release);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), task)
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::Interrupted
            );
        });
    }
    #[test]
    fn nitro_schedule_context_survives_saturated_events_and_rejects_stale_peers() {
        use crate::packet_info::PacketInfo;
        let mut options = WebOptions::new("127.0.0.1:0".parse().unwrap(), PathBuf::new());
        options.fetch_packet_info = false;
        options.packet_info = PacketInfoManager::new(
            NITRO_REVISION,
            vec![PacketInfo {
                header: 444,
                direction: Direction::ToServer,
                name: Some("Example".into()),
                hash: None,
                structure: None,
                source: "fixture".into(),
            }],
        );
        let (events, receiver) = mpsc::sync_channel(1);
        events.try_send(Event::Status("fill queue".into())).unwrap();
        let state = Arc::new(Shared {
            options,
            hartico_key: Mutex::new(None),
            city_keys: Mutex::new(None),
            classic_js_packet_info: Mutex::new(None),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            rules: Mutex::new(Rules::default()),
            pipeline: Mutex::new(()),
            events: RelayEventSink::new(events),
            index: AtomicI32::new(0),
            stop: AtomicBool::new(false),
        });
        let proxy = WebProxy {
            state: state.clone(),
            stop: None,
            worker: None,
            address: "127.0.0.1:0".parse().unwrap(),
            pac_url: String::new(),
            certificate_path: PathBuf::new(),
            certificate_der: Vec::new(),
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut previous = None;
        for port in [1001, 1002] {
            let peer = Arc::new(Peer::new(
                PeerKey {
                    client: format!("127.0.0.1:{port}").parse().unwrap(),
                    uri: "ws://fixture".into(),
                },
                Modifier::new(&crate::nitro::HotelKind::Plain).unwrap(),
            ));
            assert!(proxy.schedule_context().is_none());
            runtime
                .block_on(state.activate(&peer, &"ws://fixture".parse().unwrap()))
                .unwrap();
            let context = proxy
                .schedule_context()
                .expect("ready metadata despite saturated events");
            assert_eq!(context.version, NITRO_REVISION);
            assert_eq!(context.packets.entries()[0].header, 444);
            if let Some(old) = &previous {
                assert_eq!(
                    proxy
                        .inject_for_session(old, Direction::ToServer, Packet::new(444))
                        .unwrap_err()
                        .kind(),
                    io::ErrorKind::NotConnected
                );
            }
            assert!(!proxy.update_schedule_metadata(PacketInfoManager::new("WRONG", Vec::new())));
            assert!(proxy.update_schedule_metadata(PacketInfoManager::new(
                NITRO_REVISION,
                vec![PacketInfo {
                    header: 445,
                    direction: Direction::ToServer,
                    name: Some("Example".into()),
                    hash: None,
                    structure: None,
                    source: "refresh".into(),
                }]
            )));
            assert_eq!(
                proxy
                    .inject_for_session(&context, Direction::ToServer, Packet::new(444))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::NotConnected
            );
            let refreshed = proxy.schedule_context().unwrap();
            assert_eq!(refreshed.packets.entries()[0].header, 445);
            proxy
                .inject_for_session(&refreshed, Direction::ToServer, Packet::new(445))
                .unwrap();
            let packet = peer.receivers.lock().unwrap()[0]
                .as_mut()
                .unwrap()
                .try_recv()
                .unwrap();
            assert_eq!(packet.header(), 445);
            previous = Some(refreshed);
            state.close(&peer);
            let mut delivered = Vec::new();
            while !state.events.flush() {
                delivered.push(receiver.try_recv().unwrap());
            }
            delivered.extend(receiver.try_iter());
            let connected = delivered
                .iter()
                .position(|event| matches!(event, Event::Connected(_)))
                .unwrap();
            let disconnected = delivered
                .iter()
                .position(|event| matches!(event, Event::Disconnected))
                .unwrap();
            assert!(connected < disconnected);
        }
    }
}
