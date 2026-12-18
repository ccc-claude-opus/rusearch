//! 把索引目錄打包成一個檔案，給 rucloud Worker（wasm）整個載入記憶體用。
//!
//! 格式：`RSPACK01`，u32 檔案數，然後每個檔案 u32 名稱長度、名稱、u32 內容長度、內容（都是 little endian）。
//! 只收目前有效的分段與 `meta.json`。

use crate::engine::Engine;
use anyhow::{Result, bail};
use std::path::Path;
use tantivy::Index;
use tantivy::directory::{Directory, RamDirectory};

pub const MAGIC: &[u8; 8] = b"RSPACK01";

/// 把 (檔名, 內容) 包成一個檔案。
pub fn pack_files(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let total: usize = files.iter().map(|(n, d)| 8 + n.len() + d.len()).sum();
    let mut out = Vec::with_capacity(12 + total);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (name, data) in files {
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

/// 拆開成 (檔名, 內容)。
pub fn unpack_files(b: &[u8]) -> Result<Vec<(String, &[u8])>> {
    if b.len() < 12 || &b[..8] != MAGIC {
        bail!("不是 rusearch 的索引包");
    }
    let mut i = 8;
    let rd = |i: &mut usize, n: usize| -> Result<&[u8]> {
        if *i + n > b.len() {
            bail!("索引包不完整");
        }
        let s = &b[*i..*i + n];
        *i += n;
        Ok(s)
    };
    let u32_at = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
    let n = u32_at(rd(&mut i, 4)?);
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let l = u32_at(rd(&mut i, 4)?);
        let name = std::str::from_utf8(rd(&mut i, l)?)?.to_string();
        if name.contains('/') || name.contains("..") {
            bail!("索引包裡有不合法的檔名 {name}");
        }
        let l = u32_at(rd(&mut i, 4)?);
        out.push((name, rd(&mut i, l)?));
    }
    Ok(out)
}

/// 索引包 → 記憶體裡的目錄。
pub fn unpack(b: &[u8]) -> Result<RamDirectory> {
    let dir = RamDirectory::create();
    for (name, data) in unpack_files(b)? {
        dir.atomic_write(Path::new(&name), data)?;
    }
    Ok(dir)
}

/// 直接從索引包開索引。
pub fn open_packed(b: &[u8]) -> Result<Engine> {
    let dir = unpack(b)?;
    Engine::from_index(Index::open(dir)?)
}

/// 有效分段的檔名（含 meta.json）。
pub fn live_files(index: &Index) -> Result<Vec<String>> {
    use tantivy::index::SegmentComponent as C;
    let mut names = vec!["meta.json".to_string()];
    for m in index.searchable_segment_metas()? {
        let mut comps = vec![
            C::Postings,
            C::Positions,
            C::FastFields,
            C::FieldNorms,
            C::Terms,
            C::Store,
        ];
        if m.has_deletes() {
            comps.push(C::Delete);
        }
        for c in comps {
            names.push(m.relative_path(c).to_string_lossy().into_owned());
        }
    }
    Ok(names)
}

/// 把磁碟上的索引目錄打包。
pub fn pack_dir(dir: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::read(dir.join("meta.json"))
        .map_err(|_| anyhow::anyhow!("{} 不是索引目錄（沒有 meta.json）", dir.display()))?;
    let ram = RamDirectory::create();
    ram.atomic_write(Path::new("meta.json"), &meta)?;
    let index = Index::open(ram)?;
    let mut files = Vec::new();
    for name in live_files(&index)? {
        let p = dir.join(&name);
        match std::fs::read(&p) {
            Ok(d) => files.push((name, d)),
            // 空的欄位可能沒有某些檔案
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && name != "meta.json" => {}
            Err(e) => bail!("讀不到 {}：{e}", p.display()),
        }
    }
    Ok(pack_files(&files))
}
