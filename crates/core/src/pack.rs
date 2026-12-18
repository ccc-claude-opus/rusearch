//! 把索引目錄打包成一個檔案，給 rucloud Worker（wasm）整個載入記憶體用。
//!
//! 格式：`RSPACK01`，u32 檔案數，然後每個檔案 u32 名稱長度、名稱、u32 內容長度、內容（都是 little endian）。
//! 只收目前有效的分段與 `meta.json`。

use crate::engine::Engine;
use anyhow::{Result, bail};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tantivy::Index;
use tantivy::directory::error::{DeleteError, LockError, OpenReadError, OpenWriteError};
use tantivy::directory::{
    Directory, DirectoryLock, FileHandle, FileSlice, Lock, RamDirectory, WatchCallback,
    WatchHandle, WritePtr,
};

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

/// 直接從索引包開索引（會複製一份；能交出整個 `Vec` 時用 [`open_packed_owned`] 省一份記憶體）。
pub fn open_packed(b: &[u8]) -> Result<Engine> {
    let dir = unpack(b)?;
    Engine::from_index(Index::open(dir)?)
}

/// 從索引包開索引，不複製：每個檔案都是同一塊記憶體的切片。
pub fn open_packed_owned(b: Vec<u8>) -> Result<Engine> {
    Engine::from_index(Index::open(PackDirectory::new(b)?)?)
}

/// 唯讀、零複製的目錄：所有檔案共用索引包那一塊記憶體。只能搜尋，不能寫。
#[derive(Clone, Debug)]
pub struct PackDirectory {
    files: Arc<HashMap<PathBuf, FileSlice>>,
}

impl PackDirectory {
    pub fn new(b: Vec<u8>) -> Result<PackDirectory> {
        // 先算出每個檔案的範圍，再把整塊交給 FileSlice
        let ranges: Vec<(String, std::ops::Range<usize>)> = {
            let base = b.as_ptr() as usize;
            unpack_files(&b)?
                .into_iter()
                .map(|(n, d)| {
                    let start = d.as_ptr() as usize - base;
                    (n, start..start + d.len())
                })
                .collect()
        };
        let all = FileSlice::from(b);
        let files = ranges
            .into_iter()
            .map(|(n, r)| (PathBuf::from(n), all.slice(r)))
            .collect();
        Ok(PackDirectory {
            files: Arc::new(files),
        })
    }
}

fn read_only(path: &Path) -> io::Error {
    io::Error::other(format!("索引包是唯讀的：{}", path.display()))
}

impl Directory for PackDirectory {
    fn get_file_handle(&self, path: &Path) -> Result<Arc<dyn FileHandle>, OpenReadError> {
        match self.files.get(path) {
            Some(f) => Ok(Arc::new(f.clone())),
            None => Err(OpenReadError::FileDoesNotExist(path.to_path_buf())),
        }
    }
    fn delete(&self, path: &Path) -> Result<(), DeleteError> {
        Err(DeleteError::IoError {
            io_error: Arc::new(read_only(path)),
            filepath: path.to_path_buf(),
        })
    }
    fn exists(&self, path: &Path) -> Result<bool, OpenReadError> {
        Ok(self.files.contains_key(path))
    }
    fn open_write(&self, path: &Path) -> Result<WritePtr, OpenWriteError> {
        Err(OpenWriteError::wrap_io_error(
            read_only(path),
            path.to_path_buf(),
        ))
    }
    fn atomic_read(&self, path: &Path) -> Result<Vec<u8>, OpenReadError> {
        let f = self
            .files
            .get(path)
            .ok_or_else(|| OpenReadError::FileDoesNotExist(path.to_path_buf()))?;
        let b = f
            .read_bytes()
            .map_err(|e| OpenReadError::wrap_io_error(e, path.to_path_buf()))?;
        Ok(b.as_slice().to_vec())
    }
    fn atomic_write(&self, path: &Path, _data: &[u8]) -> io::Result<()> {
        Err(read_only(path))
    }
    fn sync_directory(&self) -> io::Result<()> {
        Ok(())
    }
    fn acquire_lock(&self, _lock: &Lock) -> Result<DirectoryLock, LockError> {
        // 唯讀：不會有寫入者，鎖不需要真的存在
        Ok(DirectoryLock::from(Box::new(())))
    }
    fn watch(&self, _cb: WatchCallback) -> tantivy::Result<WatchHandle> {
        Ok(WatchHandle::empty())
    }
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
