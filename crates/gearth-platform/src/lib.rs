//! Read-only native process access, isolated from the safe protocol core.
use std::{io, sync::atomic::AtomicBool};
mod file_dialog;
mod hotkeys;
mod ip_mapping;
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
mod macos_flash_prep;
mod macos_hosts;
mod port_checker;
mod process_tree;
mod tray;
#[cfg(any(target_os = "macos", target_os = "linux", test))]
mod unix_web_settings;
pub use file_dialog::{choose_file, open_folder, FileKind};
pub use hotkeys::GlobalHotkeys;
pub use ip_mapping::{system_ip_mapper, IpMapper};
pub use macos_flash_prep::{
    check_macos_flash_client, prepare_macos_flash_client, MacosFlashPrepStatus,
};
pub use macos_hosts::{
    ensure_macos_loopback_aliases, relaunch_macos_as_admin, write_macos_hosts_privileged,
};
pub use port_checker::process_using_port;
pub use process_tree::ProcessTree;
pub use tray::{SystemTray, TrayEvent};
#[derive(Clone, Debug)]
pub struct ClientProcess {
    pub pid: u32,
    pub executable: String,
}
pub const MAX_TABLES: usize = 8192;
#[derive(Default)]
pub struct ScanResult {
    pub states: Vec<[u8; 256]>,
    pub bytes_read: usize,
    pub complete: bool,
    /// Address to resume an incomplete scan; None when the scan reached its end.
    pub next_address: Option<usize>,
}
/// Returns `true` when the current process has administrator/root privileges
/// (beta-29 `AdminValidator.isAdmin()` parity).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        use std::mem::size_of;
        use windows_sys::Win32::{
            Foundation::{CloseHandle, HANDLE},
            Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
            System::Threading::{GetCurrentProcess, OpenProcessToken},
        };
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 || token.is_null() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                (&mut elevation as *mut TOKEN_ELEVATION).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        unsafe {
            CloseHandle(token);
        }
        ok != 0 && elevation.TokenIsElevated != 0
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        true
    }
}

pub fn tcp_owner(
    local: std::net::SocketAddr,
    remote: std::net::SocketAddr,
) -> io::Result<Option<u32>> {
    #[cfg(windows)]
    {
        windows::tcp_owner(local, remote)
    }
    #[cfg(target_os = "linux")]
    {
        linux::tcp_owner(local, remote)
    }
    #[cfg(target_os = "macos")]
    {
        macos::tcp_owner(local, remote)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (local, remote);
        Ok(None)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
pub(crate) enum Rc4TableKind {
    FlashU32,
    Byte256,
}

pub fn find_tables(bytes: &[u8], address: usize) -> Vec<[u8; 256]> {
    find_tables_with_offsets(bytes, address)
        .into_iter()
        .map(|(_, state)| state)
        .collect()
}

/// Scan raw memory for contiguous 256-byte RC4 S-box permutations (`[u8; 256]`),
/// as stored by native Rust clients such as Rustbbo (`proto::crypto::Rc4`).
pub fn find_byte_tables(bytes: &[u8]) -> Vec<[u8; 256]> {
    find_byte_tables_with_offsets(bytes)
        .into_iter()
        .map(|(_, state)| state)
        .collect()
}

#[cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
pub(crate) fn find_tables_for_kind(
    bytes: &[u8],
    address: usize,
    kind: Rc4TableKind,
) -> (Vec<(usize, [u8; 256])>, usize) {
    match kind {
        Rc4TableKind::FlashU32 => (find_tables_with_offsets(bytes, address), 4),
        Rc4TableKind::Byte256 => (find_byte_tables_with_offsets(bytes), 1),
    }
}

pub(crate) fn find_byte_tables_with_offsets(bytes: &[u8]) -> Vec<(usize, [u8; 256])> {
    if bytes.len() < 256 {
        return Vec::new();
    }
    let mut result = Vec::new();
    let mut seen_states: Option<std::collections::HashSet<[u8; 256]>> = None;
    // 1-based last-seen position of each byte value in `bytes`.
    let mut last_seen = [0usize; 256];
    let mut window_start = 0usize;
    for (pos, &byte) in bytes.iter().enumerate() {
        let prev = last_seen[byte as usize];
        if prev > window_start {
            window_start = prev;
        }
        last_seen[byte as usize] = pos + 1;
        if pos + 1 - window_start == 256 {
            let start = window_start;
            let mut state = [0u8; 256];
            state.copy_from_slice(&bytes[start..start + 256]);
            // Skip trivial identity/reverse lookup tables [0..255] or [255..0].
            let is_identity = state.iter().enumerate().all(|(i, &b)| b == i as u8);
            let is_reverse = state.iter().enumerate().all(|(i, &b)| b == (255 - i) as u8);
            if !is_identity
                && !is_reverse
                && seen_states
                    .get_or_insert_with(std::collections::HashSet::new)
                    .insert(state)
            {
                result.push((start, state));
                if result.len() == MAX_TABLES {
                    break;
                }
            }
            window_start += 1;
        }
    }
    result
}

#[cfg_attr(not(windows), allow(dead_code))]
fn find_tables_with_offsets(bytes: &[u8], address: usize) -> Vec<(usize, [u8; 256])> {
    let mut result = Vec::new();
    let mut seen_states = std::collections::HashSet::new();
    let first = (4 - address % 4) % 4;
    for offset in (first..bytes.len().saturating_sub(1023)).step_by(4) {
        // Reject most windows before inspecting all 256 words.
        if bytes[offset + 1..offset + 4] != [0, 0, 0] || bytes[offset + 5..offset + 8] != [0, 0, 0]
        {
            continue;
        }
        let mut state = [0; 256];
        let mut seen = [false; 256];
        let mut valid = true;
        for (i, word) in bytes[offset..offset + 1024]
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
        {
            let value = u32::from_le_bytes(*word);
            if value > 255 || seen[value as usize] {
                valid = false;
                break;
            }
            seen[value as usize] = true;
            state[i] = value as u8;
        }
        if valid && seen_states.insert(state) {
            result.push((offset, state));
            if result.len() == MAX_TABLES {
                break;
            }
        }
    }
    result
}
#[cfg(windows)]
mod web_settings;
#[cfg(windows)]
mod windows;
pub struct SystemProxyGuard {
    #[cfg(windows)]
    inner: web_settings::ProxyGuard,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    inner: unix_web_settings::ProxyGuard,
    pac: bool,
    target: String,
}
pub fn has_stale_system_proxy() -> bool {
    #[cfg(windows)]
    {
        web_settings::ProxyGuard::has_stale_journal()
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_web_settings::ProxyGuard::has_stale_journal()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        false
    }
}
pub fn recover_system_proxy() -> io::Result<()> {
    #[cfg(windows)]
    {
        web_settings::ProxyGuard::recover()
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_web_settings::ProxyGuard::recover()
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic system proxy restoration is unavailable on this platform",
        ))
    }
}
impl SystemProxyGuard {
    pub fn activate(address: std::net::SocketAddr) -> io::Result<Self> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: web_settings::ProxyGuard::activate(address)?,
                pac: false,
                target: address.to_string(),
            })
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            Ok(Self {
                inner: unix_web_settings::ProxyGuard::activate(address)?,
                pac: false,
                target: address.to_string(),
            })
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = address;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "automatic system proxy configuration is unavailable on this platform",
            ))
        }
    }
    pub fn activate_pac(
        address: std::net::SocketAddr,
        pac_url: &str,
        label: impl Into<String>,
    ) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let _ = address;
            Ok(Self {
                inner: web_settings::ProxyGuard::activate_pac(pac_url)?,
                pac: true,
                target: label.into(),
            })
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let _ = (pac_url, label);
            Ok(Self {
                inner: unix_web_settings::ProxyGuard::activate(address)?,
                pac: false,
                target: address.to_string(),
            })
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            let _ = (address, pac_url, label);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "automatic system proxy configuration is unavailable on this platform",
            ))
        }
    }
    pub fn is_pac(&self) -> bool {
        self.pac
    }
    pub fn target(&self) -> &str {
        &self.target
    }
    pub fn restore(&mut self) -> io::Result<()> {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        {
            self.inner.restore()
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            Ok(())
        }
    }
}
pub fn certificate_trusted(der: &[u8]) -> io::Result<bool> {
    #[cfg(windows)]
    {
        web_settings::certificate_trusted(der)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_web_settings::certificate_trusted(der)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = der;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "import the public proxy CA through the operating-system certificate manager",
        ))
    }
}
pub fn install_root_certificate(path: &std::path::Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        web_settings::install_certificate(path)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_web_settings::install_certificate(path)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = path;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic CA installation is unavailable on this platform",
        ))
    }
}
pub fn remove_root_certificate(der: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    {
        web_settings::remove_certificate(der)
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        unix_web_settings::remove_certificate(der)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = der;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic CA removal is unavailable on this platform",
        ))
    }
}
pub fn habbo_processes() -> io::Result<Vec<ClientProcess>> {
    #[cfg(windows)]
    {
        windows::processes()
    }
    #[cfg(target_os = "linux")]
    {
        linux::processes_from(std::path::Path::new("/proc"))
    }
    #[cfg(target_os = "macos")]
    {
        macos::processes()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic client process discovery is unavailable on this platform",
        ))
    }
}
pub fn rustbbo_processes() -> io::Result<Vec<ClientProcess>> {
    #[cfg(windows)]
    {
        windows::rustbbo_processes()
    }
    #[cfg(target_os = "linux")]
    {
        linux::rustbbo_processes_from(std::path::Path::new("/proc"))
    }
    #[cfg(target_os = "macos")]
    {
        macos::rustbbo_processes()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic Rustbbo process discovery is unavailable on this platform",
        ))
    }
}
pub fn scan_habbo(pid: u32, cancel: &AtomicBool) -> io::Result<ScanResult> {
    scan_habbo_from(pid, 0, cancel)
}
/// Resume a bounded read-only scan at an address previously returned by the scanner.
pub fn scan_habbo_from(pid: u32, address: usize, cancel: &AtomicBool) -> io::Result<ScanResult> {
    scan_habbo_from_with_limit(pid, address, cancel, MAX_TABLES)
}
/// Resume a scan, limiting unique RC4 tables returned on this page.
pub fn scan_habbo_from_with_limit(
    pid: u32,
    address: usize,
    cancel: &AtomicBool,
    max_tables: usize,
) -> io::Result<ScanResult> {
    if !(1..=MAX_TABLES).contains(&max_tables) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Flash scan table limit",
        ));
    }
    #[cfg(windows)]
    {
        let known = habbo_processes()?;
        if !known.iter().any(|p| p.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Habbo or Flash player process",
            ));
        }
        windows::scan_limited(pid, cancel, Some((address, usize::MAX)), max_tables)
    }
    #[cfg(target_os = "linux")]
    {
        let root = std::path::Path::new("/proc");
        let known = linux::processes_from(root)?;
        if !known.iter().any(|process| process.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Habbo or Flash player process",
            ));
        }
        linux::scan_from(root, pid, address, cancel, max_tables)
    }
    #[cfg(target_os = "macos")]
    {
        let known = habbo_processes()?;
        if !known.iter().any(|process| process.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Habbo or Flash player process",
            ));
        }
        macos::scan_from(pid, address, cancel, max_tables)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, address, cancel, max_tables);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic Flash memory scanning is unavailable on this platform",
        ))
    }
}
pub fn scan_rustbbo(pid: u32, cancel: &AtomicBool) -> io::Result<ScanResult> {
    scan_rustbbo_from(pid, 0, cancel)
}
/// Resume a bounded read-only Rustbbo `[u8; 256]` RC4 scan at a prior address.
pub fn scan_rustbbo_from(pid: u32, address: usize, cancel: &AtomicBool) -> io::Result<ScanResult> {
    scan_rustbbo_from_with_limit(pid, address, cancel, MAX_TABLES)
}
/// Resume a Rustbbo `[u8; 256]` RC4 scan, limiting unique tables returned on this page.
pub fn scan_rustbbo_from_with_limit(
    pid: u32,
    address: usize,
    cancel: &AtomicBool,
    max_tables: usize,
) -> io::Result<ScanResult> {
    if !(1..=MAX_TABLES).contains(&max_tables) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Rustbbo scan table limit",
        ));
    }
    #[cfg(windows)]
    {
        let known = rustbbo_processes()?;
        if !known.iter().any(|p| p.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Rustbbo process",
            ));
        }
        windows::scan_rustbbo_limited(pid, cancel, Some((address, usize::MAX)), max_tables)
    }
    #[cfg(target_os = "linux")]
    {
        let root = std::path::Path::new("/proc");
        let known = linux::rustbbo_processes_from(root)?;
        if !known.iter().any(|process| process.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Rustbbo process",
            ));
        }
        linux::scan_rustbbo_from(root, pid, address, cancel, max_tables)
    }
    #[cfg(target_os = "macos")]
    {
        let known = rustbbo_processes()?;
        if !known.iter().any(|process| process.pid == pid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "select a running Rustbbo process",
            ));
        }
        macos::scan_rustbbo_from(pid, address, cancel, max_tables)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = (pid, address, cancel, max_tables);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "automatic Rustbbo memory scanning is unavailable on this platform",
        ))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_scan_table_limits_before_process_lookup() {
        let cancel = AtomicBool::new(false);
        for limit in [0, MAX_TABLES + 1] {
            assert_eq!(
                scan_habbo_from_with_limit(0, 0, &cancel, limit)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }
    #[test]
    fn retains_linear_permutations_once_in_discovery_order() {
        let identity: Vec<u8> = (0u32..256).flat_map(u32::to_le_bytes).collect();
        let reverse: Vec<u8> = (0u32..256).rev().flat_map(u32::to_le_bytes).collect();
        let mut memory = identity.clone();
        memory.extend_from_slice(&[255; 16]);
        memory.extend_from_slice(&reverse);
        memory.extend_from_slice(&[255; 16]);
        memory.extend_from_slice(&identity);
        let tables = find_tables(&memory, 0);
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0], std::array::from_fn(|i| i as u8));
        assert_eq!(tables[1], std::array::from_fn(|i| 255 - i as u8));
    }

    #[test]
    fn finds_aligned_word_permutations_and_rejects_duplicates() {
        let mut words: Vec<u32> = (0..256).collect();
        for i in 0..256 {
            let j = (i * 73 + words[i] as usize + 19) % 256;
            words.swap(i, j);
        }
        let mut bytes = vec![9; 12];
        for w in &words {
            bytes.extend(w.to_le_bytes());
        }
        let tables = find_tables(&bytes, 0);
        assert_eq!(tables.len(), 1);
        assert_eq!(tables[0][0], words[0] as u8);
        bytes[16..20].copy_from_slice(&words[0].to_le_bytes());
        assert!(find_tables(&bytes, 0).is_empty());
    }

    #[test]
    fn finds_contiguous_byte_permutations_for_rustbbo_rc4() {
        let mut sbox: [u8; 256] = std::array::from_fn(|i| i as u8);
        let key = b"rustbbo-shared-dh-key";
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(sbox[i]).wrapping_add(key[i % key.len()]);
            sbox.swap(i, j as usize);
        }
        let identity: [u8; 256] = std::array::from_fn(|i| i as u8);
        let reverse: [u8; 256] = std::array::from_fn(|i| 255 - i as u8);
        let mut memory = vec![0xAA; 13]; // deliberately unaligned offset
        memory.extend_from_slice(&identity);
        memory.extend_from_slice(&[0x55; 7]);
        memory.extend_from_slice(&reverse);
        memory.extend_from_slice(&[0x77; 5]);
        memory.extend_from_slice(&sbox);
        memory.extend_from_slice(&[0x00, 0x00]); // Rustbbo Rc4 { s, i, j }
        memory.extend_from_slice(&[0xFF; 11]);
        memory.extend_from_slice(&sbox); // duplicate must be deduplicated
        let tables = find_byte_tables(&memory);
        assert_eq!(tables, vec![sbox]);
    }

    #[test]
    fn rejects_invalid_rustbbo_scan_limits_before_process_lookup() {
        let cancel = AtomicBool::new(false);
        for limit in [0, MAX_TABLES + 1] {
            assert_eq!(
                scan_rustbbo_from_with_limit(0, 0, &cancel, limit)
                    .err()
                    .unwrap()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
    }
}
