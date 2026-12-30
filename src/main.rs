#![windows_subsystem = "windows"]

mod adb;
mod network;
mod tv_protocol;

use std::fs;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use network::{
    detect_subnet_prefix, fetch_tv_name, mdns_discover_names, read_ssh_banner,
    ssdp_discover_names, test_port,
};

use eframe::egui;
use muda::{Menu, MenuEvent, MenuItem};
use tray_icon::{Icon as TrayIconImg, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tv_protocol::{
    connect_tv, fetch_device_info_name, finish_pairing, get_or_create_identity, send_key,
    send_key_long, start_pairing, ClientIdentity, PairingSession, TvSession,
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
    Sleep,
}

#[derive(Clone)]
enum ConfirmAction {
    Reboot,
    Shutdown,
    UninstallApp(String, String),
}

#[derive(Clone)]
struct InstalledApp {
    package: String,
    name: String,
    is_system: bool,
}

fn friendly_package_name(pkg: &str) -> String {
    for (known_pkg, name, _) in KNOWN_TV_APPS {
        if *known_pkg == pkg {
            return (*name).to_string();
        }
    }
    let last = pkg.rsplit('.').next().unwrap_or(pkg);
    let mut chars = last.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => pkg.to_string(),
    }
}

enum UiEvent {
    Status(String, bool),
    Connected(String, String),
    ScanDone(Vec<ScanItem>),
    AppsSynced(Vec<AppShortcut>, String),
    InstalledAppsLoaded(Vec<InstalledApp>, String),
    AppUninstalled(String, bool, String),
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
    device_name: String,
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
    show_apps_manager_modal: bool,
    pending_confirm: Option<ConfirmAction>,
    installed_apps: Vec<InstalledApp>,
    loading_installed_apps: bool,
    show_system_apps: bool,
    apps_filter: String,
    apps_manager_status: String,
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
    device_name: &str,
    paired: bool,
    keyboard_nav: bool,
    minimize_to_tray: bool,
    shortcuts: &[AppShortcut],
) {
    let clean_name = device_name.replace(['\n', '\r'], " ").trim().to_string();
    let mut content = format!(
        "ip={}\ndevice_name={}\npaired={}\nkeyboard_nav={}\nminimize_to_tray={}\n",
        ip,
        clean_name,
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

fn load_settings(dir: &PathBuf) -> (String, String, bool, bool, bool, Vec<AppShortcut>) {
    let mut ip = "192.168.2.119".to_string();
    let mut device_name = String::new();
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
            } else if let Some(v) = line.strip_prefix("device_name=") {
                device_name = v.trim().to_string();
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
    (ip, device_name, paired, keyboard_nav, minimize_to_tray, shortcuts)
}

fn resolve_device_name(ip: &str, id: &ClientIdentity) -> String {
    let mut name = if test_port(ip, 8008, 250) {
        fetch_tv_name(ip)
    } else {
        String::new()
    };
    if name.is_empty() && test_port(ip, 5555, 150) {
        if let Some(s) = adb::get_device_name(ip) {
            name = s;
        }
    }
    if name.is_empty() {
        if let Some(dname) = fetch_device_info_name(ip, id) {
            name = dname;
        }
    }
    name
}

fn extract_name_from_label(label: &str) -> String {
    if let Some((_, rest)) = label.split_once(" - ") {
        let cleaned = rest
            .replace("[Android TV]", "")
            .replace("[Porta TV]", "")
            .trim()
            .to_string();
        return cleaned;
    }
    String::new()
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

fn get_persistent_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));

    let cfg_dir = std::env::var_os("APPDATA")
        .map(|a| PathBuf::from(a).join("ControleAndroidTV"))
        .unwrap_or_else(|| exe_dir.clone());

    let _ = fs::create_dir_all(&cfg_dir);

    if cfg_dir != exe_dir {
        for fname in ["androidtv_cert.pem", "androidtv_key.pem", "tv_settings.ini"] {
            let dst = cfg_dir.join(fname);
            let src = exe_dir.join(fname);
            if !dst.exists() && src.exists() {
                let _ = fs::copy(&src, &dst);
            }
        }
    }

    cfg_dir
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

        let exe_dir = get_persistent_dir();

        let (default_ip, default_name, paired, keyboard_nav, minimize_to_tray, shortcuts) =
            load_settings(&exe_dir);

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
                                    TvAction::Sleep => send_key_long(s, 26, 1000),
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
                                        let dname = resolve_device_name(&ip, &id_w);
                                        if let Ok(mut q) = events_w.lock() {
                                            q.push(UiEvent::Connected(ip, dname));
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
            device_name: default_name,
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
            show_apps_manager_modal: false,
            pending_confirm: None,
            installed_apps: Vec::new(),
            loading_installed_apps: false,
            show_system_apps: false,
            apps_filter: String::new(),
            apps_manager_status: String::new(),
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
        let existing_name = self.device_name.clone();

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
                    let mut resolved = resolve_device_name(&ip, &id);
                    if resolved.is_empty() {
                        resolved = existing_name;
                    }
                    save_settings(&dir, &ip, &resolved, true, kb, tray, &shortcuts);
                    if let Ok(mut q) = events.lock() {
                        q.push(UiEvent::Connected(ip, resolved));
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
            let (apps, note) = match adb::list_packages(&ip, None) {
                Ok(pkgs) => {
                    let mut found = Vec::new();
                    for (pkg, name, url) in KNOWN_TV_APPS {
                        if pkgs.iter().any(|p| p == pkg) {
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
                Err(err_msg) => {
                    let fallback: Vec<AppShortcut> = KNOWN_TV_APPS
                        .iter()
                        .map(|(_, n, u)| AppShortcut {
                            name: (*n).to_string(),
                            url: (*u).to_string(),
                        })
                        .collect();
                    (fallback, err_msg)
                }
            };

            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::AppsSynced(apps, note));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_reboot(&mut self, ctx: egui::Context) {
        let ip = extract_ip(&self.ip_input);
        if ip.is_empty() {
            self.status_text = "Informe o IP da TV".to_string();
            return;
        }
        let was_connected = self.connected;
        self.status_text = "Reiniciando TV...".to_string();
        let events = self.events.clone();
        thread::spawn(move || {
            let (msg, ok) = match adb::reboot_device(&ip) {
                Ok(()) => ("TV reiniciando...".to_string(), false),
                Err(e) => (e, was_connected),
            };
            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::Status(msg, ok));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_load_installed_apps(&mut self, ctx: egui::Context) {
        if self.loading_installed_apps {
            return;
        }
        let ip = extract_ip(&self.ip_input);
        if ip.is_empty() {
            self.apps_manager_status = "Informe o IP da TV".to_string();
            return;
        }
        self.loading_installed_apps = true;
        self.apps_manager_status = "Carregando aplicativos via ADB...".to_string();
        let include_system = self.show_system_apps;
        let events = self.events.clone();

        thread::spawn(move || {
            let (apps, msg) = match adb::list_packages(&ip, Some("-3")) {
                Ok(user_pkgs_vec) => {
                    let mut user_pkgs: std::collections::HashSet<String> =
                        user_pkgs_vec.into_iter().collect();

                    let mut list = Vec::new();
                    for pkg in &user_pkgs {
                        list.push(InstalledApp {
                            name: friendly_package_name(pkg),
                            package: pkg.clone(),
                            is_system: false,
                        });
                    }

                    if include_system {
                        if let Ok(sys_pkgs) = adb::list_packages(&ip, Some("-s")) {
                            for pkg in sys_pkgs {
                                if user_pkgs.insert(pkg.clone()) {
                                    list.push(InstalledApp {
                                        name: friendly_package_name(&pkg),
                                        package: pkg,
                                        is_system: true,
                                    });
                                }
                            }
                        }
                    }

                    list.sort_by(|a, b| {
                        a.is_system
                            .cmp(&b.is_system)
                            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    });
                    let note = format!("{} aplicativo(s) encontrado(s)", list.len());
                    (list, note)
                }
                Err(err_msg) => (Vec::new(), err_msg),
            };

            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::InstalledAppsLoaded(apps, msg));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_uninstall_app(&mut self, pkg: String, ctx: egui::Context) {
        let ip = extract_ip(&self.ip_input);
        if ip.is_empty() {
            return;
        }
        self.apps_manager_status = format!("Desinstalando {}...", pkg);
        let events = self.events.clone();

        thread::spawn(move || {
            let (ok, msg) = match adb::uninstall_package(&ip, &pkg) {
                Ok(()) => (true, format!("Desinstalado: {}", pkg)),
                Err(e) => (false, e),
            };
            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::AppUninstalled(pkg, ok, msg));
            }
            ctx.request_repaint();
        });
    }

    fn trigger_launch_app(&mut self, pkg: String, ctx: egui::Context) {
        let ip = extract_ip(&self.ip_input);
        if ip.is_empty() {
            return;
        }
        self.apps_manager_status = format!("Abrindo {}...", pkg);
        let events = self.events.clone();
        thread::spawn(move || {
            let msg = match adb::launch_package(&ip, &pkg) {
                Ok(()) => format!("Comando enviado para {}", pkg),
                Err(e) => e,
            };
            if let Ok(mut q) = events.lock() {
                q.push(UiEvent::AppUninstalled(String::new(), false, msg));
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
                    let p6466 = test_port(&ip, 6466, 400);
                    let p6467 = test_port(&ip, 6467, 400);
                    let p8008 = test_port(&ip, 8008, 400);
                    let p22 = if !p6466 && !p6467 && !p8008 {
                        test_port(&ip, 22, 350)
                    } else {
                        false
                    };
                    if !p6466 && !p6467 && !p8008 && !p22 {
                        return;
                    }
                    if p22 {
                        let mut lname = mdns_c.get(&ip).cloned().unwrap_or_default();
                        if lname.is_empty() {
                            lname = read_ssh_banner(&ip);
                        }
                        let label = if lname.is_empty() {
                            format!("{} [Linux SSH]", ip)
                        } else {
                            format!("{} - {} [Linux]", ip, lname)
                        };
                        if let Ok(mut f) = found_c.lock() {
                            f.push(ScanItem {
                                ip,
                                label,
                                is_tv: false,
                            });
                        }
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
                        if let Some(s) = adb::get_device_name(&ip) {
                            name = s;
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

            let mut list = found.lock().map(|g| g.clone()).unwrap_or_default();
            list.sort_by(|a, b| b.is_tv.cmp(&a.is_tv).then_with(|| a.ip.cmp(&b.ip)));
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

        let existing_name = self.device_name.clone();

        self.show_pin_modal = false;
        self.pin_input.clear();
        self.status_text = "Validando codigo...".to_string();

        thread::spawn(move || {
            let ps_opt = pair_sess.lock().ok().and_then(|mut g| g.take());
            if let Some(ps) = ps_opt {
                match finish_pairing(ps, &pin) {
                    Ok(()) => {
                        let mut resolved = resolve_device_name(&ip, &id);
                        if resolved.is_empty() {
                            resolved = existing_name;
                        }
                        save_settings(&dir, &ip, &resolved, true, kb, tray, &shortcuts);
                        if let Ok(s) = connect_tv(&ip, &id) {
                            if let Ok(mut g) = sess.lock() {
                                *g = Some(s);
                            }
                            if let Ok(mut q) = events.lock() {
                                q.push(UiEvent::Connected(ip, resolved));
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
        save_settings(
            &self.base_dir,
            &extract_ip(&self.ip_input),
            &self.device_name,
            self.paired,
            self.keyboard_nav,
            self.minimize_to_tray,
            &self.shortcuts,
        );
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
                UiEvent::Connected(ip, dname) => {
                    self.connected = true;
                    self.paired = true;
                    if !dname.is_empty() {
                        self.device_name = dname.clone();
                        self.status_text = format!("Conectado em {}", dname);
                    } else if !self.device_name.is_empty() {
                        self.status_text = format!("Conectado em {}", self.device_name);
                    } else {
                        self.status_text = format!("Conectado em {}", ip);
                    }
                }
                UiEvent::ScanDone(list) => {
                    self.scanning = false;
                    self.scanned_items = list;
                    let tv_count = self.scanned_items.iter().filter(|x| x.is_tv).count();
                    let linux_count = self
                        .scanned_items
                        .iter()
                        .filter(|x| x.label.contains("[Linux"))
                        .count();
                    if let Some(tv) = self.scanned_items.iter().find(|x| x.is_tv) {
                        self.ip_input = tv.ip.clone();
                        let parsed = extract_name_from_label(&tv.label);
                        if !parsed.is_empty() {
                            self.device_name = parsed.clone();
                            self.status_text = if linux_count > 0 {
                                format!("{} (+{} Linux)", parsed, linux_count)
                            } else {
                                format!("Encontrada: {}", parsed)
                            };
                        } else {
                            self.status_text = format!("{} TV(s), {} Linux", tv_count, linux_count);
                        }
                    } else if let Some(first) = self.scanned_items.first() {
                        let parsed = extract_name_from_label(&first.label);
                        if linux_count > 0 {
                            self.status_text = format!("{} dispositivo(s) Linux", linux_count);
                        } else if !parsed.is_empty() {
                            self.ip_input = first.ip.clone();
                            self.device_name = parsed.clone();
                            self.status_text = format!("Encontrada: {}", parsed);
                        } else {
                            self.status_text = "Dispositivo encontrado".to_string();
                        }
                    } else {
                        self.status_text = "Nenhum dispositivo encontrado".to_string();
                    }
                }
                UiEvent::AppsSynced(apps, note) => {
                    self.syncing_apps = false;
                    self.synced_apps = apps;
                    self.sync_status = note;
                }
                UiEvent::InstalledAppsLoaded(apps, note) => {
                    self.loading_installed_apps = false;
                    self.installed_apps = apps;
                    self.apps_manager_status = note;
                }
                UiEvent::AppUninstalled(pkg, ok, note) => {
                    if ok && !pkg.is_empty() {
                        self.installed_apps.retain(|a| a.package != pkg);
                    }
                    self.apps_manager_status = note;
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
        if self.keyboard_nav
            && !self.show_pin_modal
            && !self.show_apps_manager_modal
            && self.pending_confirm.is_none()
            && !ctx.wants_keyboard_input()
        {
            let input_events = ctx.input(|i| i.events.clone());
            for ev in input_events {
                match ev {
                    egui::Event::Text(text) => {
                        if text == "+" {
                            let _ = self.action_tx.send(TvAction::Key(24));
                        } else if text == "-" {
                            let _ = self.action_tx.send(TvAction::Key(25));
                        } else if !text.is_empty() {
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

fn accent_button(ui: &mut egui::Ui, label: &str, w: f32, h: f32, size: f32) -> egui::Response {
    let sky = egui::Color32::from_rgb(56, 189, 248);
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .color(egui::Color32::from_rgb(10, 15, 24))
            .size(size)
            .strong(),
    )
    .fill(sky)
    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(125, 211, 252)))
    .rounding(egui::Rounding::same(10.0))
    .min_size(egui::vec2(w, h));
    ui.add(btn)
}

fn flat_button(ui: &mut egui::Ui, label: &str, w: f32, h: f32, size: f32) -> egui::Response {
    let btn = egui::Button::new(
        egui::RichText::new(label)
            .color(egui::Color32::from_rgb(226, 232, 240))
            .size(size)
            .strong(),
    )
    .fill(egui::Color32::from_rgb(30, 34, 43))
    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(55, 62, 76)))
    .rounding(egui::Rounding::same(10.0))
    .min_size(egui::vec2(w, h));
    ui.add(btn)
}

        let panel_frame = egui::Frame::none()
            .fill(egui::Color32::from_rgb(17, 19, 23))
            .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(54, 60, 74)))
            .rounding(egui::Rounding::same(24.0))
            .inner_margin(egui::Margin::symmetric(20.0, 16.0));

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::same(8.0)),
            )
            .show(ctx, |ui| {
                panel_frame.show(ui, |ui| {
                    ui.set_min_size(egui::vec2(320.0, ui.available_height()));
                    ui.set_max_width(320.0);
                    // Header arrastável
                    let header_top = ui.cursor().min - egui::vec2(18.0, 14.0);
                    let top_drag_rect = egui::Rect::from_min_size(
                        header_top,
                        egui::vec2(294.0, 40.0),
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
                        ui.add_space(4.0);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("Controle Android TV")
                                    .color(egui::Color32::from_rgb(241, 245, 249))
                                    .size(13.0)
                                    .strong(),
                            ),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("X")
                                            .color(egui::Color32::from_rgb(148, 163, 184))
                                            .size(11.5)
                                            .strong(),
                                    )
                                    .fill(egui::Color32::from_rgb(26, 29, 36))
                                    .rounding(egui::Rounding::same(8.0))
                                    .min_size(egui::vec2(24.0, 22.0)),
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
                                            .color(egui::Color32::from_rgb(148, 163, 184))
                                            .size(13.0)
                                            .strong(),
                                    )
                                    .fill(egui::Color32::from_rgb(26, 29, 36))
                                    .rounding(egui::Rounding::same(8.0))
                                    .min_size(egui::vec2(24.0, 22.0)),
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

                    // Faixa de Status (mostra "Conectado em <Nome>" + IP)
                    egui::Frame::none()
                        .fill(if self.connected {
                            egui::Color32::from_rgba_unmultiplied(56, 189, 248, 20)
                        } else {
                            egui::Color32::from_rgb(24, 27, 34)
                        })
                        .stroke(egui::Stroke::new(
                            1.0_f32,
                            if self.connected {
                                egui::Color32::from_rgba_unmultiplied(56, 189, 248, 80)
                            } else {
                                egui::Color32::from_rgb(42, 47, 58)
                            },
                        ))
                        .rounding(egui::Rounding::same(12.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                        .show(ui, |ui| {
                            ui.set_width(296.0);
                            ui.horizontal(|ui| {
                                let dot_color = if self.connected {
                                    egui::Color32::from_rgb(56, 189, 248)
                                } else {
                                    egui::Color32::from_rgb(100, 116, 139)
                                };
                                let (drect, _) = ui.allocate_exact_size(egui::vec2(10.0, 14.0), egui::Sense::hover());
                                ui.painter().circle_filled(drect.center(), 4.0, dot_color);
                                ui.allocate_ui(egui::vec2(196.0, 16.0), |ui| {
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&self.status_text)
                                                .size(11.5)
                                                .strong()
                                                .color(if self.connected {
                                                    egui::Color32::from_rgb(241, 245, 249)
                                                } else {
                                                    egui::Color32::from_rgb(148, 163, 184)
                                                }),
                                        )
                                        .truncate(),
                                    );
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        egui::RichText::new(extract_ip(&self.ip_input))
                                            .size(10.0)
                                            .color(egui::Color32::from_rgb(100, 116, 139)),
                                    );
                                });
                            });
                        });

                    ui.add_space(10.0);

                    // Conexão (IP + Buscar / Conectar + Parear)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let ip_box_w = 224.0;
                        let popup_id = ui.make_persistent_id("tv_ip_popup");
                        let mut drop_clicked = false;
                        let ip_frame = egui::Frame::none()
                            .fill(egui::Color32::from_rgb(24, 27, 34))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(48, 54, 66)))
                            .rounding(egui::Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                            .show(ui, |ui| {
                                ui.set_width(ip_box_w - 20.0);
                                ui.set_height(22.0);
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.ip_input)
                                            .frame(false)
                                            .desired_width(ip_box_w - 46.0)
                                            .text_color(egui::Color32::from_rgb(241, 245, 249)),
                                    );
                                    let drop_resp = ui.add(
                                        egui::Button::new(
                                            egui::RichText::new("v")
                                                .size(10.0)
                                                .color(egui::Color32::from_rgb(148, 163, 184)),
                                        )
                                        .frame(false)
                                        .min_size(egui::vec2(18.0, 20.0)),
                                    );
                                    if drop_resp.clicked() {
                                        drop_clicked = true;
                                    }
                                });
                            });
                        if drop_clicked {
                            ui.memory_mut(|m| m.toggle_popup(popup_id));
                        }
                        egui::popup_below_widget(
                            ui,
                            popup_id,
                            &ip_frame.response,
                            egui::PopupCloseBehavior::CloseOnClick,
                            |ui| {
                                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                                ui.set_min_width(304.0);
                                if self.scanned_items.is_empty() {
                                    ui.label("Clique em Buscar para procurar TVs");
                                } else {
                                    for item in &self.scanned_items {
                                        if ui.selectable_label(self.ip_input == item.ip, &item.label).clicked() {
                                            self.ip_input = item.ip.clone();
                                            let parsed = extract_name_from_label(&item.label);
                                            if !parsed.is_empty() {
                                                self.device_name = parsed;
                                            }
                                        }
                                    }
                                }
                            },
                        );

                        let scan_lbl = if self.scanning { "..." } else { "Buscar" };
                        if flat_button(ui, scan_lbl, 88.0, 32.0, 11.0).clicked() {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.trigger_scan(ctx.clone());
                        }
                    });

                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if accent_button(ui, "Conectar", 84.0, 34.0, 11.0).clicked() {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.status_text = "Conectando...".to_string();
                            self.trigger_connect(ctx.clone());
                        }
                        if flat_button(ui, "Parear", 68.0, 34.0, 11.0).clicked() {
                            self.trigger_start_pair(ctx.clone());
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Reiniciar")
                                        .color(egui::Color32::from_rgb(253, 224, 71))
                                        .size(11.0)
                                        .strong(),
                                )
                                .fill(egui::Color32::from_rgb(56, 46, 20))
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    egui::Color32::from_rgb(161, 122, 40),
                                ))
                                .rounding(egui::Rounding::same(10.0))
                                .min_size(egui::vec2(76.0, 34.0)),
                            )
                            .clicked()
                        {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.pending_confirm = Some(ConfirmAction::Reboot);
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("Desligar")
                                        .color(egui::Color32::from_rgb(252, 165, 165))
                                        .size(11.0)
                                        .strong(),
                                )
                                .fill(egui::Color32::from_rgb(56, 22, 26))
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    egui::Color32::from_rgb(150, 52, 60),
                                ))
                                .rounding(egui::Rounding::same(10.0))
                                .min_size(egui::vec2(74.0, 34.0)),
                            )
                            .clicked()
                        {
                            ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                            self.pending_confirm = Some(ConfirmAction::Shutdown);
                        }
                    });

                    ui.add_space(12.0);

                    // Enviar Texto para a TV
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let txt_w = 224.0;
                        let mut send_now = false;
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(24, 27, 34))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(48, 54, 66)))
                            .rounding(egui::Rounding::same(10.0))
                            .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                            .show(ui, |ui| {
                                ui.set_width(txt_w - 20.0);
                                ui.set_height(22.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.tv_text_input)
                                        .frame(false)
                                        .hint_text("Enviar texto para a TV...")
                                        .desired_width(txt_w - 24.0)
                                        .text_color(egui::Color32::from_rgb(241, 245, 249)),
                                );
                                if (resp.has_focus() || resp.lost_focus())
                                    && ctx.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    send_now = true;
                                }
                            });

                        if accent_button(ui, "Enviar", 88.0, 32.0, 11.0).clicked() {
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

                    ui.add_space(8.0);

                    // Barra rápida de ações
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if flat_button(ui, "Home", 60.0, 30.0, 10.5).clicked() {
                            let _ = self.action_tx.send(TvAction::Key(3));
                        }
                        if flat_button(ui, "Mudo", 60.0, 30.0, 10.5).clicked() {
                            let _ = self.action_tx.send(TvAction::Key(164));
                        }
                        if flat_button(ui, "Vol -", 60.0, 30.0, 10.5).clicked() {
                            let _ = self.action_tx.send(TvAction::Key(25));
                        }
                        if flat_button(ui, "Vol +", 60.0, 30.0, 10.5).clicked() {
                            let _ = self.action_tx.send(TvAction::Key(24));
                        }
                        if flat_button(ui, "Config", 60.0, 30.0, 10.5).clicked() {
                            let _ = self.action_tx.send(TvAction::Key(176));
                        }
                    });

                    ui.add_space(8.0);

                    if flat_button(ui, "Gerenciar Aplicativos Instalados", 320.0, 32.0, 11.5).clicked() {
                        ctx.memory_mut(|m| m.surrender_focus(egui::Id::NULL));
                        self.show_apps_manager_modal = true;
                        self.trigger_load_installed_apps(ctx.clone());
                    }

                    ui.add_space(10.0);

                    // Grade Compacta de Atalhos do Teclado (2 colunas)
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(22, 25, 31))
                        .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(38, 43, 54)))
                        .rounding(egui::Rounding::same(14.0))
                        .inner_margin(egui::Margin::symmetric(12.0, 12.0))
                        .show(ui, |ui| {
                            ui.set_width(296.0);
                            ui.label(
                                egui::RichText::new("TECLADO DO PC")
                                    .size(10.0)
                                    .strong()
                                    .color(egui::Color32::from_rgb(148, 163, 184)),
                            );
                            ui.add_space(6.0);

                            let key_chip = |ui: &mut egui::Ui, k: &str, d: &str| {
                                egui::Frame::none()
                                    .fill(egui::Color32::from_rgb(28, 32, 40))
                                    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(46, 52, 64)))
                                    .rounding(egui::Rounding::same(8.0))
                                    .inner_margin(egui::Margin::symmetric(8.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.set_width(126.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                egui::RichText::new(k)
                                                    .size(10.5)
                                                    .strong()
                                                    .color(egui::Color32::from_rgb(56, 189, 248)),
                                            );
                                            ui.label(
                                                egui::RichText::new(d)
                                                    .size(10.5)
                                                    .color(egui::Color32::from_rgb(203, 213, 225)),
                                            );
                                        });
                                    });
                            };

                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                key_chip(ui, "Setas", "Navegar");
                                key_chip(ui, "Enter", "Confirmar");
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                key_chip(ui, "Esc", "Voltar");
                                key_chip(ui, "+ / -", "Volume");
                            });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                key_chip(ui, "Espaco", "Play/Pause");
                                key_chip(ui, "A-Z", "Digitar");
                            });
                        });

                    ui.add_space(10.0);

                    // Rodapé
                    ui.vertical_centered(|ui| {
                        let r2 = ui.checkbox(&mut self.minimize_to_tray, "Minimizar na bandeja ao fechar/minimizar");
                        if r2.changed() {
                            save_settings(
                                &self.base_dir,
                                &extract_ip(&self.ip_input),
                                &self.device_name,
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
                            &self.device_name,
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

        // Modal Gerenciador de Aplicativos Instalados (ADB)
        if self.show_apps_manager_modal {
            egui::Window::new("apps_manager_dialog")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(18, 21, 28))
                        .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(56, 189, 248)))
                        .rounding(egui::Rounding::same(16.0))
                        .inner_margin(egui::Margin::same(16.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(336.0);
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("APLICATIVOS DA TV")
                                .size(13.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if flat_button(ui, "Fechar", 64.0, 26.0, 10.5).clicked() {
                                self.show_apps_manager_modal = false;
                            }
                            let ref_lbl = if self.loading_installed_apps { "..." } else { "Atualizar" };
                            if flat_button(ui, ref_lbl, 72.0, 26.0, 10.5).clicked() {
                                self.trigger_load_installed_apps(ctx.clone());
                            }
                        });
                    });

                    ui.add_space(8.0);

                    ui.horizontal(|ui| {
                        egui::Frame::none()
                            .fill(egui::Color32::from_rgb(24, 27, 34))
                            .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(48, 54, 66)))
                            .rounding(egui::Rounding::same(8.0))
                            .inner_margin(egui::Margin::symmetric(8.0, 4.0))
                            .show(ui, |ui| {
                                ui.set_width(196.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.apps_filter)
                                        .frame(false)
                                        .hint_text("Filtrar aplicativo...")
                                        .desired_width(190.0)
                                        .text_color(egui::Color32::from_rgb(241, 245, 249)),
                                );
                            });
                        if ui.checkbox(&mut self.show_system_apps, "Sistema").changed() {
                            self.trigger_load_installed_apps(ctx.clone());
                        }
                    });

                    ui.add_space(6.0);
                    if !self.apps_manager_status.is_empty() {
                        ui.label(
                            egui::RichText::new(&self.apps_manager_status)
                                .size(10.5)
                                .color(egui::Color32::from_rgb(148, 163, 184)),
                        );
                        ui.add_space(6.0);
                    }

                    let filter = self.apps_filter.trim().to_lowercase();
                    let filtered: Vec<InstalledApp> = self
                        .installed_apps
                        .iter()
                        .filter(|a| {
                            filter.is_empty()
                                || a.name.to_lowercase().contains(&filter)
                                || a.package.to_lowercase().contains(&filter)
                        })
                        .cloned()
                        .collect();

                    egui::ScrollArea::vertical()
                        .max_height(280.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if filtered.is_empty() && !self.loading_installed_apps {
                                ui.label(
                                    egui::RichText::new("Nenhum aplicativo encontrado.")
                                        .size(11.0)
                                        .color(egui::Color32::from_rgb(148, 163, 184)),
                                );
                            }
                            for app in filtered {
                                egui::Frame::none()
                                    .fill(egui::Color32::from_rgb(24, 28, 36))
                                    .stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_rgb(40, 46, 58)))
                                    .rounding(egui::Rounding::same(10.0))
                                    .inner_margin(egui::Margin::symmetric(10.0, 7.0))
                                    .show(ui, |ui| {
                                        ui.set_width(308.0);
                                        ui.horizontal(|ui| {
                                            ui.vertical(|ui| {
                                                ui.set_width(170.0);
                                                let title = if app.is_system {
                                                    format!("{} [Sis]", app.name)
                                                } else {
                                                    app.name.clone()
                                                };
                                                ui.label(
                                                    egui::RichText::new(title)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(egui::Color32::from_rgb(241, 245, 249)),
                                                );
                                                ui.label(
                                                    egui::RichText::new(&app.package)
                                                        .size(9.5)
                                                        .color(egui::Color32::from_rgb(148, 163, 184)),
                                                );
                                            });
                                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                if ui
                                                    .add(
                                                        egui::Button::new(
                                                            egui::RichText::new("Desinstalar")
                                                                .color(egui::Color32::from_rgb(252, 165, 165))
                                                                .size(10.0)
                                                                .strong(),
                                                        )
                                                        .fill(egui::Color32::from_rgb(56, 22, 26))
                                                        .stroke(egui::Stroke::new(
                                                            1.0_f32,
                                                            egui::Color32::from_rgb(150, 52, 60),
                                                        ))
                                                        .rounding(egui::Rounding::same(7.0))
                                                        .min_size(egui::vec2(72.0, 26.0)),
                                                    )
                                                    .clicked()
                                                {
                                                    self.pending_confirm = Some(ConfirmAction::UninstallApp(
                                                        app.package.clone(),
                                                        app.name.clone(),
                                                    ));
                                                }
                                                if flat_button(ui, "Abrir", 48.0, 26.0, 10.0).clicked() {
                                                    self.trigger_launch_app(app.package.clone(), ctx.clone());
                                                }
                                            });
                                        });
                                    });
                                ui.add_space(5.0);
                            }
                        });
                });
        }

        // Modal de Confirmação para ações críticas
        if let Some(action) = self.pending_confirm.clone() {
            egui::Window::new("confirm_dialog")
                .title_bar(false)
                .collapsible(false)
                .resizable(false)
                .order(egui::Order::Foreground)
                .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                .frame(
                    egui::Frame::none()
                        .fill(egui::Color32::from_rgb(18, 21, 28))
                        .stroke(egui::Stroke::new(1.5_f32, egui::Color32::from_rgb(245, 158, 11)))
                        .rounding(egui::Rounding::same(16.0))
                        .inner_margin(egui::Margin::same(16.0)),
                )
                .show(ctx, |ui| {
                    ui.set_width(270.0);
                    let (title, body) = match &action {
                        ConfirmAction::Reboot => (
                            "REINICIAR TV",
                            "Deseja realmente reiniciar o Android TV agora?".to_string(),
                        ),
                        ConfirmAction::Shutdown => (
                            "DESLIGAR TV",
                            "Deseja realmente desligar/suspender o Android TV?".to_string(),
                        ),
                        ConfirmAction::UninstallApp(pkg, name) => (
                            "DESINSTALAR APP",
                            format!("Deseja desinstalar {} ({}) da TV?", name, pkg),
                        ),
                    };
                    ui.vertical_centered(|ui| {
                        ui.label(
                            egui::RichText::new(title)
                                .size(13.0)
                                .strong()
                                .color(egui::Color32::WHITE),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            egui::RichText::new(body)
                                .size(11.0)
                                .color(egui::Color32::from_rgb(203, 213, 225)),
                        );
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if flat_button(ui, "Cancelar", 126.0, 32.0, 11.0).clicked() {
                                self.pending_confirm = None;
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("Confirmar")
                                            .color(egui::Color32::from_rgb(252, 165, 165))
                                            .size(11.0)
                                            .strong(),
                                    )
                                    .fill(egui::Color32::from_rgb(56, 22, 26))
                                    .stroke(egui::Stroke::new(
                                        1.0_f32,
                                        egui::Color32::from_rgb(150, 52, 60),
                                    ))
                                    .rounding(egui::Rounding::same(10.0))
                                    .min_size(egui::vec2(126.0, 32.0)),
                                )
                                .clicked()
                            {
                                self.pending_confirm = None;
                                match action {
                                    ConfirmAction::Reboot => self.trigger_reboot(ctx.clone()),
                                    ConfirmAction::Shutdown => {
                                        let _ = self.action_tx.send(TvAction::Sleep);
                                    }
                                    ConfirmAction::UninstallApp(pkg, _) => {
                                        self.trigger_uninstall_app(pkg, ctx.clone());
                                    }
                                }
                            }
                        });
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
        .with_inner_size([376.0, 594.0])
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
