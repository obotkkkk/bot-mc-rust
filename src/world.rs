//! Chỉ giữ chunk quanh chỗ đào => RAM rất nhỏ.
use crate::proto::R;
use std::{collections::HashMap, io};

pub struct Block { pub name: &'static str, pub hardness: f32, pub tool: char, pub need: i8 }

pub fn block_info(state: u32) -> Block {
    static T: &str = include_str!("blocks.tsv");
    let mut best = "0\tair\t-1\t-\t-1";
    for l in T.lines() {
        if l.split('\t').next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0) > state { break; }
        best = l;
    }
    let mut f = best.split('\t').skip(1);
    Block {
        name: f.next().unwrap_or("air"),
        hardness: f.next().and_then(|s| s.parse().ok()).unwrap_or(-1.0),
        tool: f.next().and_then(|s| s.chars().next()).unwrap_or('-'),
        need: f.next().and_then(|s| s.parse().ok()).unwrap_or(-1),
    }
}

/// Một section 16x16x16 ở dạng nén gốc của server
struct Section { bits: u8, palette: Vec<u32>, data: Vec<u64> }
impl Section {
    fn index(&self, i: usize) -> usize {
        let per = 64 / self.bits as usize;
        (self.data.get(i / per).map_or(0, |v| v >> ((i % per) * self.bits as usize)) & ((1u64 << self.bits) - 1)) as usize
    }
    fn get(&self, i: usize) -> u32 {
        if self.bits == 0 { return self.palette[0]; }
        let v = self.index(i);
        if self.bits > 8 { v as u32 } else { *self.palette.get(v).unwrap_or(&0) }
    }
    /// Đổi 1 block: chuyển sang dạng trực tiếp 15 bit
    fn set(&mut self, i: usize, state: u32) {
        if self.bits != 15 {
            let mut d = vec![0u64; 1024];
            for j in 0..4096 { d[j / 4] |= (self.get(j) as u64) << ((j % 4) * 15); }
            self.bits = 15;
            self.data = d;
            self.palette = Vec::new();
        }
        let sh = (i % 4) * 15;
        self.data[i / 4] = (self.data[i / 4] & !(0x7FFF << sh)) | ((state as u64) << sh);
    }
}

fn container(r: &mut R, max_indirect: u8) -> io::Result<Section> {
    let bits = r.u8()?;
    let mut palette = Vec::new();
    if bits == 0 {
        palette.push(r.var()? as u32);
    } else if bits <= max_indirect {
        for _ in 0..r.var()? { palette.push(r.var()? as u32); }
    }
    let n = r.var()?.max(0) as usize;
    let raw = r.take(n.saturating_mul(8))?;
    let data = raw.chunks_exact(8).map(|c| u64::from_be_bytes(c.try_into().unwrap())).collect();
    Ok(Section { bits, palette, data })
}

#[derive(Default)]
pub struct World { chunks: HashMap<(i32, i32), (i32, Vec<Section>)> }

impl World {
    pub fn clear(&mut self) { self.chunks = HashMap::new(); }
    pub fn unload(&mut self, x: i32, z: i32) { self.chunks.remove(&(x, z)); }
    pub fn load(&mut self, x: i32, z: i32, data: &[u8]) -> io::Result<()> {
        let mut r = R::new(data);
        let mut v = Vec::new();
        while !r.rest().is_empty() && v.len() < 24 {
            r.i16()?;
            v.push(container(&mut r, 8)?);
            container(&mut r, 3)?; // biome: bỏ
        }
        // 24 section = overworld (-64..320), 16 section = 0..256
        let min_y = if v.len() == 24 { -64 } else { 0 };
        self.chunks.insert((x, z), (min_y, v));
        Ok(())
    }
    pub fn get(&self, p: [i32; 3]) -> Option<u32> {
        let (min, s) = self.chunks.get(&(p[0] >> 4, p[2] >> 4))?;
        if p[1] < *min { return Some(0); }
        match s.get(((p[1] - min) >> 4) as usize) {
            Some(sec) => Some(sec.get(idx(p))),
            None => Some(0),
        }
    }
    pub fn set(&mut self, p: [i32; 3], state: u32) {
        if let Some((min, s)) = self.chunks.get_mut(&(p[0] >> 4, p[2] >> 4)) {
            if p[1] >= *min {
                if let Some(sec) = s.get_mut(((p[1] - *min) >> 4) as usize) { sec.set(idx(p), state); }
            }
        }
    }
}
fn idx(p: [i32; 3]) -> usize { (((p[1] & 15) << 8) | ((p[2] & 15) << 4) | (p[0] & 15)) as usize }
