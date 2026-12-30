use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pkcs8::{DecodePrivateKey, EncodePrivateKey, LineEnding};
use rcgen::{CertificateParams, KeyPair};
use rsa::rand_core::OsRng;
use rsa::traits::PublicKeyParts;
use rsa::{RsaPrivateKey, RsaPublicKey};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use sha2::{Digest, Sha256};

#[derive(Debug)]
struct NoCertVerify {
    captured_server_cert: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ServerCertVerifier for NoCertVerify {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut guard) = self.captured_server_cert.lock() {
            *guard = Some(end_entity.as_ref().to_vec());
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
        ]
    }
}

#[derive(Clone)]
pub struct ClientIdentity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

pub fn get_or_create_identity(dir: &Path) -> Result<ClientIdentity, String> {
    let cert_path = dir.join("androidtv_cert.pem");
    let key_path = dir.join("androidtv_key.pem");

    if cert_path.exists() && key_path.exists() {
        let cert_pem = fs::read(&cert_path).map_err(|e| e.to_string())?;
        let key_pem = fs::read(&key_path).map_err(|e| e.to_string())?;
        let mut cert_reader = std::io::BufReader::new(cert_pem.as_slice());
        let mut key_reader = std::io::BufReader::new(key_pem.as_slice());
        let certs: Vec<_> = rustls_pemfile_certs(&mut cert_reader)?;
        let key = rustls_pemfile_key(&mut key_reader)?;
        if let Some(c) = certs.into_iter().next() {
            return Ok(ClientIdentity {
                cert_der: c,
                key_der: key,
            });
        }
    }

    let mut rng = OsRng;
    let rsa_priv = RsaPrivateKey::new(&mut rng, 2048).map_err(|e| e.to_string())?;
    let pkcs8_der = rsa_priv.to_pkcs8_der().map_err(|e| e.to_string())?;
    let pkcs8_pem = rsa_priv.to_pkcs8_pem(LineEnding::LF).map_err(|e| e.to_string())?;

    let kp = KeyPair::from_der_and_sign_algo(
        &PrivateKeyDer::Pkcs8(pkcs8_der.as_bytes().to_vec().into()),
        &rcgen::PKCS_RSA_SHA256,
    )
    .map_err(|e| e.to_string())?;

    let params = CertificateParams::new(vec!["AndroidTVRemoteRust".to_string()])
        .map_err(|e| e.to_string())?;
    let cert = params.self_signed(&kp).map_err(|e| e.to_string())?;

    fs::write(&cert_path, cert.pem()).map_err(|e| e.to_string())?;
    fs::write(&key_path, pkcs8_pem.as_bytes()).map_err(|e| e.to_string())?;

    Ok(ClientIdentity {
        cert_der: cert.der().to_vec(),
        key_der: pkcs8_der.as_bytes().to_vec(),
    })
}

fn rustls_pemfile_certs(reader: &mut dyn std::io::BufRead) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut inside = false;
    let mut line = String::new();
    while reader.read_line(&mut line).map_err(|e| e.to_string())? > 0 {
        let trimmed = line.trim();
        if trimmed == "-----BEGIN CERTIFICATE-----" {
            inside = true;
            current.clear();
        } else if trimmed == "-----END CERTIFICATE-----" {
            inside = false;
            out.push(base64_decode(&current)?);
        } else if inside {
            current.push_str(trimmed);
        }
        line.clear();
    }
    Ok(out)
}

fn rustls_pemfile_key(reader: &mut dyn std::io::BufRead) -> Result<Vec<u8>, String> {
    let mut text = String::new();
    reader.read_to_string(&mut text).map_err(|e| e.to_string())?;
    let priv_key = RsaPrivateKey::from_pkcs8_pem(&text).map_err(|e| e.to_string())?;
    let der = priv_key.to_pkcs8_der().map_err(|e| e.to_string())?;
    Ok(der.as_bytes().to_vec())
}

fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::new();
    let mut buf: u32 = 0;
    let mut bits: u8 = 0;
    for b in s.bytes() {
        if b == b'=' || b.is_ascii_whitespace() {
            continue;
        }
        let val = TABLE
            .iter()
            .position(|&x| x == b)
            .ok_or_else(|| "Invalid base64".to_string())? as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[allow(deprecated)]
fn build_tls_config(
    id: &ClientIdentity,
    captured: Arc<Mutex<Option<Vec<u8>>>>,
) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certs = vec![CertificateDer::from(id.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(id.key_der.clone().into());
    let cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(NoCertVerify {
            captured_server_cert: captured,
        }))
        .with_client_auth_cert(certs, key)
        .map_err(|e| e.to_string())?;
    Ok(Arc::new(cfg))
}

fn connect_tls(
    ip: &str,
    port: u16,
    id: &ClientIdentity,
    timeout_ms: u64,
) -> Result<(StreamOwned<ClientConnection, TcpStream>, Option<Vec<u8>>), String> {
    let addr: SocketAddr = format!("{}:{}", ip, port)
        .parse()
        .map_err(|e: std::net::AddrParseError| e.to_string())?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms))
        .map_err(|e| format!("Falha TCP ({}:{}): {}", ip, port, e))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_millis(3500)));
    let _ = tcp.set_write_timeout(Some(Duration::from_millis(2500)));

    let captured = Arc::new(Mutex::new(None));
    let cfg = build_tls_config(id, captured.clone())?;
    let server_name = ServerName::try_from(ip.to_string()).map_err(|e| e.to_string())?;
    let conn = ClientConnection::new(cfg, server_name).map_err(|e| e.to_string())?;
    let mut stream = StreamOwned::new(conn, tcp);
    stream.flush().map_err(|e| format!("Falha TLS: {}", e))?;

    let srv_cert = captured.lock().ok().and_then(|g| g.clone());
    Ok((stream, srv_cert))
}

// --- Protobuf Helpers ---
fn write_varint(mut val: u32) -> Vec<u8> {
    let mut out = Vec::new();
    while val >= 0x80 {
        out.push(((val & 0x7F) | 0x80) as u8);
        val >>= 7;
    }
    out.push(val as u8);
    out
}

fn read_varint(stream: &mut dyn Read) -> Result<usize, String> {
    let mut result: usize = 0;
    let mut shift: u32 = 0;
    let mut byte = [0u8; 1];
    loop {
        stream.read_exact(&mut byte).map_err(|e| e.to_string())?;
        let b = byte[0];
        result |= ((b & 0x7F) as usize) << shift;
        if (b & 0x80) == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return Err("Varint inválido".to_string());
        }
    }
    Ok(result)
}

fn pb_varint(field: u32, val: u32) -> Vec<u8> {
    let mut out = write_varint((field << 3) | 0);
    out.extend(write_varint(val));
    out
}

fn pb_bytes(field: u32, data: &[u8]) -> Vec<u8> {
    let mut out = write_varint((field << 3) | 2);
    out.extend(write_varint(data.len() as u32));
    out.extend_from_slice(data);
    out
}

fn pb_string(field: u32, text: &str) -> Vec<u8> {
    pb_bytes(field, text.as_bytes())
}

fn send_framed(stream: &mut dyn Write, payload: &[u8]) -> Result<(), String> {
    let len = write_varint(payload.len() as u32);
    stream.write_all(&len).map_err(|e| e.to_string())?;
    stream.write_all(payload).map_err(|e| e.to_string())?;
    stream.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn read_framed(stream: &mut dyn Read) -> Result<Vec<u8>, String> {
    let len = read_varint(stream)?;
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).map_err(|e| e.to_string())?;
    Ok(buf)
}

fn trim_leading_zero(b: &[u8]) -> &[u8] {
    let mut i = 0;
    while i + 1 < b.len() && b[i] == 0 {
        i += 1;
    }
    &b[i..]
}

pub struct PairingSession {
    stream: StreamOwned<ClientConnection, TcpStream>,
    server_cert_der: Vec<u8>,
    client_id: ClientIdentity,
}

pub fn start_pairing(ip: &str, id: &ClientIdentity) -> Result<PairingSession, String> {
    let (mut stream, srv_cert) = connect_tls(ip, 6467, id, 2500)?;
    let server_cert_der = srv_cert.ok_or_else(|| "Certificado da TV não recebido".to_string())?;

    let mut req_inner = pb_string(1, "Rust Smart Remote");
    req_inner.extend(pb_string(2, "PC-Windows"));
    let mut msg1 = pb_varint(1, 2);
    msg1.extend(pb_varint(2, 200));
    msg1.extend(pb_bytes(10, &req_inner));
    send_framed(&mut stream, &msg1)?;
    let _ = read_framed(&mut stream)?;

    let mut enc = pb_varint(1, 3);
    enc.extend(pb_varint(2, 6));
    let mut opt_inner = pb_bytes(1, &enc);
    opt_inner.extend(pb_varint(3, 1));
    let mut msg2 = pb_varint(1, 2);
    msg2.extend(pb_varint(2, 200));
    msg2.extend(pb_bytes(20, &opt_inner));
    send_framed(&mut stream, &msg2)?;
    let _ = read_framed(&mut stream)?;

    let mut cfg_inner = pb_bytes(1, &enc);
    cfg_inner.extend(pb_varint(2, 1));
    let mut msg3 = pb_varint(1, 2);
    msg3.extend(pb_varint(2, 200));
    msg3.extend(pb_bytes(30, &cfg_inner));
    send_framed(&mut stream, &msg3)?;
    let _ = read_framed(&mut stream)?;

    Ok(PairingSession {
        stream,
        server_cert_der,
        client_id: id.clone(),
    })
}

pub fn finish_pairing(mut session: PairingSession, pin: &str) -> Result<(), String> {
    let pin = pin.trim().to_uppercase();
    if pin.len() < 6 {
        return Err("Código PIN inválido (precisa ter 6 caracteres)".to_string());
    }
    let nonce = hex::decode(&pin[2..6]).map_err(|_| "PIN hexadecimal inválido".to_string())?;

    let cli_priv = RsaPrivateKey::from_pkcs8_der(&session.client_id.key_der).map_err(|e| e.to_string())?;
    let cli_pub = RsaPublicKey::from(&cli_priv);
    let cli_mod = cli_pub.n().to_bytes_be();
    let cli_exp = cli_pub.e().to_bytes_be();

    let (_, x509) = x509_parser::parse_x509_certificate(&session.server_cert_der)
        .map_err(|e| format!("Erro ao ler certificado da TV: {}", e))?;
    let srv_spki = x509.public_key();
    let srv_pub = match srv_spki.parsed().map_err(|e| e.to_string())? {
        x509_parser::public_key::PublicKey::RSA(rsa_pk) => rsa_pk,
        _ => return Err("Chave pública da TV não é RSA".to_string()),
    };

    let mut hasher = Sha256::new();
    hasher.update(trim_leading_zero(&cli_mod));
    hasher.update(trim_leading_zero(&cli_exp));
    hasher.update(trim_leading_zero(srv_pub.modulus));
    hasher.update(trim_leading_zero(srv_pub.exponent));
    hasher.update(&nonce);
    let secret = hasher.finalize();

    let mut msg4 = pb_varint(1, 2);
    msg4.extend(pb_varint(2, 200));
    msg4.extend(pb_bytes(40, &pb_bytes(1, &secret)));
    send_framed(&mut session.stream, &msg4)?;
    let _ = read_framed(&mut session.stream)?;
    Ok(())
}

pub struct TvSession {
    stream: StreamOwned<ClientConnection, TcpStream>,
    pub ime_active: bool,
    ime_counter: u32,
    field_counter: u32,
    ime_text: String,
}

fn pb_read_varint(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let mut res: u32 = 0;
    let mut shift = 0;
    while *pos < buf.len() && shift <= 28 {
        let b = buf[*pos];
        *pos += 1;
        res |= ((b & 0x7F) as u32) << shift;
        if (b & 0x80) == 0 {
            return Some(res);
        }
        shift += 7;
    }
    None
}

enum PbVal<'a> {
    Varint(u32),
    Bytes(&'a [u8]),
}

fn pb_iter(buf: &[u8]) -> Vec<(u32, PbVal<'_>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = match pb_read_varint(buf, &mut pos) {
            Some(t) => t,
            None => break,
        };
        let field = tag >> 3;
        let wire = tag & 7;
        match wire {
            0 => {
                if let Some(v) = pb_read_varint(buf, &mut pos) {
                    out.push((field, PbVal::Varint(v)));
                } else {
                    break;
                }
            }
            2 => {
                if let Some(len) = pb_read_varint(buf, &mut pos) {
                    let l = len as usize;
                    if pos + l <= buf.len() {
                        out.push((field, PbVal::Bytes(&buf[pos..pos + l])));
                        pos += l;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            1 => {
                if pos + 8 <= buf.len() {
                    pos += 8;
                } else {
                    break;
                }
            }
            5 => {
                if pos + 4 <= buf.len() {
                    pos += 4;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    out
}

fn parse_ime_object(buf: &[u8]) -> Option<String> {
    for (f, v) in pb_iter(buf) {
        if let (3, PbVal::Bytes(b)) = (f, v) {
            return Some(String::from_utf8_lossy(b).to_string());
        }
    }
    None
}

fn try_read_framed(stream: &mut StreamOwned<ClientConnection, TcpStream>) -> Option<Result<Vec<u8>, String>> {
    let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(15)));
    let mut len: usize = 0;
    let mut shift: u32 = 0;
    let mut byte = [0u8; 1];
    loop {
        match stream.read_exact(&mut byte) {
            Ok(()) => {
                let b = byte[0];
                len |= ((b & 0x7F) as usize) << shift;
                if (b & 0x80) == 0 {
                    break;
                }
                shift += 7;
                if shift > 28 {
                    let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(3500)));
                    return Some(Err("Varint invalido".to_string()));
                }
            }
            Err(e)
                if shift == 0
                    && (e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut) =>
            {
                let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(3500)));
                return None;
            }
            Err(e) => {
                let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(3500)));
                return Some(Err(e.to_string()));
            }
        }
        let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(500)));
    }
    let _ = stream.sock.set_read_timeout(Some(Duration::from_millis(3500)));
    let mut buf = vec![0u8; len];
    if let Err(e) = stream.read_exact(&mut buf) {
        return Some(Err(e.to_string()));
    }
    Some(Ok(buf))
}

impl TvSession {
    pub fn poll_incoming(&mut self) -> Result<(), String> {
        for _ in 0..16 {
            let msg = match try_read_framed(&mut self.stream) {
                Some(Ok(m)) => m,
                Some(Err(e)) => return Err(e),
                None => break,
            };
            for (field, val) in pb_iter(&msg) {
                match (field, val) {
                    (8, PbVal::Bytes(ping_b)) => {
                        let mut val1 = 0;
                        for (pf, pv) in pb_iter(ping_b) {
                            if let (1, PbVal::Varint(v)) = (pf, pv) {
                                val1 = v;
                            }
                        }
                        send_framed(&mut self.stream, &pb_bytes(9, &pb_varint(1, val1)))?;
                    }
                    (20, PbVal::Bytes(ime_ki)) => {
                        for (rf, rv) in pb_iter(ime_ki) {
                            if let (2, PbVal::Bytes(tfs)) = (rf, rv) {
                                for (tf, tv) in pb_iter(tfs) {
                                    match (tf, tv) {
                                        (1, PbVal::Varint(fc)) => self.field_counter = fc,
                                        (2, PbVal::Bytes(b)) => {
                                            self.ime_text = String::from_utf8_lossy(b).to_string();
                                        }
                                        _ => {}
                                    }
                                }
                                self.ime_active = true;
                            }
                        }
                    }
                    (21, PbVal::Bytes(ime_batch)) => {
                        for (bf, bv) in pb_iter(ime_batch) {
                            match (bf, bv) {
                                (1, PbVal::Varint(ic)) => self.ime_counter = ic,
                                (2, PbVal::Varint(fc)) => self.field_counter = fc,
                                (3, PbVal::Bytes(ei)) => {
                                    for (ef, ev) in pb_iter(ei) {
                                        if let (2, PbVal::Bytes(imo)) = (ef, ev) {
                                            if let Some(txt) = parse_ime_object(imo) {
                                                self.ime_text = txt;
                                            }
                                            self.ime_active = true;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    (22, PbVal::Bytes(ime_req)) => {
                        for (rf, rv) in pb_iter(ime_req) {
                            if let (2, PbVal::Bytes(tfs)) = (rf, rv) {
                                for (tf, tv) in pb_iter(tfs) {
                                    match (tf, tv) {
                                        (1, PbVal::Varint(fc)) => self.field_counter = fc,
                                        (2, PbVal::Bytes(b)) => {
                                            self.ime_text = String::from_utf8_lossy(b).to_string();
                                        }
                                        _ => {}
                                    }
                                }
                                self.ime_counter = 0;
                                self.ime_active = true;
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub fn send_ime_text(&mut self, new_text: String) -> Result<(), String> {
        let old_len = self.ime_text.chars().count() as u32;
        self.ime_text = new_text;
        self.ime_counter = self.ime_counter.wrapping_add(1);

        let mut ime_obj = pb_varint(1, 0);
        ime_obj.extend(pb_varint(2, old_len));
        ime_obj.extend(pb_string(3, &self.ime_text));

        let mut edit_info = pb_varint(1, 1);
        edit_info.extend(pb_bytes(2, &ime_obj));

        let mut batch = pb_varint(1, self.ime_counter);
        batch.extend(pb_varint(2, self.field_counter));
        batch.extend(pb_bytes(3, &edit_info));

        send_framed(&mut self.stream, &pb_bytes(21, &batch))
    }

    pub fn append_ime_text(&mut self, text: &str) -> Result<(), String> {
        let mut updated = self.ime_text.clone();
        updated.push_str(text);
        self.send_ime_text(updated)
    }

    pub fn backspace_ime(&mut self) -> Result<(), String> {
        let mut updated = self.ime_text.clone();
        updated.pop();
        self.send_ime_text(updated)
    }
}

pub fn connect_tv(ip: &str, id: &ClientIdentity) -> Result<TvSession, String> {
    let (mut stream, _) = connect_tls(ip, 6466, id, 2500)?;

    let _ = read_framed(&mut stream)?;
    let mut dev_info = pb_string(1, "Windows-PC");
    dev_info.extend(pb_string(2, "Rust"));
    dev_info.extend(pb_varint(3, 1));
    dev_info.extend(pb_string(4, "1"));
    dev_info.extend(pb_string(5, "rust.androidtv.remote"));
    dev_info.extend(pb_string(6, "1.0"));

    let mut cfg = pb_varint(1, 622);
    cfg.extend(pb_bytes(2, &dev_info));
    send_framed(&mut stream, &pb_bytes(1, &cfg))?;

    let _ = read_framed(&mut stream)?;
    send_framed(&mut stream, &pb_bytes(2, &pb_varint(1, 622)))?;

    let mut session = TvSession {
        stream,
        ime_active: false,
        ime_counter: 0,
        field_counter: 0,
        ime_text: String::new(),
    };
    let _ = session.poll_incoming();
    Ok(session)
}

pub fn fetch_device_info_name(ip: &str, id: &ClientIdentity) -> Option<String> {
    let (mut stream, _) = connect_tls(ip, 6466, id, 1000).ok()?;
    let frame = read_framed(&mut stream).ok()?;
    let mut model = String::new();
    let mut vendor = String::new();

    for (f, v) in pb_iter(&frame) {
        if let (1, PbVal::Bytes(cfg)) = (f, v) {
            for (cf, cv) in pb_iter(cfg) {
                if let (2, PbVal::Bytes(dev)) = (cf, cv) {
                    for (df, dv) in pb_iter(dev) {
                        match (df, dv) {
                            (1, PbVal::Bytes(b)) => {
                                model = String::from_utf8_lossy(b).trim().to_string();
                            }
                            (2, PbVal::Bytes(b)) => {
                                vendor = String::from_utf8_lossy(b).trim().to_string();
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    match (vendor.is_empty(), model.is_empty()) {
        (false, false) => {
            if model.to_lowercase().starts_with(&vendor.to_lowercase()) {
                Some(model)
            } else {
                Some(format!("{} {}", vendor, model))
            }
        }
        (false, true) => Some(vendor),
        (true, false) => Some(model),
        (true, true) => None,
    }
}

pub fn send_key(session: &mut TvSession, key_code: u32) -> Result<(), String> {
    let mut inner = pb_varint(1, key_code);
    inner.extend(pb_varint(2, 3));
    send_framed(&mut session.stream, &pb_bytes(10, &inner))
}

#[allow(dead_code)]
pub fn send_key_long(session: &mut TvSession, key_code: u32, hold_ms: u64) -> Result<(), String> {
    let mut down = pb_varint(1, key_code);
    down.extend(pb_varint(2, 1));
    send_framed(&mut session.stream, &pb_bytes(10, &down))?;
    std::thread::sleep(Duration::from_millis(hold_ms));
    let mut up = pb_varint(1, key_code);
    up.extend(pb_varint(2, 2));
    send_framed(&mut session.stream, &pb_bytes(10, &up))
}

#[allow(dead_code)]
pub fn send_app_link(session: &mut TvSession, url: &str) -> Result<(), String> {
    send_framed(&mut session.stream, &pb_bytes(90, &pb_string(1, url)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_persists_across_reloads() {
        let dir = std::env::temp_dir().join("androidtv_rust_cert_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let id1 = get_or_create_identity(&dir).unwrap();
        let id2 = get_or_create_identity(&dir).unwrap();
        assert_eq!(id1.cert_der, id2.cert_der);
        assert_eq!(id1.key_der, id2.key_der);
        let _ = fs::remove_dir_all(&dir);
    }
}
