//! Direct TLS/WebSocket MITM relay and hosts-file attachment for Rustbbo
//! (`https://github.com/michyaraque/rustbbo`), a native Rust Habbo HTML5 client.
//!
//! Unlike browser-based Classic HTML5, Rustbbo connects directly via `tokio-tungstenite`
//! (`wss://game-<hotel>.habbo.com:30001/websocket`, subprotocol `habbo-classic`) without
//! reading OS HTTP/PAC proxy settings, trusts OS native root CAs (`rustls-tls-native-roots`),
//! and stores its RC4 S-boxes as contiguous `[u8; 256]` arrays in process memory.
//!
//! G-Earth Rust intercepts Rustbbo by:
//! 1. Pre-resolving upstream hotel IP(s) and redirecting `game-*.habbo.com` via `HostsRedirect`.
//! 2. Serving per-host TLS certificates signed by the local `ProxyIdentity` CA and negotiating
//!    the `habbo-classic` WebSocket subprotocol.
//! 3. Bridging EVA_WIRE frames over WSS while recovering RC4 keys from Rustbbo's `[u8; 256]`
//!    memory tables (with instant shared-key reuse between outgoing and incoming directions).
//! 4. Applying the full Classic HTML5 pipeline (including per-extension `Users` format
//!    adaptation for QX Scripter and legacy extensions, rules, `PacketSafety`, and logging).

use crate::{
    attachment::{HostsRedirect, FLASH_HOTELS},
    classic_js::CLASSIC_JS_SUBPROTOCOL,
    classic_js_room::UsersCompatibility,
    extension_host::{ConnectionDetails, ExtensionHost},
    flash::FlashSession,
    packet::{Direction, Message, Packet},
    packet_info::PacketInfoManager,
    relay::{Event, RelayEventSink},
    rules::Rules,
    socks::SocksConfig,
    web_ca::ProxyIdentity,
};
use hudsucker::{
    certificate_authority::CertificateAuthority,
    futures::{SinkExt, StreamExt},
    rustls::{
        self,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, ServerName},
    },
    tokio_tungstenite::{
        accept_hdr_async_with_config, client_async_with_config,
        tungstenite::{
            client::IntoClientRequest,
            handshake::server::{ErrorResponse, Request, Response},
            http::header::HeaderValue,
            protocol::WebSocketConfig,
            Message as WsMessage,
        },
    },
};
use std::{
    io::{self, Read},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI32, Ordering},
        mpsc::{self, Receiver},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use tokio::{
    net::TcpStream,
    sync::{mpsc as asynchronous, oneshot, watch},
    task::JoinSet,
};

/// Default WebSocket port for official Habbo Classic HTML5 game servers.
pub const RUSTBBO_DEFAULT_PORT: u16 = 30001;
/// Sandbox (`game-s2.habbo.com`) WebSocket port.
pub const RUSTBBO_SANDBOX_PORT: u16 = 30301;

const MAX_CLASSIC_JS_SCRIPT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INJECTION_QUEUE: usize = 256;

/// Default hotel endpoints for Rustbbo auto-detect mode.
pub fn default_rustbbo_hotels() -> Vec<(String, u16)> {
    FLASH_HOTELS
        .iter()
        .map(|host| {
            let port = if *host == "game-s2.habbo.com" {
                RUSTBBO_SANDBOX_PORT
            } else {
                RUSTBBO_DEFAULT_PORT
            };
            ((*host).to_owned(), port)
        })
        .collect()
}

/// Pre-resolved listener route mapping a local loopback address to an upstream hotel server.
#[derive(Clone, Debug)]
pub struct RustbboRoute {
    pub host: String,
    pub port: u16,
    pub listen: SocketAddr,
    pub upstream: SocketAddr,
}

#[cfg(test)]
pub(crate) type TestScanner =
    Arc<dyn Fn(usize, &AtomicBool, usize) -> io::Result<gearth_platform::ScanResult> + Send + Sync>;

#[derive(Clone)]
pub struct RustbboOptions {
    pub identity_directory: PathBuf,
    pub packet_info: PacketInfoManager,
    pub fetch_packet_info: bool,
    pub upstream_socks: Option<SocksConfig>,
    pub packet_safety: Option<Arc<Mutex<crate::packet_safety::PacketSafety>>>,
    pub admin_service: Option<Arc<Mutex<crate::admin_service::AdminService>>>,
    pub extensions: Option<Arc<ExtensionHost>>,
    pub disable_decryption: bool,
    pub client_pid: u32,
    pub extra_roots: Vec<Vec<u8>>,
    #[cfg(test)]
    pub test_scanner: Option<TestScanner>,
}

impl RustbboOptions {
    pub fn new(identity_directory: PathBuf) -> Self {
        Self {
            identity_directory,
            packet_info: PacketInfoManager::default(),
            fetch_packet_info: true,
            upstream_socks: None,
            packet_safety: None,
            admin_service: None,
            extensions: None,
            disable_decryption: false,
            client_pid: 0,
            extra_roots: Vec::new(),
            #[cfg(test)]
            test_scanner: None,
        }
    }
}

struct Shared {
    options: RustbboOptions,
    rules: Mutex<Rules>,
    events: RelayEventSink,
    index: AtomicI32,
    connected: AtomicBool,
    stop: AtomicBool,
    inject_tx: Mutex<Option<asynchronous::Sender<(Direction, Packet)>>>,
    schedule_metadata: Mutex<Option<(Arc<PacketInfoManager>, String)>>,
}

impl Shared {
    fn set_rules(&self, rules: Rules) -> io::Result<()> {
        *self
            .rules
            .lock()
            .map_err(|_| io::Error::other("Rustbbo rule lock poisoned"))? = rules;
        Ok(())
    }

    fn inject(&self, direction: Direction, packet: Packet) -> io::Result<()> {
        let sender = self
            .inject_tx
            .lock()
            .map_err(|_| io::Error::other("Rustbbo injection lock poisoned"))?
            .clone()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "Rustbbo not connected"))?;
        sender
            .try_send((direction, packet))
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "Rustbbo injection queue full"))
    }
}

pub struct RustbboConnection {
    shared: Arc<Shared>,
    stop_tx: Option<watch::Sender<bool>>,
    worker: Option<JoinHandle<()>>,
    redirect: Option<HostsRedirect>,
    pub listens: Vec<SocketAddr>,
}

impl RustbboConnection {
    /// Attach to a single hotel host/port (e.g. `game-fr.habbo.com:30001`).
    pub fn start(
        host: &str,
        port: u16,
        options: RustbboOptions,
        hosts_path: &Path,
    ) -> io::Result<(Self, Receiver<Event>)> {
        let host = host.trim();
        if host.is_empty() || port == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Rustbbo host or port",
            ));
        }
        let upstream = resolve_upstream(host, port)?;
        let route = RustbboRoute {
            host: host.to_owned(),
            port,
            listen: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            upstream,
        };
        Self::start_with_hosts(vec![route], options, hosts_path)
    }

    /// Resolve all candidate hotels, bind local listeners, and install a scoped `hosts` redirect.
    pub fn start_auto_detect(
        candidates: &[(String, u16)],
        options: RustbboOptions,
        hosts_path: &Path,
    ) -> io::Result<(Self, Receiver<Event>)> {
        if candidates.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no Rustbbo hotel candidates supplied",
            ));
        }
        let mut resolved = Vec::new();
        let mut seen_hosts = std::collections::HashSet::new();
        let mut last_error = None;
        for (host, port) in candidates {
            let trimmed = host.trim();
            if trimmed.is_empty() || *port == 0 {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            if !seen_hosts.insert(key) {
                continue;
            }
            match resolve_upstream(trimmed, *port) {
                Ok(upstream) => resolved.push((trimmed.to_owned(), *port, upstream)),
                Err(err) => last_error = Some(err),
            }
        }
        if resolved.is_empty() {
            return Err(last_error.unwrap_or_else(|| {
                io::Error::other("could not resolve any Habbo Classic HTML5 hotel server")
            }));
        }
        let use_distinct_loopbacks = resolved.len() > 1;
        let mut routes = Vec::with_capacity(resolved.len());
        let mut aliases = Vec::new();
        for (index, (host, port, upstream)) in resolved.into_iter().enumerate() {
            let ip = if use_distinct_loopbacks {
                let offset = u8::try_from(index + 2)
                    .map_err(|_| io::Error::other("too many Rustbbo hotel entries"))?;
                let ip = Ipv4Addr::new(127, 0, 0, offset);
                aliases.push(ip);
                ip
            } else {
                Ipv4Addr::LOCALHOST
            };
            routes.push(RustbboRoute {
                host,
                port,
                listen: SocketAddr::from((ip, port)),
                upstream,
            });
        }
        #[cfg(target_os = "macos")]
        if !aliases.is_empty() {
            gearth_platform::ensure_macos_loopback_aliases(&aliases)?;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = aliases;
        Self::start_with_hosts(routes, options, hosts_path)
    }

    fn start_with_hosts(
        routes: Vec<RustbboRoute>,
        options: RustbboOptions,
        hosts_path: &Path,
    ) -> io::Result<(Self, Receiver<Event>)> {
        let entries: Vec<(String, Ipv4Addr)> = routes
            .iter()
            .map(|r| match r.listen.ip() {
                IpAddr::V4(ip) => Ok((r.host.clone(), ip)),
                IpAddr::V6(_) => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Rustbbo hosts redirect requires IPv4 loopback",
                )),
            })
            .collect::<io::Result<Vec<_>>>()?;
        let (mut connection, events) = Self::start_direct(routes, options)?;
        match HostsRedirect::install_many(hosts_path, &entries) {
            Ok(redirect) => {
                connection.redirect = Some(redirect);
                Ok((connection, events))
            }
            Err(err) => {
                connection.stop();
                Err(err)
            }
        }
    }

    /// Start the Rustbbo WSS MITM listener directly without modifying the OS `hosts` file.
    pub fn start_direct(
        routes: Vec<RustbboRoute>,
        options: RustbboOptions,
    ) -> io::Result<(Self, Receiver<Event>)> {
        if routes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Rustbbo requires at least one route",
            ));
        }
        for route in &routes {
            if !route.listen.ip().is_loopback() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Rustbbo listener must bind loopback",
                ));
            }
        }
        let identity = ProxyIdentity::ensure(&options.identity_directory)?;
        let authority = identity.authority()?;
        let mut bound = Vec::with_capacity(routes.len());
        let mut listens = Vec::with_capacity(routes.len());
        for mut route in routes {
            let listener = TcpListener::bind(route.listen)?;
            listener.set_nonblocking(true)?;
            let actual = listener.local_addr()?;
            route.listen = actual;
            listens.push(actual);
            bound.push((route, listener));
        }
        let (event_tx, event_rx) = mpsc::sync_channel(4096);
        let shared = Arc::new(Shared {
            options,
            rules: Mutex::new(Rules::default()),
            events: RelayEventSink::new(event_tx),
            index: AtomicI32::new(0),
            connected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            inject_tx: Mutex::new(None),
            schedule_metadata: Mutex::new(None),
        });
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = oneshot::channel();
        let worker_shared = shared.clone();
        let worker = thread::Builder::new()
            .name("rustbbo-wss".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let result =
                        run_server(worker_shared, authority, bound, stop_rx, ready_tx).await;
                    if let Err(err) = result {
                        // Error already emitted if after startup.
                        let _ = err;
                    }
                });
            })?;
        match ready_rx.blocking_recv() {
            Ok(Ok(())) => Ok((
                Self {
                    shared,
                    stop_tx: Some(stop_tx),
                    worker: Some(worker),
                    redirect: None,
                    listens,
                },
                event_rx,
            )),
            Ok(Err(e)) => {
                let _ = worker.join();
                Err(e)
            }
            Err(_) => {
                let _ = worker.join();
                Err(io::Error::other("Rustbbo worker exited before startup"))
            }
        }
    }

    pub fn connected(&self) -> bool {
        self.shared.connected.load(Ordering::Acquire)
    }

    pub fn schedule_metadata(&self) -> Option<(Arc<PacketInfoManager>, String)> {
        if !self.connected() {
            return None;
        }
        self.shared.schedule_metadata.lock().ok()?.clone()
    }

    pub fn inject(&self, direction: Direction, packet: Packet) -> io::Result<()> {
        self.shared.inject(direction, packet)
    }

    pub fn set_rules(&self, rules: Rules) -> io::Result<()> {
        self.shared.set_rules(rules)
    }

    pub fn restore_redirect(&mut self) -> io::Result<()> {
        if let Some(redirect) = self.redirect.as_mut() {
            redirect.restore()?;
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        if let Some(mut redirect) = self.redirect.take() {
            let _ = redirect.restore();
        }
    }
}

impl Drop for RustbboConnection {
    fn drop(&mut self) {
        self.stop();
    }
}

fn resolve_upstream(host: &str, port: u16) -> io::Result<SocketAddr> {
    let mut ipv6_fallback = None;
    for addr in (host, port).to_socket_addrs()? {
        if addr.ip().is_loopback() {
            continue;
        }
        if addr.is_ipv4() {
            return Ok(addr);
        }
        if ipv6_fallback.is_none() {
            ipv6_fallback = Some(addr);
        }
    }
    ipv6_fallback.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("could not resolve non-loopback upstream address for {host}:{port}"),
        )
    })
}

async fn run_server(
    shared: Arc<Shared>,
    authority: hudsucker::certificate_authority::RcgenAuthority,
    bound: Vec<(RustbboRoute, TcpListener)>,
    mut stop_rx: watch::Receiver<bool>,
    ready_tx: oneshot::Sender<io::Result<()>>,
) -> io::Result<()> {
    let mut listeners = Vec::with_capacity(bound.len());
    for (route, std_listener) in bound {
        let authority_uri: hudsucker::hyper::http::uri::Authority = route
            .host
            .parse()
            .map_err(|e| io::Error::other(format!("invalid host authority {}: {e}", route.host)))?;
        let server_config = authority.gen_server_config(&authority_uri).await;
        let acceptor = tokio_rustls::TlsAcceptor::from(server_config);
        let listener = tokio::net::TcpListener::from_std(std_listener)?;
        listeners.push((route, acceptor, listener));
    }
    if let Some((first, _, _)) = listeners.first() {
        let _ = shared.events.try_send(Event::Listening(first.listen));
    }
    let _ = ready_tx.send(Ok(()));

    let mut tasks = JoinSet::new();
    let (accept_tx, mut accept_rx) = asynchronous::channel(8);
    for (route, acceptor, listener) in listeners {
        let tx = accept_tx.clone();
        let mut child_stop = stop_rx.clone();
        tasks.spawn(async move {
            loop {
                tokio::select! {
                    _ = child_stop.changed() => break,
                    res = listener.accept() => {
                        match res {
                            Ok((stream, peer_addr)) => {
                                let local_addr = stream.local_addr().unwrap_or(route.listen);
                                if tx.send((route.clone(), acceptor.clone(), stream, peer_addr, local_addr)).await.is_err() {
                                    break;
                                }
                            }
                            Err(_) => tokio::time::sleep(Duration::from_millis(25)).await,
                        }
                    }
                }
            }
        });
    }
    drop(accept_tx);

    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            incoming = accept_rx.recv() => {
                let Some((route, acceptor, stream, peer_addr, local_addr)) = incoming else {
                    break;
                };
                if shared.stop.load(Ordering::Acquire) {
                    break;
                }
                if shared.connected.swap(true, Ordering::AcqRel) {
                    drop(stream);
                    continue;
                }
                let result = handle_client(
                    shared.clone(),
                    route,
                    acceptor,
                    stream,
                    peer_addr,
                    local_addr,
                    stop_rx.clone(),
                )
                .await;
                shared.connected.store(false, Ordering::Release);
                if let Ok(mut tx) = shared.inject_tx.lock() {
                    *tx = None;
                }
                if let Ok(mut meta) = shared.schedule_metadata.lock() {
                    *meta = None;
                }
                if let Err(err) = result {
                    if !shared.stop.load(Ordering::Acquire) {
                        let _ = shared.events.try_send(Event::Error(err.to_string()));
                    }
                }
                let _ = shared.events.try_send(Event::Disconnected);
            }
        }
    }
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    Ok(())
}

fn build_upstream_tls_config(extra_roots: &[Vec<u8>]) -> io::Result<Arc<rustls::ClientConfig>> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in extra_roots {
        roots
            .add(CertificateDer::from(der.clone()))
            .map_err(|e| io::Error::other(format!("invalid extra TLS root: {e}")))?;
    }
    let config =
        rustls::ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|e| io::Error::other(e.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn connect_upstream_tcp(
    upstream: SocketAddr,
    host: &str,
    port: u16,
    socks: Option<SocksConfig>,
) -> io::Result<TcpStream> {
    if let Some(socks) = socks {
        let target = format!("{host}:{port}");
        tokio::time::timeout(Duration::from_secs(15), socks.connect_async(&target))
            .await
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::TimedOut,
                    "upstream SOCKS5 hotel connect timed out",
                )
            })?
    } else {
        tokio::time::timeout(Duration::from_secs(15), TcpStream::connect(upstream))
            .await
            .map_err(|_| {
                io::Error::new(io::ErrorKind::TimedOut, "upstream hotel connect timed out")
            })?
    }
}

fn is_valid_classic_js_revision(revision: &str) -> bool {
    !revision.is_empty()
        && revision.len() <= 128
        && revision
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Download `HabboAirLauncher.browser.js` for `revision` directly from Habbo's CDN
/// and extract its Classic HTML5 packet identifiers as a fallback when Sulek does not
/// carry the build yet.
pub fn fetch_classic_js_packet_info(
    revision: &str,
    socks: Option<SocksConfig>,
) -> io::Result<PacketInfoManager> {
    if !is_valid_classic_js_revision(revision) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Classic HTML5 revision identifier",
        ));
    }
    let url = format!(
        "https://images.habbo.com/habbo-clients/classic-js/{revision}/HabboAirLauncher.browser.js"
    );
    let bytes = if let Some(socks) = socks {
        let tls = crate::socks_http::default_tls()?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(crate::socks_http::download_json(socks, tls, &url))?
    } else {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(15))
            .build();
        let response = agent
            .get(&url)
            .call()
            .map_err(|e| io::Error::other(format!("Classic HTML5 bundle fetch failed: {e}")))?;
        let mut buf = Vec::new();
        response
            .into_reader()
            .take(MAX_CLASSIC_JS_SCRIPT_BYTES + 1)
            .read_to_end(&mut buf)?;
        if buf.len() as u64 > MAX_CLASSIC_JS_SCRIPT_BYTES {
            return Err(io::Error::other("Classic HTML5 bundle exceeds size limit"));
        }
        buf
    };
    let script = String::from_utf8(bytes)
        .map_err(|_| io::Error::other("Classic HTML5 bundle is not valid UTF-8"))?;
    let mut info = crate::classic_js::extract_packet_info(&script)
        .ok_or_else(|| io::Error::other("failed to parse Classic HTML5 packet tables"))?;
    info.version = revision.to_owned();
    Ok(info)
}

fn load_rustbbo_packet_info(
    revision: &str,
    base: &PacketInfoManager,
    fetch: bool,
    socks: Option<SocksConfig>,
) -> PacketInfoManager {
    if !base.entries().is_empty() && (base.version == revision || !fetch) {
        let mut info = base.clone();
        info.version = revision.to_owned();
        return info;
    }
    if !fetch {
        return PacketInfoManager::new(revision, Vec::new());
    }
    if let Ok(info) = PacketInfoManager::fetch_sulek_for_proxy(revision, false, socks.clone()) {
        if !info.entries().is_empty() {
            return info;
        }
    }
    if let Ok(info) = fetch_classic_js_packet_info(revision, socks) {
        if !info.entries().is_empty() {
            return info;
        }
    }
    PacketInfoManager::new(revision, Vec::new())
}

#[derive(Default)]
struct HandshakeHeaders {
    path: String,
    origin: Option<String>,
    subprotocol: Option<String>,
}

async fn handle_client(
    shared: Arc<Shared>,
    route: RustbboRoute,
    acceptor: tokio_rustls::TlsAcceptor,
    client_tcp: TcpStream,
    peer_addr: SocketAddr,
    local_addr: SocketAddr,
    mut stop_rx: watch::Receiver<bool>,
) -> io::Result<()> {
    let _ = client_tcp.set_nodelay(true);
    let detected_pid = gearth_platform::tcp_owner(peer_addr, local_addr)
        .ok()
        .flatten()
        .unwrap_or(shared.options.client_pid);

    let client_tls = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(client_tcp))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Rustbbo TLS handshake timed out"))?
        .map_err(|e| io::Error::other(format!("Rustbbo TLS handshake failed: {e}")))?;

    let captured = Arc::new(Mutex::new(HandshakeHeaders::default()));
    let captured_cb = captured.clone();
    let ws_config = WebSocketConfig::default();
    #[allow(clippy::result_large_err)]
    let client_ws = accept_hdr_async_with_config(
        client_tls,
        move |req: &Request, mut resp: Response| -> Result<Response, ErrorResponse> {
            let path = req
                .uri()
                .path_and_query()
                .map(|p| p.as_str().to_owned())
                .unwrap_or_else(|| "/websocket".into());
            let origin = req
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let subprotocol = req
                .headers()
                .get("sec-websocket-protocol")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| {
                    v.split(',')
                        .map(str::trim)
                        .find(|s| !s.is_empty())
                        .map(str::to_owned)
                });
            if let Some(sub) = &subprotocol {
                if let Ok(val) = HeaderValue::from_str(sub) {
                    resp.headers_mut().insert("sec-websocket-protocol", val);
                }
            }
            if let Ok(mut guard) = captured_cb.lock() {
                guard.path = path;
                guard.origin = origin;
                guard.subprotocol = subprotocol;
            }
            Ok(resp)
        },
        Some(ws_config),
    )
    .await
    .map_err(|e| io::Error::other(format!("Rustbbo WebSocket handshake failed: {e}")))?;

    let headers = captured
        .lock()
        .map_err(|_| io::Error::other("handshake lock poisoned"))?
        .clone_values();
    let path = if headers.path.is_empty() {
        "/websocket".to_owned()
    } else {
        headers.path
    };
    let subprotocol = headers
        .subprotocol
        .unwrap_or_else(|| CLASSIC_JS_SUBPROTOCOL.to_owned());

    // Connect upstream to the real hotel server IP with SNI = hotel hostname.
    let upstream_tcp = connect_upstream_tcp(
        route.upstream,
        &route.host,
        route.port,
        shared.options.upstream_socks.clone(),
    )
    .await?;
    let _ = upstream_tcp.set_nodelay(true);
    let tls_config = build_upstream_tls_config(&shared.options.extra_roots)?;
    let server_name = ServerName::try_from(route.host.clone())
        .map_err(|e| io::Error::other(format!("invalid TLS SNI {}: {e}", route.host)))?;
    let upstream_tls = tokio::time::timeout(
        Duration::from_secs(15),
        tokio_rustls::TlsConnector::from(tls_config).connect(server_name, upstream_tcp),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "upstream TLS handshake timed out"))?
    .map_err(|e| io::Error::other(format!("upstream TLS handshake failed: {e}")))?;

    let upstream_uri = format!("wss://{}:{}{}", route.host, route.port, path);
    let mut upstream_req = upstream_uri
        .into_client_request()
        .map_err(|e| io::Error::other(format!("invalid upstream WS URI: {e}")))?;
    if let Ok(val) = HeaderValue::from_str(&subprotocol) {
        upstream_req
            .headers_mut()
            .insert("sec-websocket-protocol", val);
    }
    if let Some(origin) = &headers.origin {
        if let Ok(val) = HeaderValue::from_str(origin) {
            upstream_req.headers_mut().insert("origin", val);
        }
    }
    let (upstream_ws, _) = client_async_with_config(upstream_req, upstream_tls, Some(ws_config))
        .await
        .map_err(|e| io::Error::other(format!("upstream WebSocket handshake failed: {e}")))?;

    let (mut client_sink, mut client_stream) = client_ws.split();
    let (mut server_sink, mut server_stream) = upstream_ws.split();

    let (inject_tx, mut inject_rx) =
        asynchronous::channel::<(Direction, Packet)>(MAX_INJECTION_QUEUE);
    if let Ok(mut guard) = shared.inject_tx.lock() {
        *guard = Some(inject_tx);
    }

    let _ = shared.events.try_send(Event::Connected(format!(
        "Rustbbo {}:{}",
        route.host, route.port
    )));

    let mut session = FlashSession::for_rustbbo();
    let mut packet_info = shared.options.packet_info.clone();
    let mut revision = String::new();
    let mut extension_epoch: Option<u64> = None;
    let cancel = AtomicBool::new(false);
    let mut tick = tokio::time::interval(Duration::from_millis(15));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let loop_result: io::Result<()> = async {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    cancel.store(true, Ordering::Release);
                    break;
                }
                msg = client_stream.next() => {
                    match msg {
                        Some(Ok(WsMessage::Binary(data))) => {
                            let (packets, err) = session.feed_batch(Direction::ToServer, &data)?;
                            if let Some(ident) = session.take_identity() {
                                revision = ident.version.clone();
                                let _ = shared.events.try_send(Event::Identified {
                                    version: ident.version.clone(),
                                    identifier: ident.identifier.clone(),
                                });
                                let base = packet_info.clone();
                                let fetch = shared.options.fetch_packet_info;
                                let socks = shared.options.upstream_socks.clone();
                                let rev_clone = revision.clone();
                                let loaded = tokio::task::spawn_blocking(move || {
                                    load_rustbbo_packet_info(&rev_clone, &base, fetch, socks)
                                })
                                .await
                                .map_err(|e| io::Error::other(e.to_string()))?;
                                packet_info = loaded;
                                if let Ok(mut meta) = shared.schedule_metadata.lock() {
                                    *meta = Some((Arc::new(packet_info.clone()), revision.clone()));
                                }
                                if !packet_info.entries().is_empty() {
                                    let _ = shared.events.try_send(Event::PacketIdentifiers(packet_info.clone()));
                                }
                                if let Some(safety) = &shared.options.packet_safety {
                                    if let Ok(mut s) = safety.lock() {
                                        s.register_metadata(&revision, &packet_info);
                                    }
                                }
                                if let Some(host) = &shared.options.extensions {
                                    let epoch = host.start_owned_connection(ConnectionDetails {
                                        host: route.host.clone(),
                                        port: route.port,
                                        version: revision.clone(),
                                        identifier: ident.identifier,
                                        client_type: "FLASH".into(),
                                        packets: packet_info.clone(),
                                    })?;
                                    extension_epoch = Some(epoch);
                                }
                                if let Some(service) = &shared.options.admin_service {
                                    if let Ok(mut s) = service.lock() {
                                        s.on_connect();
                                    }
                                }
                            }
                            for decoded in packets {
                                if let Some(out) = process_packet(
                                    &shared,
                                    &packet_info,
                                    &revision,
                                    Direction::ToServer,
                                    decoded.packet,
                                    false,
                                )
                                .await?
                                {
                                    let bytes = session.encode(Direction::ToServer, &out, decoded.encrypted)?;
                                    server_sink
                                        .send(WsMessage::Binary(bytes.into()))
                                        .await
                                        .map_err(|e| io::Error::other(e.to_string()))?;
                                }
                            }
                            if let Some(err) = err {
                                return Err(err);
                            }
                        }
                        Some(Ok(WsMessage::Ping(p))) => {
                            let _ = server_sink.send(WsMessage::Ping(p)).await;
                        }
                        Some(Ok(WsMessage::Pong(p))) => {
                            let _ = server_sink.send(WsMessage::Pong(p)).await;
                        }
                        Some(Ok(WsMessage::Close(frame))) => {
                            let _ = server_sink.send(WsMessage::Close(frame)).await;
                            break;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => return Err(io::Error::other(format!("Rustbbo read: {e}"))),
                        None => break,
                    }
                }
                msg = server_stream.next() => {
                    match msg {
                        Some(Ok(WsMessage::Binary(data))) => {
                            let (packets, err) = session.feed_batch(Direction::ToClient, &data)?;
                            for decoded in packets {
                                if let Some(out) = process_packet(
                                    &shared,
                                    &packet_info,
                                    &revision,
                                    Direction::ToClient,
                                    decoded.packet,
                                    false,
                                )
                                .await?
                                {
                                    let bytes = session.encode(Direction::ToClient, &out, decoded.encrypted)?;
                                    client_sink
                                        .send(WsMessage::Binary(bytes.into()))
                                        .await
                                        .map_err(|e| io::Error::other(e.to_string()))?;
                                }
                            }
                            if let Some(err) = err {
                                return Err(err);
                            }
                        }
                        Some(Ok(WsMessage::Ping(p))) => {
                            let _ = client_sink.send(WsMessage::Ping(p)).await;
                        }
                        Some(Ok(WsMessage::Pong(p))) => {
                            let _ = client_sink.send(WsMessage::Pong(p)).await;
                        }
                        Some(Ok(WsMessage::Close(frame))) => {
                            let _ = client_sink.send(WsMessage::Close(frame)).await;
                            break;
                        }
                        Some(Ok(_)) => {}
                        Some(Err(e)) => return Err(io::Error::other(format!("upstream read: {e}"))),
                        None => break,
                    }
                }
                injected = inject_rx.recv() => {
                    if let Some((direction, packet)) = injected {
                        if session.ready_for_injection(direction) {
                            let encrypted = session.encrypted(direction);
                            if let Some(out) = process_packet(
                                &shared,
                                &packet_info,
                                &revision,
                                direction,
                                packet,
                                true,
                            )
                            .await?
                            {
                                let bytes = session.encode(direction, &out, encrypted)?;
                                match direction {
                                    Direction::ToServer => {
                                        server_sink
                                            .send(WsMessage::Binary(bytes.into()))
                                            .await
                                            .map_err(|e| io::Error::other(e.to_string()))?;
                                    }
                                    Direction::ToClient => {
                                        client_sink
                                            .send(WsMessage::Binary(bytes.into()))
                                            .await
                                            .map_err(|e| io::Error::other(e.to_string()))?;
                                    }
                                }
                            }
                        }
                    }
                }
                _ = tick.tick() => {
                    if !shared.options.disable_decryption {
                        #[cfg(test)]
                        if let Some(scanner) = &shared.options.test_scanner {
                            let s = scanner.clone();
                            session.discover_with_scanner(&cancel, move |addr, cancel, limit| {
                                s(addr, cancel, limit)
                            })?;
                        } else {
                            session.discover(detected_pid, &cancel)?;
                        }
                        #[cfg(not(test))]
                        session.discover(detected_pid, &cancel)?;

                        // Drain any newly decrypted buffered frames in both directions.
                        for direction in [Direction::ToServer, Direction::ToClient] {
                            let (packets, err) = session.feed_batch(direction, &[])?;
                            for decoded in packets {
                                if let Some(out) = process_packet(
                                    &shared,
                                    &packet_info,
                                    &revision,
                                    direction,
                                    decoded.packet,
                                    false,
                                )
                                .await?
                                {
                                    let bytes = session.encode(direction, &out, decoded.encrypted)?;
                                    match direction {
                                        Direction::ToServer => {
                                            server_sink
                                                .send(WsMessage::Binary(bytes.into()))
                                                .await
                                                .map_err(|e| io::Error::other(e.to_string()))?;
                                        }
                                        Direction::ToClient => {
                                            client_sink
                                                .send(WsMessage::Binary(bytes.into()))
                                                .await
                                                .map_err(|e| io::Error::other(e.to_string()))?;
                                        }
                                    }
                                }
                            }
                            if let Some(err) = err {
                                return Err(err);
                            }
                        }
                    }
                    if let Some(host) = &shared.options.extensions {
                        for (direction, packet) in host.take_injections() {
                            if !session.ready_for_injection(direction) {
                                continue;
                            }
                            let encrypted = session.encrypted(direction);
                            if let Some(out) = process_packet(
                                &shared,
                                &packet_info,
                                &revision,
                                direction,
                                packet,
                                true,
                            )
                            .await?
                            {
                                let bytes = session.encode(direction, &out, encrypted)?;
                                match direction {
                                    Direction::ToServer => {
                                        server_sink
                                            .send(WsMessage::Binary(bytes.into()))
                                            .await
                                            .map_err(|e| io::Error::other(e.to_string()))?;
                                    }
                                    Direction::ToClient => {
                                        client_sink
                                            .send(WsMessage::Binary(bytes.into()))
                                            .await
                                            .map_err(|e| io::Error::other(e.to_string()))?;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
    .await;

    if let (Some(host), Some(epoch)) = (&shared.options.extensions, extension_epoch) {
        host.end_owned_connection(epoch);
    }
    let _ = client_sink.close().await;
    let _ = server_sink.close().await;
    loop_result
}

impl HandshakeHeaders {
    fn clone_values(&self) -> Self {
        Self {
            path: self.path.clone(),
            origin: self.origin.clone(),
            subprotocol: self.subprotocol.clone(),
        }
    }
}

async fn process_packet(
    shared: &Arc<Shared>,
    packet_info: &PacketInfoManager,
    revision: &str,
    direction: Direction,
    packet: Packet,
    injected: bool,
) -> io::Result<Option<Packet>> {
    let is_classic_users = !injected
        && direction == Direction::ToClient
        && !revision.is_empty()
        && packet_info.version == revision
        && packet_info
            .by_name(direction, "Users")
            .is_some_and(|entry| entry.header == packet.header());

    let (packet, mut compatibility) = if is_classic_users {
        match UsersCompatibility::decode(&packet) {
            Some((legacy, saved)) => (legacy, Some(saved)),
            None => (packet, None),
        }
    } else {
        (packet, None)
    };

    let shared = shared.clone();
    let revision = revision.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut message = Message {
            packet,
            direction,
            index: shared.index.fetch_add(1, Ordering::Relaxed),
            blocked: false,
        };
        if !injected {
            if let Some(safety) = &shared.options.packet_safety {
                if let Ok(mut s) = safety.lock() {
                    s.observe(&revision, direction, message.packet.header());
                }
            }
            if let Some(service) = &shared.options.admin_service {
                if let Ok(mut s) = service.lock() {
                    s.on_message(&mut message);
                }
            }
            shared
                .rules
                .lock()
                .map_err(|_| io::Error::other("Rustbbo rule lock poisoned"))?
                .apply(&mut message);
            if let Some(host) = &shared.options.extensions {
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
            message.packet = saved
                .finish(message.packet, message.blocked)
                .map_err(io::Error::other)?;
        }
        let output = if message.blocked {
            None
        } else {
            Some(message.packet.clone())
        };
        let _ = shared.events.try_send(Event::Packet(message));
        Ok(output)
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::Rc4,
        extension::{self, ExtensionInfo},
        extension_host::HostEvent,
        packet::{read_frame, write_frame},
        packet_info::PacketInfo,
    };
    use hudsucker::tokio_tungstenite::tungstenite::handshake::server::{
        ErrorResponse as ServerErr, Request as ServerReq, Response as ServerResp,
    };
    use std::sync::mpsc::RecvTimeoutError;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            let mut rand = [0u8; 8];
            getrandom::fill(&mut rand).unwrap();
            let suffix: String = rand.iter().map(|b| format!("{b:02x}")).collect();
            let path = std::env::temp_dir().join(format!("gearth-{prefix}-{suffix}"));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn spawn_echo_peer(
        host: &ExtensionHost,
        events: &Receiver<HostEvent>,
        title: &str,
        expected: usize,
    ) -> JoinHandle<Vec<Packet>> {
        let mut stream = std::net::TcpStream::connect(host.address).unwrap();
        let timeout = Duration::from_secs(5);
        stream.set_read_timeout(Some(timeout)).unwrap();
        assert_eq!(read_frame(&mut stream).unwrap().header(), 2);
        let info = ExtensionInfo {
            title: title.into(),
            author: "test".into(),
            version: "1.0".into(),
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
        thread::spawn(move || {
            let mut seen = Vec::new();
            while seen.len() < expected {
                let mut frame = read_frame(&mut stream).unwrap();
                match frame.header() {
                    3 => {
                        let message = Message::parse(&frame.read_long_string().unwrap()).unwrap();
                        write_frame(&mut stream, &extension::manipulated(&message).unwrap())
                            .unwrap();
                        seen.push(message.packet);
                    }
                    5..=7 => {}
                    other => panic!("unexpected extension frame header {other}"),
                }
            }
            seen
        })
    }

    #[test]
    fn default_hotels_use_30001_and_sandbox_30301() {
        let hotels = default_rustbbo_hotels();
        assert_eq!(hotels.len(), FLASH_HOTELS.len());
        assert!(hotels.contains(&("game-fr.habbo.com".into(), 30001)));
        assert!(hotels.contains(&("game-us.habbo.com".into(), 30001)));
        assert!(hotels.contains(&("game-s2.habbo.com".into(), 30301)));
    }

    #[test]
    fn end_to_end_rustbbo_wss_mitm_recovers_byte_rc4_and_adapts_users_per_extension() {
        let dir = TempDir::new("rustbbo-e2e");
        let ca_dir = dir.0.join("ca");
        let identity = ProxyIdentity::ensure(&ca_dir).unwrap();
        let (legacy_users, modern_users) = crate::classic_js_room::tests::fixture();
        let revision = "147_classic-js-0922c19fdb53";
        let shared_key = b"rustbbo-dh-shared-secret-key-0123456789";

        // Build a synthetic upstream Habbo WSS server with a self-signed TLS cert for game-fr.habbo.com.
        let upstream_cert =
            hudsucker::rcgen::generate_simple_self_signed(vec!["game-fr.habbo.com".into()])
                .unwrap();
        let upstream_cert_der = upstream_cert.cert.der().to_vec();
        let upstream_tls_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(upstream_cert_der.clone())],
                    rustls::pki_types::PrivateKeyDer::try_from(
                        upstream_cert.signing_key.serialize_der(),
                    )
                    .unwrap(),
                )
                .unwrap(),
        );

        let upstream_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let server_modern_users = modern_users.clone();
        let upstream_thread = thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                upstream_listener.set_nonblocking(true).unwrap();
                let listener = tokio::net::TcpListener::from_std(upstream_listener).unwrap();
                let (tcp, _) = listener.accept().await.unwrap();
                let tls = tokio_rustls::TlsAcceptor::from(upstream_tls_config)
                    .accept(tcp)
                    .await
                    .unwrap();
                #[allow(clippy::result_large_err)]
                let mut ws = accept_hdr_async_with_config(
                    tls,
                    |req: &ServerReq, mut resp: ServerResp| -> Result<ServerResp, ServerErr> {
                        assert_eq!(req.uri().path(), "/websocket");
                        assert_eq!(
                            req.headers()
                                .get("sec-websocket-protocol")
                                .and_then(|v| v.to_str().ok()),
                            Some(CLASSIC_JS_SUBPROTOCOL)
                        );
                        resp.headers_mut().insert(
                            "sec-websocket-protocol",
                            HeaderValue::from_static(CLASSIC_JS_SUBPROTOCOL),
                        );
                        Ok(resp)
                    },
                    None,
                )
                .await
                .unwrap();

                // 1. Read plaintext ClientHello from Rustbbo.
                let Some(Ok(WsMessage::Binary(hello_bytes))) = ws.next().await else {
                    panic!("expected ClientHello");
                };
                let hello = Packet::from_bytes(hello_bytes.to_vec()).unwrap();
                assert_eq!(hello.header(), 4000);

                // 2. Send InitDiffieHandshake (2 strings).
                let mut init_dh = Packet::new(2391);
                init_dh
                    .put_string(&"a".repeat(256))
                    .unwrap()
                    .put_string(&"b".repeat(256))
                    .unwrap();
                ws.send(WsMessage::Binary(init_dh.bytes().to_vec().into()))
                    .await
                    .unwrap();

                // 3. Send CompleteDiffieHandshake (>504 bytes + bool server_to_client = true).
                let mut complete_dh = Packet::new(1106);
                complete_dh
                    .put_string(&"c".repeat(512))
                    .unwrap()
                    .put_bool(true)
                    .unwrap();
                ws.send(WsMessage::Binary(complete_dh.bytes().to_vec().into()))
                    .await
                    .unwrap();

                // 4. Read encrypted VersionCheck + SSOTicket from client (decrypted with shared RC4).
                let mut in_rc4 = Rc4::new(shared_key).unwrap();
                let mut out_rc4 = Rc4::new(shared_key).unwrap();
                let mut received = Vec::new();
                while received.len() < 2 {
                    let Some(Ok(WsMessage::Binary(mut data))) = ws.next().await else {
                        panic!("expected encrypted auth packet");
                    };
                    let mut buf = data.to_vec();
                    in_rc4.apply(&mut buf);
                    let mut offset = 0;
                    while offset < buf.len() {
                        let len = u32::from_be_bytes(buf[offset..offset + 4].try_into().unwrap())
                            as usize;
                        received.push(
                            Packet::from_bytes(buf[offset..offset + 4 + len].to_vec()).unwrap(),
                        );
                        offset += 4 + len;
                    }
                    data = buf.into();
                    let _ = data;
                }
                assert_eq!(received[0].header(), 4001);
                assert_eq!(received[1].header(), 3672);

                // 5. Send encrypted Classic HTML5 Users packet (with collectibles) to client.
                let mut wire_users = server_modern_users.bytes().to_vec();
                out_rc4.apply(&mut wire_users);
                ws.send(WsMessage::Binary(wire_users.into())).await.unwrap();

                // Keep socket open briefly until client closes.
                let _ = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
            });
        });

        // Start extension host with BOTH QX Scripter (native HTML5) and G-Friends (legacy).
        let (ext_host, ext_events) =
            ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        // Expect: ClientHello, InitDH, CompleteDH, VersionCheck, SSOTicket, Users = 6 packets.
        let qx_peer = spawn_echo_peer(&ext_host, &ext_events, "QX Scripter", 6);
        let legacy_peer = spawn_echo_peer(&ext_host, &ext_events, "G-Friends", 6);

        // Simulated Rustbbo process heap containing its contiguous `[u8; 256]` RC4 S-box.
        let (initial_sbox, _, _) = Rc4::new(shared_key).unwrap().state();
        let mut fake_heap = vec![0x42u8; 37];
        fake_heap.extend_from_slice(&initial_sbox);
        fake_heap.extend_from_slice(&[0u8, 0u8]); // Rustbbo Rc4 { s, i, j }
        let fake_heap = Arc::new(fake_heap);

        let mut options = RustbboOptions::new(ca_dir);
        options.fetch_packet_info = false;
        options.packet_info = PacketInfoManager::new(
            revision,
            vec![PacketInfo {
                header: modern_users.header(),
                direction: Direction::ToClient,
                name: Some("Users".into()),
                hash: None,
                structure: None,
                source: "fixture".into(),
            }],
        );
        options.extensions = Some(ext_host);
        options.extra_roots = vec![upstream_cert_der];
        options.test_scanner = Some(Arc::new(move |_addr, _cancel, _limit| {
            let states = gearth_platform::find_byte_tables(&fake_heap);
            Ok(gearth_platform::ScanResult {
                states,
                bytes_read: fake_heap.len(),
                complete: true,
                next_address: None,
            })
        }));

        let route = RustbboRoute {
            host: "game-fr.habbo.com".into(),
            port: RUSTBBO_DEFAULT_PORT,
            listen: "127.0.0.1:0".parse().unwrap(),
            upstream: upstream_addr,
        };
        let (mut conn, events) = RustbboConnection::start_direct(vec![route], options).unwrap();
        let listen_addr = conn.listens[0];

        // Connect a synthetic Rustbbo client trusting ONLY ProxyIdentity's CA.
        let client_tls_cfg = build_upstream_tls_config(&[identity.certificate_der]).unwrap();
        let client_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let received_users = client_rt.block_on(async move {
            let tcp = TcpStream::connect(listen_addr).await.unwrap();
            let sni = ServerName::try_from("game-fr.habbo.com".to_owned()).unwrap();
            let tls = tokio_rustls::TlsConnector::from(client_tls_cfg)
                .connect(sni, tcp)
                .await
                .unwrap();
            let mut req = "wss://game-fr.habbo.com:30001/websocket"
                .into_client_request()
                .unwrap();
            req.headers_mut().insert(
                "sec-websocket-protocol",
                HeaderValue::from_static(CLASSIC_JS_SUBPROTOCOL),
            );
            req.headers_mut()
                .insert("origin", HeaderValue::from_static("https://www.habbo.fr"));
            let (mut ws, resp) = client_async_with_config(req, tls, None).await.unwrap();
            assert_eq!(
                resp.headers()
                    .get("sec-websocket-protocol")
                    .and_then(|v| v.to_str().ok()),
                Some(CLASSIC_JS_SUBPROTOCOL)
            );

            // 1. Send realistic release-147 ClientHello (194 bytes with all 6 capabilities).
            let mut hello = Packet::new(4000);
            hello
                .put_string(revision)
                .unwrap()
                .put_string("FLASH34")
                .unwrap()
                .put_i32(8)
                .unwrap()
                .put_i32(4)
                .unwrap()
                .put_i32(6)
                .unwrap()
                .put_string("avatar_collectibles")
                .unwrap()
                .put_string("paid_name_change")
                .unwrap()
                .put_string("pet_inventory_locations")
                .unwrap()
                .put_string("private_marketplace_offers")
                .unwrap()
                .put_string("room_dimmer_lights")
                .unwrap()
                .put_string("trax_playlist_machine_id")
                .unwrap();
            assert!(
                hello.bytes().len() >= 190,
                "regression guard: ClientHello must exceed Flash's legacy 104-byte cap"
            );
            ws.send(WsMessage::Binary(hello.bytes().to_vec().into()))
                .await
                .unwrap();

            // 2. Receive InitDiffieHandshake & CompleteDiffieHandshake.
            assert!(matches!(ws.next().await, Some(Ok(WsMessage::Binary(_)))));
            assert!(matches!(ws.next().await, Some(Ok(WsMessage::Binary(_)))));

            // 3. Encrypt & send VersionCheck + SSOTicket with Rustbbo's RC4.
            let mut out_rc4 = Rc4::new(shared_key).unwrap();
            let mut in_rc4 = Rc4::new(shared_key).unwrap();
            let mut version_check = Packet::new(4001);
            version_check
                .put_i32(401)
                .unwrap()
                .put_string("https://images.habbo.com/")
                .unwrap();
            let mut sso = Packet::new(3672);
            sso.put_string("rustbbo-sso-ticket")
                .unwrap()
                .put_i32(10)
                .unwrap();
            let mut burst = version_check.bytes().to_vec();
            burst.extend_from_slice(sso.bytes());
            out_rc4.apply(&mut burst);
            ws.send(WsMessage::Binary(burst.into())).await.unwrap();

            // 4. Receive encrypted Users packet from G-Earth Rust and decrypt it.
            let Some(Ok(WsMessage::Binary(data))) = ws.next().await else {
                panic!("expected encrypted Users packet");
            };
            let mut buf = data.to_vec();
            in_rc4.apply(&mut buf);
            let _ = ws.close(None).await;
            Packet::from_bytes(buf).unwrap()
        });

        // Client MUST receive the exact native HTML5 Users packet byte-for-byte.
        assert_eq!(received_users.bytes(), modern_users.bytes());

        // QX Scripter MUST see native HTML5 Users; G-Friends MUST see legacy Users.
        let qx_packets = qx_peer.join().unwrap();
        let legacy_packets = legacy_peer.join().unwrap();
        assert_eq!(qx_packets.last().unwrap().bytes(), modern_users.bytes());
        assert_eq!(legacy_packets.last().unwrap().bytes(), legacy_users.bytes());

        // Logger MUST record the native HTML5 Users packet.
        let mut saw_users_log = false;
        loop {
            match events.recv_timeout(Duration::from_millis(200)) {
                Ok(Event::Packet(msg)) if msg.packet.header() == modern_users.header() => {
                    assert_eq!(msg.packet.bytes(), modern_users.bytes());
                    saw_users_log = true;
                    break;
                }
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => break,
            }
        }
        assert!(
            saw_users_log,
            "expected native HTML5 Users packet in logger"
        );

        conn.stop();
        upstream_thread.join().unwrap();
    }

    #[test]
    fn rustbbo_revision_validation_rejects_path_traversal() {
        assert!(is_valid_classic_js_revision("147_classic-js-0922c19fdb53"));
        assert!(is_valid_classic_js_revision("149_classic-js-0e4320313ac1"));
        assert!(!is_valid_classic_js_revision(""));
        assert!(!is_valid_classic_js_revision("../147_classic-js"));
        assert!(!is_valid_classic_js_revision("147/classic-js"));
        assert!(!is_valid_classic_js_revision("147?foo=bar"));
    }
}
