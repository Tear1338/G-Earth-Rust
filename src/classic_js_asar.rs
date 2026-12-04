//! Pure-Rust ASAR reader/patcher and lifecycle guard for the standalone
//! Habbo Classic HTML5 Electron client (`classic-electron` launched via Habbo Launcher).
//!
//! Unlike the browser Classic HTML5 client (which fetches `HabboAirLauncher.browser.js`
//! over HTTPS from `images.habbo.com`), the Habbo Launcher's HTML5 client loads
//! `habbo-air/HabboAirLauncher.app.js` directly from a local Electron ASAR archive:
//! `<Habbo Launcher>/downloads/html/<version>/HabboClassicClient/app.asar`.
//!
//! When Classic HTML5 interception is active, `ClassicElectronSession`:
//! 1. Backs up each installed clean `app.asar` to `app.asar.gearth-backup`.
//! 2. Extracts the full `PacketInfoManager` directly from `habbo-air/HabboAirLauncher.app.js`.
//! 3. Patches `habbo-air/HabboAirLauncher.app.js` with the same subprotocol + RC4 S-box
//!    synchronization hook used for the browser client, updating ASAR offsets and SHA-256
//!    integrity hashes.
//! 4. Automatically restores every `app.asar` from `app.asar.gearth-backup` when the proxy
//!    stops or drops (and recovers any stale backup on next G-Earth startup).

use crate::packet_info::PacketInfoManager;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Relative path of the Electron Classic HTML5 bundle inside `HabboClassicClient/app.asar`.
pub const ELECTRON_APP_JS_PATH: &str = "habbo-air/HabboAirLauncher.app.js";

const ASAR_PICKLE_HEADER_SIZE: usize = 16;
const DEFAULT_INTEGRITY_BLOCK_SIZE: usize = 4 * 1024 * 1024;
const BACKUP_FILE_NAME: &str = "app.asar.gearth-backup";
const TMP_FILE_NAME: &str = "app.asar.gearth-tmp";
const PATCH_MARKER: &str = "GEARTH_CLJS_RC4";

/// Summary returned by [`ClassicElectronSession::sync`].
#[derive(Debug, Default)]
pub struct ElectronSyncReport {
    /// Newly patched `app.asar` paths during this sync pass.
    pub newly_patched: Vec<PathBuf>,
    /// Paths that could not be patched because Habbo Classic currently holds a file lock.
    pub locked: Vec<PathBuf>,
    /// Extracted packet info from the newest installed Classic Electron client, if any.
    pub packet_info: Option<PacketInfoManager>,
}

/// Parse an Electron ASAR binary header, returning `(header_json, data_offset)`.
pub fn parse_asar(data: &[u8]) -> io::Result<(Value, usize)> {
    if data.len() < ASAR_PICKLE_HEADER_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ASAR archive is truncated",
        ));
    }
    let pickle_len = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
    let header_size = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let json_len = u32::from_le_bytes(data[12..16].try_into().unwrap()) as usize;
    if pickle_len != 4 || header_size < 8 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ASAR pickle header",
        ));
    }
    let data_offset = 8usize
        .checked_add(header_size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ASAR header overflow"))?;
    let json_end = ASAR_PICKLE_HEADER_SIZE
        .checked_add(json_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ASAR JSON length overflow"))?;
    if json_end > data_offset || data_offset > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ASAR header extends past end of file",
        ));
    }
    let header: Value =
        serde_json::from_slice(&data[ASAR_PICKLE_HEADER_SIZE..json_end]).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid ASAR JSON: {e}"),
            )
        })?;
    Ok((header, data_offset))
}

/// Read a single file payload from an already-parsed ASAR archive.
pub fn read_asar_file<'a>(
    data: &'a [u8],
    header: &Value,
    data_offset: usize,
    rel_path: &str,
) -> io::Result<&'a [u8]> {
    let mut node = header;
    for part in rel_path.split('/').filter(|s| !s.is_empty()) {
        node = node.get("files").and_then(|f| f.get(part)).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("ASAR entry not found: {rel_path}"),
            )
        })?;
    }
    if node.get("unpacked").and_then(Value::as_bool) == Some(true) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ASAR entry is unpacked: {rel_path}"),
        ));
    }
    let offset = node
        .get("offset")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<usize>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing ASAR file offset"))?;
    let size = node
        .get("size")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing ASAR file size"))?;
    let start = data_offset
        .checked_add(offset)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ASAR offset overflow"))?;
    let end = start
        .checked_add(size)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ASAR end overflow"))?;
    if end > data.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ASAR file slice extends past EOF",
        ));
    }
    Ok(&data[start..end])
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

fn build_integrity_value(bytes: &[u8], block_size: usize) -> Value {
    let block_size = block_size.max(1);
    let mut blocks = Vec::new();
    if bytes.is_empty() {
        blocks.push(Value::String(sha256_hex(&[])));
    } else {
        for chunk in bytes.chunks(block_size) {
            blocks.push(Value::String(sha256_hex(chunk)));
        }
    }
    json!({
        "algorithm": "SHA256",
        "hash": sha256_hex(bytes),
        "blockSize": block_size,
        "blocks": blocks,
    })
}

/// Rebuild an Electron ASAR archive, replacing the exact payload of `target_rel_path`
/// and updating all file offsets plus the replaced file's `size` and SHA-256 `integrity`.
pub fn rebuild_asar_with_replacement(
    original: &[u8],
    target_rel_path: &str,
    replacement: &[u8],
) -> io::Result<Vec<u8>> {
    let (mut header, old_data_offset) = parse_asar(original)?;
    let target_norm = target_rel_path.trim_matches('/');
    let new_payload = Vec::with_capacity(
        original
            .len()
            .saturating_sub(old_data_offset)
            .saturating_add(4096),
    );
    struct RebuildCtx<'a> {
        target: &'a str,
        original: &'a [u8],
        old_data_offset: usize,
        replacement: &'a [u8],
        new_payload: Vec<u8>,
        replaced: bool,
    }

    fn visit(node: &mut Value, prefix: &str, ctx: &mut RebuildCtx<'_>) -> io::Result<()> {
        let Some(obj) = node.as_object_mut() else {
            return Ok(());
        };
        if let Some(files) = obj.get_mut("files").and_then(Value::as_object_mut) {
            for (name, child) in files.iter_mut() {
                let child_path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                visit(child, &child_path, ctx)?;
            }
            return Ok(());
        }
        // Leaf entry: skip symlinks / unpacked entries that have no offset in the archive.
        if obj.get("unpacked").and_then(Value::as_bool) == Some(true) || obj.contains_key("link") {
            return Ok(());
        }
        let Some(old_off) = obj
            .get("offset")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<usize>().ok())
        else {
            return Ok(());
        };
        let Some(old_size) = obj
            .get("size")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
        else {
            return Ok(());
        };
        let new_off = ctx.new_payload.len();
        if prefix == ctx.target {
            ctx.new_payload.extend_from_slice(ctx.replacement);
            obj.insert("offset".to_owned(), Value::String(new_off.to_string()));
            obj.insert("size".to_owned(), Value::from(ctx.replacement.len() as u64));
            if let Some(existing_integrity) = obj.get("integrity") {
                let block_size = existing_integrity
                    .get("blockSize")
                    .and_then(Value::as_u64)
                    .and_then(|v| usize::try_from(v).ok())
                    .unwrap_or(DEFAULT_INTEGRITY_BLOCK_SIZE);
                obj.insert(
                    "integrity".to_owned(),
                    build_integrity_value(ctx.replacement, block_size),
                );
            }
            ctx.replaced = true;
        } else {
            let start = ctx.old_data_offset.checked_add(old_off).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "ASAR file offset overflow")
            })?;
            let end = start.checked_add(old_size).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "ASAR file end overflow")
            })?;
            if end > ctx.original.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ASAR file entry out of bounds",
                ));
            }
            ctx.new_payload.extend_from_slice(&ctx.original[start..end]);
            obj.insert("offset".to_owned(), Value::String(new_off.to_string()));
        }
        Ok(())
    }

    let mut ctx = RebuildCtx {
        target: target_norm,
        original,
        old_data_offset,
        replacement,
        new_payload,
        replaced: false,
    };
    visit(&mut header, "", &mut ctx)?;
    let new_payload = ctx.new_payload;

    if !ctx.replaced {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("ASAR target entry not found: {target_rel_path}"),
        ));
    }

    let json_bytes = serde_json::to_vec(&header).map_err(io::Error::other)?;
    let pad = (4 - (json_bytes.len() % 4)) % 4;
    let padded_json_len = json_bytes.len() + pad;
    let string_pickle_payload = u32::try_from(4 + padded_json_len)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR header too large"))?;
    let header_size = u32::try_from(4 + string_pickle_payload as usize)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR header too large"))?;
    let json_len_u32 = u32::try_from(json_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "ASAR JSON too large"))?;

    let mut out = Vec::with_capacity(ASAR_PICKLE_HEADER_SIZE + padded_json_len + new_payload.len());
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&header_size.to_le_bytes());
    out.extend_from_slice(&string_pickle_payload.to_le_bytes());
    out.extend_from_slice(&json_len_u32.to_le_bytes());
    out.extend_from_slice(&json_bytes);
    out.resize(ASAR_PICKLE_HEADER_SIZE + padded_json_len, 0u8);
    out.extend_from_slice(&new_payload);
    Ok(out)
}

/// Return the default Habbo Launcher `downloads` directories for the current OS.
pub fn habbo_launcher_download_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            roots.push(
                PathBuf::from(appdata)
                    .join("Habbo Launcher")
                    .join("downloads"),
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("Habbo Launcher")
                    .join("downloads"),
            );
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
            roots.push(PathBuf::from(xdg).join("Habbo Launcher").join("downloads"));
        } else if let Some(home) = std::env::var_os("HOME") {
            roots.push(
                PathBuf::from(home)
                    .join(".config")
                    .join("Habbo Launcher")
                    .join("downloads"),
            );
        }
    }
    roots
}

/// Discover installed `HabboClassicClient/app.asar` archives under the given download roots,
/// ordered newest-modified first.
pub fn discover_classic_electron_asars_in(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for root in roots {
        for sub in ["html", "air"] {
            let dir = root.join(sub);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let candidate = entry.path().join("HabboClassicClient").join("app.asar");
                if candidate.is_file() {
                    let mtime = fs::metadata(&candidate)
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    found.push((mtime, candidate));
                }
            }
        }
    }
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Discover all installed Classic HTML5 Electron `app.asar` archives on this machine.
pub fn discover_classic_electron_asars() -> Vec<PathBuf> {
    discover_classic_electron_asars_in(&habbo_launcher_download_roots())
}

fn backup_path_for(asar_path: &Path) -> PathBuf {
    asar_path.with_file_name(BACKUP_FILE_NAME)
}

fn tmp_path_for(asar_path: &Path) -> PathBuf {
    asar_path.with_file_name(TMP_FILE_NAME)
}

fn restore_single_asar(asar_path: &Path) -> bool {
    let backup = backup_path_for(asar_path);
    let tmp = tmp_path_for(asar_path);
    let _ = fs::remove_file(&tmp);
    if !backup.is_file() {
        return true;
    }
    if fs::copy(&backup, asar_path).is_ok() {
        let _ = fs::remove_file(&backup);
        true
    } else {
        false
    }
}

/// Restore any stale `app.asar.gearth-backup` files left behind after an unexpected exit.
/// Call this on application startup when the Classic HTML5 proxy is not active.
pub fn restore_stale_electron_backups() -> usize {
    restore_stale_electron_backups_in(&habbo_launcher_download_roots())
}

pub fn restore_stale_electron_backups_in(roots: &[PathBuf]) -> usize {
    let mut restored = 0usize;
    for asar_path in discover_classic_electron_asars_in(roots) {
        let backup = backup_path_for(&asar_path);
        if backup.is_file() && restore_single_asar(&asar_path) {
            restored += 1;
        }
    }
    restored
}

/// Manages temporary patching and automatic restoration of installed Habbo Classic HTML5
/// Electron (`classic-electron`) `app.asar` archives for the lifetime of a proxy session.
pub struct ClassicElectronSession {
    token_hex: String,
    roots: Vec<PathBuf>,
    patched: HashSet<PathBuf>,
    extracted_packet_info: bool,
}

impl ClassicElectronSession {
    pub fn new(token_hex: String) -> Self {
        Self::with_roots(token_hex, habbo_launcher_download_roots())
    }

    pub fn with_roots(token_hex: String, roots: Vec<PathBuf>) -> Self {
        Self {
            token_hex,
            roots,
            patched: HashSet::new(),
            extracted_packet_info: false,
        }
    }

    /// Scan for installed Classic Electron `app.asar` files, patch any unpatched ones,
    /// and extract `PacketInfoManager` from the newest installed version.
    pub fn sync(&mut self) -> ElectronSyncReport {
        let mut report = ElectronSyncReport::default();
        let asars = discover_classic_electron_asars_in(&self.roots);

        for asar_path in asars {
            let backup = backup_path_for(&asar_path);
            let already_tracked = self.patched.contains(&asar_path);
            if already_tracked && backup.is_file() {
                // Verify the file was not replaced externally; if it already contains our
                // current session token, nothing to do.
                if let Ok(bytes) = fs::read(&asar_path) {
                    if let Ok((hdr, off)) = parse_asar(&bytes) {
                        if let Ok(js_bytes) =
                            read_asar_file(&bytes, &hdr, off, ELECTRON_APP_JS_PATH)
                        {
                            if let Ok(js_str) = std::str::from_utf8(js_bytes) {
                                if js_str.contains(&self.token_hex) {
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            // Ensure a clean backup exists before modifying `app.asar`.
            if !backup.is_file() {
                let Ok(current) = fs::read(&asar_path) else {
                    continue;
                };
                let Ok((hdr, off)) = parse_asar(&current) else {
                    continue;
                };
                let Ok(js_bytes) = read_asar_file(&current, &hdr, off, ELECTRON_APP_JS_PATH) else {
                    continue;
                };
                let Ok(js_str) = std::str::from_utf8(js_bytes) else {
                    continue;
                };
                if js_str.contains(PATCH_MARKER) {
                    // Already patched with no clean backup — do not overwrite backup.
                    continue;
                }
                if fs::copy(&asar_path, &backup).is_err() {
                    report.locked.push(asar_path);
                    continue;
                }
            }

            let Ok(clean_bytes) = fs::read(&backup) else {
                continue;
            };
            let Ok((hdr, off)) = parse_asar(&clean_bytes) else {
                continue;
            };
            let Ok(js_bytes) = read_asar_file(&clean_bytes, &hdr, off, ELECTRON_APP_JS_PATH) else {
                continue;
            };
            let Ok(source) = std::str::from_utf8(js_bytes) else {
                continue;
            };

            if !self.extracted_packet_info && report.packet_info.is_none() {
                if let Some(info) = crate::classic_js::extract_packet_info(source) {
                    report.packet_info = Some(info);
                    self.extracted_packet_info = true;
                }
            }

            let Ok(patched_js) = crate::classic_js::patch_launcher_js(source, &self.token_hex)
            else {
                if !self.patched.contains(&asar_path) {
                    let _ = fs::remove_file(&backup);
                }
                continue;
            };
            let Ok(rebuilt) = rebuild_asar_with_replacement(
                &clean_bytes,
                ELECTRON_APP_JS_PATH,
                patched_js.as_bytes(),
            ) else {
                continue;
            };

            let tmp = tmp_path_for(&asar_path);
            if fs::write(&tmp, &rebuilt).is_err() {
                let _ = fs::remove_file(&tmp);
                report.locked.push(asar_path);
                continue;
            }
            if fs::copy(&tmp, &asar_path).is_ok() {
                let _ = fs::remove_file(&tmp);
                self.patched.insert(asar_path.clone());
                report.newly_patched.push(asar_path);
            } else {
                let _ = fs::remove_file(&tmp);
                // If Habbo Classic is currently open and locking `app.asar`, clean up our
                // untouched backup only if we hadn't previously patched it.
                if !self.patched.contains(&asar_path) {
                    let _ = fs::remove_file(&backup);
                }
                report.locked.push(asar_path);
            }
        }

        report
    }

    /// Restore all patched `app.asar` archives from their clean backups.
    pub fn restore_all(&mut self) {
        let paths: Vec<PathBuf> = self.patched.drain().collect();
        for path in paths {
            restore_single_asar(&path);
        }
        // Also clean up any other backups under our roots.
        for path in discover_classic_electron_asars_in(&self.roots) {
            let backup = backup_path_for(&path);
            if backup.is_file() {
                restore_single_asar(&path);
            }
        }
    }
}

impl Drop for ClassicElectronSession {
    fn drop(&mut self) {
        self.restore_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_asar(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut root = json!({"files": {}});
        let mut payload = Vec::new();
        for &(rel, content) in files {
            let off = payload.len();
            payload.extend_from_slice(content);
            let parts: Vec<&str> = rel.split('/').collect();
            let mut cur = &mut root;
            for &dir in &parts[..parts.len() - 1] {
                cur = cur
                    .get_mut("files")
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .entry(dir.to_owned())
                    .or_insert_with(|| json!({"files": {}}));
            }
            let leaf = parts[parts.len() - 1];
            cur.get_mut("files")
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert(
                    leaf.to_owned(),
                    json!({
                        "size": content.len(),
                        "offset": off.to_string(),
                        "integrity": build_integrity_value(content, DEFAULT_INTEGRITY_BLOCK_SIZE),
                    }),
                );
        }
        let json_bytes = serde_json::to_vec(&root).unwrap();
        let pad = (4 - (json_bytes.len() % 4)) % 4;
        let padded = json_bytes.len() + pad;
        let str_payload = (4 + padded) as u32;
        let hdr_size = 4 + str_payload;
        let mut out = Vec::new();
        out.extend_from_slice(&4u32.to_le_bytes());
        out.extend_from_slice(&hdr_size.to_le_bytes());
        out.extend_from_slice(&str_payload.to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.resize(ASAR_PICKLE_HEADER_SIZE + padded, 0);
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn roundtrips_and_patches_synthetic_asar_with_integrity_and_restore() {
        let app_js = br#"class P1{static _x="habbo-classic";}class Conn{setEncryption(e,r){this.o=e,this.i=r}call(){r.setEncryption(c,d)}}"#;
        let index_html = b"<!doctype html><script src=\"./HabboAirLauncher.app.js\"></script>";
        let asar_bytes = build_synthetic_asar(&[
            ("habbo-air/index.html", index_html),
            (ELECTRON_APP_JS_PATH, app_js),
        ]);

        let token = crate::classic_js::token_to_hex(&[0x5a; 32]);
        let patched_js =
            crate::classic_js::patch_launcher_js(std::str::from_utf8(app_js).unwrap(), &token)
                .unwrap();
        let rebuilt =
            rebuild_asar_with_replacement(&asar_bytes, ELECTRON_APP_JS_PATH, patched_js.as_bytes())
                .unwrap();

        let (hdr, off) = parse_asar(&rebuilt).unwrap();
        assert_eq!(
            read_asar_file(&rebuilt, &hdr, off, "habbo-air/index.html").unwrap(),
            index_html
        );
        let read_back = read_asar_file(&rebuilt, &hdr, off, ELECTRON_APP_JS_PATH).unwrap();
        assert_eq!(read_back, patched_js.as_bytes());
        let expected_hash = sha256_hex(patched_js.as_bytes());
        assert_eq!(
            hdr["files"]["habbo-air"]["files"]["HabboAirLauncher.app.js"]["integrity"]["hash"]
                .as_str(),
            Some(expected_hash.as_str())
        );

        // Full filesystem backup + patch + restore lifecycle in a temp directory.
        let tmp_root =
            std::env::temp_dir().join(format!("gearth-asar-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_root);
        let client_dir = tmp_root
            .join("html")
            .join("121_classic-js-test")
            .join("HabboClassicClient");
        fs::create_dir_all(&client_dir).unwrap();
        let asar_path = client_dir.join("app.asar");
        fs::write(&asar_path, &asar_bytes).unwrap();

        {
            let mut session =
                ClassicElectronSession::with_roots(token.clone(), vec![tmp_root.clone()]);
            let report = session.sync();
            assert_eq!(report.newly_patched, vec![asar_path.clone()]);
            assert!(report.locked.is_empty());
            assert!(backup_path_for(&asar_path).is_file());

            // Second sync is a no-op.
            let report2 = session.sync();
            assert!(report2.newly_patched.is_empty());

            // Patched on disk contains our token.
            let on_disk = fs::read(&asar_path).unwrap();
            let (dh, doff) = parse_asar(&on_disk).unwrap();
            let djs = std::str::from_utf8(
                read_asar_file(&on_disk, &dh, doff, ELECTRON_APP_JS_PATH).unwrap(),
            )
            .unwrap();
            assert!(djs.contains(&token));
        }

        // Drop restored the exact original bytes and deleted the backup!
        assert_eq!(fs::read(&asar_path).unwrap(), asar_bytes);
        assert!(!backup_path_for(&asar_path).exists());
        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn real_electron_121_asar_patches_and_extracts_packets_when_provided() {
        let Ok(asar_path) = std::env::var("GEARTH_TEST_CLASSIC_ASAR") else {
            return;
        };
        let bytes = fs::read(&asar_path).expect("read real classic-electron app.asar");
        let (hdr, off) = parse_asar(&bytes).expect("parse real ASAR");
        let js_bytes =
            read_asar_file(&bytes, &hdr, off, ELECTRON_APP_JS_PATH).expect("read app.js");
        let js_str = std::str::from_utf8(js_bytes).expect("valid utf8");

        let info = crate::classic_js::extract_packet_info(js_str).expect("extract packet info");
        let named = info.entries().iter().filter(|e| e.name.is_some()).count();
        eprintln!(
            "Real Electron ASAR {}: {named} named / {} total packets",
            info.version,
            info.entries().len()
        );
        assert!(named >= 1177);
        assert!(info.entries().len() >= 1258);
        for name in [
            "WiredFurniTrigger",
            "WiredFurniSelector",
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
            "GiftReceiverNotFound",
            "LimitedEditionSoldOut",
        ] {
            assert!(
                info.by_name(crate::packet::Direction::ToClient, name)
                    .is_some(),
                "missing 121 incoming packet {name}"
            );
        }
        for name in [
            "GetYoutubeDisplayStatus",
            "SetYoutubeDisplayPlaylist",
            "ControlYoutubeDisplayPlayback",
            "BuildersClubQueryFurniCount",
            "GetDiscordPreferences",
            "RecycleItems",
            "RenderRoom",
            "RenderRoomThumbnail",
            "FriendFurniConfirmLock",
            "CancelAllMarketplaceOffers",
            "GetIsBadgeRequestFulfilled",
            "ForwardToRandomCompetitionRoom",
            "Game2PlayAgain",
            "Game2ThrowSnowballAtHuman",
            "PurchaseMintToken",
            "NftStorePurchase",
            "RedeemNftLootBox",
        ] {
            assert!(
                info.by_name(crate::packet::Direction::ToServer, name)
                    .is_some(),
                "missing 121 outgoing packet {name}"
            );
        }

        let token = crate::classic_js::token_to_hex(&[0x33; 32]);
        let patched = crate::classic_js::patch_launcher_js(js_str, &token).expect("patch app.js");
        assert!(patched.contains("windows-1252"));
        let rebuilt =
            rebuild_asar_with_replacement(&bytes, ELECTRON_APP_JS_PATH, patched.as_bytes())
                .expect("rebuild real ASAR");
        let (hdr2, off2) = parse_asar(&rebuilt).expect("re-parse rebuilt ASAR");
        let js2 = read_asar_file(&rebuilt, &hdr2, off2, ELECTRON_APP_JS_PATH).expect("re-read");
        assert_eq!(js2, patched.as_bytes());
        assert_eq!(
            hdr2["files"]["habbo-air"]["files"]["HabboAirLauncher.app.js"]["integrity"]["hash"]
                .as_str(),
            Some(sha256_hex(patched.as_bytes()).as_str())
        );
    }
}
