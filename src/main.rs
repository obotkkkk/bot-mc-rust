mod proto;
mod stats;
mod world;

use proto::{err, recv, send, Nbt, R, W};
use serde_json::{json, Value};
use stats::Stats;
use std::io::{self, BufRead, IsTerminal, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use world::{block_info, Block, World};

enum Ev {
    Packet(Vec<u8>),
    Line(String),
    Closed(String),
}

static HUD_READY: AtomicBool = AtomicBool::new(false);
static HUD_HEIGHT: AtomicUsize = AtomicUsize::new(1);

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn term_size() -> (usize, usize) {
    if let Ok(out) = std::process::Command::new("sh")
        .arg("-c")
        .arg("stty size < /dev/tty 2>/dev/null")
        .output()
    {
        if let Ok(s) = String::from_utf8(out.stdout) {
            let mut it = s.split_whitespace();
            if let (Some(r), Some(c)) = (it.next(), it.next()) {
                if let (Ok(rows), Ok(cols)) = (r.parse::<usize>(), c.parse::<usize>()) {
                    if rows >= 4 && cols >= 20 {
                        return (rows, cols);
                    }
                }
            }
        }
    }
    let rows = std::env::var("LINES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(24);
    let cols = std::env::var("COLUMNS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(80);
    (rows.max(4), cols.max(20))
}

fn scroll_bottom(rows: usize) -> usize {
    let hud_h = HUD_HEIGHT.load(Ordering::SeqCst).max(1);
    rows.saturating_sub(hud_h + 1).max(1)
}

fn hud_init() {
    if !io::stdout().is_terminal() {
        return;
    }
    let (rows, _) = term_size();
    HUD_HEIGHT.store(1, Ordering::SeqCst);
    let bot = scroll_bottom(rows);
    let mut o = io::stdout().lock();
    let _ = write!(
        o,
        "\x1b[1;{bot}r\x1b[{};1H\x1b[2K\x1b[{rows};1H\x1b[2K> ",
        rows - 1
    );
    let _ = o.flush();
    HUD_READY.store(true, Ordering::SeqCst);
}

fn hud_draw(summary: &str) {
    if !HUD_READY.load(Ordering::SeqCst) {
        return;
    }
    let (rows, cols) = term_size();
    let width = cols.max(1);
    let chars: Vec<char> = summary.chars().collect();
    let lines: Vec<String> = if chars.is_empty() {
        vec!["chua co item".to_string()]
    } else {
        chars.chunks(width).map(|c| c.iter().collect()).collect()
    };
    let hud_h = lines.len().max(1).min(4);
    HUD_HEIGHT.store(hud_h, Ordering::SeqCst);
    let bot = scroll_bottom(rows);

    let mut o = io::stdout().lock();
    let _ = write!(o, "\x1b7\x1b[1;{bot}r");
    for (i, line) in lines.iter().rev().take(hud_h).enumerate() {
        let r = rows - 1 - i;
        let _ = write!(o, "\x1b[{r};1H\x1b[2K\x1b[36m{line}\x1b[0m");
    }
    let _ = write!(o, "\x1b[{rows};1H\x1b[2K> \x1b8");
    let _ = o.flush();
}

fn hud_prompt() {
    if !HUD_READY.load(Ordering::SeqCst) {
        return;
    }
    let (rows, _) = term_size();
    let mut o = io::stdout().lock();
    let _ = write!(o, "\x1b[{rows};1H\x1b[2K> ");
    let _ = o.flush();
}

fn hud_restore() {
    if !HUD_READY.load(Ordering::SeqCst) {
        return;
    }
    let (rows, _) = term_size();
    let mut o = io::stdout().lock();
    let _ = write!(o, "\x1b[r\x1b[{rows};1H\n");
    let _ = o.flush();
    HUD_READY.store(false, Ordering::SeqCst);
}

fn log(m: &str) {
    let mut o = io::stdout().lock();
    if HUD_READY.load(Ordering::SeqCst) {
        let (rows, _) = term_size();
        let bot = scroll_bottom(rows);
        let _ = write!(o, "\x1b7\x1b[{bot};1H\n{m}\x1b8");
        let _ = o.flush();
    } else {
        let _ = writeln!(o, "{m}");
    }
}

// ---------- config ----------
struct Cfg(Value);
impl Cfg {
    fn s<'a>(&'a self, p: &str, d: &'a str) -> &'a str {
        self.0.pointer(p).and_then(Value::as_str).unwrap_or(d)
    }
    fn n(&self, p: &str, d: f64) -> f64 {
        self.0.pointer(p).and_then(Value::as_f64).unwrap_or(d)
    }
    fn u(&self, p: &str, d: u64) -> u64 {
        self.n(p, d as f64) as u64
    }
    fn b(&self, p: &str, d: bool) -> bool {
        self.0.pointer(p).and_then(Value::as_bool).unwrap_or(d)
    }
    fn xyz(&self, p: &str) -> Option<[i32; 3]> {
        let v = self.0.pointer(p)?;
        let f = |k| v.get(k).and_then(Value::as_f64).map(|x| x.floor() as i32);
        Some([f("x")?, f("y")?, f("z")?])
    }
}

fn connect(addr: &str) -> io::Result<TcpStream> {
    let mut last = err("không phân giải được địa chỉ");
    for a in addr.to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, ms(10000)) {
            Ok(s) => {
                s.set_read_timeout(Some(ms(30000)))?;
                s.set_write_timeout(Some(ms(10000)))?;
                return Ok(s);
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ---------- chat ----------
fn flat(v: &Value, out: &mut String) {
    match v {
        Value::String(s) => out.push_str(s),
        Value::Array(a) => a.iter().for_each(|x| flat(x, out)),
        Value::Object(o) => {
            if let Some(t) = o.get("text") {
                flat(t, out);
            }
            if let Some(t) = o.get("translate").and_then(Value::as_str) {
                out.push_str(t);
                out.push(' ');
            }
            if let Some(w) = o.get("with") {
                flat(w, out);
            }
            if let Some(e) = o.get("extra") {
                flat(e, out);
            }
        }
        _ => {}
    }
}

/// JSON chat (hoặc chuỗi thường) -> text đã bỏ mã màu
fn plain(s: &str) -> String {
    let mut t = String::new();
    match serde_json::from_str::<Value>(s) {
        Ok(v) => flat(&v, &mut t),
        Err(_) => t.push_str(s),
    }
    let mut skip = false;
    t.chars()
        .filter(|&c| {
            if skip {
                skip = false;
                return false;
            }
            if c == '§' {
                skip = true;
                return false;
            }
            true
        })
        .collect()
}

// ---------- GUI ----------
#[derive(Clone)]
struct Item {
    id: i32,
    count: i8,
    name: String,
    eff: i64,
}
impl Item {
    fn kind(&self) -> &'static str {
        static T: &str = include_str!("items.txt");
        T.lines().nth(self.id as usize).unwrap_or("?")
    }
}
fn slot(r: &mut R) -> io::Result<Option<Item>> {
    if r.u8()? == 0 {
        return Ok(None);
    }
    let (id, count, tag) = (r.var()?, r.i8()?, r.nbt()?);
    let name = tag
        .get("display")
        .and_then(|d| d.get("Name"))
        .and_then(Nbt::str)
        .map(plain)
        .unwrap_or_default();
    let mut eff = 0;
    if let Some(Nbt::List(l)) = tag.get("Enchantments") {
        for e in l {
            if e.get("id").and_then(Nbt::str) == Some("minecraft:efficiency") {
                eff = e.get("lvl").and_then(Nbt::num).unwrap_or(0);
            }
        }
    }
    Ok(Some(Item {
        id,
        count,
        name,
        eff,
    }))
}
struct Window {
    id: u8,
    state: i32,
    title: String,
    slots: Vec<Option<Item>>,
    dump_at: Option<Instant>,
}
impl Window {
    fn size(&self) -> usize {
        self.slots.len().saturating_sub(36)
    }
    fn ready(&self) -> bool {
        self.slots.iter().take(self.size()).any(Option::is_some)
    }
    fn dump(&self, glass: bool) {
        let mut lines = Vec::new();
        for (i, it) in self.slots.iter().take(self.size()).enumerate() {
            let Some(it) = it else { continue };
            if !glass && it.kind().contains("stained_glass_pane") {
                continue;
            }
            let label = if it.name.is_empty() {
                it.kind()
            } else {
                &it.name
            };
            lines.push(format!("  [{i}] {} x{} — \"{label}\"", it.kind(), it.count));
        }
        log(&format!(
            "[GUI] Mở \"{}\" (id={}, slots={}, items={})",
            self.title,
            self.id,
            self.size(),
            lines.len()
        ));
        lines.iter().for_each(|l| log(l));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Idle,
    Spawned,
    LoginWait,
    Win1,
    Win2,
    Arrive,
    Mining,
}

struct Dig {
    pos: [i32; 3],
    done: Instant,
    swing: Instant,
}

struct Bot<'a> {
    cfg: &'a mut Cfg,
    stats: &'a mut Stats,
    net: TcpStream,
    threshold: i32,
    world: World,
    pos: [f64; 3],
    look: (f32, f32),
    on_ground: bool,
    spawned: bool,
    eid: i32,
    haste: i8,
    fatigue: i8,
    win: Option<Window>,
    inv: Vec<Option<Item>>,
    held: usize,
    step: Step,
    at: Instant,
    deadline: Instant,
    clicked: u8,
    dig: Option<Dig>,
    queue: Vec<[i32; 3]>,
    seq: i32,
    last_move: Instant,
}

impl Bot<'_> {
    fn send(&mut self, p: W) -> io::Result<()> {
        send(&mut self.net, &p.0, self.threshold)
    }

    fn chat(&mut self, text: &str) -> io::Result<()> {
        let (id, body) = match text.strip_prefix('/') {
            Some(c) => (0x04, c),
            None => (0x05, text),
        };
        let body: String = body.chars().take(256).collect();
        let p = W::new(id)
            .str(&body)
            .i64(now_ms() as i64)
            .i64(0)
            .var(0)
            .bool(false)
            .var(0)
            .bool(false);
        self.send(p)
    }

    fn send_pos(&mut self) -> io::Result<()> {
        self.last_move = Instant::now();
        let p = W::new(0x15)
            .f64(self.pos[0])
            .f64(self.pos[1])
            .f64(self.pos[2])
            .f32(self.look.0)
            .f32(self.look.1)
            .bool(self.on_ground);
        self.send(p)
    }

    fn cancel_dig(&mut self) {
        self.queue.clear();
        if let Some(d) = self.dig.take() {
            let _ = self.dig_packet(1, d.pos);
        }
    }

    fn sync(&mut self) -> io::Result<()> {
        if !self.stats.enabled {
            return Ok(());
        }
        self.stats.sync();
        Ok(())
    }

    fn packet(&mut self, buf: &[u8]) -> io::Result<()> {
        let mut r = R::new(buf);
        match r.var()? {
            0x20 => {
                let id = r.i64()?;
                self.send(W::new(0x12).i64(id))?;
            }
            0x2f => {
                let id = r.i32()?;
                self.send(W::new(0x20).raw(&id.to_be_bytes()))?;
            }
            0x25 => {
                self.eid = r.i32()?;
                self.world.clear();
                self.win = None;
                self.dig = None;
                self.haste = 0;
                self.fatigue = 0;
                let brand = W::new(0x0d).str("minecraft:brand").str("vanilla");
                self.send(brand)?;
                let s = W::new(0x08)
                    .str("vi_vn")
                    .u8(2)
                    .var(0)
                    .bool(true)
                    .u8(127)
                    .var(1)
                    .bool(false)
                    .bool(true);
                self.send(s)?;
            }
            0x3e => {
                log("[BOT] Đã chuyển server / respawn!");
                self.world.clear();
                self.win = None;
                self.dig = None;
                if self.step == Step::Mining {
                    self.begin_mining();
                }
            }
            0x39 => {
                let p = [r.f64()?, r.f64()?, r.f64()?];
                let (yaw, pitch, flags, tp) = (r.f32()?, r.f32()?, r.u8()?, r.var()?);
                for i in 0..3 {
                    self.pos[i] = if flags & (1 << i) != 0 {
                        self.pos[i] + p[i]
                    } else {
                        p[i]
                    };
                }
                self.look = (
                    if flags & 8 != 0 {
                        self.look.0 + yaw
                    } else {
                        yaw
                    },
                    if flags & 16 != 0 {
                        self.look.1 + pitch
                    } else {
                        pitch
                    },
                );
                self.send(W::new(0x00).var(tp))?;
                self.send_pos()?;
                if !self.spawned {
                    self.spawned = true;
                    log("[BOT] Đã spawn vào lobby.");
                    self.step = Step::Spawned;
                    self.at = Instant::now() + ms(1500);
                }
            }
            0x55 => {
                if r.f32()? <= 0.0 {
                    self.send(W::new(0x07).var(0))?;
                }
            }
            0x19 => log(&format!("[KICK] {}", plain(&r.str()?))),
            0x62 => {
                let s = plain(&r.str()?);
                self.message(&s);
            }
            0x33 => {
                if r.u8()? != 0 {
                    let n = r.var()? as usize;
                    r.take(n)?;
                }
                r.take(16)?;
                let n = r.var()? as usize;
                r.take(n)?;
                let s = r.str()?;
                self.message(&plain(&s));
            }
            0x21 => {
                let (x, z) = (r.i32()?, r.i32()?);
                let near = self
                    .targets()
                    .iter()
                    .any(|t| (x - (t[0] >> 4)).abs() <= 1 && (z - (t[2] >> 4)).abs() <= 1);
                if near {
                    r.nbt()?;
                    let n = r.var()? as usize;
                    self.world.load(x, z, r.take(n)?)?;
                }
            }
            0x1c => {
                let (x, z) = (r.i32()?, r.i32()?);
                self.world.unload(x, z);
            }
            0x09 => {
                let p = r.pos()?;
                let s = r.var()?;
                self.world.set(p, s as u32);
            }
            0x40 => {
                let v = r.i64()?;
                let (cx, cz, cy) = (
                    (v >> 42) as i32,
                    (v << 22 >> 42) as i32,
                    (v << 44 >> 44) as i32,
                );
                r.u8()?;
                for _ in 0..r.var()? {
                    let (mut rec, mut sh) = (0u64, 0);
                    loop {
                        let b = r.u8()?;
                        rec |= ((b & 0x7F) as u64) << sh;
                        sh += 7;
                        if b & 0x80 == 0 || sh >= 63 {
                            break;
                        }
                    }
                    let l = (rec & 0xFFF) as i32;
                    let p = [
                        cx * 16 + (l >> 8),
                        cy * 16 + (l & 15),
                        cz * 16 + ((l >> 4) & 15),
                    ];
                    self.world.set(p, (rec >> 12) as u32);
                }
            }
            0x2d => {
                let (id, _type, title) = (r.var()? as u8, r.var()?, plain(&r.str()?));
                self.cancel_dig();
                self.win = Some(Window {
                    id,
                    state: 0,
                    title,
                    slots: Vec::new(),
                    dump_at: None,
                });
            }
            0x10 => {
                if self.win.take().is_some() {
                    log("[GUI] Đã đóng GUI");
                }
            }
            0x11 => {
                let (id, state) = (r.u8()?, r.var()?);
                let mut slots = Vec::new();
                for _ in 0..r.var()? {
                    slots.push(slot(&mut r)?);
                }
                if id == 0 {
                    self.inv = slots;
                } else if let Some(w) = self.win.as_mut().filter(|w| w.id == id) {
                    w.state = state;
                    w.slots = slots;
                    w.dump_at.get_or_insert(Instant::now() + ms(500));
                }
            }
            0x13 => {
                let (id, state, i) = (r.i8()?, r.var()?, r.i16()? as usize);
                let it = slot(&mut r)?;
                if id == 0 || id == -2 {
                    let i = if id == -2 {
                        if i < 9 {
                            i + 36
                        } else {
                            i
                        }
                    } else {
                        i
                    };
                    if let Some(s) = self.inv.get_mut(i) {
                        *s = it;
                    }
                } else if let Some(w) = self.win.as_mut().filter(|w| w.id == id as u8) {
                    w.state = state;
                    if let Some(s) = w.slots.get_mut(i) {
                        *s = it;
                    }
                }
            }
            0x4a => self.held = r.u8()? as usize,
            0x69 => {
                if r.var()? == self.eid {
                    let (e, amp) = (r.var()?, r.i8()?);
                    if e == 3 {
                        self.haste = amp + 1;
                    }
                    if e == 4 {
                        self.fatigue = amp + 1;
                    }
                }
            }
            0x3c => {
                if r.var()? == self.eid {
                    let e = r.var()?;
                    if e == 3 {
                        self.haste = 0;
                    }
                    if e == 4 {
                        self.fatigue = 0;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn message(&mut self, s: &str) {
        if s.trim().is_empty() {
            return;
        }
        if self.stats.enabled && self.stats.parse(s) {
            self.stats.save();
            return;
        }
        log(s);
    }

    // ----- đào -----
    fn begin_mining(&mut self) {
        self.cancel_dig();
        if self.cfg.b("/autoMine/enabled", false) && self.cfg.xyz("/autoMine/targetBlock").is_some()
        {
            self.step = Step::Arrive;
            self.at = Instant::now() + ms(1000);
            self.deadline = Instant::now() + ms(self.cfg.u("/autoMine/joinTimeoutMs", 25000));
        } else {
            self.step = Step::Idle;
        }
    }

    fn arrived(&self) -> bool {
        let Some(s) = self.cfg.xyz("/autoMine/standPos") else {
            return false;
        };
        let t = self.cfg.n("/autoMine/positionTolerance", 1.2);
        (self.pos[0] - s[0] as f64 - 0.5).abs() <= t
            && (self.pos[1] - s[1] as f64).abs() <= t + 0.6
            && (self.pos[2] - s[2] as f64 - 0.5).abs() <= t
    }

    fn mineable(&self, p: [i32; 3]) -> Option<Block> {
        let b = block_info(self.world.get(p)?);
        if matches!(b.name, "air" | "cave_air" | "void_air")
            || b.hardness < 0.0
            || self.ignored(b.name)
        {
            return None;
        }
        (self.dist(p) <= self.cfg.n("/autoMine/maxReach", 4.5)).then_some(b)
    }
    fn ignored(&self, name: &str) -> bool {
        self.cfg
            .0
            .pointer("/autoMine/ignoreBlocks")
            .and_then(Value::as_array)
            .map_or(false, |a| {
                a.iter()
                    .any(|v| v.as_str().map_or(false, |s| s.eq_ignore_ascii_case(name)))
            })
    }
    fn dist(&self, p: [i32; 3]) -> f64 {
        (0..3)
            .map(|i| (p[i] as f64 + 0.5 - self.pos[i]).powi(2))
            .sum::<f64>()
            .sqrt()
    }

    fn behind(&self) -> Vec<[i32; 3]> {
        let Some(t) = self.cfg.xyz("/autoMine/targetBlock") else {
            return vec![];
        };
        let flat = self.cfg.b("/autoMine/horizontalOnly", true);
        let eye = self.cfg.s("/autoMine/behindScanMode", "") == "eye";
        let origin = match self.cfg.xyz("/autoMine/standPos") {
            Some(s) if !eye => [s[0] as f64 + 0.5, s[1] as f64 + 1.5, s[2] as f64 + 0.5],
            _ => [self.pos[0], self.pos[1] + 1.8, self.pos[2]],
        };
        let mut d = [0.0; 3];
        for i in 0..3 {
            d[i] = t[i] as f64 + 0.5 - origin[i];
        }
        if flat {
            d[1] = 0.0;
        }
        if eye {
            let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if len > 0.0 {
                d.iter_mut().for_each(|v| *v /= len);
            } else {
                d = [-1.0, 0.0, 0.0];
            }
        } else {
            let (ax, az) = (d[0].abs(), d[2].abs());
            let sg = |v: f64| {
                if v > 0.0 {
                    1.0
                } else if v < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            };
            let (mut x, mut z) = (sg(d[0]), sg(d[2]));
            if ax > az * 2.0 {
                z = 0.0
            } else if az > ax * 2.0 {
                x = 0.0
            }
            d = [if x == 0.0 { -1.0 } else { x }, 0.0, z];
        }
        let primary = self.world.get(t).map(|s| block_info(s).name);
        let same = self.cfg.b("/autoMine/sameTypeOnly", false);
        let mut out = Vec::new();
        for i in 1..=self.cfg.u("/autoMine/behindScanDepth", 4).max(1) {
            let mut p = [0; 3];
            for k in 0..3 {
                p[k] = (t[k] as f64 + d[k] * i as f64 + 0.5).floor() as i32;
            }
            if self.dist(p) > self.cfg.n("/autoMine/maxReach", 4.5) + 0.5 {
                break;
            }
            let Some(st) = self.world.get(p) else {
                continue;
            };
            let name = block_info(st).name;
            if name == "bedrock" || name == "barrier" {
                break;
            }
            if p == t || out.contains(&p) || (same && primary.map_or(false, |n| n != name)) {
                continue;
            }
            out.push(p);
        }
        out
    }

    fn targets(&self) -> Vec<[i32; 3]> {
        let mut out: Vec<[i32; 3]> = self.cfg.xyz("/autoMine/targetBlock").into_iter().collect();
        for v in self
            .cfg
            .0
            .pointer("/autoMine/extraTargets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let f = |k: &str| v.get(k).and_then(Value::as_f64).map(|x| x.floor() as i32);
            if let (Some(x), Some(y), Some(z)) = (f("x"), f("y"), f("z")) {
                out.push([x, y, z]);
            }
        }
        out
    }

    fn cluster(&self) -> Vec<[i32; 3]> {
        let max = self.cfg.u("/autoMine/maxTargets", 4).max(1) as usize;
        let dflt = if self.cfg.0.pointer("/autoMine/digBehindAfterPrimary") == Some(&Value::Bool(false))
        {
            "fallback"
        } else {
            "always"
        };
        let mode = self.cfg.s("/autoMine/behindMode", dflt).to_ascii_lowercase();
        let mut out = Vec::new();
        let push = |out: &mut Vec<[i32; 3]>, p| {
            if out.len() < max && !out.contains(&p) && self.mineable(p).is_some() {
                out.push(p);
            }
        };
        for p in self.targets() {
            push(&mut out, p);
        }
        if mode == "always" || (mode == "fallback" && out.is_empty()) {
            for p in self.behind() {
                push(&mut out, p);
            }
        }
        out
    }

    fn dig_ticks(&self, b: &Block) -> u64 {
        let item = self.inv.get(36 + self.held).and_then(Option::as_ref);
        let kind = item.map_or("", Item::kind);
        let (mat, tool) = kind.split_once('_').unwrap_or(("", ""));
        let (mut speed, tier) = match mat {
            "wooden" => (2.0, 0),
            "stone" => (4.0, 1),
            "iron" => (6.0, 2),
            "diamond" => (8.0, 3),
            "netherite" => (9.0, 4),
            "golden" => (12.0, 0),
            _ => (1.0, -1),
        };
        let right = matches!(
            (b.tool, tool),
            ('p', "pickaxe") | ('a', "axe") | ('s', "shovel") | ('h', "hoe")
        );
        if !right {
            speed = 1.0;
        }
        if speed > 1.0 {
            let e = item.map_or(0, |i| i.eff) as f64;
            if e > 0.0 {
                speed += e * e + 1.0;
            }
        }
        speed *= 1.0 + 0.2 * self.haste as f64;
        if self.fatigue > 0 {
            speed *= 0.3f64.powi(self.fatigue.min(4) as i32);
        }
        if !self.on_ground {
            speed /= 5.0;
        }
        let harvest = b.need < 0 || (right && tier >= b.need as i32);
        let dmg = speed / b.hardness.max(0.0001) as f64 / if harvest { 30.0 } else { 100.0 };
        if dmg >= 1.0 {
            0
        } else {
            (1.0 / dmg).ceil() as u64
        }
    }

    fn eye(&self) -> [f64; 3] {
        match self.cfg.xyz("/autoMine/standPos") {
            Some(s) if self.arrived() => [s[0] as f64 + 0.5, self.pos[1] + 1.62, s[2] as f64 + 0.5],
            _ => [self.pos[0], self.pos[1] + 1.62, self.pos[2]],
        }
    }

    fn aim(&mut self, p: [i32; 3]) -> io::Result<()> {
        let e = self.eye();
        let d = [
            p[0] as f64 + 0.5 - e[0],
            p[1] as f64 + 0.5 - e[1],
            p[2] as f64 + 0.5 - e[2],
        ];
        let yaw = (-d[0]).atan2(d[2]).to_degrees() as f32;
        let pitch = (-d[1]).atan2(d[0].hypot(d[2])).to_degrees() as f32;
        self.look = (yaw, pitch);
        self.send_pos()
    }

    fn dig_packet(&mut self, status: i32, p: [i32; 3]) -> io::Result<()> {
        let d = [
            self.pos[0] - p[0] as f64 - 0.5,
            self.pos[1] + 1.62 - p[1] as f64 - 0.5,
            self.pos[2] - p[2] as f64 - 0.5,
        ];
        let (a, b, c) = (d[0].abs(), d[1].abs(), d[2].abs());
        let face = if b >= a && b >= c {
            if d[1] > 0.0 {
                1
            } else {
                0
            }
        } else if a >= c {
            if d[0] > 0.0 {
                5
            } else {
                4
            }
        } else if d[2] > 0.0 {
            3
        } else {
            2
        };
        self.seq += 1;
        let pk = W::new(0x1d).var(status).pos(p).u8(face).var(self.seq);
        self.send(pk)
    }

    fn mine_tick(&mut self) -> io::Result<()> {
        let now = Instant::now();
        if self.win.is_some() {
            return Ok(());
        }
        let hold = self.cfg.b("/autoMine/holdDig", true);
        if let Some((p, done, swing)) = self.dig.as_ref().map(|d| (d.pos, d.done, d.swing)) {
            if now >= done {
                self.dig = None;
                self.dig_packet(2, p)?;
                self.world.set(p, 0);
                self.at = if hold {
                    now
                } else {
                    now + ms(self.cfg.u("/autoMine/swingIntervalMs", 250))
                };
            } else if self.mineable(p).is_none() {
                self.cancel_dig();
            } else if now >= swing {
                if let Some(d) = &mut self.dig {
                    d.swing = now + ms(300);
                }
                self.send(W::new(0x2f).var(0))?;
            }
            return Ok(());
        }
        if now < self.at {
            return Ok(());
        }
        if self.queue.is_empty() {
            self.queue = self.cluster();
            self.queue.reverse();
        }
        let Some(p) = self.queue.pop() else {
            self.at = now + ms(self.cfg.u("/autoMine/swingIntervalMs", 250));
            return Ok(());
        };
        let Some(b) = self.mineable(p) else {
            return Ok(());
        };
        let ticks = self.dig_ticks(&b);
        self.aim(p)?;
        self.dig_packet(0, p)?;
        self.send(W::new(0x2f).var(0))?;
        if ticks == 0 {
            self.world.set(p, 0);
            let gap = if hold {
                50
            } else {
                self.cfg.u("/autoMine/swingIntervalMs", 250).max(50)
            };
            self.at = now + ms(gap);
        } else {
            self.dig = Some(Dig {
                pos: p,
                done: now + ms(ticks * 50 + 50),
                swing: now + ms(300),
            });
        }
        Ok(())
    }

    fn gravity(&mut self) -> io::Result<()> {
        let x = self.pos[0].floor() as i32;
        let z = self.pos[2].floor() as i32;
        let below = [x, (self.pos[1] - 0.01).floor() as i32, z];
        let Some(s) = self.world.get(below) else {
            return Ok(());
        };
        if matches!(block_info(s).name, "air" | "cave_air" | "void_air") {
            self.on_ground = false;
            if self.pos[1] > -64.0 {
                self.pos[1] = (self.pos[1] - 0.5).max(below[1] as f64);
                self.send_pos()?;
            }
        } else {
            self.on_ground = true;
        }
        Ok(())
    }

    fn click(&mut self, slot_key: &str, btn_key: &str, def: u64, label: &str) -> io::Result<bool> {
        let n = self.cfg.u(slot_key, def) as usize;
        let btn = self.cfg.u(btn_key, 0) as u8;
        let Some(w) = &self.win else {
            return Ok(false);
        };
        let Some(Some(it)) = w.slots.get(n) else {
            log(&format!("[ERR] Slot {n} trống trong {label}"));
            return Ok(false);
        };
        log(&format!(
            "[BOT] Click (btn={btn}) slot {n} ({})",
            if it.name.is_empty() {
                it.kind()
            } else {
                &it.name
            }
        ));
        let p = W::new(0x0b)
            .u8(w.id)
            .var(w.state)
            .i16(n as i16)
            .u8(btn)
            .var(0)
            .var(0)
            .bool(false);
        self.clicked = w.id;
        self.send(p)?;
        Ok(true)
    }

    fn tick(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let glass = self.cfg.b("/dumpGlass", false);
        if let Some(w) = &mut self.win {
            if w.dump_at.map_or(false, |t| now >= t) && w.ready() {
                w.dump(glass);
                w.dump_at = Some(now + ms(86_400_000));
            }
        }
        if self.spawned && now.duration_since(self.last_move) >= ms(50) {
            self.gravity()?;
            if now.duration_since(self.last_move) >= ms(1000) {
                self.send_pos()?;
            }
        }
        let click_delay = ms(self.cfg.u("/guiClickDelayMs", 800));
        match self.step {
            Step::Spawned if now >= self.at => {
                log("[BOT] Gửi /login...");
                let c = format!("/login {}", self.cfg.s("/password", ""));
                self.chat(&c)?;
                let (a, b) = (
                    self.cfg.u("/loginDelayMinMs", 5000),
                    self.cfg.u("/loginDelayMaxMs", 6000),
                );
                let d = a + now_ms() % (b.saturating_sub(a) + 1);
                log(&format!(
                    "[BOT] Đợi {:.2}s trước khi mở /menu...",
                    d as f64 / 1000.0
                ));
                self.step = Step::LoginWait;
                self.at = now + ms(d);
            }
            Step::LoginWait if now >= self.at => {
                self.win = None;
                self.chat("/menu")?;
                self.step = Step::Win1;
                self.deadline = now + ms(20000);
                self.at = now;
            }
            Step::Win1 | Step::Win2 => {
                let first = self.step == Step::Win1;
                let fresh = self
                    .win
                    .as_ref()
                    .map_or(false, |w| w.ready() && (first || w.id != self.clicked));
                if !fresh {
                    self.at = now + click_delay;
                    if now >= self.deadline {
                        log("[ERR] Hết thời gian chờ mở GUI");
                        self.step = Step::Idle;
                    }
                } else if now >= self.at {
                    let ok = if first {
                        self.click("/menuSlot", "/menuMouseButton", 11, "GUI 1")?
                    } else {
                        self.click("/targetSlot", "/targetMouseButton", 14, "GUI 2")?
                    };
                    if !ok {
                        self.step = Step::Idle;
                    } else if first {
                        self.step = Step::Win2;
                        self.deadline = now + ms(20000);
                    } else {
                        log("[BOT] Đang vào Skyblock...");
                        self.begin_mining();
                    }
                }
            }
            Step::Arrive if now >= self.at && (self.arrived() || now >= self.deadline) => {
                log(&format!(
                    "[MINE] {} ({:.1}, {:.1}, {:.1}). Bắt đầu đào.",
                    if self.arrived() {
                        "Đã đứng tại đảo"
                    } else {
                        "Chưa tới đúng toạ độ, vẫn thử ở"
                    },
                    self.pos[0],
                    self.pos[1],
                    self.pos[2]
                ));
                self.step = Step::Mining;
            }
            Step::Mining => self.mine_tick()?,
            _ => {}
        }
        Ok(())
    }

    fn command(&mut self, line: &str) -> io::Result<bool> {
        let cmd = line.trim();
        match cmd {
            "" => {}
            ".quit" | ".exit" => return Ok(true),
            ".help" => {
                log("[console] .mine | .stopmine | .stats | .sync | .rescan | .behind <off|fallback|always> | .help | .exit");
                hud_draw(&self.stats.summary());
            }
            ".mine" => {
                self.begin_mining();
                log("[console] Da bat dau dao.");
            }
            ".stopmine" => {
                self.step = Step::Idle;
                self.cancel_dig();
                log("[console] Da dung dao.");
            }
            ".stats" => {
                log(&format!(
                    "[console] {} | {}",
                    self.stats.report(),
                    self.stats.summary()
                ));
            }
            ".sync" => {
                self.sync()?;
                log("[console] Da luu & dong bo stats.");
            }
            ".rescan" => {
                log(&format!("[console] behind: {:?}", self.behind()));
            }
            l if l.starts_with(".behind ") => {
                let m = l[8..].trim().to_ascii_lowercase();
                if ["off", "fallback", "always"].contains(&m.as_str())
                    && self.cfg.0["autoMine"].is_object()
                {
                    self.cfg.0["autoMine"]["behindMode"] = json!(m);
                    self.cancel_dig();
                    log(&format!("[console] behindMode -> {m}"));
                } else {
                    log("[console] Dung: .behind <off|fallback|always>");
                }
            }
            l => {
                self.chat(l)?;
                log(&format!("[console] > {l}"));
            }
        }
        hud_prompt();
        Ok(false)
    }
}

// ---------- kết nối ----------
fn session(
    cfg: &mut Cfg,
    stats: &mut Stats,
    rx: &Receiver<Ev>,
    tx: &SyncSender<Ev>,
    next_sync: &mut Instant,
) -> io::Result<bool> {
    let host = cfg.s("/host", "localhost").to_string();
    let port = cfg.u("/port", 25565) as u16;
    let user = cfg.s("/username", "jokhehe").to_string();
    log(&format!(
        "[BOT] Đang kết nối {host}:{port} (1.19.2) as {user}..."
    ));
    let mut net = connect(&format!("{host}:{port}"))?;
    net.set_nodelay(true)?;
    let mut threshold = -1;
    send(
        &mut net,
        &W::new(0)
            .var(760)
            .str(&host)
            .i16(port as i16)
            .var(2)
            .0,
        threshold,
    )?;
    send(
        &mut net,
        &W::new(0).str(&user).bool(false).bool(false).0,
        threshold,
    )?;
    loop {
        let p = recv(&mut net, threshold)?;
        let mut r = R::new(&p);
        match r.var()? {
            0 => return Err(err(&format!("bị từ chối: {}", plain(&r.str()?)))),
            1 => return Err(err("server bật online-mode, bot chỉ hỗ trợ offline")),
            2 => break,
            3 => threshold = r.var()?,
            4 => {
                let id = r.var()?;
                send(&mut net, &W::new(2).var(id).bool(false).0, threshold)?;
            }
            _ => return Err(err("gói login lạ")),
        }
    }

    let mut rd = io::BufReader::with_capacity(4096, net.try_clone()?);
    let t = tx.clone();
    std::thread::Builder::new()
        .stack_size(128 * 1024)
        .spawn(move || loop {
            match recv(&mut rd, threshold) {
                Ok(p) => {
                    if t.send(Ev::Packet(p)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    let _ = t.send(Ev::Closed(e.to_string()));
                    break;
                }
            }
        })?;

    let now = Instant::now();
    let mut bot = Bot {
        cfg,
        stats,
        net,
        threshold,
        world: World::default(),
        pos: [0.0; 3],
        look: (0.0, 0.0),
        on_ground: true,
        spawned: false,
        eid: 0,
        haste: 0,
        fatigue: 0,
        win: None,
        inv: Vec::new(),
        held: 0,
        step: Step::Idle,
        at: now,
        deadline: now,
        clicked: 0,
        dig: None,
        queue: Vec::new(),
        seq: 0,
        last_move: now,
    };
    let result = loop {
        let r = match rx.recv_timeout(ms(50)) {
            Ok(Ev::Packet(p)) => bot.packet(&p).map(|_| false),
            Ok(Ev::Line(l)) => bot.command(&l),
            Ok(Ev::Closed(why)) => return Err(err(&why)),
            Err(RecvTimeoutError::Timeout) => Ok(false),
            Err(RecvTimeoutError::Disconnected) => Ok(true),
        };
        match r.and_then(|q| bot.tick().map(|_| q)) {
            Ok(false) => {}
            other => break other,
        }
        if bot.stats.enabled && Instant::now() >= *next_sync {
            *next_sync = Instant::now() + ms(bot.cfg.u("/stats/syncIntervalMs", 300000).max(1000));
            if let Err(e) = bot.sync() {
                break Err(e);
            }
        }
    };
    bot.cancel_dig();
    let _ = bot.net.shutdown(std::net::Shutdown::Both);
    if !matches!(result, Ok(true)) {
        while let Ok(ev) = rx.recv() {
            if matches!(ev, Ev::Closed(_)) {
                break;
            }
        }
    }
    result
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "config.json".into());
    let mut cfg = match std::fs::read_to_string(&path)
        .map_err(|e| e.to_string())
        .and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string()))
    {
        Ok(v) => Cfg(v),
        Err(e) => {
            eprintln!("Không đọc được {path}: {e}");
            std::process::exit(1)
        }
    };
    let mut stats = Stats::new(&cfg);
    hud_init();
    hud_draw(&stats.summary());
    hud_prompt();

    let (tx, rx) = sync_channel(32);
    let t = tx.clone();
    let _ = std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(move || {
            for line in io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if t.send(Ev::Line(line)).is_err() {
                    break;
                }
            }
        });
    let mut next_sync = Instant::now() + ms(cfg.u("/stats/syncIntervalMs", 300000));
    loop {
        match session(&mut cfg, &mut stats, &rx, &tx, &mut next_sync) {
            Ok(true) => break,
            Ok(false) => {}
            Err(e) => log(&format!("[END] Mất kết nối: {e}")),
        }
        if !cfg.b("/autoReconnect", false) {
            break;
        }
        let wait = cfg.u("/reconnectDelayMs", 8000);
        log(&format!("[BOT] Thử kết nối lại sau {}s...", wait / 1000));
        std::thread::sleep(ms(wait));
    }
    stats.save();
    hud_restore();
}