#![windows_subsystem = "windows"]

mod tv_protocol;

use std::collections::HashMap;
use std::fs;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui;
use muda::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon as TrayIconImg, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tv_protocol::{
    connect_tv, fetch_device_info_name, finish_pairing, get_or_create_identity, send_key,
    start_pairing, ClientIdentity, PairingSession, TvSession,
};

#[derive(Clone, PartialEq)]
struct AppShortcut {
    name: String,
    url: String,
}

const KNOWN_TV_APPS: &[(&str, &str, &str)] = &[
    ("com.google.android.youtube.tv", "YouTube", "https://www.youtube.com"),
    ("com.netflix.ninja", "Netflix", "https://www.netflix.com"),
    ("com.amazon.amazonvideo.livingroom", "Prime Video", "https://www.primevideo.com"),
    ("com.disney.disneyplus", "Disney+", "https://www.disneyplus.com"),
    ("com.spotify.tv.android", "Spotify", "https://open.spotify.com"),
    ("com.wbd.stream", "Max", "https://play.max.com"),
    ("com.hbo.hbonow", "HBO Max", "https://play.max.com"),
    ("com.globo.globotv", "Globoplay", "https://globoplay.globo.com"),
    ("tv.twitch.android.app", "Twitch", "https://www.twitch.tv"),
    ("com.plexapp.android", "Plex", "package:com.plexapp.android"),
    ("org.xbmc.kodi", "Kodi", "package:org.xbmc.kodi"),
    ("com.crunchyroll.crunchyroid", "Crunchyroll", "https://www.crunchyroll.com"),
    ("com.cbs.ott", "Paramount+", "https://www.paramountplus.com"),
    ("com.apple.atve.androidtv.appletv", "Apple TV", "https://tv.apple.com"),
    ("tv.pluto.android", "Pluto TV", "https://pluto.tv"),
    ("com.google.android.youtube.tvmusic", "YT Music", "https://music.youtube.com"),
    ("com.android.vending", "Play Store", "package:com.android.vending"),
];

#[derive(Clone)]
struct ScanItem {
    ip: String,
    label: String,
    is_tv: bool,
}

enum TvAction {
    Key(u32),
    TypeText(String),
    Backspace,
}

enum UiEvent {
    Status(String, bool),
    ScanDone(Vec<ScanItem>),
    AppsSynced(Vec<AppShortcut>, String),
    PairReady,
    PairError(String),
}

struct RemoteApp {
    base_dir: PathBuf,
    identity: ClientIdentity,
    session: Arc<Mutex<Option<TvSession>>>,
    pairing_session: Arc<Mutex<Option<PairingSession>>>,
    events: Arc<Mutex<Vec<UiEvent>>>,
    action_tx: mpsc::Sender<TvAction>,
    ip_shared: Arc<Mutex<String>>,

    ip_input: String,
    tv_text_input: String,
    scanned_items: Vec<ScanItem>,
    scanning: bool,
    connected: bool,
    status_text: String,

    shortcuts: Vec<AppShortcut>,
    synced_apps: Vec<AppShortcut>,
    syncing_apps: bool,
    sync_status: String,
    custom_app_name: String,
    custom_app_url: String,

    show_pin_modal: bool,
    show_power_modal: bool,
    show_shortcuts_modal: bool,
    pin_input: String,
    paired: bool,
    keyboard_nav: bool,
    minimize_to_tray: bool,
    force_exit: bool,

    _tray: Option<TrayIcon>,
}

fn save_settings(
    dir: &PathBuf,
    ip: &str,
    paired: bool,
    keyboard_nav: bool,
    minimize_to_tray: bool,
    shortcuts: &[AppShortcut],
) {
    let mut content = format!(
        "ip={}\npaired={}\nkeyboard_nav={}\nminimize_to_tray={}\n",
        ip,
        if paired { 1 } else { 0 },
        if keyboard_nav { 1 } else { 0 },
        if minimize_to_tray { 1 } else { 0 }
    );
    for sc in shortcuts {
        let n = sc.name.replace(['\n', '\r', '|'], " ");
        let u = sc.url.replace(['\n', '\r', '|'], " ");
        content.push_str(&format!("shortcut={}|{}\n", n, u));
    }
    let _ = fs::write(dir.join("tv_settings.ini"), content);
}

fn load_settings(dir: &PathBuf) -> (String, bool, bool, bool, Vec<AppShortcut>) {
    let mut ip = "192.168.2.119".to_string();
    let mut paired = false;
    let mut keyboard_nav = true;
    let mut minimize_to_tray = true;
    let mut shortcuts = Vec::new();

    if let Ok(text) = fs::read_to_string(dir.join("tv_settings.ini")) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("ip=") {
                if !v.trim().is_empty() {
                    ip = v.trim().to_string();
                }
            } else if let Some(v) = line.strip_prefix("paired=") {
                paired = v.trim() == "1";
            } else if let Some(v) = line.strip_prefix("keyboard_nav=") {
                keyboard_nav = v.trim() != "0";
            } else if let Some(v) = line.strip_prefix("minimize_to_tray=") {
                minimize_to_tray = v.trim() != "0";
            } else if let Some(v) = line.strip_prefix("shortcut=") {
                if let Some((n, u)) = v.split_once('|') {
                    let name = n.trim();
                    let url = u.trim();
                    if !name.is_empty() && !url.is_empty() {
                        shortcuts.push(AppShortcut {
                            name: name.to_string(),
                            url: url.to_string(),
                        });
                    }
                }
            }
        }
    } else if let Ok(old_ip) = fs::read_to_string(dir.join("tv_config.txt")) {
        if !old_ip.trim().is_empty() {
            ip = old_ip.trim().to_string();
            paired = true;
        }
    }
    (ip, paired, keyboard_nav, minimize_to_tray, shortcuts)
}

fn dist_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let vx = bx - ax;
    let vy = by - ay;
    let len2 = vx * vx + vy * vy;
    if len2 <= 1e-6 {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * vx + (py - ay) * vy) / len2).clamp(0.0, 1.0);
    let proj_x = ax + t * vx;
    let proj_y = ay + t * vy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

fn create_android_icon_rgba(size: u32) -> Vec<u8> {
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let scale = size as f32 / 32.0;

    for y in 0..size {
        for x in 0..size {
            let px = (x as f32 + 0.5) / scale;
            let py = (y as f32 + 0.5) / scale;
            let idx = ((y * size + x) * 4) as usize;

            let dx = px - 16.0;
            let dy = py - 23.0;
            let in_head = py <= 23.5 && (dx * dx + dy * dy) <= 11.5 * 11.5;

            let eye_l = (px - 11.5).powi(2) + (py - 18.0).powi(2) <= 1.7 * 1.7;
            let eye_r = (px - 20.5).powi(2) + (py - 18.0).powi(2) <= 1.7 * 1.7;

            let ant_l = dist_to_segment(px, py, 11.5, 13.5, 7.5, 6.5) <= 1.25;
            let ant_r = dist_to_segment(px, py, 20.5, 13.5, 24.5, 6.5) <= 1.25;

            if eye_l || eye_r {
                rgba[idx..idx + 4].copy_from_slice(&[16, 16, 16, 255]);
            } else if in_head || ant_l || ant_r {
                rgba[idx..idx + 4].copy_from_slice(&[61, 220, 132, 255]);
            }
        }
    }
    rgba
}

fn extract_ip(raw: &str) -> String {
    for part in raw.split_whitespace() {
        let segs: Vec<&str> = part.split('.').collect();
        if segs.len() == 4 && segs.iter().all(|s| s.parse::<u8>().is_ok()) {
            return part.to_string();
        }
    }
    raw.trim().to_string()
}

fn detect_subnet_prefix() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip_str = addr.ip().to_string();
                let parts: Vec<&str> = ip_str.split('.').collect();
                if parts.len() == 4 {
                    return format!("{}.{}.{}", parts[0], parts[1], parts[2]);
                }
            }
        }
    }
    "192.168.2".to_string()
}

fn test_port(ip: &str, port: u16, timeout_ms: u64) -> bool {
    if let Ok(addr) = format!("{}:{}", ip, port).parse::<SocketAddr>() {
        TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).is_ok()
    } else {
        false
    }
}

fn extract_json_str(body: &str, key: &str) -> Option<String> {
    let pat = format!("\"{}\"", key);
    let idx = body.find(&pat)?;
    let rest = body[idx + pat.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    let val = rest[..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn extract_xml_tag(body: &str, tag: &str) -> Option<String> {
    let open = format!("<{}>", tag);
    let close = format!("</{}>", tag);
    let start = body.find(&open)? + open.len();
    let end = body[start..].find(&close)? + start;
    let val = body[start..end].trim();
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn fetch_tv_name(ip: &str) -> String {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(800))
        .build();

    let eureka_url = format!("http://{}:8008/setup/eureka_info", ip);
    if let Ok(resp) = agent.get(&eureka_url).call() {
        if let Ok(body) = resp.into_string() {
            if let Some(name) = extract_json_str(&body, "name") {
                return name;
            }
        }
    }

    let dial_url = format!("http://{}:8008/ssdp/device-desc.xml", ip);
    if let Ok(resp) = agent.get(&dial_url).call() {
        if let Ok(body) = resp.into_string() {
            if let Some(name) = extract_xml_tag(&body, "friendlyName") {
                return name;
            }
        }
    }

    String::new()
}

fn read_dns_name(pkt: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut jumped = false;
    let mut end_pos = pos;
    let mut hops = 0;

    while pos < pkt.len() && hops < 32 {
        let len = pkt[pos];
        if len == 0 {
            if !jumped {
                end_pos = pos + 1;
            }
            return Some((labels.join("."), end_pos));
        }
        if (len & 0xC0) == 0xC0 {
            if pos + 1 >= pkt.len() {
                return None;
            }
            if !jumped {
                end_pos = pos + 2;
                jumped = true;
            }
            let offset = (((len & 0x3F) as usize) << 8) | (pkt[pos + 1] as usize);
            pos = offset;
            hops += 1;
        } else {
            let l = len as usize;
            pos += 1;
            if pos + l > pkt.len() {
                return None;
            }
            labels.push(String::from_utf8_lossy(&pkt[pos..pos + l]).to_string());
            pos += l;
        }
    }
    None
}

fn build_mdns_ptr_query(service: &str) -> Vec<u8> {
    let mut pkt = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    for part in service.split('.') {
        if !part.is_empty() {
            pkt.push(part.len() as u8);
            pkt.extend_from_slice(part.as_bytes());
        }
    }
    pkt.push(0);
    pkt.extend_from_slice(&[0, 12, 0x80, 1]); // PTR, IN + QU (unicast response)
    pkt
}

fn mdns_discover_names() -> HashMap<String, String> {
    let mut names_by_ip: HashMap<String, String> = HashMap::new();
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return names_by_ip,
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    for svc in [
        "_googlecast._tcp.local",
        "_androidtvremote2._tcp.local",
        "_dial-multiscreen._tcp.local",
    ] {
        let q = build_mdns_ptr_query(svc);
        let _ = sock.send_to(&q, "224.0.0.251:5353");
    }

    let mut target_to_ip: HashMap<String, String> = HashMap::new();
    let mut instance_to_target: HashMap<String, String> = HashMap::new();
    let mut instance_to_fn: HashMap<String, String> = HashMap::new();

    let start = std::time::Instant::now();
    let mut buf = [0u8; 4096];
    while start.elapsed() < Duration::from_millis(800) {
        let (n, src) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let pkt = &buf[..n];
        if pkt.len() < 12 {
            continue;
        }
        let qd = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
        let an = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
        let ns = u16::from_be_bytes([pkt[8], pkt[9]]) as usize;
        let ar = u16::from_be_bytes([pkt[10], pkt[11]]) as usize;

        let mut pos = 12;
        for _ in 0..qd {
            if let Some((_, next)) = read_dns_name(pkt, pos) {
                pos = next + 4;
            } else {
                break;
            }
        }
        for _ in 0..(an + ns + ar) {
            let (rr_name, next) = match read_dns_name(pkt, pos) {
                Some(v) => v,
                None => break,
            };
            if next + 10 > pkt.len() {
                break;
            }
            let rtype = u16::from_be_bytes([pkt[next], pkt[next + 1]]);
            let rdlen = u16::from_be_bytes([pkt[next + 8], pkt[next + 9]]) as usize;
            let rdata_start = next + 10;
            if rdata_start + rdlen > pkt.len() {
                break;
            }
            let rdata = &pkt[rdata_start..rdata_start + rdlen];

            match rtype {
                1 if rdlen == 4 => {
                    let ip = format!("{}.{}.{}.{}", rdata[0], rdata[1], rdata[2], rdata[3]);
                    target_to_ip.insert(rr_name.to_lowercase(), ip);
                }
                12 => {
                    if let Some((inst, _)) = read_dns_name(pkt, rdata_start) {
                        if let Some(short) = inst.split('.').next() {
                            if !short.is_empty() {
                                names_by_ip
                                    .entry(src.ip().to_string())
                                    .or_insert_with(|| short.to_string());
                            }
                        }
                    }
                }
                33 if rdlen >= 6 => {
                    if let Some((target, _)) = read_dns_name(pkt, rdata_start + 6) {
                        instance_to_target.insert(rr_name.to_lowercase(), target.to_lowercase());
                    }
                }
                16 => {
                    let mut p = 0;
                    while p < rdata.len() {
                        let l = rdata[p] as usize;
                        p += 1;
                        if p + l > rdata.len() {
                            break;
                        }
                        let kv = String::from_utf8_lossy(&rdata[p..p + l]);
                        if let Some(fn_val) = kv.strip_prefix("fn=") {
                            if !fn_val.trim().is_empty() {
                                instance_to_fn
                                    .insert(rr_name.to_lowercase(), fn_val.trim().to_string());
                            }
                        }
                        p += l;
                    }
                }
                _ => {}
            }
            pos = rdata_start + rdlen;
        }
    }

    for (inst, target) in instance_to_target {
        if let Some(ip) = target_to_ip.get(&target) {
            if let Some(friendly) = instance_to_fn.get(&inst) {
                names_by_ip.insert(ip.clone(), friendly.clone());
            } else if let Some(short) = inst.split('.').next() {
                names_by_ip
                    .entry(ip.clone())
                    .or_insert_with(|| short.to_string());
            }
        }
    }

    names_by_ip
}

fn ssdp_discover_names() -> HashMap<String, String> {
    let mut names: HashMap<String, String> = HashMap::new();
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return names,
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    for st in [
        "urn:dial-multiscreen-org:service:dial:1",
        "ssdp:all",
    ] {
        let req = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {}\r\n\r\n",
            st
        );
        let _ = sock.send_to(req.as_bytes(), "239.255.255.250:1900");
    }

    let mut locations: HashMap<String, String> = HashMap::new();
    let start = std::time::Instant::now();
    let mut buf = [0u8; 2048];
    while start.elapsed() < Duration::from_millis(700) {
        let (n, src) = match sock.recv_from(&mut buf) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let ip = src.ip().to_string();
        if locations.contains_key(&ip) {
            continue;
        }
        let text = String::from_utf8_lossy(&buf[..n]);
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.len() > 9 && trimmed[..9].eq_ignore_ascii_case("location:") {
                let url = trimmed[9..].trim().to_string();
                if url.starts_with("http://") {
                    locations.insert(ip.clone(), url);
                    break;
                }
            }
        }
    }

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(600))
        .build();
    for (ip, url) in locations {
        if let Ok(resp) = agent.get(&url).call() {
            if let Ok(body) = resp.into_string() {
                if let Some(friendly) = extract_xml_tag(&body, "friendlyName") {
                    names.insert(ip, friendly);
                }
            }
        }
    }
    names
}

fn normalize_pt_char(ch: char) -> char {
    match ch {
        'á' | 'à' | 'ã' | 'â' | 'ä' | 'Á' | 'À' | 'Ã' | 'Â' | 'Ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'õ' | 'ô' | 'ö' | 'Ó' | 'Ò' | 'Õ' | 'Ô' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        _ => ch,
    }
}

fn char_to_android_keycode(raw: char) -> Option<u32> {
    let ch = normalize_pt_char(raw);
    match ch {
        'a'..='z' => Some(29 + (ch as u32 - b'a' as u32)),
        'A'..='Z' => Some(29 + (ch.to_ascii_lowercase() as u32 - b'a' as u32)),
        '0'..='9' => Some(7 + (ch as u32 - b'0' as u32)),
        ' ' => Some(62),
        ',' => Some(55),
        '.' => Some(56),
        '-' => Some(69),
        '=' => Some(70),
        '[' => Some(71),
        ']' => Some(72),
        '\\' => Some(73),
        ';' => Some(74),
        '\'' => Some(75),
        '/' => Some(76),
        '@' => Some(77),
        '+' => Some(81),
        '*' => Some(17),
        '#' => Some(18),
        '`' => Some(68),
        _ => None,
    }
}

impl RemoteApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.widgets.noninteractive.bg_fill = egui::Color32::from_rgb(16, 16, 16);
        visuals.widgets.inactive.bg_fill = egui::Color32::from_rgb(24, 24, 24);
        visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(40, 40, 40);
        visuals.widgets.active.bg_fill = egui::Color32::from_rgb(60, 60, 60);
        visuals.selection.bg_fill = egui::Color32::from_rgb(220, 220, 220);
        visuals.selection.stroke = egui::Stroke::new(1.0_f32, egui::Color32::BLACK);
        cc.egui_ctx.set_visuals(visuals);

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));

        let (default_ip, paired, keyboard_nav, minimize_to_tray, shortcuts) = load_settings(&exe_dir);

        let identity = get_or_create_identity(&exe_dir).expect("Falha ao criar certificado");
        let session = Arc::new(Mutex::new(None));
        let pairing_session = Arc::new(Mutex::new(None));
        let events = Arc::new(Mutex::new(Vec::new()));
        let ip_shared = Arc::new(Mutex::new(extract_ip(&default_ip)));
        let (action_tx, action_rx) = mpsc::channel::<TvAction>();

        {
            let sess_w = session.clone();
            let id_w = identity.clone();
            let events_w = events.clone();
            let ip_w = ip_shared.clone();
            let ctx_w = cc.egui_ctx.clone();
            thread::spawn(move || {
                loop {
                    match action_rx.recv_timeout(Duration::from_millis(200)) {
                        Ok(action) => {
                            let ip = ip_w.lock().map(|g| g.clone()).unwrap_or_default();
                            let mut guard = match sess_w.lock() {
                                Ok(g) => g,
                                Err(_) => continue,
                            };
                            if guard.is_none() {
                                if let Ok(s) = connect_tv(&ip, &id_w) {
                                    *guard = Some(s);
                                }
                            }
                            let exec_action = |s: &mut TvSession, act: &TvAction| -> Result<(), String> {
                                let _ = s.poll_incoming();
                                match act {
                                    TvAction::Key(k) => send_key(s, *k),
                                    TvAction::TypeText(t) => {
                                        if s.ime_active {
                                            s.append_ime_text(t)
                                        } else {
                                            for ch in t.chars() {
                                                if let Some(code) = char_to_android_keycode(ch) {
                                                    send_key(s, code)?;
                                                }
                                            }
                                            Ok(())
                                        }
                                    }
                                    TvAction::Backspace => {
                                        if s.ime_active {
                                            s.backspace_ime()
                                        } else {
                                            send_key(s, 67)
                                        }
                                    }
                                }
                            };
                            let ok = if let Some(ref mut s) = *guard {
                                exec_action(s, &action).is_ok()
                            } else {
                                false
                            };
                            if !ok {
                                *guard = None;
                                if let Ok(mut s) = connect_tv(&ip, &id_w) {
                                    if exec_action(&mut s, &action).is_ok() {
                                        *guard = Some(s);
                                        if let Ok(mut q) = events_w.lock() {
                                            q.push(UiEvent::Status(format!("Conectado em {}", ip), true));
                                        }
                                        ctx_w.request_repaint();
                                        continue;
                                    }
                                }
                                if let Ok(mut q) = events_w.lock() {
                                    q.push(UiEvent::Status(
                                        "TV desligada ou nao pareada".to_string(),
                                        false,
                                    ));
                                }
                                ctx_w.request_repaint();
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Ok(mut guard) = sess_w.try_lock() {
                                if let Some(ref mut s) = *guard {
                                    if s.poll_incoming().is_err() {
                                        *guard = None;
                                    }
                                }
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            });
        }

        let menu = Menu::new();
        let item_exit = MenuItem::new("Sair", true, None);
        let exit_id = item_exit.id().clone();
        let _ = menu.append(&item_exit);

        let rgba = create_android_icon_rgba(32);
        let tray_icon = TrayIconImg::from_rgba(rgba, 32, 32).ok();
        let tray = tray_icon.and_then(|icon| {
            TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("Smart TV Remote (Rust)")
                .with_icon(icon)
                .build()
                .ok()
        });

        let synced_apps = KNOWN_TV_APPS
            .iter()
            .map(|(_, n, u)| AppShortcut {
                name: (*n).to_string(),
                url: (*u).to_string(),
            })
            .collect();

#[cfg(target_os = "windows")]
fn restore_native_window() {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(lp_class_name: *const u16, lp_window_name: *const u16) -> isize;
        fn ShowWindow(h_wnd: isize, n_cmd_show: i32) -> i32;
        fn SetForegroundWindow(h_wnd: isize) -> i32;
    }
    let title: Vec<u16> = "Smart TV Remote\0".encode_utf16().collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd != 0 {
            ShowWindow(hwnd, 5); // SW_SHOW
            ShowWindow(hwnd, 9); // SW_RESTORE
            SetForegroundWindow(hwnd);
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn restore_native_window() {}

        let tray_ctx = cc.egui_ctx.clone();
        thread::spawn(move || {
            while let Ok(ev) = TrayIconEvent::receiver().recv() {
                if let TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } = ev
                {
                    restore_native_window();
                    tray_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    tray_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    tray_ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    tray_ctx.request_repaint();
                }
            }
        });

        thread::spawn(move || {
            while let Ok(ev) = MenuEvent::receiver().recv() {
                if ev.id == exit_id {
                    std::process::exit(0);
                }
            }
        });

        let app = Self {
            base_dir: exe_dir,
            identity,
            session,
            pairing_session,
            events,
            action_tx,
            ip_shared,
            ip_input: default_ip,
            tv_text_input: String::new(),
            scanned_items: Vec::new(),
            scanning: false,
            connected: false,
            status_text: "Conectando automaticamente...".to_string(),
            shortcuts,
            synced_apps,
            syncing_apps: false,
            sync_status: String::new(),
            custom_app_name: String::new(),
            custom_app_url: String::new(),
            show_pin_modal: false,
            show_power_modal: false,
            show_shortcuts_modal: false,
            pin_input: String::new(),
            paired,
            keyboard_nav,
            minimize_to_tray,
            force_exit: false,
            _tray: tray,
        };

        if app.paired || app.base_dir.join("androidtv_cert.pem").exists() {
            app.trigger_connect(cc.egui_ctx.clone());
        } else if let Ok(mut ev) = app.events.lock() {
            ev.push(UiEvent::Status(
                "Pronto - clique em Parear na 1a vez".to_string(),
                false,
            ));
        }

        app
    }

    fn trigger_connect(&self, ctx: egui::Context) {
        let ip = extract_ip(&self.ip_input);
        let id = self.identity.clone();
        let sess = self.session.clone();
        let events = self.events.clone();
        let dir = self.base_dir.clone();
        let kb = self.keyboard_nav;
        let tray = self.minimize_to_tray;
        let shortcuts = self.shortcuts.clone();

        thread::spawn(move || {
            let mut res = connect_tv(&ip, &id);
            if res.is_err() {
                thread::sleep(Duration::from_millis(700));
                res = connect_tv(&ip, &id);
            }
            match res {
                Ok(s) => {
                    if let Ok(mut g) = sess.lock() {
                        *g = Some(s);
                    }
                    save_settings(&dir, &ip, true, kb, tray, &shortcuts);
                    if let Ok(mut q) = events.lock() {
                        q.push(UiEvent::Status(format!("Conectado em {}", ip), true));
                    }
                }
                Err(err) => {
                    if let Ok(mut q) = events.lock() {
                        q.push(UiEvent::Status(
                            format!("Desconectado: {}", err),
                            false,
                        ));
                    }
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_send_key(&self, key: u32, _ctx: egui::Context) {
        let _ = self.action_tx.send(TvAction::Key(key));
    }

    fn trigger_sync_apps(&mut self, ctx: egui::Context) {
        if self.syncing_apps {
            return;
        }
        self.syncing_apps = true;
        self.sync_status = "Sincronizando com Android TV...".to_string();
        let ip = extract_ip(&self.ip_input);
        let events = self.events.clone();

        thread::spawn(move || {
            let target = format!("{}:5555", ip);
            let _ = Command::new("adb").args(["connect", &target]).output();
            let adb_out = Command::new("adb")
                .args(["-s", &target, "shell", "pm", "list", "packages"])
                .output();

            let (apps, note) = match adb_out {
                Ok(out) if out.status.success() => {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    let pkgs: Vec<&str> = stdout
                        .lines()
                        .filter_map(|l| l.trim().strip_prefix("package:"))
                        .collect();
                    let mut found = Vec::new();
                    for (pkg, name, url) in KNOWN_TV_APPS {
                        if pkgs.contains(pkg) {
                            found.push(AppShortcut {
                                name: (*name).to_string(),
                                url: (*url).to_string(),
                            });
                        }
                    }
                    if found.is_empty() {
                        let fallback: Vec<AppShortcut> = KNOWN_TV_APPS
                            .iter()
                            .map(|(_, n, u)| AppShortcut {
                                name: (*n).to_string(),
                                url: (*u).to_string(),
                            })
                            .collect();
                        (
                            fallback,
                            "Nenhum app conhecido via ADB - exibindo catalogo".to_string(),
                        )
                    } else {
                        let msg = format!("{} apps encontrados na TV via ADB", found.len());
                        (found, msg)
                    }
                }
                _ => {
                    let fallback: Vec<AppShortcut> = KNOWN_TV_APPS
                        .iter()
                        .map(|(_, n, u)| AppShortcut {
                            name: (*n).to_string(),
                            url: (*u).to_string(),
                        })
                        .collect();
                    (
                        fallback,
                        "ADB (porta 5555) indisponivel - exibindo catalogo Android TV".to_string(),
                    )
                }
            };

            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::AppsSynced(apps, note));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_scan(&mut self, ctx: egui::Context) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        self.status_text = "Escaneando rede...".to_string();
        let events = self.events.clone();
        let id = self.identity.clone();

        thread::spawn(move || {
            let mdns_names = Arc::new(mdns_discover_names());
            let ssdp_names = Arc::new(ssdp_discover_names());
            let prefix = detect_subnet_prefix();
            let found = Arc::new(Mutex::new(Vec::<ScanItem>::new()));
            let mut handles = Vec::new();

            for i in 1..=254 {
                let ip = format!("{}.{}", prefix, i);
                let found_c = found.clone();
                let mdns_c = mdns_names.clone();
                let ssdp_c = ssdp_names.clone();
                let id_c = id.clone();
                handles.push(thread::spawn(move || {
                    let p6466 = test_port(&ip, 6466, 180);
                    let p6467 = test_port(&ip, 6467, 180);
                    let p8008 = test_port(&ip, 8008, 180);
                    if !p6466 && !p6467 && !p8008 {
                        return;
                    }
                    let mut name = if p8008 { fetch_tv_name(&ip) } else { String::new() };
                    if name.is_empty() {
                        if let Some(mname) = mdns_c.get(&ip) {
                            name = mname.clone();
                        }
                    }
                    if name.is_empty() {
                        if let Some(sname) = ssdp_c.get(&ip) {
                            name = sname.clone();
                        }
                    }
                    if name.is_empty() && test_port(&ip, 5555, 120) {
                        let target = format!("{}:5555", ip);
                        let _ = Command::new("adb").args(["connect", &target]).output();
                        if let Ok(out) = Command::new("adb")
                            .args(["-s", &target, "shell", "settings", "get", "global", "device_name"])
                            .output()
                        {
                            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                            if !s.is_empty() && s != "null" {
                                name = s;
                            }
                        }
                    }
                    if name.is_empty() && p6466 {
                        if let Some(dname) = fetch_device_info_name(&ip, &id_c) {
                            name = dname;
                        }
                    }
                    let is_tv = p6466 && p6467;
                    let tag = if is_tv { "[Android TV]" } else { "[Porta TV]" };
                    let label = if name.is_empty() {
                        format!("{} {}", ip, tag)
                    } else {
                        format!("{} - {} {}", ip, name, tag)
                    };
                    if let Ok(mut f) = found_c.lock() {
                        f.push(ScanItem { ip, label, is_tv });
                    }
                }));
            }

            for h in handles {
                let _ = h.join();
            }

            let list = found.lock().map(|g| g.clone()).unwrap_or_default();
            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::ScanDone(list));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_start_pair(&mut self, ctx: egui::Context) {
        let ip = extract_ip(&self.ip_input);
        let id = self.identity.clone();
        let pair_sess = self.pairing_session.clone();
        let events = self.events.clone();
        self.status_text = format!("Iniciando pareamento em {}...", ip);

        thread::spawn(move || {
            match start_pairing(&ip, &id) {
                Ok(ps) => {
                    if let Ok(mut g) = pair_sess.lock() {
                        *g = Some(ps);
                    }
                    if let Ok(mut q) = events.lock() {
                        q.push(UiEvent::PairReady);
                    }
                }
                Err(e) => {
                    if let Ok(mut q) = events.lock() {
                        q.push(UiEvent::PairError(e));
                    }
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_finish_pair(&mut self, ctx: egui::Context) {
        let pin = self.pin_input.trim().to_string();
        let ip = extract_ip(&self.ip_input);
        let id = self.identity.clone();
        let pair_sess = self.pairing_session.clone();
        let sess = self.session.clone();
        let events = self.events.clone();
        let dir = self.base_dir.clone();
        let kb = self.keyboard_nav;
        let tray = self.minimize_to_tray;
        let shortcuts = self.shortcuts.clone();

        self.show_pin_modal = false;
        self.pin_input.clear();
        self.status_text = "Validando codigo...".to_string();

        thread::spawn(move || {
            let ps_opt = pair_sess.lock().ok().and_then(|mut g| g.take());
            if let Some(ps) = ps_opt {
                match finish_pairing(ps, &pin) {
                    Ok(()) => {
                        save_settings(&dir, &ip, true, kb, tray, &shortcuts);
                        if let Ok(s) = connect_tv(&ip, &id) {
                            if let Ok(mut g) = sess.lock() {
                                *g = Some(s);
                            }
                            if let Ok(mut q) = events.lock() {
                                q.push(UiEvent::Status(format!("Pareado e conectado em {}", ip), true));
                            }
                        } else if let Ok(mut q) = events.lock() {
                            q.push(UiEvent::Status("Pareado! Clique em Conectar".to_string(), false));
                        }
                    }
                    Err(e) => {
                        if let Ok(mut q) = events.lock() {
                            q.push(UiEvent::PairError(e));
                        }
                    }
                }
            }
            ctx.request_repaint();
        });
    }
}

fn bw_button(
    ui: &mut egui::Ui,
    label: &str,
    w: f32,
    h: f32,
    inverted: bool,
    round: bool,
    size: f32,
) -> egui::Response {
    let fill = if inverted {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(24, 24, 24)
    };
    let fg = if inverted {
        egui::Color32::BLACK
    } else {
        egui::Color32::WHITE
    };
    let stroke = egui::Stroke::new(
        1.0_f32,
        if inverted {
            egui::Color32::WHITE
        } else {
            egui::Color32::from_rgb(50, 50, 50)
        },
    );
    let rounding = if round {
        egui::Rounding::same(h / 2.0)
    } else {
        egui::Rounding::same(12.0)
    };

    let btn = egui::Button::new(egui::RichText::new(label).color(fg).size(size).strong())
        .fill(fill)
        .stroke(stroke)
        .rounding(rounding)
        .min_size(egui::vec2(w, h));
    ui.add(btn)
}

fn draw_android_logo(ui: &mut egui::Ui, connected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::drag());
    let c = rect.center() + egui::vec2(0.0, 1.5);
    let p = ui.painter();

    let color = if connected {
        egui::Color32::from_rgb(61, 220, 132)
    } else {
        egui::Color32::from_rgb(92, 92, 92)
    };

    // Antennae
    p.line_segment(
        [c + egui::vec2(-2.4, -3.5), c + egui::vec2(-4.6, -7.2)],
        egui::Stroke::new(1.5_f32, color),
    );
    p.line_segment(
        [c + egui::vec2(2.4, -3.5), c + egui::vec2(4.6, -7.2)],
        egui::Stroke::new(1.5_f32, color),
    );

    // Semi-circle Android head
    let r = 6.6_f32;
    let steps = 16;
    let mut pts = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let ang = std::f32::consts::PI + (i as f32 / steps as f32) * std::f32::consts::PI;
        pts.push(c + egui::vec2(ang.cos() * r, ang.sin() * r + 2.2));
    }
    p.add(egui::Shape::convex_polygon(pts, color, egui::Stroke::NONE));

    // Eyes
    let eye_color = egui::Color32::from_rgb(10, 10, 10);
    p.circle_filled(c + egui::vec2(-2.5, -0.5), 1.05, eye_color);
    p.circle_filled(c + egui::vec2(2.5, -0.5), 1.05, eye_color);

    resp
}

impl RemoteApp {
    fn exit_app(&mut self, ctx: &egui::Context) {
        self.force_exit = true;
        self._tray.take();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        std::process::exit(0);
    }
}

impl eframe::App for RemoteApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let drained: Vec<UiEvent> = self
            .events
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();

        for ev in drained {
            match ev {
                UiEvent::Status(msg, ok) => {
                    self.status_text = msg;
                    self.connected = ok;
                    if ok { self.paired = true; }
                }
                UiEvent::ScanDone(list) => {
                    self.scanning = false;
                    self.scanned_items = list;
                    if let Some(tv) = self.scanned_items.iter().find(|x| x.is_tv) {
                        self.ip_input = tv.ip.clone();
                        self.status_text = format!("TV encontrada: {}", tv.label);
                    } else if let Some(first) = self.scanned_items.first() {
                        self.ip_input = first.ip.clone();
                        self.status_text = format!("Encontrado: {}", first.label);
                    } else {
                        self.status_text = "Nenhuma TV encontrada na rede".to_string();
                    }
                }
                UiEvent::AppsSynced(apps, note) => {
                    self.syncing_apps = false;
                    self.synced_apps = apps;
                    self.sync_status = note;
                }
                UiEvent::PairReady => {
                    self.show_pin_modal = true;
                    self.status_text = "Digite o PIN exibido na TV".to_string();
                }
                UiEvent::PairError(e) => {
                    self.status_text = format!("Erro: {}", e);
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.force_exit && self.minimize_to_tray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else {
                self.exit_app(ctx);
            }
        }

        if let Ok(mut ipg) = self.ip_shared.lock() {
            let clean = extract_ip(&self.ip_input);
            if *ipg != clean {
                *ipg = clean;
            }
        }

        // Navegação e digitação pelo teclado do PC
        if self.keyboard_nav && !self.show_pin_modal && !ctx.wants_keyboard_input() {
            let input_events = ctx.input(|i| i.events.clone());
            for ev in input_events {
                match ev {
                    egui::Event::Text(text) => {
                        if !text.is_empty() {
                            let _ = self.action_tx.send(TvAction::TypeText(text));
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        ..
                    } => match key {
                        egui::Key::ArrowUp => {
                            let _ = self.action_tx.send(TvAction::Key(19));
                        }
                        egui::Key::ArrowDown => {
                            let _ = self.action_tx.send(TvAction::Key(20));
                        }
                        egui::Key::ArrowLeft => {
                            let _ = self.action_tx.send(TvAction::Key(21));
                        }
                        egui::Key::ArrowRight => {
                            let _ = self.action_tx.send(TvAction::Key(22));
                        }
                        egui::Key::Enter => {
                            let _ = self.action_tx.send(TvAction::Key(23));
                        }
                        egui::Key::Escape => {
                            let _ = self.action_tx.send(TvAction::Key(4));
                        }
                        egui::Key::Backspace => {
                            let _ = self.action_tx.send(TvAction::Backspace);
                        }
                        egui::Key::Delete => {
                            let _ = self.action_tx.send(TvAction::Key(112));
                        }
                        egui::Key::Tab => {
                            let _ = self.action_tx.send(TvAction::Key(61));
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }
        }

        let panel_frame = egui::Frame::none()
            .fill(egui::Color32::from_rgb(10, 10, 10))
            .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(76, 76, 76)))
            .rounding(egui::Rounding::same(28.0))
            .inner_margin(egui::Margin::symmetric(18.0, 14.0));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::same(6.0)),
            )
            .show(ctx, |ui| {
                panel_frame.show(ui, |ui| {
                    ui.set_min_size(egui::vec2(304.0, ui.available_height()));
                    // Header minimalista arrastável (toda a faixa superior, exceto - e X)
                    let header_top = ui.cursor().min - egui::vec2(18.0, 14.0);
                    let top_drag_rect = egui::Rect::from_min_size(
                        header_top,
                        egui::vec2(280.0, 40.0),
                    );
                    let top_drag_resp = ui.interact(
                        top_drag_rect,
                        ui.id().with("top_window_drag"),
                        egui::Sense::click_and_drag(),
                    );
                    if top_drag_resp.drag_started()
                        || (top_drag_resp.hovered()
                            && ctx.input(|i| i.pointer.primary_pressed()))
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }

                    ui.horizontal(|ui| {
                        let _logo_resp = draw_android_logo(ui, self.connected);

                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("ANDROID TV REMOTE")
                                    .color(egui::Color32::from_rgb(220, 220, 220))
                                    .size(11.5)
                                    .strong(),
                            ),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("X")
                                            .color(egui::Color32::from_rgb(220, 220, 220))
                                            .size(12.0)
                                            .strong(),
                                    )
                                    .frame(false)
                                    .min_size(egui::vec2(22.0, 22.0)),
                                )
                                .clicked()
                            {
                                if self.minimize_to_tray {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                                } else {
                                    self.exit_app(ctx);
                                }
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("-")
                                            .color(egui::Color32::from_rgb(220, 220, 220))
                                            .size(14.0)
                                            .strong(),
                                    )
                                    .frame(false)
                                    .min_size(egui::vec2(22.0, 22.0)),
                                )
                                .clicked()
                            {
                                if self.minimize_to_tray {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                                } else {
                                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                                }
                            }
                        });
                    });

                    ui.add_space(10.0);

                    // Linha 1: Campo de IP + dropdown de TVs encontradas + Escanear
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let ip_box_w = 204.0;
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(240, 240, 240))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(200, 200, 200)))
                            .rounding(egui::Rounding::same(6.0))
                            .inner_margin(egui::Margin::symmetric(8.0, 4.0))
                            .show(ui, |ui| {
                                ui.set_width(ip_box_w - 16.0);
                                ui.set_height(22.0);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.ip_input)
                                            .frame(false)
                                            .desired_width(ip_box_w - 42.0)
                                            .text_color(egui::Color32::from_rgb(20, 20, 20)),
                                    );
                                    let drop_resp = ui.add(
                                        egui::Button::new(
                                            egui::RichText::new("v")
                                                .size(10.0)
                                                .color(egui::Color32::from_rgb(70, 70, 70)),
                                        )
                                        .frame(false)
                                        .min_size(egui::vec2(18.0, 20.0)),
                                    );
                                    let popup_id = ui.make_persistent_id("tv_ip_popup");
                                    if drop_resp.clicked() {
                                        ui.memory_mut(|m| m.toggle_popup(popup_id));
                                    }
                                    egui::popup_below_widget(
                                        ui,
                                        popup_id,
                                        &drop_resp,
                                        egui::PopupCloseBehavior::CloseOnClick,
                                        |ui| {
                                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                                            ui.set_min_width(280.0);
                                            if self.scanned_items.is_empty() {
                                                ui.label("Clique em Escanear para buscar TVs");
                                            } else {
                                                for item in &self.scanned_items {
                                                    if ui.selectable_label(self.ip_input == item.ip, &item.label).clicked() {
                                                        self.ip_input = item.ip.clone();
                                                    }
                                                }
                                            }
                                        },
                                    );
                                });
                            });

                        let scan_lbl = if self.scanning { "Buscando..." } else { "Escanear" };
                        if bw_button(ui, scan_lbl, 92.0, 32.0, false, true, 11.5).clicked() {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.trigger_scan(ctx.clone());
                        }
                    });

                    ui.add_space(8.0);

                    // Linha 2: Conectar / Parear
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if bw_button(ui, "Conectar", 148.0, 34.0, true, true, 11.5).clicked() {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.status_text = "Conectando...".to_string();
                            self.trigger_connect(ctx.clone());
                        }
                        if bw_button(ui, "Parear", 148.0, 34.0, false, true, 11.5).clicked() {
                            self.trigger_start_pair(ctx.clone());
                        }
                    });

                    ui.add_space(8.0);

                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(&self.status_text)
                                .size(11.0)
                                .color(if self.connected {
                                    egui::Color32::from_rgb(230, 230, 230)
                                } else {
                                    egui::Color32::from_rgb(150, 150, 150)
                                }),
                        );
                    });

                    ui.add_space(12.0);

                    // Campo para digitar e enviar texto para a TV
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let txt_w = 212.0;
                        let mut send_now = false;
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(24, 24, 24))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(56, 56, 56)))
                            .rounding(egui::Rounding::same(8.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                            .show(ui, |ui| {
                                ui.set_width(txt_w - 20.0);
                                ui.set_height(22.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.tv_text_input)
                                        .frame(false)
                                        .hint_text("Digitar texto na TV...")
                                        .desired_width(txt_w - 24.0)
                                        .text_color(egui::Color32::WHITE),
                                );
                                if (resp.has_focus() || resp.lost_focus())
                                    && ctx.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    send_now = true;
                                }
                            });

                        if bw_button(ui, "Enviar", 84.0, 32.0, true, true, 11.0).clicked() {
                            send_now = true;
                        }

                        if send_now {
                            let txt = self.tv_text_input.trim().to_string();
                            if !txt.is_empty() {
                                let _ = self.action_tx.send(TvAction::TypeText(txt));
                                let _ = self.action_tx.send(TvAction::Key(66));
                                self.tv_text_input.clear();
                            }
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                        }
                    });

                    ui.add_space(12.0);

                    // Guia de navegação pelo teclado
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(16, 16, 16))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(44, 44, 44)))
                        .rounding(egui::Rounding::same(16.0))
                        .inner_margin(egui::Margin::symmetric(16.0, 14.0))
                        .show(ui, |ui| {
                            ui.set_width(272.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new("NAVEGACAO PELO TECLADO")
                                        .size(12.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new("Use o teclado do PC para controlar a TV:")
                                        .size(10.5)
                                        .color(egui::Color32::from_rgb(165, 165, 165)),
                                );
                            });
                            ui.add_space(10.0);

                            let mut key_row = |key_label: &str, desc: &str| {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::Button::new(
                                            egui::RichText::new(key_label)
                                                .size(10.5)
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                        )
                                        .fill(egui::Color32::from_rgb(30, 30, 30))
                                        .stroke(egui::Stroke::new(
                                            1.0_f32,
                                            egui::Color32::from_rgb(65, 65, 65),
                                        ))
                                        .rounding(egui::Rounding::same(6.0))
                                        .min_size(egui::vec2(88.0, 24.0))
                                        .sense(egui::Sense::hover()),
                                    );
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new(desc)
                                            .size(11.0)
                                            .color(egui::Color32::from_rgb(215, 215, 215)),
                                    );
                                });
                            };

                            key_row("Setas", "Mover foco na TV");
                            key_row("Enter", "Confirmar / OK");
                            key_row("Esc", "Voltar");
                            key_row("Espaco", "Play / Pause");

                            ui.add_space(8.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    egui::RichText::new("Mantenha esta janela em foco para navegar.")
                                        .size(10.0)
                                        .color(egui::Color32::from_rgb(130, 130, 130)),
                                );
                            });
                        });

                    ui.add_space(12.0);

                    // Opções
                    ui.vertical_centered(|ui| {
                        let r2 = ui.checkbox(&mut self.minimize_to_tray, "Minimizar na bandeja ao fechar/minimizar");
                        if r2.changed() {
                            save_settings(
                                &self.base_dir,
                                &extract_ip(&self.ip_input),
                                self.paired,
                                self.keyboard_nav,
                                self.minimize_to_tray,
                                &self.shortcuts,
                            );
                        }
                    });
                });
            });

        // Modal de Atalhos (Engrenagem)
        if self.show_shortcuts_modal {
            egui::Window::new("shortcuts_dialog")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(18, 18, 18))
                        .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(90, 90, 90)))
                        .rounding(egui::Rounding::same(18.0))
                        .inner_margin(egui::Margin::same(16.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(284.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("ATALHOS DO CONTROLE")
                                .size(13.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(8.0);
                        let sync_lbl = if self.syncing_apps {
                            "Sincronizando..."
                        } else {
                            "Sincronizar com Android TV"
                        };
                        if bw_button(ui, sync_lbl, 260.0, 30.0, true, true, 11.0).clicked() {
                            self.trigger_sync_apps(ctx.clone());
                        }
                        if !self.sync_status.is_empty() {
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(&self.sync_status)
                                    .size(10.0)
                                    .color(egui::Color32::from_rgb(170, 170, 170)),
                            );
                        }
                    });

                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new("Atalhos posicionados:")
                            .size(11.0)
                            .strong()
                            .color(egui::Color32::from_rgb(220, 220, 220)),
                    );
                    ui.add_space(4.0);

                    let mut changed = false;
                    let mut move_up: Option<usize> = None;
                    let mut move_dn: Option<usize> = None;
                    let mut remove_idx: Option<usize> = None;
                    let total_sc = self.shortcuts.len();

                    if total_sc == 0 {
                        ui.label(
                            egui::RichText::new("Nenhum atalho adicionado.")
                                .size(10.5)
                                .color(egui::Color32::from_rgb(130, 130, 130)),
                        );
                    } else {
                        egui::ScrollArea::vertical().max_height(120.0).id_salt("sc_active").show(ui, |ui| {
                            for (i, sc) in self.shortcuts.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new(&sc.name).size(11.0).color(egui::Color32::WHITE));
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        if bw_button(ui, "X", 24.0, 22.0, false, true, 10.0).clicked() {
                                            remove_idx = Some(i);
                                        }
                                        if i + 1 < total_sc
                                            && bw_button(ui, "v", 24.0, 22.0, false, true, 10.0).clicked()
                                        {
                                            move_dn = Some(i);
                                        }
                                        if i > 0
                                            && bw_button(ui, "^", 24.0, 22.0, false, true, 10.0).clicked()
                                        {
                                            move_up = Some(i);
                                        }
                                    });
                                });
                            }
                        });
                    }

                    if let Some(i) = move_up {
                        self.shortcuts.swap(i, i - 1);
                        changed = true;
                    } else if let Some(i) = move_dn {
                        self.shortcuts.swap(i, i + 1);
                        changed = true;
                    } else if let Some(i) = remove_idx {
                        self.shortcuts.remove(i);
                        changed = true;
                    }

                    ui.add_space(10.0);
                    ui.label(
                        egui::RichText::new("Aplicativos disponiveis:")
                            .size(11.0)
                            .strong()
                            .color(egui::Color32::from_rgb(220, 220, 220)),
                    );
                    ui.add_space(4.0);

                    egui::ScrollArea::vertical().max_height(130.0).id_salt("sc_avail").show(ui, |ui| {
                        for app in &self.synced_apps {
                            let already = self.shortcuts.iter().any(|s| s.name == app.name);
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(&app.name).size(11.0).color(egui::Color32::from_rgb(210, 210, 210)));
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if !already && bw_button(ui, "+", 28.0, 22.0, false, true, 11.0).clicked() {
                                        self.shortcuts.push(app.clone());
                                        changed = true;
                                    }
                                });
                            });
                        }
                    });

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.custom_app_name)
                                .hint_text("Nome")
                                .desired_width(90.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.custom_app_url)
                                .hint_text("URL ou package:")
                                .desired_width(120.0),
                        );
                        if bw_button(ui, "+", 32.0, 24.0, true, true, 11.0).clicked() {
                            let n = self.custom_app_name.trim().to_string();
                            let u = self.custom_app_url.trim().to_string();
                            if !n.is_empty() && !u.is_empty() {
                                self.shortcuts.push(AppShortcut { name: n, url: u });
                                self.custom_app_name.clear();
                                self.custom_app_url.clear();
                                changed = true;
                            }
                        }
                    });

                    if changed {
                        save_settings(
                            &self.base_dir,
                            &extract_ip(&self.ip_input),
                            self.paired,
                            self.keyboard_nav,
                            self.minimize_to_tray,
                            &self.shortcuts,
                        );
                    }

                    ui.add_space(10.0);
                    ui.vertical_centered(|ui| {
                        if bw_button(ui, "Fechar", 120.0, 30.0, false, true, 11.0).clicked() {
                            self.show_shortcuts_modal = false;
                        }
                    });
                });
        }

        // Modal de Energia (Suspender / Reiniciar / Desligar)
        if self.show_power_modal {
            egui::Window::new("power_dialog")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(18, 18, 18))
                        .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(90, 90, 90)))
                        .rounding(egui::Rounding::same(18.0))
                        .inner_margin(egui::Margin::same(18.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(230.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("ENERGIA DA TV")
                                .size(13.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(10.0);
                        if bw_button(ui, "Suspender", 210.0, 34.0, false, true, 12.0).clicked() {
                            self.trigger_send_key(223, ctx.clone());
                            self.show_power_modal = false;
                        }
                        ui.add_space(8.0);
                        if bw_button(ui, "Reiniciar", 210.0, 34.0, false, true, 12.0).clicked() {
                            self.trigger_send_key(26, ctx.clone());
                            self.show_power_modal = false;
                        }
                        ui.add_space(8.0);
                        if bw_button(ui, "Desligar", 210.0, 34.0, true, true, 12.0).clicked() {
                            self.trigger_send_key(26, ctx.clone());
                            self.show_power_modal = false;
                        }
                        ui.add_space(10.0);
                        if bw_button(ui, "Cancelar", 210.0, 30.0, false, true, 11.0).clicked() {
                            self.show_power_modal = false;
                        }
                    });
                });
        }

        // Modal moderno de Pareamento (Preto e Branco) sem blur/escurecimento de fundo
        if self.show_pin_modal {
            egui::Window::new("pin_dialog")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(18, 18, 18))
                        .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(90, 90, 90)))
                        .rounding(egui::Rounding::same(18.0))
                        .inner_margin(egui::Margin::same(18.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(250.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new("PAREAMENTO ANDROID TV")
                                .size(13.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("Digite o codigo de 6 caracteres exibido na tela da sua TV:")
                                .size(11.0)
                                .color(egui::Color32::from_rgb(175, 175, 175)),
                        );
                        ui.add_space(12.0);
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.pin_input)
                                .desired_width(180.0)
                                .horizontal_align(egui::Align::Center)
                                .font(egui::FontId::monospace(20.0))
                                .text_color(egui::Color32::WHITE),
                        );
                        if !resp.has_focus() {
                            resp.request_focus();
                        }
                        if (resp.has_focus() || resp.lost_focus())
                            && ctx.input(|i| i.key_pressed(egui::Key::Enter))
                        {
                            self.trigger_finish_pair(ctx.clone());
                        }
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if bw_button(ui, "Confirmar", 118.0, 32.0, true, false, 12.0).clicked() {
                                self.trigger_finish_pair(ctx.clone());
                            }
                            if bw_button(ui, "Cancelar", 118.0, 32.0, false, false, 12.0).clicked() {
                                self.show_pin_modal = false;
                                self.pin_input.clear();
                            }
                        });
                    });
                });
        }
    }
}

fn main() -> eframe::Result<()> {
    let rgba = create_android_icon_rgba(32);
    let vp = egui::ViewportBuilder::default()
        .with_inner_size([352.0, 616.0])
        .with_decorations(false)
        .with_transparent(true)
        .with_resizable(false)
        .with_icon(egui::IconData {
            rgba,
            width: 32,
            height: 32,
        });

    let options = eframe::NativeOptions {
        viewport: vp,
        ..Default::default()
    };

    eframe::run_native(
        "Smart TV Remote",
        options,
        Box::new(|cc| Ok(Box::new(RemoteApp::new(cc)))),
    )
}
