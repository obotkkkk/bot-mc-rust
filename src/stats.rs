//! Đọc /kho, chuẩn hoá tên, quy đổi tiền, lưu file và gọi API.
use crate::{connect, hud_draw, log, now_ms, Cfg};
use crate::proto::err;
use serde_json::{json, Map, Value};
use std::io::{self, Read, Write};

/// (khoá, số lượng, giá $, bí danh đã bỏ dấu)
const ITEMS: &[(&str, f64, f64, &[&str])] = &[
    ("coal", 9.0, 16.0, &["coal", "than", "than da", "quang than", "coal ore"]),
    ("diamond", 9.0, 20.0, &["diamond", "kim cuong", "quang kim cuong", "diamond ore"]),
    ("emerald", 9.0, 20.0, &["emerald", "ngoc luc bao", "luc bao", "quang luc bao", "emerald ore"]),
    ("lapis_lazuli", 9.0, 17.0, &["lapis lazuli", "lapis", "ngoc luu ly", "luu ly", "lapis ore"]),
    ("quartz", 4.0, 12.0, &["quartz", "thach anh", "nether quartz", "quang thach anh"]),
    ("raw_gold", 9.0, 18.0, &["raw gold", "vang tho", "vang", "quang vang", "gold ore"]),
    ("raw_iron", 9.0, 17.0, &["raw iron", "sat tho", "sat", "quang sat", "iron ore"]),
    ("cobblestone", 64.0, 3.0, &["cobblestone", "da cuoi", "cuoi", "da", "stone"]),
];

/// Bỏ dấu tiếng Việt (cả dạng dựng sẵn lẫn tổ hợp), viết thường, gộp khoảng trắng
fn fold(s: &str) -> String {
    const GROUPS: &[(char, &str)] = &[
        ('a', "àáạảãâầấậẩẫăằắặẳẵ"), ('e', "èéẹẻẽêềếệểễ"), ('i', "ìíịỉĩ"),
        ('o', "òóọỏõôồốộổỗơờớợởỡ"), ('u', "ùúụủũưừứựửữ"), ('y', "ỳýỵỷỹ"), ('d', "đ"),
    ];
    let t: String = s.to_lowercase().chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .map(|c| GROUPS.iter().find(|g| g.1.contains(c)).map_or(c, |g| g.0))
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn key_of(name: &str) -> String {
    let f = fold(name);
    ITEMS.iter().find(|i| i.3.contains(&f.as_str())).map_or_else(|| f.replace(' ', "_"), |i| i.0.to_string())
}

fn short(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Giờ UTC dạng ISO 8601 (thuật toán civil_from_days)
fn iso_now() -> String {
    let s = (now_ms() / 1000) as i64;
    let z = s / 86400 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600 % 24, s / 60 % 60, s % 60)
}

pub struct Stats {
    path: String,
    api: String,
    pub enabled: bool,
    pub items: Map<String, Value>,
    user: String,
    server: String,
    multiplier: Value,
}

impl Stats {
    pub fn new(c: &Cfg) -> Stats {
        let path = c.s("/stats/saveFile", "mined_stats.json").to_string();
        let mut items = Map::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            match serde_json::from_str::<Value>(&text) {
                // gộp lại khoá của file cũ (vd "Kim Cương" -> diamond)
                Ok(v) => for (k, n) in v["items"].as_object().into_iter().flatten() {
                    add(&mut items, key_of(k), n.as_u64().unwrap_or(0));
                },
                Err(e) => {
                    log(&format!("[STATS] File cũ hỏng ({e}), đã đổi tên thành .bad"));
                    let _ = std::fs::rename(&path, format!("{path}.bad"));
                }
            }
        }
        let has = c.0.get("stats").is_some();
        Stats {
            path, items,
            api: c.s("/stats/apiBaseUrl", if has { "" } else { "http://192.168.1.7/update" }).into(),
            enabled: c.b("/stats/enabled", !has),
            user: c.s("/username", "jokhehe").into(),
            server: c.s("/host", "").into(),
            multiplier: c.0.pointer("/stats/dropMultiplier").cloned().unwrap_or(Value::Null),
        }
    }

    pub fn total(&self) -> u64 { self.items.values().filter_map(Value::as_u64).sum() }
    pub fn money(&self) -> f64 {
        ITEMS.iter().map(|i| self.items.get(i.0).and_then(Value::as_u64).unwrap_or(0) as f64 * i.2 / i.1).sum()
    }
    pub fn report(&self) -> String { format!("{}item|{}$", self.total(), short(self.money())) }

    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self.items.iter()
            .filter_map(|(k, v)| {
                let n = v.as_u64().unwrap_or(0);
                (n > 0).then(|| format!("{}x{}item", k.replace('_', " "), n))
            })
            .collect();
        parts.sort();
        if parts.is_empty() {
            format!("chua co item | {}", self.report())
        } else {
            format!("{} | {}", parts.join(" | "), self.report())
        }
    }

    pub fn save(&self) {
        let data = json!({
            "username": self.user, "server": self.server, "updatedAt": iso_now(),
            "items": self.items, "totalCount": self.total(),
            "totalMoney": (self.money() * 100.0).round() / 100.0,
        });
        let tmp = format!("{}.tmp", self.path);
        if let Err(e) = std::fs::write(&tmp, data.to_string()).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            log(&format!("[STATS] Lỗi lưu file: {e}"));
        }
    }

    /// "+ 12 Kim Cương | /kho"
    pub fn parse(&mut self, line: &str) -> bool {
        let Some(rest) = line.trim().strip_prefix('+') else { return false };
        let Some((body, tail)) = rest.rsplit_once('|') else { return false };
        let tail = tail.trim();
        if !tail.eq_ignore_ascii_case("/kho") && !tail.eq_ignore_ascii_case("/kho.") { return false; }
        let Some((n, name)) = body.trim().split_once(char::is_whitespace) else { return false };
        let Ok(n) = n.parse::<u64>() else { return false };
        let key = key_of(name);
        if n == 0 || key.is_empty() { return false; }
        let mul = self.multiplier.get(&key).and_then(Value::as_f64).unwrap_or(1.0).max(0.0);
        add(&mut self.items, key, (n as f64 * mul).round() as u64);
        hud_draw(&self.summary());
        true
    }

    /// Lưu + gọi API (chạy nền) — không gửi chat lên server
    pub fn sync(&self) {
        if !self.enabled { return; }
        self.save();
        hud_draw(&self.summary());
        if self.api.is_empty() { return; }
        let q: String = self.report().bytes().map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }
        }).collect();
        let url = format!("{}?m={q}", self.api);
        let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || match http_get(&url) {
            Ok(200..=299) => log(&format!("[API] Đã gọi: {url}")),
            Ok(c) => log(&format!("[API] Lỗi HTTP {c} ({url})")),
            Err(e) => log(&format!("[API] Không kết nối được {url}: {e}")),
        });
    }
}

fn add(m: &mut Map<String, Value>, k: String, n: u64) {
    let old = m.get(&k).and_then(Value::as_u64).unwrap_or(0);
    m.insert(k, json!(old + n));
}

fn http_get(url: &str) -> io::Result<u16> {
    let rest = url.strip_prefix("http://").ok_or_else(|| err("chỉ hỗ trợ http://"))?;
    let (host, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
    let addr = if host.contains(':') { host.to_string() } else { format!("{host}:80") };
    let mut s = connect(&addr)?;
    let slash = if path.starts_with('/') { "" } else { "/" };
    write!(s, "GET {slash}{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n")?;
    let mut head = [0u8; 12];
    s.read_exact(&mut head)?;
    std::str::from_utf8(&head[9..]).ok().and_then(|c| c.parse().ok()).ok_or_else(|| err("phản hồi lạ"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalize_price_report() {
        let mut s = Stats::new(&Cfg(json!({"stats": {"saveFile": "/nonexistent", "dropMultiplier": {"diamond": 3}}})));
        assert!(s.parse("+ 3 Kim Cương | /kho"));
        assert!(s.parse("+ 18 Than Đá | /kho."));
        assert!(s.parse("+ 64 Đá cuội | /kho"));
        assert!(s.parse("+ 4 Thạch Anh | /kho"));
        assert!(!s.parse("<ai do> + 4 Thạch Anh | /kho"));
        assert_eq!(s.items["diamond"], 9);
        assert_eq!(s.report(), "95item|67$");
        assert_eq!(key_of("Ngọc Lục Bảo"), "emerald");
        assert_eq!(short(1.5), "1.5");
    }
}