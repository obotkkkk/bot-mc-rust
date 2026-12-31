//! Mã hoá/giải mã gói tin Minecraft + NBT tối giản.
use std::io::{self, Read, Write};

pub fn err(m: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m.to_string())
}

/// Bộ ghi packet
pub struct W(pub Vec<u8>);
impl W {
    pub fn new(id: i32) -> W { W(Vec::with_capacity(48)).var(id) }
    pub fn var(mut self, v: i32) -> W { put_var(&mut self.0, v); self }
    pub fn raw(mut self, b: &[u8]) -> W { self.0.extend_from_slice(b); self }
    pub fn u8(self, v: u8) -> W { self.raw(&[v]) }
    pub fn bool(self, v: bool) -> W { self.u8(v as u8) }
    pub fn i16(self, v: i16) -> W { self.raw(&v.to_be_bytes()) }
    pub fn i64(self, v: i64) -> W { self.raw(&v.to_be_bytes()) }
    pub fn f32(self, v: f32) -> W { self.raw(&v.to_be_bytes()) }
    pub fn f64(self, v: f64) -> W { self.raw(&v.to_be_bytes()) }
    pub fn str(self, s: &str) -> W { self.var(s.len() as i32).raw(s.as_bytes()) }
    pub fn pos(self, p: [i32; 3]) -> W {
        self.i64(((p[0] as i64 & 0x3FF_FFFF) << 38) | ((p[2] as i64 & 0x3FF_FFFF) << 12) | (p[1] as i64 & 0xFFF))
    }
}

pub fn put_var(out: &mut Vec<u8>, v: i32) {
    let mut u = v as u32;
    loop {
        if u < 0x80 { out.push(u as u8); return; }
        out.push((u as u8 & 0x7F) | 0x80);
        u >>= 7;
    }
}

fn read_var(s: &mut impl Read) -> io::Result<i32> {
    let mut v = 0u32;
    for i in 0..5 {
        let mut b = [0u8];
        s.read_exact(&mut b)?;
        v |= ((b[0] & 0x7F) as u32) << (7 * i);
        if b[0] & 0x80 == 0 { return Ok(v as i32); }
    }
    Err(err("varint quá dài"))
}

pub fn send(s: &mut impl Write, data: &[u8], threshold: i32) -> io::Result<()> {
    let mut body = Vec::with_capacity(data.len() + 4);
    if threshold >= 0 {
        if data.len() >= threshold as usize {
            put_var(&mut body, data.len() as i32);
            body.extend(miniz_oxide::deflate::compress_to_vec_zlib(data, 1));
        } else {
            body.push(0);
            body.extend_from_slice(data);
        }
    } else {
        body.extend_from_slice(data);
    }
    let mut out = Vec::with_capacity(body.len() + 3);
    put_var(&mut out, body.len() as i32);
    out.extend(body);
    s.write_all(&out)
}

pub fn recv(s: &mut impl Read, threshold: i32) -> io::Result<Vec<u8>> {
    let len = read_var(s)? as usize;
    if len > 4 << 20 { return Err(err("packet quá lớn")); }
    let mut buf = vec![0; len];
    s.read_exact(&mut buf)?;
    if threshold < 0 { return Ok(buf); }
    let mut r = R::new(&buf);
    let size = r.var()? as usize;
    if size == 0 { buf.remove(0); return Ok(buf); }
    if size > 8 << 20 { return Err(err("packet giải nén quá lớn")); }
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(r.rest(), size).map_err(|_| err("lỗi zlib"))
}

/// Bộ đọc packet (mọi lỗi thiếu dữ liệu đều trả Err, không panic)
pub struct R<'a>(&'a [u8]);
macro_rules! num {
    ($($n:ident $t:ty),*) => { $(pub fn $n(&mut self) -> io::Result<$t> {
        Ok(<$t>::from_be_bytes(self.take(std::mem::size_of::<$t>())?.try_into().unwrap()))
    })* };
}
impl<'a> R<'a> {
    pub fn new(b: &'a [u8]) -> R<'a> { R(b) }
    pub fn rest(&self) -> &'a [u8] { self.0 }
    pub fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if n > self.0.len() { return Err(err("thiếu dữ liệu")); }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    num!(u8 u8, i8 i8, i16 i16, u16 u16, i32 i32, i64 i64, f32 f32, f64 f64);
    pub fn var(&mut self) -> io::Result<i32> { read_var(&mut self.0) }
    pub fn str(&mut self) -> io::Result<String> {
        let n = self.var()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    pub fn pos(&mut self) -> io::Result<[i32; 3]> {
        let v = self.i64()?;
        Ok([(v >> 38) as i32, (v << 52 >> 52) as i32, (v << 26 >> 38) as i32])
    }
    fn nbt_str(&mut self) -> io::Result<String> {
        let n = self.u16()? as usize;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
    /// NBT có tên gốc; tag 0 = không có
    pub fn nbt(&mut self) -> io::Result<Nbt> {
        let t = self.u8()?;
        if t == 0 { return Ok(Nbt::None); }
        self.nbt_str()?;
        self.nbt_body(t, 0)
    }
    fn nbt_body(&mut self, t: u8, depth: u8) -> io::Result<Nbt> {
        if depth > 32 { return Err(err("NBT quá sâu")); }
        Ok(match t {
            1 => Nbt::Num(self.i8()? as i64),
            2 => Nbt::Num(self.i16()? as i64),
            3 => Nbt::Num(self.i32()? as i64),
            4 => Nbt::Num(self.i64()?),
            5 => { self.take(4)?; Nbt::None }
            6 => { self.take(8)?; Nbt::None }
            7 | 11 | 12 => {
                let n = self.i32()?.max(0) as usize;
                self.take(n.saturating_mul(match t { 7 => 1, 11 => 4, _ => 8 }))?;
                Nbt::None
            }
            8 => Nbt::Str(self.nbt_str()?),
            9 => {
                let et = self.u8()?;
                let n = self.i32()?.max(0);
                let mut v = Vec::new();
                if et != 0 { for _ in 0..n { v.push(self.nbt_body(et, depth + 1)?); } }
                Nbt::List(v)
            }
            10 => {
                let mut v = Vec::new();
                loop {
                    let t = self.u8()?;
                    if t == 0 { break; }
                    let k = self.nbt_str()?;
                    v.push((k, self.nbt_body(t, depth + 1)?));
                }
                Nbt::Map(v)
            }
            _ => return Err(err("NBT lạ")),
        })
    }
}

pub enum Nbt { None, Num(i64), Str(String), List(Vec<Nbt>), Map(Vec<(String, Nbt)>) }
impl Nbt {
    pub fn get(&self, k: &str) -> Option<&Nbt> {
        match self { Nbt::Map(m) => m.iter().find(|e| e.0 == k).map(|e| &e.1), _ => None }
    }
    pub fn str(&self) -> Option<&str> { match self { Nbt::Str(s) => Some(s), _ => None } }
    pub fn num(&self) -> Option<i64> { match self { Nbt::Num(n) => Some(*n), _ => None } }
}
