//! BM25F 排名。
//!
//! 三個欄位：標題、標籤、內文，權重 3、2、1。每個欄位各自做長度正規化，
//! 加權後的詞頻再做一次 BM25 飽和：
//!
//! ```text
//! tf~ = Σ_f w_f · tf_f / (1 − b_f + b_f · len_f / avglen_f)
//! score = idf · tf~ · (k1 + 1) / (k1 + tf~)
//! idf = ln(1 + (N − df + 0.5) / (df + 0.5))
//! ```

pub const NUM_FIELDS: usize = 3;
pub const TITLE: usize = 0;
pub const TAGS: usize = 1;
pub const BODY: usize = 2;
pub const FIELD_NAMES: [&str; NUM_FIELDS] = ["title", "tags", "body"];

/// 各欄位的詞頻。
pub type Tf = [u32; NUM_FIELDS];
/// 各欄位的長度（詞數）。
pub type Norms = [u32; NUM_FIELDS];

pub const WEIGHTS: [f32; NUM_FIELDS] = [3.0, 2.0, 1.0];
pub const B: [f32; NUM_FIELDS] = [0.5, 0.3, 0.75];
pub const K1: f32 = 1.2;

/// 片語位置在欄位之間留的空隙，讓片語不會跨欄位成立。
pub const FIELD_GAP: u32 = 64;

/// 整個文件集的統計。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CorpusStats {
    /// 有效文件數
    pub num_docs: u64,
    /// 各欄位總長度
    pub total_len: [u64; NUM_FIELDS],
}

impl CorpusStats {
    pub fn avg_len(&self) -> [f32; NUM_FIELDS] {
        let n = self.num_docs.max(1) as f32;
        let mut a = [1.0; NUM_FIELDS];
        for f in 0..NUM_FIELDS {
            a[f] = (self.total_len[f] as f32 / n).max(1.0);
        }
        a
    }
}

#[inline]
pub fn idf(num_docs: u64, df: u64) -> f32 {
    let n = num_docs as f32;
    let df = df as f32;
    (1.0 + (n - df + 0.5) / (df + 0.5)).ln().max(0.0)
}

/// 預先算好的評分器：每個查詢詞一個，只差在 idf。
#[derive(Debug, Clone, Copy)]
pub struct Bm25f {
    /// 1 / avglen
    inv_avg: [f32; NUM_FIELDS],
}

impl Bm25f {
    pub fn new(stats: &CorpusStats) -> Bm25f {
        let avg = stats.avg_len();
        let mut inv_avg = [0.0; NUM_FIELDS];
        for f in 0..NUM_FIELDS {
            inv_avg[f] = 1.0 / avg[f];
        }
        Bm25f { inv_avg }
    }

    /// 加權正規化後的詞頻。
    #[inline]
    pub fn weighted_tf(&self, tf: &Tf, norms: &Norms) -> f32 {
        let mut s = 0.0;
        for f in 0..NUM_FIELDS {
            if tf[f] > 0 {
                let denom = 1.0 - B[f] + B[f] * norms[f] as f32 * self.inv_avg[f];
                s += WEIGHTS[f] * tf[f] as f32 / denom;
            }
        }
        s
    }

    #[inline]
    pub fn score(&self, idf: f32, tf: &Tf, norms: &Norms) -> f32 {
        let t = self.weighted_tf(tf, norms);
        idf * t * (K1 + 1.0) / (K1 + t)
    }
}

/// idf 乘上飽和上限（tf~ → ∞），任何文件都不會超過，用來剪枝。
#[inline]
pub fn upper_bound(idf: f32) -> f32 {
    idf * (K1 + 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_beats_body() {
        let stats = CorpusStats {
            num_docs: 10,
            total_len: [30, 20, 1000],
        };
        let s = Bm25f::new(&stats);
        let i = idf(10, 2);
        let title = s.score(i, &[1, 0, 0], &[3, 2, 100]);
        let body = s.score(i, &[0, 0, 1], &[3, 2, 100]);
        assert!(title > body);
        assert!(title < upper_bound(i));
    }

    #[test]
    fn idf_monotone() {
        assert!(idf(100, 1) > idf(100, 50));
        assert!(idf(100, 100) >= 0.0);
    }
}
