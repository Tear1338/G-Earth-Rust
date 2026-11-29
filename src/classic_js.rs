//! Habbo Classic HTML5 (`classic-js` / `HabboAirLauncher.browser.js`) asset patching
//! and synchronized RC4 WebSocket interception.
use crate::{
    crypto::Rc4,
    nitro::Decoded,
    packet::{Direction, Packet},
};
use hudsucker::hyper::Uri;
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

/// Locate the unique `setEncryption(<p1>,<p2>){` method definition in `HabboAirLauncher.browser.js`.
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

/// Patch `HabboAirLauncher.browser.js` so that:
/// 1. Browser WebSocket does not require the local proxy to echo `Sec-WebSocket-Protocol`
///    (the proxy injects `Sec-WebSocket-Protocol: habbo-classic` upstream instead).
/// 2. `SocketConnection.setEncryption(outCipher, inCipher)` synchronously transmits the
///    initialized 256-byte RC4 S-boxes in-band over the active WebSocket using an
///    authenticated per-session control frame that the proxy strips before forwarding.
pub fn patch_launcher_js(source: &str, token_hex: &str) -> io::Result<String> {
    if token_hex.len() != 64 || !token_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Classic HTML5 session token",
        ));
    }
    let subproto_needle = format!("=\"{CLASSIC_JS_SUBPROTOCOL}\"");
    let subproto_count = source.matches(&subproto_needle).count();
    if subproto_count != 1 {
        return Err(io::Error::other(format!(
            "Classic HTML5 subprotocol marker count was {subproto_count}, expected 1"
        )));
    }
    let patched_subproto = source.replacen(&subproto_needle, "=null", 1);

    let (insert_at, out_param, in_param) = find_set_encryption_definition(&patched_subproto)?;
    let hook = format!(
        "try{{const __gS=x=>x&&typeof x===\"object\"?Object.values(x).find(v=>(Array.isArray(v)||v instanceof Uint8Array)&&v.length===256):null;const __gO=__gS({out_param}),__gI=__gS({in_param});let __gW=null;for(const __gV of Object.values(this)){{if(__gV&&typeof __gV===\"object\"){{const __gF=Object.values(__gV).find(x=>typeof WebSocket!==\"undefined\"&&x instanceof WebSocket);if(__gF){{__gW=__gF;break}}}}}}if(__gO&&__gW&&__gW.readyState===WebSocket.OPEN){{const __gT=\"{token_hex}\",__gH=__gI?1:0,__gB=new Uint8Array(49+256+(__gH?256:0)),__gM=\"GEARTH_CLJS_RC4\\0\";for(let __gK=0;__gK<16;__gK++)__gB[__gK]=__gM.charCodeAt(__gK);for(let __gK=0;__gK<32;__gK++)__gB[16+__gK]=parseInt(__gT.slice(__gK*2,__gK*2+2),16);__gB[48]=1|(__gH?2:0);for(let __gK=0;__gK<256;__gK++)__gB[49+__gK]=__gO[__gK]&255;if(__gH)for(let __gK=0;__gK<256;__gK++)__gB[305+__gK]=__gI[__gK]&255;__gW.send(__gB)}}}}catch(_e){{}}"
    );

    let mut out = String::with_capacity(patched_subproto.len() + hook.len());
    out.push_str(&patched_subproto[..insert_at]);
    out.push_str(&hook);
    out.push_str(&patched_subproto[insert_at..]);
    Ok(out)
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
        let sample = r#"class P1{static _x="habbo-classic";}class Conn{setEncryption(e,r){this.o=e,this.i=r}call(){r.setEncryption(c,d)}}"#;
        let token = token_to_hex(&[0xab; 32]);
        let patched = patch_launcher_js(sample, &token).unwrap();
        assert!(!patched.contains("\"habbo-classic\""));
        assert!(patched.contains("static _x=null;"));
        assert!(patched.contains("setEncryption(e,r){try{"));
        assert!(patched.contains(&token));
        assert!(patched.contains("r.setEncryption(c,d)"));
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
}
