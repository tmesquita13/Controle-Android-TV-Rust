use std::collections::HashMap;
use std::io::Read;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

pub fn detect_subnet_prefix() -> String {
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

pub fn test_port(ip: &str, port: u16, timeout_ms: u64) -> bool {
    if let Ok(addr) = format!("{}:{}", ip, port).parse::<SocketAddr>() {
        TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms)).is_ok()
    } else {
        false
    }
}

pub fn extract_json_str(body: &str, key: &str) -> Option<String> {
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

pub fn extract_xml_tag(body: &str, tag: &str) -> Option<String> {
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

pub fn fetch_tv_name(ip: &str) -> String {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_millis(500))
        .build();

    let url = format!("http://{}:8008/setup/eureka_info", ip);
    if let Ok(resp) = agent.get(&url).call() {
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

pub fn read_ssh_banner(ip: &str) -> String {
    let addr: SocketAddr = match format!("{}:22", ip).parse() {
        Ok(a) => a,
        Err(_) => return String::new(),
    };
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(350)) {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(350)));
    let mut buf = [0u8; 160];
    if let Ok(n) = stream.read(&mut buf) {
        let banner = String::from_utf8_lossy(&buf[..n]);
        let line = banner.lines().next().unwrap_or("").trim();
        if let Some((_, rest)) = line.split_once("OpenSSH_") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 2 {
                return parts[1..].join(" ");
            }
            return format!("OpenSSH {}", parts.first().copied().unwrap_or(""));
        }
        if !line.is_empty() {
            return line.to_string();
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

pub fn mdns_discover_names() -> HashMap<String, String> {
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
        "_ssh._tcp.local",
        "_workstation._tcp.local",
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

pub fn ssdp_discover_names() -> HashMap<String, String> {
    let mut names: HashMap<String, String> = HashMap::new();
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return names,
    };
    let _ = sock.set_read_timeout(Some(Duration::from_millis(120)));

    for st in ["urn:dial-multiscreen-org:service:dial:1", "ssdp:all"] {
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
