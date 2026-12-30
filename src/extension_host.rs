//! Authenticated beta-29 extension host, with a nonblocking worker per extension.
use crate::{
    expression,
    extension::{self, ExtensionInfo, Incoming},
    packet::{Direction, FrameDecoder, Message, Packet},
    packet_info::PacketInfoManager,
};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct ConnectionDetails {
    pub host: String,
    pub port: u16,
    pub version: String,
    pub identifier: String,
    pub client_type: String,
    pub packets: PacketInfoManager,
}
impl ConnectionDetails {
    fn packet(&self) -> io::Result<Packet> {
        let mut p = Packet::new(5);
        p.put_string(&self.host)
            .and_then(|p| p.put_i32(i32::from(self.port)))
            .and_then(|p| p.put_string(&self.version))
            .and_then(|p| p.put_string(&self.identifier))
            .and_then(|p| p.put_string(&self.client_type))
            .map_err(io::Error::other)?;
        self.packets.append_to(&mut p).map_err(io::Error::other)?;
        Ok(p)
    }
}
#[derive(Clone, Debug)]
pub enum HostEvent {
    Pending { id: u64, info: ExtensionInfo },
    Connected { id: u64, info: ExtensionInfo },
    Disconnected(u64),
    Console { id: u64, text: String },
    Error { id: u64, text: String },
}
#[derive(Clone, Debug)]
pub struct ExtensionView {
    pub id: u64,
    pub info: ExtensionInfo,
    pub approved: bool,
}
struct Peer {
    id: u64,
    info: ExtensionInfo,
    approved: AtomicBool,
    closed: Arc<AtomicBool>,
    output: SyncSender<Packet>,
    responses: Mutex<Receiver<Message>>,
}
struct Shared {
    language: Mutex<String>,
    theme: Mutex<String>,
    peers: Mutex<BTreeMap<u64, Arc<Peer>>>,
    tokens: Mutex<HashMap<String, (String, Instant)>>,
    connection: Mutex<Option<ConnectionDetails>>,
    connection_epoch: AtomicU64,
    packet_safety: Mutex<Option<Arc<Mutex<crate::packet_safety::PacketSafety>>>>,
    injections: SyncSender<(Direction, Packet)>,
    events: SyncSender<HostEvent>,
    stop: AtomicBool,
    next_id: AtomicU64,
    flags: Vec<String>,
}
pub struct ExtensionHost {
    shared: Arc<Shared>,
    injections: Mutex<InjectionQueue>,
    worker: Mutex<Option<JoinHandle<()>>>,
    pub address: SocketAddr,
}
struct InjectionQueue {
    receiver: Receiver<(Direction, Packet)>,
    pending: Option<(Direction, Packet)>,
}
const MAX_CONSOLE_LINE_BYTES: usize = 4096;

#[derive(Default)]
struct ConsoleLines {
    pending: Vec<u8>,
}
impl ConsoleLines {
    fn push(&mut self, bytes: &[u8], mut emit: impl FnMut(String)) {
        self.pending.extend_from_slice(bytes);
        loop {
            let newline = self.pending.iter().position(|&byte| byte == b'\n');
            let length = match newline {
                Some(index) if index <= MAX_CONSOLE_LINE_BYTES => index,
                _ if self.pending.len() > MAX_CONSOLE_LINE_BYTES => {
                    let prefix = &self.pending[..MAX_CONSOLE_LINE_BYTES];
                    match std::str::from_utf8(prefix) {
                        Err(error) if error.error_len().is_none() => error.valid_up_to(),
                        _ => MAX_CONSOLE_LINE_BYTES,
                    }
                }
                _ => break,
            };
            let mut line: Vec<_> = self.pending.drain(..length).collect();
            if self.pending.first() == Some(&b'\n') {
                self.pending.remove(0);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
            }
            emit(String::from_utf8_lossy(&line).into_owned());
        }
    }
    fn finish(&mut self, mut emit: impl FnMut(String)) {
        if !self.pending.is_empty() {
            emit(String::from_utf8_lossy(&self.pending).into_owned());
            self.pending.clear();
        }
    }
}
// A launch token is retained only once the child has actually started.
struct LaunchTokenGuard {
    shared: Arc<Shared>,
    token: String,
    committed: bool,
}
impl Drop for LaunchTokenGuard {
    fn drop(&mut self) {
        if !self.committed {
            if let Ok(mut tokens) = self.shared.tokens.lock() {
                tokens.remove(&self.token);
            }
        }
    }
}
impl ExtensionHost {
    /// Use the same observed-ID and developer-mode state as the desktop.
    pub fn set_packet_safety(
        &self,
        safety: Arc<Mutex<crate::packet_safety::PacketSafety>>,
    ) -> io::Result<()> {
        *self
            .shared
            .packet_safety
            .lock()
            .map_err(|_| io::Error::other("packet safety lock poisoned"))? = Some(safety);
        Ok(())
    }

    pub fn start(
        address: SocketAddr,
        flags: Vec<String>,
    ) -> io::Result<(Arc<Self>, Receiver<HostEvent>)> {
        if !address.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "extension host must bind loopback",
            ));
        }
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let (events, event_rx) = mpsc::sync_channel(1024);
        let (injections, injection_rx) = mpsc::sync_channel(256);
        let shared = Arc::new(Shared {
            language: Mutex::new("en".into()),
            theme: Mutex::new(extension::DEFAULT_THEME.into()),
            peers: Mutex::new(BTreeMap::new()),
            tokens: Mutex::new(HashMap::new()),
            connection: Mutex::new(None),
            connection_epoch: AtomicU64::new(0),
            packet_safety: Mutex::new(None),
            injections,
            events,
            stop: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            flags,
        });
        let actor = shared.clone();
        let worker = thread::spawn(move || {
            let mut children = Vec::new();
            while !actor.stop.load(Ordering::Acquire) {
                children.retain(|j: &JoinHandle<()>| !j.is_finished());
                match listener.accept() {
                    Ok((stream, _)) => {
                        // Pending handshakes are bounded as well as authenticated peers.
                        if children.len() >= 32 {
                            drop(stream);
                            continue;
                        }
                        let state = actor.clone();
                        let id = state.next_id.fetch_add(1, Ordering::Relaxed);
                        children.push(thread::spawn(move || {
                            if let Err(e) = serve_peer(stream, id, &state) {
                                let _ = state.events.try_send(HostEvent::Error {
                                    id,
                                    text: e.to_string(),
                                });
                            }
                            if let Ok(mut peers) = state.peers.lock() {
                                if let Some(p) = peers.remove(&id) {
                                    p.closed.store(true, Ordering::Release);
                                }
                            }
                            let _ = state.events.try_send(HostEvent::Disconnected(id));
                        }));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(_) => break,
                }
            }
            for child in children {
                let _ = child.join();
            }
        });
        Ok((
            Arc::new(Self {
                shared,
                injections: Mutex::new(InjectionQueue {
                    receiver: injection_rx,
                    pending: None,
                }),
                worker: Mutex::new(Some(worker)),
                address,
            }),
            event_rx,
        ))
    }
    pub fn extensions(&self) -> Vec<ExtensionView> {
        self.shared
            .peers
            .lock()
            .map(|p| {
                p.values()
                    .map(|p| ExtensionView {
                        id: p.id,
                        info: p.info.clone(),
                        approved: p.approved.load(Ordering::Acquire),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn set_language(&self, language: &str) -> io::Result<()> {
        if !crate::i18n::LANGUAGES
            .iter()
            .any(|(code, _)| *code == language)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported language",
            ));
        }
        *self
            .shared
            .language
            .lock()
            .map_err(|_| io::Error::other("language lock poisoned"))? = language.into();
        let theme = self
            .shared
            .theme
            .lock()
            .map_err(|_| io::Error::other("theme lock poisoned"))?
            .clone();
        self.broadcast(
            extension::update_host_info_with_theme(language, &theme).map_err(io::Error::other)?,
        );
        Ok(())
    }
    pub fn set_theme(&self, theme: &str) -> io::Result<()> {
        let theme = theme.trim();
        if theme.is_empty() || theme.len() > 64 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid theme"));
        }
        *self
            .shared
            .theme
            .lock()
            .map_err(|_| io::Error::other("theme lock poisoned"))? = theme.into();
        let language = self
            .shared
            .language
            .lock()
            .map_err(|_| io::Error::other("language lock poisoned"))?
            .clone();
        self.broadcast(
            extension::update_host_info_with_theme(&language, theme).map_err(io::Error::other)?,
        );
        Ok(())
    }
    pub fn approve(&self, id: u64) -> io::Result<()> {
        let peer = self.peer(id)?;
        initialize(&self.shared, &peer)
    }
    pub fn disconnect(&self, id: u64) -> io::Result<()> {
        self.peer(id)?.closed.store(true, Ordering::Release);
        Ok(())
    }
    pub fn click(&self, id: u64) -> io::Result<()> {
        let p = self.peer(id)?;
        if !p.approved.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "extension not approved",
            ));
        }
        send(&p.output, Packet::new(1))
    }
    fn peer(&self, id: u64) -> io::Result<Arc<Peer>> {
        self.shared
            .peers
            .lock()
            .map_err(|_| io::Error::other("peer lock poisoned"))?
            .get(&id)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "extension not found"))
    }
    pub fn start_connection(&self, details: ConnectionDetails) -> io::Result<()> {
        self.start_owned_connection(details).map(|_| ())
    }
    /// Start a session and return its identity for conditional teardown.
    pub fn start_owned_connection(&self, details: ConnectionDetails) -> io::Result<u64> {
        let packet = details.packet()?;
        let epoch = {
            let mut connection = self
                .shared
                .connection
                .lock()
                .map_err(|_| io::Error::other("connection lock poisoned"))?;
            // A new session can replace an existing one without an explicit
            // end_connection call. Discard the shared and transport-pending
            // injections while workers are excluded by the connection lock.
            let mut injections = self
                .injections
                .lock()
                .map_err(|_| io::Error::other("extension injection lock poisoned"))?;
            injections.pending = None;
            while injections.receiver.try_recv().is_ok() {}
            let epoch = self
                .shared
                .connection_epoch
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1);
            *connection = Some(details);
            drop(injections);
            self.broadcast(packet);
            epoch
        };
        Ok(epoch)
    }
    pub fn end_connection(&self) {
        self.end_connection_inner(None);
    }
    /// End only the session identified by `epoch`; an older owner cannot
    /// disconnect a replacement session.
    pub fn end_owned_connection(&self, epoch: u64) -> bool {
        self.end_connection_inner(Some(epoch))
    }
    fn end_connection_inner(&self, expected: Option<u64>) -> bool {
        if let Ok(mut c) = self.shared.connection.lock() {
            if expected.is_some_and(|epoch| {
                c.is_none() || self.shared.connection_epoch.load(Ordering::Relaxed) != epoch
            }) {
                return false;
            }
            *c = None;
            self.shared.connection_epoch.fetch_add(1, Ordering::Relaxed);
            // Keep the connection lock until pending injections are discarded:
            // extension workers use the same lock while they enqueue, so an
            // old-session packet cannot race this drain into the next session.
            if let Ok(mut injections) = self.injections.lock() {
                injections.pending = None;
                while injections.receiver.try_recv().is_ok() {}
            }
            self.broadcast(Packet::new(6));
            return true;
        }
        false
    }
    fn broadcast(&self, packet: Packet) {
        if let Ok(peers) = self.shared.peers.lock() {
            for p in peers
                .values()
                .filter(|p| p.approved.load(Ordering::Acquire))
            {
                if send(&p.output, packet.clone()).is_err() {
                    p.closed.store(true, Ordering::Release);
                }
            }
        }
    }
    pub fn intercept(&self, message: &mut Message) -> io::Result<()> {
        self.intercept_with(message, |_, _| Ok(()))
    }

    /// Prepare the current packet for each peer after the preceding peer's edits.
    pub(crate) fn intercept_with(
        &self,
        message: &mut Message,
        mut prepare: impl FnMut(&ExtensionInfo, &mut Packet) -> io::Result<()>,
    ) -> io::Result<()> {
        let peers: Vec<_> = self
            .shared
            .peers
            .lock()
            .map_err(|_| io::Error::other("peer lock poisoned"))?
            .values()
            .filter(|p| p.approved.load(Ordering::Acquire) && !p.closed.load(Ordering::Acquire))
            .cloned()
            .collect();
        let deadline = Instant::now() + Duration::from_millis(500);
        for peer in peers {
            if self.shared.stop.load(Ordering::Acquire) || message.blocked {
                break;
            }
            prepare(&peer.info, &mut message.packet)?;
            let response = peer
                .responses
                .lock()
                .map_err(|_| io::Error::other("extension response lock poisoned"))?;
            // Discard old responses before a fresh transaction; indices are never trusted alone.
            while response.try_recv().is_ok() {}
            send(
                &peer.output,
                extension::intercept(message).map_err(io::Error::other)?,
            )?;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    peer.closed.store(true, Ordering::Release);
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "extension interception timed out; session stopped",
                    ));
                }
                match response.recv_timeout(remaining.min(Duration::from_millis(20))) {
                    Ok(mut updated) => {
                        if updated.index != message.index
                            || updated.direction != message.direction
                            || updated.packet.format() != message.packet.format()
                        {
                            peer.closed.store(true, Ordering::Release);
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "extension response transaction or packet format mismatch",
                            ));
                        }
                        updated.packet.reset();
                        *message = updated;
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if self.shared.stop.load(Ordering::Acquire)
                            || peer.closed.load(Ordering::Acquire)
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::Interrupted,
                                "extension disconnected during interception",
                            ));
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionAborted,
                            "extension response channel closed",
                        ))
                    }
                }
            }
        }
        Ok(())
    }
    pub fn take_injections(&self) -> Vec<(Direction, Packet)> {
        self.injections
            .lock()
            .map(|mut queue| {
                let mut packets = Vec::new();
                if let Some(packet) = queue.pending.take() {
                    packets.push(packet);
                }
                packets.extend(queue.receiver.try_iter().take(64 - packets.len()));
                packets
            })
            .unwrap_or_default()
    }
    /// Only the current transport may take injections belonging to its session.
    pub fn take_owned_injections(&self, epoch: u64) -> io::Result<Vec<(Direction, Packet)>> {
        let connection = self
            .shared
            .connection
            .lock()
            .map_err(|_| io::Error::other("connection lock poisoned"))?;
        if connection.is_none() || self.shared.connection_epoch.load(Ordering::Relaxed) != epoch {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "extension session was replaced",
            ));
        }
        Ok(self.take_injections())
    }
    /// Forward up to 64 queued packets, retaining the first one that cannot
    /// yet be accepted by the transport. No later packet can pass it.
    pub fn forward_injections(
        &self,
        mut enqueue: impl FnMut(Direction, Packet) -> Result<(), (io::Error, Packet)>,
    ) -> io::Result<usize> {
        let mut queue = self
            .injections
            .lock()
            .map_err(|_| io::Error::other("extension injection lock poisoned"))?;
        let mut count = 0;
        while count < 64 {
            let Some((direction, packet)) = queue
                .pending
                .take()
                .or_else(|| queue.receiver.try_recv().ok())
            else {
                break;
            };
            match enqueue(direction, packet) {
                Ok(()) => count += 1,
                Err((error, packet)) => {
                    queue.pending = Some((direction, packet));
                    if error.kind() == io::ErrorKind::WouldBlock {
                        break;
                    }
                    return Err(error);
                }
            }
        }
        Ok(count)
    }
    /// Forward while holding the session guard. The callback must be
    /// nonblocking and must not call back into the extension host.
    pub fn forward_owned_injections(
        &self,
        epoch: u64,
        enqueue: impl FnMut(Direction, Packet) -> Result<(), (io::Error, Packet)>,
    ) -> io::Result<usize> {
        let connection = self
            .shared
            .connection
            .lock()
            .map_err(|_| io::Error::other("connection lock poisoned"))?;
        if connection.is_none() || self.shared.connection_epoch.load(Ordering::Relaxed) != epoch {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "extension session was replaced",
            ));
        }
        self.forward_injections(enqueue)
    }
    pub fn launch(&self, executable: &Path, path: &Path) -> io::Result<Child> {
        let path = normalize_launch_path(path.canonicalize()?);
        if !path.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "extension must be a regular file",
            ));
        }
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid extension filename"))?
            .to_owned();
        let mut token = self.launch_token_guard(&filename)?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        let mut command = match ext.as_deref() {
            Some("jar") => {
                let plan = crate::java_runtime::resolve_java_launch(
                    executable,
                    Some(&path),
                    &crate::java_runtime::default_javafx_cache_dir(),
                )?;
                let mut cmd = Command::new(&plan.executable);
                cmd.args(&plan.extra_jvm_args).arg("-jar").arg(&path);
                cmd
            }
            Some("exe") => Command::new(&path),
            Some("py" | "py3") => {
                let interpreter =
                    if executable.as_os_str().is_empty() || is_java_executable(executable) {
                        if cfg!(windows) {
                            std::path::PathBuf::from("python")
                        } else {
                            std::path::PathBuf::from("python3")
                        }
                    } else {
                        executable.to_path_buf()
                    };
                let mut cmd = Command::new(interpreter);
                cmd.arg(&path);
                cmd
            }
            Some("js") => {
                let interpreter =
                    if executable.as_os_str().is_empty() || is_java_executable(executable) {
                        std::path::PathBuf::from("node")
                    } else {
                        executable.to_path_buf()
                    };
                let mut cmd = Command::new(interpreter);
                cmd.arg(&path);
                cmd
            }
            Some("sh") => {
                let interpreter =
                    if executable.as_os_str().is_empty() || is_java_executable(executable) {
                        if cfg!(unix) {
                            std::path::PathBuf::from("/bin/sh")
                        } else {
                            std::path::PathBuf::from("sh")
                        }
                    } else {
                        executable.to_path_buf()
                    };
                let mut cmd = Command::new(interpreter);
                cmd.arg(&path);
                cmd
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "choose a .jar, .exe, .py, .py3, .js or .sh extension",
                ))
            }
        };
        if let Some(parent) = path.parent() {
            command.current_dir(parent);
        }
        command
            .arg("-p")
            .arg(self.address.port().to_string())
            .arg("-f")
            .arg(&filename)
            .arg("-c")
            .arg(&token.token);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut process = command.spawn()?;
        token.committed = true;
        if let Some(output) = process.stdout.take() {
            self.capture_output(output, format!("{filename} stdout"));
        }
        if let Some(output) = process.stderr.take() {
            self.capture_output(output, format!("{filename} stderr"));
        }
        Ok(process)
    }
    pub fn register_launch(&self, filename: &str) -> io::Result<String> {
        let mut random = [0u8; 32];
        getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
        let token = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut tokens = self
            .shared
            .tokens
            .lock()
            .map_err(|_| io::Error::other("token lock poisoned"))?;
        tokens.retain(|_, (_, expires)| *expires > Instant::now());
        tokens.insert(
            token.clone(),
            (
                filename.to_owned(),
                Instant::now() + Duration::from_secs(60),
            ),
        );
        Ok(token)
    }
    fn launch_token_guard(&self, filename: &str) -> io::Result<LaunchTokenGuard> {
        Ok(LaunchTokenGuard {
            shared: self.shared.clone(),
            token: self.register_launch(filename)?,
            committed: false,
        })
    }
    /// Launch an installed store command with the original file-bound IPC placeholders.
    pub fn launch_command(
        &self,
        words: &[String],
        directory: &Path,
        filename: &str,
        label: &str,
        java_runtime: &Path,
    ) -> io::Result<Child> {
        if words.is_empty()
            || words.len() > 128
            || words
                .iter()
                .any(|word| word.contains('\0') || word.len() > 16384)
            || filename.is_empty()
            || filename.len() > 256
            || !filename
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(io::Error::other("invalid installed extension command"));
        }
        let directory = directory.canonicalize()?;
        if !directory.is_dir() {
            return Err(io::Error::other(
                "extension working directory is unavailable",
            ));
        }
        let mut token = self.launch_token_guard(filename)?;
        let command = words
            .iter()
            .map(|word| {
                word.replace("{port}", &self.address.port().to_string())
                    .replace("{filename}", filename)
                    .replace("{cookie}", &token.token)
            })
            .collect::<Vec<_>>();
        let is_java_cmd = matches!(
            command[0].to_ascii_lowercase().as_str(),
            "java" | "java.exe" | "javaw" | "javaw.exe"
        );
        let mut program = if is_java_cmd && !java_runtime.as_os_str().is_empty() {
            java_runtime.to_path_buf()
        } else {
            let program = std::path::PathBuf::from(&command[0]);
            if !program.is_absolute() && (command[0].contains('/') || command[0].contains('\\')) {
                let path = directory.join(program).canonicalize()?;
                if !path.starts_with(&directory) {
                    return Err(io::Error::other(
                        "relative extension entry point escapes its installation",
                    ));
                }
                normalize_launch_path(path)
            } else {
                program
            }
        };
        let working_dir = normalize_launch_path(directory);
        let mut extra_jvm_args = Vec::new();
        let has_module_path = command
            .iter()
            .any(|arg| arg == "--module-path" || arg.starts_with("--module-path="));
        let jar_arg = command
            .windows(2)
            .find_map(|pair| (pair[0] == "-jar").then(|| working_dir.join(&pair[1])));
        if is_java_cmd && !has_module_path && jar_arg.is_some() {
            if let Ok(plan) = crate::java_runtime::resolve_java_launch(
                &program,
                jar_arg.as_deref(),
                &crate::java_runtime::default_javafx_cache_dir(),
            ) {
                program = plan.executable;
                extra_jvm_args = plan.extra_jvm_args;
            }
        }
        let mut child = Command::new(program);
        child
            .args(&extra_jvm_args)
            .args(&command[1..])
            .current_dir(working_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            child.creation_flags(0x08000000);
        }
        let mut process = child.spawn()?;
        token.committed = true;
        if let Some(output) = process.stdout.take() {
            self.capture_output(output, format!("{label} stdout"));
        }
        if let Some(output) = process.stderr.take() {
            self.capture_output(output, format!("{label} stderr"));
        }
        Ok(process)
    }
    fn capture_output(&self, mut output: impl Read + Send + 'static, label: String) {
        let state = self.shared.clone();
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            let mut lines = ConsoleLines::default();
            let emit = |line: String| {
                let _ = state.events.try_send(HostEvent::Console {
                    id: 0,
                    text: format!("{label}: {line}"),
                });
            };
            loop {
                match output.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => lines.push(&buffer[..count], &emit),
                }
                if state.stop.load(Ordering::Acquire) {
                    break;
                }
            }
            lines.finish(emit);
        });
    }
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Ok(peers) = self.shared.peers.lock() {
            for p in peers.values() {
                p.closed.store(true, Ordering::Release);
            }
        }
        if let Ok(mut worker) = self.worker.lock() {
            if let Some(j) = worker.take() {
                let _ = j.join();
            }
        }
    }
}
impl Drop for ExtensionHost {
    fn drop(&mut self) {
        self.stop();
    }
}
fn send(sender: &SyncSender<Packet>, packet: Packet) -> io::Result<()> {
    sender.try_send(packet).map_err(|_| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            "extension output queue unavailable",
        )
    })
}
fn initialize(shared: &Shared, peer: &Peer) -> io::Result<()> {
    let connection = shared
        .connection
        .lock()
        .map_err(|_| io::Error::other("connection lock poisoned"))?;
    if peer.approved.load(Ordering::Acquire) {
        return Ok(());
    }
    let language = shared
        .language
        .lock()
        .map_err(|_| io::Error::other("language lock poisoned"))?
        .clone();
    let theme = shared
        .theme
        .lock()
        .map_err(|_| io::Error::other("theme lock poisoned"))?
        .clone();
    send(
        &peer.output,
        extension::init_with_host_info(connection.is_some(), &language, &theme)
            .map_err(io::Error::other)?,
    )?;
    if let Some(c) = connection.as_ref() {
        send(&peer.output, c.packet()?)?;
    }
    peer.approved.store(true, Ordering::Release);
    let _ = shared.events.try_send(HostEvent::Connected {
        id: peer.id,
        info: peer.info.clone(),
    });
    Ok(())
}

#[cfg(test)]
mod initialization_tests {
    use super::*;

    #[test]
    fn captured_process_output_emits_labelled_console_events() {
        let (host, events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        host.capture_output(
            std::io::Cursor::new("first\nlast".as_bytes().to_vec()),
            "fixture.jar stdout".into(),
        );
        let mut messages = Vec::new();
        for _ in 0..2 {
            match events.recv_timeout(Duration::from_secs(2)).unwrap() {
                HostEvent::Console { id, text } => {
                    assert_eq!(id, 0);
                    messages.push(text);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert_eq!(
            messages,
            ["fixture.jar stdout: first", "fixture.jar stdout: last"]
        );
        host.stop();
    }

    #[test]
    #[ignore = "requires GEARTH_TEST_PYTHON to name a Python interpreter"]
    fn manual_python_launch_captures_stdout_and_stderr() {
        let python = std::env::var_os("GEARTH_TEST_PYTHON").expect("Python path required");
        let (host, events) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).unwrap();
        let suffix = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let path = std::env::temp_dir().join(format!("gearth-output-{suffix}.py"));
        std::fs::write(&path, "import sys\nprint('hello stdout', flush=True)\nprint('hello stderr', file=sys.stderr, flush=True)\n").unwrap();
        let mut child = host.launch(Path::new(&python), &path).unwrap();
        assert!(child.wait().unwrap().success());
        let mut messages = Vec::new();
        for _ in 0..2 {
            match events.recv_timeout(Duration::from_secs(5)).unwrap() {
                HostEvent::Console { text, .. } => messages.push(text),
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(messages
            .iter()
            .any(|s| s.ends_with(" stdout: hello stdout")));
        assert!(messages
            .iter()
            .any(|s| s.ends_with(" stderr: hello stderr")));
        host.stop();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn console_lines_preserve_utf8_across_reads_and_bound_long_lines() {
        let mut lines = ConsoleLines::default();
        let mut output = Vec::new();
        lines.push(b"caf\xc3", |line| output.push(line));
        assert!(output.is_empty());
        lines.push(b"\xa9\r\nnext\nlast", |line| output.push(line));
        assert_eq!(output, ["café", "next"]);
        lines.finish(|line| output.push(line));
        assert_eq!(output, ["café", "next", "last"]);

        let mut long = vec![b'a'; MAX_CONSOLE_LINE_BYTES - 1];
        long.extend_from_slice("é".as_bytes());
        long.extend_from_slice(b"finish\n");
        let mut chunks = Vec::new();
        lines.push(&long, |line| chunks.push(line));
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), MAX_CONSOLE_LINE_BYTES - 1);
        assert_eq!(chunks[1], "éfinish");
        assert!(lines.pending.is_empty());
    }

    #[test]
    fn failed_launches_discard_their_temporary_tokens() {
        let (host, _) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let name = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let directory = std::env::temp_dir().join(format!("gearth-launch-test-{name}"));
        std::fs::create_dir(&directory).unwrap();
        let jar = directory.join("fixture.jar");
        std::fs::write(&jar, b"fixture").unwrap();
        let missing = directory.join("missing-runtime.exe");
        assert!(host.launch(&missing, &jar).is_err());
        assert!(host.shared.tokens.lock().unwrap().is_empty());

        let unsupported = directory.join("fixture.txt");
        std::fs::write(&unsupported, b"fixture").unwrap();
        assert!(host.launch(&missing, &unsupported).is_err());
        assert!(host.shared.tokens.lock().unwrap().is_empty());

        let command = vec![missing.to_string_lossy().into_owned(), "{cookie}".into()];
        assert!(host
            .launch_command(
                &command,
                &directory,
                "fixture.jar",
                "fixture",
                Path::new("")
            )
            .is_err());
        assert!(host.shared.tokens.lock().unwrap().is_empty());
        let command = vec!["./missing-program".into(), "{cookie}".into()];
        assert!(host
            .launch_command(
                &command,
                &directory,
                "fixture.jar",
                "fixture",
                Path::new("")
            )
            .is_err());
        assert!(host.shared.tokens.lock().unwrap().is_empty());
        let retained = {
            let mut guard = host.launch_token_guard("fixture.jar").unwrap();
            guard.committed = true;
            guard.token.clone()
        };
        assert!(host.shared.tokens.lock().unwrap().contains_key(&retained));
        host.shared.tokens.lock().unwrap().remove(&retained);
        host.stop();
        std::fs::remove_file(jar).unwrap();
        std::fs::remove_file(unsupported).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn pending_approval_cannot_receive_broadcast_before_initialization() {
        let (host, _) = ExtensionHost::start("127.0.0.1:0".parse().unwrap(), vec![]).unwrap();
        let (output, packets) = mpsc::sync_channel(8);
        let (_responses, response_rx) = mpsc::sync_channel(1);
        let peer = Arc::new(Peer {
            id: 42,
            info: ExtensionInfo {
                title: "fixture".into(),
                author: "test".into(),
                version: "1".into(),
                description: String::new(),
                on_click: false,
                file: None,
                cookie: String::new(),
                can_leave: true,
                can_delete: true,
            },
            approved: AtomicBool::new(false),
            closed: Arc::new(AtomicBool::new(false)),
            output,
            responses: Mutex::new(response_rx),
        });
        host.shared
            .peers
            .lock()
            .unwrap()
            .insert(peer.id, peer.clone());
        let connection = host.shared.connection.lock().unwrap();
        let (started, started_rx) = mpsc::channel();
        let actor = host.clone();
        let task = thread::spawn(move || {
            started.send(()).unwrap();
            actor.approve(42).unwrap();
        });
        started_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(!peer.approved.load(Ordering::Acquire));
        host.broadcast(Packet::new(6));
        assert!(packets.try_recv().is_err());
        drop(connection);
        task.join().unwrap();
        assert_eq!(
            packets
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .header(),
            7
        );
        assert!(peer.approved.load(Ordering::Acquire));
        host.broadcast(Packet::new(6));
        assert_eq!(
            packets
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .header(),
            6
        );
        host.stop();
    }
}

// A per-extension buffer lets the peer continue answering interception
// requests while the shared injection channel is temporarily full.
const MAX_DEFERRED_PACKETS: usize = 128;
const MAX_DEFERRED_BYTES: usize = 32 * 1024 * 1024;
#[derive(Default)]
struct DeferredInjections {
    epoch: Option<u64>,
    packets: VecDeque<(Direction, Packet)>,
    bytes: usize,
}
impl DeferredInjections {
    fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
        self.epoch = None;
    }
    fn enqueue(
        &mut self,
        sender: &SyncSender<(Direction, Packet)>,
        epoch: u64,
        direction: Direction,
        packet: Packet,
    ) -> io::Result<bool> {
        if self.epoch.is_some_and(|old| old != epoch) {
            self.clear();
        }
        let packet = if self.packets.is_empty() {
            match sender.try_send((direction, packet)) {
                Ok(()) => return Ok(true),
                Err(mpsc::TrySendError::Full((_, packet))) => packet,
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::other("extension injection queue closed"))
                }
            }
        } else {
            packet
        };
        let bytes = packet.bytes().len();
        if self.packets.len() >= MAX_DEFERRED_PACKETS
            || self
                .bytes
                .checked_add(bytes)
                .is_none_or(|size| size > MAX_DEFERRED_BYTES)
        {
            return Ok(false);
        }
        self.epoch = Some(epoch);
        self.bytes += bytes;
        self.packets.push_back((direction, packet));
        Ok(true)
    }
    fn flush(&mut self, shared: &Shared) -> io::Result<bool> {
        if self.packets.is_empty() {
            return Ok(false);
        }
        let connection = shared
            .connection
            .lock()
            .map_err(|_| io::Error::other("connection lock poisoned"))?;
        if connection.is_none()
            || self.epoch != Some(shared.connection_epoch.load(Ordering::Relaxed))
        {
            self.clear();
            return Ok(true);
        }
        let mut progress = false;
        for _ in 0..64 {
            let Some((direction, packet)) = self.packets.pop_front() else {
                break;
            };
            let bytes = packet.bytes().len();
            match shared.injections.try_send((direction, packet)) {
                Ok(()) => {
                    self.bytes -= bytes;
                    progress = true;
                }
                Err(mpsc::TrySendError::Full(item)) => {
                    self.packets.push_front(item);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(io::Error::other("extension injection queue closed"))
                }
            }
        }
        if self.packets.is_empty() {
            self.epoch = None;
        }
        Ok(progress)
    }
}
fn serve_peer(mut stream: TcpStream, id: u64, shared: &Arc<Shared>) -> io::Result<()> {
    stream.set_nonblocking(true)?;
    stream.set_nodelay(true)?;
    let (output, commands) = mpsc::sync_channel::<Packet>(64);
    let (responses, response_rx) = mpsc::sync_channel::<Message>(8);
    let closed = Arc::new(AtomicBool::new(false));
    let mut response_rx = Some(response_rx);
    let mut peer: Option<Arc<Peer>> = None;
    let mut pending = VecDeque::from([(extension::info_request(), 0usize)]);
    let mut pending_bytes = 6usize;
    let mut deferred = DeferredInjections::default();
    let mut decoder = FrameDecoder::default();
    let mut buffer = [0u8; 8192];
    let handshake = Instant::now() + Duration::from_secs(30);
    while !shared.stop.load(Ordering::Acquire) && !closed.load(Ordering::Acquire) {
        if peer.is_none() && Instant::now() > handshake {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "extension handshake timed out",
            ));
        }
        let mut progress = false;
        progress |= deferred.flush(shared)?;
        for p in commands.try_iter().take(64) {
            pending_bytes += p.bytes().len();
            if pending_bytes > 32 * 1024 * 1024 {
                return Err(io::Error::other("extension output byte limit"));
            }
            pending.push_back((p, 0));
        }
        if let Some((p, offset)) = pending.front_mut() {
            match stream.write(&p.bytes()[*offset..]) {
                Ok(0) => break,
                Ok(n) => {
                    progress = true;
                    pending_bytes -= n;
                    *offset += n;
                    if *offset == p.bytes().len() {
                        pending.pop_front();
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                progress = true;
                decoder.push(&buffer[..n]).map_err(io::Error::other)?;
                while let Some(p) = decoder.next_packet().map_err(io::Error::other)? {
                    let incoming = extension::decode(p).map_err(io::Error::other)?;
                    if let Incoming::Info(info) = incoming {
                        if peer.is_some() {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "duplicate extension info",
                            ));
                        }
                        let auto = if let Some(filename) = &info.file {
                            let claimed = shared
                                .tokens
                                .lock()
                                .map_err(|_| io::Error::other("token lock poisoned"))?
                                .remove(&info.cookie);
                            match claimed {
                                Some((expected, expires))
                                    if expected == *filename && expires > Instant::now() =>
                                {
                                    true
                                }
                                _ => {
                                    return Err(io::Error::new(
                                        io::ErrorKind::PermissionDenied,
                                        "invalid or expired extension launch token",
                                    ))
                                }
                            }
                        } else {
                            false
                        };
                        let p = Arc::new(Peer {
                            id,
                            info: info.clone(),
                            approved: AtomicBool::new(false),
                            closed: closed.clone(),
                            output: output.clone(),
                            responses: Mutex::new(response_rx.take().unwrap()),
                        });
                        shared
                            .peers
                            .lock()
                            .map_err(|_| io::Error::other("peer lock poisoned"))?
                            .insert(id, p.clone());
                        if auto {
                            initialize(shared, &p)?;
                        } else {
                            let _ = shared.events.try_send(HostEvent::Pending { id, info });
                        }
                        peer = Some(p);
                        continue;
                    }
                    let p = peer
                        .as_ref()
                        .filter(|p| p.approved.load(Ordering::Acquire))
                        .ok_or_else(|| {
                            io::Error::new(
                                io::ErrorKind::PermissionDenied,
                                "extension has not been approved",
                            )
                        })?;
                    match incoming {
                        Incoming::Manipulated(m) => {
                            responses
                                .try_send(m)
                                .map_err(|_| io::Error::other("unsolicited extension responses"))?;
                        }
                        Incoming::RequestFlags => send(
                            &output,
                            extension::flags(&shared.flags).map_err(io::Error::other)?,
                        )?,
                        Incoming::Send { direction, packet } => {
                            let connection = shared
                                .connection
                                .lock()
                                .map_err(|_| io::Error::other("connection lock poisoned"))?;
                            let revision = connection
                                .as_ref()
                                .map(|connection| connection.version.clone());
                            if let Some(revision) = revision {
                                let allowed = match shared.packet_safety.lock() {
                                    Ok(policy) => match policy.as_ref() {
                                        Some(safety) => safety.lock().is_ok_and(|safety| {
                                            safety.may_send_with_current_mode(
                                                Some(&revision),
                                                direction,
                                                packet.header(),
                                            )
                                        }),
                                        None => true,
                                    },
                                    Err(_) => false,
                                };
                                if !allowed {
                                    let _ = shared.events.try_send(HostEvent::Console {
                                        id: p.id,
                                        text: format!("Packet {} not sent: ID not observed for this hotel version and direction", packet.header()),
                                    });
                                    continue;
                                }
                                let header = packet.header();
                                let epoch = shared.connection_epoch.load(Ordering::Relaxed);
                                match deferred.enqueue(
                                    &shared.injections,
                                    epoch,
                                    direction,
                                    packet,
                                )? {
                                    true => {}
                                    false => {
                                        let _ = shared.events.try_send(HostEvent::Console {
                                            id: p.id,
                                            text: format!("Packet {header} not sent: extension injection queue full"),
                                        });
                                    }
                                }
                            }
                            drop(connection);
                        }
                        Incoming::Console(text) => {
                            let _ = shared
                                .events
                                .try_send(HostEvent::Console { id: p.id, text });
                        }
                        Incoming::PacketToString { text, format } => {
                            let decoded = Packet::from_stringified_with_format(&text, format)
                                .map_err(io::Error::other)?;
                            let connection = shared
                                .connection
                                .lock()
                                .map_err(|_| io::Error::other("connection lock poisoned"))?
                                .clone();
                            let expression = if format == crate::packet::PacketFormat::EvaWire {
                                if decoded.bytes().len().saturating_sub(4) >= 3000 {
                                    String::new()
                                } else {
                                    let find = |direction| {
                                        connection.as_ref().and_then(|connection| {
                                            let mut entries = connection
                                                .packets
                                                .by_header(direction, decoded.header());
                                            let first = entries.next()?;
                                            if first.structure.is_some() {
                                                Some(first)
                                            } else {
                                                Some(
                                                    entries
                                                        .find(|entry| entry.structure.is_some())
                                                        .unwrap_or(first),
                                                )
                                            }
                                        })
                                    };
                                    let incoming = find(Direction::ToClient);
                                    let outgoing = find(Direction::ToServer);
                                    let selected = match (incoming, outgoing) {
                                        (Some(info), None) => Some(("in", info)),
                                        (None, Some(info)) => Some(("out", info)),
                                        _ => None,
                                    };
                                    let identifier = selected.and_then(|(direction, info)| {
                                        info.name
                                            .as_ref()
                                            .or(info.hash.as_ref())
                                            .map(|name| format!("{direction}:{name}"))
                                    });
                                    let unity = connection.as_ref().is_some_and(|c| {
                                        c.client_type.eq_ignore_ascii_case("UNITY")
                                    });
                                    let structure = selected
                                        .and_then(|(_, info)| info.structure.clone())
                                        .map(Ok)
                                        .unwrap_or_else(|| {
                                            crate::structure_prediction::predict(&decoded, unity)
                                        });
                                    structure
                                        .and_then(|s| {
                                            crate::structure_prediction::expression_from_structure(
                                                &decoded,
                                                &s,
                                                identifier.as_deref(),
                                            )
                                        })
                                        .unwrap_or_default()
                                }
                            } else {
                                expression::to_lossless_expression(&decoded)
                            };
                            let mut result = Packet::new(20);
                            result
                                .put_long_string(&expression::wire_display(decoded.bytes()))
                                .and_then(|p| p.put_long_bytes(expression.as_bytes()))
                                .map_err(io::Error::other)?;
                            send(&output, result)?;
                        }
                        Incoming::StringToPacket { text, format } => {
                            let connection = shared
                                .connection
                                .lock()
                                .map_err(|_| io::Error::other("connection lock poisoned"))?
                                .clone();
                            let direction = if text.starts_with("{in:") {
                                Direction::ToClient
                            } else {
                                Direction::ToServer
                            };
                            let context = connection.as_ref().map(|c| (direction, &c.packets));
                            let decoded = expression::parse_with_format(&text, format, context)
                                .map_err(io::Error::other)?;
                            let mut result = Packet::new(21);
                            result
                                .put_long_string(&decoded.stringify())
                                .map_err(io::Error::other)?;
                            send(&output, result)?;
                        }
                        Incoming::Info(_) => unreachable!(),
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e),
        }
        if !progress {
            thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

/// Supported standalone extension file extensions (matching beta-29 `ExecutionInfo.java`).
pub const SUPPORTED_EXTENSION_FILE_TYPES: &[&str] = &["jar", "py", "py3", "exe", "sh", "js"];

/// Returns `true` when `path` has one of the 6 supported beta-29 extension file types.
pub fn is_supported_extension_file(path: &Path) -> bool {
    path.extension()
        .and_then(|s| s.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSION_FILE_TYPES
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(ext))
        })
}

fn is_java_executable(path: &Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|stem| stem.eq_ignore_ascii_case("java") || stem.eq_ignore_ascii_case("javaw"))
}

fn safe_extension_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 256
        && filename != "."
        && filename != ".."
        && !filename.contains(['/', '\\', ':', '\0'])
}

/// Discover all standalone extension files stored directly inside `extensions_dir`.
pub fn discover_installed_files(extensions_dir: &Path) -> Vec<std::path::PathBuf> {
    let dir = extensions_dir
        .canonicalize()
        .map(normalize_launch_path)
        .unwrap_or_else(|_| extensions_dir.to_path_buf());
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_file()))
        .map(|entry| entry.path())
        .filter(|path| is_supported_extension_file(path))
        .map(normalize_launch_path)
        .collect();
    files.sort();
    files
}

/// Terminate a spawned extension process (and its child process tree on Windows)
/// and wait for it to exit so locked `.jar` / `.exe` files can be removed cleanly.
pub fn kill_extension_process(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/PID", &pid, "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn strip_installed_suffix(stem: &str) -> (&str, bool) {
    if stem.len() > 13 {
        let split = stem.len() - 13;
        if stem.as_bytes()[split] == b'-'
            && stem.as_bytes()[split + 1..]
                .iter()
                .all(|b| b.is_ascii_digit())
        {
            return (&stem[..split], true);
        }
    }
    (stem, false)
}

fn logical_extension_key(path: &Path) -> Option<(String, String, bool)> {
    let stem = path.file_stem()?.to_str()?;
    let ext = path.extension()?.to_str()?;
    let (base, has_suffix) = strip_installed_suffix(stem);
    if base.is_empty() {
        return None;
    }
    Some((
        base.to_ascii_lowercase(),
        ext.to_ascii_lowercase(),
        has_suffix,
    ))
}

fn files_have_identical_bytes(a: &Path, b: &Path) -> bool {
    let Ok(ma) = std::fs::metadata(a) else {
        return false;
    };
    let Ok(mb) = std::fs::metadata(b) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
    }
}

/// Remove exact duplicate `<name>-<12digits>.<ext>` copies from `extensions_dir`,
/// keeping the first copy of each identical file. Returns how many duplicates were deleted.
pub fn deduplicate_installed_files(extensions_dir: &Path) -> usize {
    let files = discover_installed_files(extensions_dir);
    let mut kept: Vec<(String, String, u64, std::path::PathBuf)> = Vec::new();
    let mut removed = 0usize;
    for path in files {
        let Some((base, ext, has_suffix)) = logical_extension_key(&path) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let size = meta.len();
        if has_suffix
            && kept.iter().any(|(kb, ke, ks, kp)| {
                kb == &base && ke == &ext && *ks == size && files_have_identical_bytes(kp, &path)
            })
        {
            if std::fs::remove_file(&path).is_ok() {
                removed += 1;
            }
            continue;
        }
        kept.push((base, ext, size, path));
    }
    removed
}

/// Copy a standalone extension file into `extensions_dir` with a unique 12-digit suffix
/// (matching beta-29 `NormalExtensionRunner.java`) so it auto-launches on future startups.
///
/// Reuses an existing installed copy when an identical file with the same base name is already
/// present, and cleans up older copies with the same base name when upgrading, preventing duplicates.
pub fn install_extension_file(
    extensions_dir: &Path,
    source_path: &Path,
) -> io::Result<std::path::PathBuf> {
    let source = normalize_launch_path(source_path.canonicalize()?);
    if !source.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "extension must be a regular file",
        ));
    }
    if !is_supported_extension_file(&source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "choose a .jar, .exe, .py, .py3, .js or .sh extension",
        ));
    }
    std::fs::create_dir_all(extensions_dir)?;
    let dest_dir = normalize_launch_path(extensions_dir.canonicalize()?);
    if source.parent() == Some(dest_dir.as_path()) {
        return Ok(source);
    }
    let raw_stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("extension");
    let (stem, _) = strip_installed_suffix(raw_stem);
    let stem = if stem.is_empty() { "extension" } else { stem };
    let ext = source
        .extension()
        .and_then(|s| s.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing file extension"))?;

    // Check existing installed files with the same logical name + extension to avoid duplicates.
    let target_key = (stem.to_ascii_lowercase(), ext.to_ascii_lowercase());
    let mut matching_existing = Vec::new();
    for existing in discover_installed_files(&dest_dir) {
        if let Some((eb, ee, _)) = logical_extension_key(&existing) {
            if eb == target_key.0 && ee == target_key.1 {
                matching_existing.push(existing);
            }
        }
    }
    if let Some(identical_idx) = matching_existing
        .iter()
        .position(|p| files_have_identical_bytes(p, &source))
    {
        let kept = matching_existing.remove(identical_idx);
        for extra in matching_existing {
            let _ = std::fs::remove_file(extra);
        }
        return Ok(kept);
    }
    for old in matching_existing {
        let _ = std::fs::remove_file(old);
    }

    let mut dest = None;
    for _ in 0..8 {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| io::Error::other(e.to_string()))?;
        let num = u64::from_le_bytes(bytes) % 1_000_000_000_000;
        let candidate = dest_dir.join(format!("{stem}-{num:012}.{ext}"));
        if !candidate.exists() {
            dest = Some(candidate);
            break;
        }
    }
    let dest = dest.ok_or_else(|| io::Error::other("could not allocate unique extension name"))?;
    std::fs::copy(&source, &dest)?;
    Ok(normalize_launch_path(dest))
}

/// Returns `true` when `filename` corresponds to an installed standalone file or Store directory.
pub fn is_installed_file(extensions_dir: &Path, filename: &str) -> bool {
    if !safe_extension_filename(filename) {
        return false;
    }
    let target = extensions_dir.join(filename);
    if target.is_file() && is_supported_extension_file(&target) {
        return true;
    }
    target.is_dir() && filename.starts_with("extension-")
}

/// Remove an installed standalone extension file or Store directory from `extensions_dir`.
/// Returns `Ok(true)` if removed, `Ok(false)` if it was not an installed entry.
pub fn uninstall_installed(extensions_dir: &Path, filename: &str) -> io::Result<bool> {
    if !safe_extension_filename(filename) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid extension filename",
        ));
    }
    let root = match extensions_dir.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let target = root.join(filename);
    if !target.exists() {
        return Ok(false);
    }
    let canonical = target.canonicalize()?;
    if canonical.parent() != Some(root.as_path()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "extension path escapes extensions directory",
        ));
    }
    if canonical.is_file() && is_supported_extension_file(&canonical) {
        std::fs::remove_file(&canonical)?;
        return Ok(true);
    }
    if canonical.is_dir() && filename.starts_with("extension-") {
        let records = crate::extension_store::installed(&root)?;
        if let Some(record) = records
            .into_iter()
            .find(|r| r.directory.canonicalize().ok().as_deref() == Some(canonical.as_path()))
        {
            crate::extension_store::uninstall(&root, &record)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Strip Windows `\\?\` verbatim prefixes added by `Path::canonicalize()`, which break
/// Java's `URLClassLoader` (`ClassNotFoundException` on `java -jar \\?\C:\...`).
fn normalize_launch_path(path: std::path::PathBuf) -> std::path::PathBuf {
    if let Some(text) = path.to_str() {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return std::path::PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return std::path::PathBuf::from(rest);
        }
    }
    path
}

#[cfg(test)]
mod launch_path_tests {
    use super::{
        deduplicate_installed_files, discover_installed_files, install_extension_file,
        is_installed_file, is_supported_extension_file, normalize_launch_path, uninstall_installed,
    };
    use std::path::{Path, PathBuf};

    #[test]
    fn strips_windows_verbatim_prefix_for_external_runtimes() {
        assert_eq!(
            normalize_launch_path(PathBuf::from(r"\\?\C:\Users\Test\GPresets.jar")),
            PathBuf::from(r"C:\Users\Test\GPresets.jar")
        );
        assert_eq!(
            normalize_launch_path(PathBuf::from(r"\\?\UNC\server\share\GPresets.jar")),
            PathBuf::from(r"\\server\share\GPresets.jar")
        );
        assert_eq!(
            normalize_launch_path(PathBuf::from("/tmp/GPresets.jar")),
            PathBuf::from("/tmp/GPresets.jar")
        );
    }

    #[test]
    fn supports_all_six_beta29_extension_file_types() {
        for name in [
            "GPresets.jar",
            "QXScripter.exe",
            "script.py",
            "script.py3",
            "bot.js",
            "runner.sh",
            "UPPER.JAR",
            "TOOL.EXE",
        ] {
            assert!(is_supported_extension_file(Path::new(name)), "{name}");
        }
        for bad in ["readme.txt", "archive.zip", "noext", ""] {
            assert!(!is_supported_extension_file(Path::new(bad)), "{bad}");
        }
    }

    #[test]
    fn installs_discovers_and_uninstalls_standalone_extensions_safely() {
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).unwrap();
        let tag = random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let base = std::env::temp_dir().join(format!("gearth-ext-install-{tag}"));
        let src_dir = base.join("src");
        let ext_dir = base.join("extensions");
        std::fs::create_dir_all(&src_dir).unwrap();
        let src_file = src_dir.join("QXScripter.exe");
        std::fs::write(&src_file, b"MZ-test").unwrap();

        let installed = install_extension_file(&ext_dir, &src_file).unwrap();
        assert!(installed.is_file());
        let fname = installed.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(fname.starts_with("QXScripter-"));
        assert!(fname.ends_with(".exe"));
        assert!(is_installed_file(&ext_dir, &fname));

        // Installing a file already inside extensions_dir should not duplicate it.
        let same = install_extension_file(&ext_dir, &installed).unwrap();
        assert_eq!(same, installed);

        let found = discover_installed_files(&ext_dir);
        assert_eq!(found, vec![installed.clone()]);

        // Installing the same source file again must reuse the existing installed copy (no duplicates!).
        let reused = install_extension_file(&ext_dir, &src_file).unwrap();
        assert_eq!(reused, installed);
        assert_eq!(discover_installed_files(&ext_dir).len(), 1);

        // Pre-existing duplicate copies on disk are cleaned up automatically by deduplicate_installed_files.
        let dup1 = ext_dir.join("QXScripter-111111111111.exe");
        let dup2 = ext_dir.join("QXScripter-222222222222.exe");
        std::fs::write(&dup1, b"MZ-test").unwrap();
        std::fs::write(&dup2, b"MZ-test").unwrap();
        assert_eq!(deduplicate_installed_files(&ext_dir), 2);
        assert_eq!(discover_installed_files(&ext_dir).len(), 1);

        // Installing a newer version replaces the previous installed copy instead of duplicating.
        std::fs::write(&src_file, b"MZ-test-v2").unwrap();
        let upgraded = install_extension_file(&ext_dir, &src_file).unwrap();
        assert_eq!(discover_installed_files(&ext_dir), vec![upgraded.clone()]);
        let fname = upgraded.file_name().unwrap().to_str().unwrap().to_owned();

        // Path traversal must be rejected.
        assert!(uninstall_installed(&ext_dir, "../src/QXScripter.exe").is_err());
        assert!(!is_installed_file(&ext_dir, "../src/QXScripter.exe"));

        assert!(uninstall_installed(&ext_dir, &fname).unwrap());
        assert!(!upgraded.exists());
        assert!(discover_installed_files(&ext_dir).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
