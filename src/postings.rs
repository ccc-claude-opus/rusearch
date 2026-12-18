//! postings 編碼。
//!
//! 每個詞的文件依編號遞增，128 份一塊：
//! - 滿 128 份的塊用 SIMD 位元壓縮（`bitpacking` 的 BitPacker4x）：
//!   `[位元數][文件編號差值]`、再三個欄位的詞頻各 `[位元數][詞頻]`（全是 0 時只佔 1 位元組）。
//! - 最後不滿 128 份的塊用 varint：每份 `差值×2+旗標`、內文詞頻，旗標是 1 時再接標題、標籤詞頻。
//! - 不只一塊時，前面有跳躍表，每塊 36 位元組：最後一個文件編號、資料結束位置、位置資料起點、
//!   三個欄位的最大詞頻、三個欄位（有出現時）的最短長度。用它可以整塊跳過，也能算這塊的分數上限。
//!
//! 位置另存：每份文件的位置用差值 varint，個數是三個欄位詞頻的和。

use crate::score::{BODY, Bm25f, K1, NUM_FIELDS, Norms, TAGS, TITLE, Tf, WEIGHTS};
use crate::varint;
use bitpacking::{BitPacker, BitPacker4x};

pub const BLOCK: usize = BitPacker4x::BLOCK_LEN; // 128
pub const SKIP_ENTRY: usize = 36;

/// 一個詞編好的結果。
#[derive(Debug, Default, Clone)]
pub struct EncodedTerm {
    pub post: Vec<u8>,
    pub pos: Vec<u8>,
    pub df: u32,
    pub max_tf: Tf,
    pub min_norm: Norms,
}

/// 一個詞（或一塊）的分數上限需要的資料。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bound {
    pub max_tf: Tf,
    pub min_norm: Norms,
}

impl Bound {
    pub fn new() -> Bound {
        Bound {
            max_tf: [0; NUM_FIELDS],
            min_norm: [u32::MAX; NUM_FIELDS],
        }
    }
    fn add(&mut self, tf: &Tf, n: &Norms) {
        for f in 0..NUM_FIELDS {
            if tf[f] > 0 {
                self.max_tf[f] = self.max_tf[f].max(tf[f]);
                self.min_norm[f] = self.min_norm[f].min(n[f]);
            }
        }
    }
    fn fix(mut self) -> Bound {
        for f in 0..NUM_FIELDS {
            if self.max_tf[f] == 0 {
                self.min_norm[f] = 0;
            }
        }
        self
    }
    /// 任何文件在這個詞上能拿到的最高分（給定 idf 與評分器）。
    pub fn upper(&self, scorer: &Bm25f, idf: f32) -> f32 {
        let t = scorer.weighted_tf(&self.max_tf, &self.min_norm);
        let _ = WEIGHTS;
        idf * t * (K1 + 1.0) / (K1 + t)
    }
}

impl Default for Bound {
    fn default() -> Self {
        Bound::new()
    }
}

/// 編一個詞。`norms` 用文件編號索引。
pub fn encode_term(docs: &[u32], tfs: &[Tf], positions: &[u32], norms: &[Norms]) -> EncodedTerm {
    let df = docs.len();
    let nblocks = df.div_ceil(BLOCK);
    let bp = BitPacker4x::new();
    let mut skip: Vec<u8> = Vec::with_capacity(if nblocks > 1 { nblocks * SKIP_ENTRY } else { 0 });
    let mut data: Vec<u8> = Vec::new();
    let mut pos: Vec<u8> = Vec::new();
    let mut total = Bound::new();
    let mut prev_last: Option<u32> = None;
    let mut pk = 0usize; // positions 的索引
    let mut tmp = vec![0u8; 4 * BLOCK + 16];
    for b in 0..nblocks {
        let s = b * BLOCK;
        let e = (s + BLOCK).min(df);
        let pos_start = pos.len();
        let mut bound = Bound::new();
        for k in s..e {
            bound.add(&tfs[k], &norms[docs[k] as usize]);
            // 位置
            let cnt: u32 = tfs[k].iter().sum();
            let mut last = 0u32;
            for j in 0..cnt as usize {
                let p = positions[pk + j];
                varint::put(&mut pos, (p - last) as u64);
                last = p;
            }
            pk += cnt as usize;
        }
        if e - s == BLOCK {
            let d = &docs[s..e];
            let nb = bp.num_bits_strictly_sorted(prev_last, d);
            data.push(nb);
            let n = bp.compress_strictly_sorted(prev_last, d, &mut tmp, nb);
            data.extend_from_slice(&tmp[..n]);
            let mut col = [0u32; BLOCK];
            for f in [TITLE, TAGS, BODY] {
                for k in 0..BLOCK {
                    col[k] = tfs[s + k][f];
                }
                let nb = bp.num_bits(&col);
                data.push(nb);
                let n = bp.compress(&col, &mut tmp, nb);
                data.extend_from_slice(&tmp[..n]);
            }
        } else {
            let mut prev = prev_last.map(|x| x + 1).unwrap_or(0);
            for k in s..e {
                let delta = docs[k] - prev;
                let tf = &tfs[k];
                let flag = (tf[TITLE] | tf[TAGS]) != 0;
                varint::put(&mut data, ((delta as u64) << 1) | flag as u64);
                varint::put(&mut data, tf[BODY] as u64);
                if flag {
                    varint::put(&mut data, tf[TITLE] as u64);
                    varint::put(&mut data, tf[TAGS] as u64);
                }
                prev = docs[k] + 1;
            }
        }
        prev_last = Some(docs[e - 1]);
        let bound = bound.fix();
        for f in 0..NUM_FIELDS {
            total.max_tf[f] = total.max_tf[f].max(bound.max_tf[f]);
            if bound.max_tf[f] > 0 {
                total.min_norm[f] = total.min_norm[f].min(bound.min_norm[f]);
            }
        }
        if nblocks > 1 {
            varint::put_u32le(&mut skip, docs[e - 1]);
            varint::put_u32le(&mut skip, data.len() as u32);
            varint::put_u32le(&mut skip, pos_start as u32);
            for f in 0..NUM_FIELDS {
                varint::put_u32le(&mut skip, bound.max_tf[f]);
            }
            for f in 0..NUM_FIELDS {
                varint::put_u32le(&mut skip, bound.min_norm[f]);
            }
        }
    }
    let total = total.fix();
    skip.extend_from_slice(&data);
    EncodedTerm {
        post: skip,
        pos,
        df: df as u32,
        max_tf: total.max_tf,
        min_norm: total.min_norm,
    }
}

/// 讀一個詞的 postings：一次解一塊。
pub struct Cursor<'a> {
    buf: &'a [u8],
    pos_buf: &'a [u8],
    df: u32,
    nblocks: usize,
    data_base: usize,
    /// 目前這塊的編號（`usize::MAX` 表示還沒開始）
    block: usize,
    /// 這塊解出來的文件編號與詞頻
    pub docs: Vec<u32>,
    pub tfs: Vec<Tf>,
    /// 目前在這塊的第幾筆
    pub i: usize,
    bp: BitPacker4x,
}

impl<'a> Cursor<'a> {
    pub fn new(buf: &'a [u8], pos_buf: &'a [u8], df: u32) -> Cursor<'a> {
        let nblocks = (df as usize).div_ceil(BLOCK);
        let data_base = if nblocks > 1 { nblocks * SKIP_ENTRY } else { 0 };
        Cursor {
            buf,
            pos_buf,
            df,
            nblocks,
            data_base,
            block: usize::MAX,
            docs: Vec::with_capacity(BLOCK),
            tfs: Vec::with_capacity(BLOCK),
            i: 0,
            bp: BitPacker4x::new(),
        }
    }

    pub fn df(&self) -> u32 {
        self.df
    }

    pub fn num_blocks(&self) -> usize {
        self.nblocks
    }

    fn skip_u32(&self, b: usize, k: usize) -> u32 {
        varint::u32le(self.buf, b * SKIP_ENTRY + 4 * k)
    }

    /// 第 `b` 塊的最後一個文件編號。
    pub fn block_last(&self, b: usize) -> u32 {
        if self.nblocks > 1 {
            self.skip_u32(b, 0)
        } else {
            u32::MAX
        }
    }

    /// 第 `b` 塊的分數上限資料（只有一塊時回傳 `None`，用整個詞的）。
    pub fn block_bound(&self, b: usize) -> Option<Bound> {
        if self.nblocks <= 1 {
            return None;
        }
        let mut bd = Bound::new();
        for f in 0..NUM_FIELDS {
            bd.max_tf[f] = self.skip_u32(b, 3 + f);
            bd.min_norm[f] = self.skip_u32(b, 6 + f);
        }
        Some(bd)
    }

    fn block_range(&self, b: usize) -> (usize, usize) {
        if self.nblocks <= 1 {
            return (0, self.buf.len());
        }
        let start = if b == 0 {
            0
        } else {
            self.skip_u32(b - 1, 1) as usize
        };
        let end = self.skip_u32(b, 1) as usize;
        (self.data_base + start, self.data_base + end)
    }

    fn block_len(&self, b: usize) -> usize {
        if b + 1 < self.nblocks {
            BLOCK
        } else {
            self.df as usize - b * BLOCK
        }
    }

    fn prev_last(&self, b: usize) -> Option<u32> {
        if b == 0 {
            None
        } else if self.nblocks > 1 {
            Some(self.skip_u32(b - 1, 0))
        } else {
            None
        }
    }

    /// 解第 `b` 塊。
    pub fn load_block(&mut self, b: usize) {
        self.block = b;
        self.i = 0;
        self.docs.clear();
        self.tfs.clear();
        if b >= self.nblocks {
            return;
        }
        let (s, e) = self.block_range(b);
        let data = &self.buf[s..e];
        let n = self.block_len(b);
        let prev = self.prev_last(b);
        if n == BLOCK {
            let mut p = 0;
            let mut tmp = [0u32; BLOCK];
            let nb = data[p];
            p += 1;
            p += self
                .bp
                .decompress_strictly_sorted(prev, &data[p..], &mut tmp, nb);
            self.docs.extend_from_slice(&tmp);
            self.tfs.resize(BLOCK, [0; NUM_FIELDS]);
            for f in [TITLE, TAGS, BODY] {
                let nb = data[p];
                p += 1;
                if nb == 0 {
                    continue;
                }
                p += self.bp.decompress(&data[p..], &mut tmp, nb);
                for k in 0..BLOCK {
                    self.tfs[k][f] = tmp[k];
                }
            }
        } else {
            let mut p = 0;
            let mut prevd = prev.map(|x| x + 1).unwrap_or(0);
            for _ in 0..n {
                let v = varint::get(data, &mut p);
                let doc = prevd + (v >> 1) as u32;
                let mut tf = [0u32; NUM_FIELDS];
                tf[BODY] = varint::get32(data, &mut p);
                if v & 1 == 1 {
                    tf[TITLE] = varint::get32(data, &mut p);
                    tf[TAGS] = varint::get32(data, &mut p);
                }
                self.docs.push(doc);
                self.tfs.push(tf);
                prevd = doc + 1;
            }
        }
    }

    /// 目前的文件編號；讀完時是 `u32::MAX`。
    #[inline]
    pub fn doc(&self) -> u32 {
        if self.block == usize::MAX || self.i >= self.docs.len() {
            u32::MAX
        } else {
            self.docs[self.i]
        }
    }

    #[inline]
    pub fn tf(&self) -> &Tf {
        &self.tfs[self.i]
    }

    /// 移到第一筆（建好 cursor 後先呼叫）。
    pub fn start(&mut self) {
        self.load_block(0);
    }

    /// 下一筆。
    #[inline]
    pub fn advance(&mut self) {
        self.i += 1;
        if self.i >= self.docs.len() && self.block + 1 < self.nblocks {
            let b = self.block + 1;
            self.load_block(b);
        }
    }

    /// 跳到第一個編號 >= target 的文件。
    pub fn seek(&mut self, target: u32) {
        if self.doc() >= target {
            return;
        }
        // 先用跳躍表找塊
        if self.nblocks > 1 {
            let mut b = self.block;
            while b < self.nblocks && self.block_last(b) < target {
                b += 1;
            }
            if b >= self.nblocks {
                self.block = self.nblocks - 1;
                self.docs.clear();
                self.i = 0;
                return;
            }
            if b != self.block {
                self.load_block(b);
            }
        }
        while self.i < self.docs.len() && self.docs[self.i] < target {
            self.i += 1;
        }
        if self.i >= self.docs.len() && self.block + 1 < self.nblocks {
            let b = self.block + 1;
            self.load_block(b);
        }
    }

    /// 目前這塊的編號。
    pub fn block_index(&self) -> usize {
        self.block
    }

    /// 目前這份文件的位置（全部欄位接成一條）。
    pub fn positions(&self, out: &mut Vec<u32>) {
        out.clear();
        if self.doc() == u32::MAX {
            return;
        }
        let mut p = if self.nblocks > 1 {
            self.skip_u32(self.block, 2) as usize
        } else {
            0
        };
        // 略過這塊前面的文件
        for k in 0..self.i {
            let cnt: u32 = self.tfs[k].iter().sum();
            varint::skip(self.pos_buf, &mut p, cnt as usize);
        }
        let cnt: u32 = self.tfs[self.i].iter().sum();
        let mut last = 0u32;
        for _ in 0..cnt {
            last += varint::get32(self.pos_buf, &mut p);
            out.push(last);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make(n: usize, step: u32) -> (Vec<u32>, Vec<Tf>, Vec<u32>, Vec<Norms>) {
        let docs: Vec<u32> = (0..n as u32).map(|i| i * step + 1).collect();
        let tfs: Vec<Tf> = (0..n)
            .map(|i| [(i % 3 == 0) as u32, 0, 1 + (i % 5) as u32])
            .collect();
        let mut positions = Vec::new();
        for (i, tf) in tfs.iter().enumerate() {
            let c: u32 = tf.iter().sum();
            for j in 0..c {
                positions.push(i as u32 + j * 7);
            }
        }
        let maxdoc = docs.last().copied().unwrap_or(0) as usize + 1;
        let norms = (0..maxdoc).map(|d| [3, 1, 10 + (d % 7) as u32]).collect();
        (docs, tfs, positions, norms)
    }

    fn check(n: usize, step: u32) {
        let (docs, tfs, positions, norms) = make(n, step);
        let enc = encode_term(&docs, &tfs, &positions, &norms);
        let mut c = Cursor::new(&enc.post, &enc.pos, enc.df);
        c.start();
        let mut got = Vec::new();
        let mut pk = 0;
        let mut pv = Vec::new();
        while c.doc() != u32::MAX {
            got.push((c.doc(), *c.tf()));
            c.positions(&mut pv);
            let cnt: u32 = c.tf().iter().sum();
            assert_eq!(pv, positions[pk..pk + cnt as usize].to_vec());
            pk += cnt as usize;
            c.advance();
        }
        let want: Vec<(u32, Tf)> = docs.iter().copied().zip(tfs.iter().copied()).collect();
        assert_eq!(got, want);
        assert_eq!(
            enc.max_tf[BODY],
            tfs.iter().map(|t| t[BODY]).max().unwrap_or(0)
        );
    }

    #[test]
    fn roundtrip_sizes() {
        for n in [1, 2, 127, 128, 129, 255, 256, 257, 1000] {
            check(n, 1);
            check(n, 37);
        }
    }

    #[test]
    fn seek() {
        let (docs, tfs, positions, norms) = make(1000, 3);
        let enc = encode_term(&docs, &tfs, &positions, &norms);
        let mut c = Cursor::new(&enc.post, &enc.pos, enc.df);
        c.start();
        c.seek(500);
        assert_eq!(c.doc(), 502);
        c.seek(502);
        assert_eq!(c.doc(), 502);
        c.seek(2000);
        assert_eq!(c.doc(), 2002);
        let mut pv = Vec::new();
        c.positions(&mut pv);
        assert_eq!(pv.len() as u32, c.tf().iter().sum::<u32>());
        c.seek(5000);
        assert_eq!(c.doc(), u32::MAX);
    }

    #[test]
    fn bounds_hold() {
        let (docs, tfs, positions, norms) = make(600, 2);
        let enc = encode_term(&docs, &tfs, &positions, &norms);
        let stats = crate::score::CorpusStats {
            num_docs: 1200,
            total_len: [3600, 1200, 14400],
        };
        let sc = Bm25f::new(&stats);
        let idf = 2.0;
        let ub = Bound {
            max_tf: enc.max_tf,
            min_norm: enc.min_norm,
        }
        .upper(&sc, idf);
        let mut c = Cursor::new(&enc.post, &enc.pos, enc.df);
        c.start();
        while c.doc() != u32::MAX {
            let s = sc.score(idf, c.tf(), &norms[c.doc() as usize]);
            assert!(s <= ub + 1e-5);
            let bb = c.block_bound(c.block_index()).unwrap().upper(&sc, idf);
            assert!(s <= bb + 1e-5);
            c.advance();
        }
    }
}
