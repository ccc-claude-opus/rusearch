//! 文件庫：一筆筆的位元組記錄依序分成塊，每塊用 zstd 壓縮。
//!
//! - `NAME.zst`：壓縮後的塊接在一起。每塊解壓後是「varint 長度 + 內容」一筆接一筆。
//! - `NAME.idx`：`"RSI1"`、塊數（u32），接著每塊一筆 (起始位元組 u64, 第一筆的編號 u32)，
//!   最後多一筆哨兵 (檔案長度, 總筆數)。
//!
//! 讀的時候只解壓需要的那一塊。

use crate::varint;
use anyhow::{Context, Result, bail};
use memmap2::Mmap;
use rayon::prelude::*;
use std::fs::File;
use std::io::Write;
use std::path::Path;

/// 唯讀的檔案內容（mmap；空檔案時是空切片）。
pub struct Bytes(Option<Mmap>);

impl Bytes {
    pub fn open(path: &Path) -> Result<Bytes> {
        let f = File::open(path).with_context(|| format!("打不開 {}", path.display()))?;
        let len = f.metadata()?.len();
        if len == 0 {
            return Ok(Bytes(None));
        }
        // SAFETY: 索引檔寫完後不再改動（新增資料都寫成新檔案），所以 mmap 期間內容不變。
        let m = unsafe { Mmap::map(&f)? };
        Ok(Bytes(Some(m)))
    }
}

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match &self.0 {
            Some(m) => m,
            None => &[],
        }
    }
}

const IDX_MAGIC: &[u8; 4] = b"RSI1";
const ZSTD_LEVEL: i32 = 3;

/// 寫文件庫。`records` 依編號排好；`block_bytes` 是每塊解壓後大約的大小。
pub fn write_store(dir: &Path, name: &str, records: &[Vec<u8>], block_bytes: usize) -> Result<u64> {
    // 先分塊
    let mut blocks: Vec<(usize, usize)> = Vec::new(); // [start, end) 記錄編號
    let mut start = 0;
    let mut size = 0;
    for (i, r) in records.iter().enumerate() {
        size += r.len() + 3;
        if size >= block_bytes {
            blocks.push((start, i + 1));
            start = i + 1;
            size = 0;
        }
    }
    if start < records.len() {
        blocks.push((start, records.len()));
    }
    // 平行壓縮
    let compressed: Vec<Result<Vec<u8>>> = blocks
        .par_iter()
        .map(|&(s, e)| {
            let mut raw = Vec::new();
            for r in &records[s..e] {
                varint::put(&mut raw, r.len() as u64);
                raw.extend_from_slice(r);
            }
            Ok(zstd::bulk::compress(&raw, ZSTD_LEVEL)?)
        })
        .collect();
    let mut data = File::create(dir.join(format!("{name}.zst")))?;
    let mut idx = Vec::with_capacity(8 + 12 * (blocks.len() + 1));
    idx.extend_from_slice(IDX_MAGIC);
    varint::put_u32le(&mut idx, blocks.len() as u32);
    let mut off = 0u64;
    let mut w = std::io::BufWriter::new(&mut data);
    for (b, c) in blocks.iter().zip(compressed) {
        let c = c?;
        varint::put_u64le(&mut idx, off);
        varint::put_u32le(&mut idx, b.0 as u32);
        w.write_all(&c)?;
        off += c.len() as u64;
    }
    w.flush()?;
    varint::put_u64le(&mut idx, off);
    varint::put_u32le(&mut idx, records.len() as u32);
    std::fs::write(dir.join(format!("{name}.idx")), idx)?;
    Ok(off)
}

/// 讀文件庫。
pub struct Store {
    data: Bytes,
    idx: Bytes,
    nblocks: usize,
}

impl Store {
    pub fn open(dir: &Path, name: &str) -> Result<Store> {
        let data = Bytes::open(&dir.join(format!("{name}.zst")))?;
        let idx = Bytes::open(&dir.join(format!("{name}.idx")))?;
        if idx.len() < 8 || &idx[..4] != IDX_MAGIC {
            bail!("{name}.idx 格式不對");
        }
        let nblocks = varint::u32le(&idx, 4) as usize;
        if idx.len() < 8 + 12 * (nblocks + 1) {
            bail!("{name}.idx 長度不對");
        }
        Ok(Store { data, idx, nblocks })
    }

    #[inline]
    fn entry(&self, b: usize) -> (u64, u32) {
        let at = 8 + 12 * b;
        (
            varint::u64le(&self.idx, at),
            varint::u32le(&self.idx, at + 8),
        )
    }

    pub fn len(&self) -> usize {
        self.entry(self.nblocks).1 as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn num_blocks(&self) -> usize {
        self.nblocks
    }

    pub fn compressed_bytes(&self) -> usize {
        self.data.len()
    }

    /// 哪一塊有第 `doc` 筆。
    fn block_of(&self, doc: u32) -> usize {
        // 第一筆編號 <= doc 的最後一塊
        let (mut lo, mut hi) = (0, self.nblocks);
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if self.entry(mid).1 <= doc {
                lo = mid
            } else {
                hi = mid
            }
        }
        lo
    }

    /// 解壓第 `b` 塊。回傳 (第一筆編號, 解壓後內容)。
    pub fn block(&self, b: usize) -> Result<(u32, Vec<u8>)> {
        let (s, first) = self.entry(b);
        let (e, _) = self.entry(b + 1);
        let raw = zstd::stream::decode_all(&self.data[s as usize..e as usize])?;
        Ok((first, raw))
    }

    /// 解壓第 `b` 塊並切成一筆筆記錄。
    pub fn block_records(&self, b: usize) -> Result<(u32, Vec<Vec<u8>>)> {
        let (first, raw) = self.block(b)?;
        let mut out = Vec::new();
        let mut p = 0;
        while p < raw.len() {
            let n = varint::get(&raw, &mut p) as usize;
            out.push(raw[p..p + n].to_vec());
            p += n;
        }
        Ok((first, out))
    }

    /// 讀第 `doc` 筆。
    pub fn get(&self, doc: u32) -> Result<Vec<u8>> {
        if doc as usize >= self.len() {
            bail!("沒有第 {doc} 筆");
        }
        let b = self.block_of(doc);
        let (first, raw) = self.block(b)?;
        let mut p = 0;
        for _ in first..doc {
            let n = varint::get(&raw, &mut p) as usize;
            p += n;
        }
        let n = varint::get(&raw, &mut p) as usize;
        Ok(raw[p..p + n].to_vec())
    }

    /// 讀多筆（同一塊只解壓一次）。回傳順序和 `docs` 相同。
    pub fn get_many(&self, docs: &[u32]) -> Result<Vec<Vec<u8>>> {
        let mut order: Vec<usize> = (0..docs.len()).collect();
        order.sort_by_key(|&i| docs[i]);
        let mut out = vec![Vec::new(); docs.len()];
        let mut cur: Option<(usize, u32, Vec<u8>)> = None;
        for i in order {
            let d = docs[i];
            let b = self.block_of(d);
            if cur.as_ref().map(|c| c.0) != Some(b) {
                let (first, raw) = self.block(b)?;
                cur = Some((b, first, raw));
            }
            let (_, first, raw) = cur.as_ref().unwrap();
            let mut p = 0;
            for _ in *first..d {
                let n = varint::get(raw, &mut p) as usize;
                p += n;
            }
            let n = varint::get(raw, &mut p) as usize;
            out[i] = raw[p..p + n].to_vec();
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let recs: Vec<Vec<u8>> = (0..1000)
            .map(|i| format!("record number {i} {}", "x".repeat(i % 50)).into_bytes())
            .collect();
        write_store(dir.path(), "s", &recs, 4096).unwrap();
        let s = Store::open(dir.path(), "s").unwrap();
        assert_eq!(s.len(), 1000);
        assert!(s.num_blocks() > 3);
        for i in [0u32, 1, 499, 998, 999] {
            assert_eq!(s.get(i).unwrap(), recs[i as usize]);
        }
        let many = s.get_many(&[999, 3, 500, 4]).unwrap();
        assert_eq!(many[0], recs[999]);
        assert_eq!(many[3], recs[4]);
        assert!(s.get(1000).is_err());
    }

    #[test]
    fn empty() {
        let dir = tempfile::tempdir().unwrap();
        write_store(dir.path(), "s", &[], 4096).unwrap();
        let s = Store::open(dir.path(), "s").unwrap();
        assert_eq!(s.len(), 0);
    }
}
