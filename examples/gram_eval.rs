//! 比較不分詞文字（中日韓泰等）的幾種 n 字切法：索引大小、建索引時間、查詢時間、找得到的比例。
//!
//! 用法：cargo run --release --example gram_eval -- 文件.jsonl [每種長度的查詢數]
//!
//! 查詢是從文件裡隨機抽的 1、2、3、4、6 字漢字子字串；正確答案是原文含有這個子字串的文件。

use rusearch::doc::{Doc, read_jsonl};
use rusearch::index::Index;
use rusearch::search::{MatchMode, Query, search_query};
use rusearch::segment::BodyMode;
use rusearch::tokenize::{Grams, is_gram_char};
use std::path::Path;
use std::time::Instant;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn han_runs(s: &str) -> Vec<Vec<char>> {
    let mut runs = Vec::new();
    let mut cur = Vec::new();
    for c in s.chars() {
        if is_gram_char(c) && ('\u{4E00}'..='\u{9FFF}').contains(&c) {
            cur.push(c);
        } else if !cur.is_empty() {
            runs.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        runs.push(cur);
    }
    runs
}

fn sample_queries(docs: &[Doc], len: usize, count: usize, rng: &mut Rng) -> Vec<String> {
    let mut out = Vec::new();
    let mut tries = 0;
    while out.len() < count && tries < count * 1000 {
        tries += 1;
        let d = &docs[rng.below(docs.len())];
        let runs: Vec<Vec<char>> = han_runs(&d.body).into_iter().filter(|r| r.len() >= len).collect();
        if runs.is_empty() {
            continue;
        }
        let r = &runs[rng.below(runs.len())];
        let s = rng.below(r.len() - len + 1);
        let q: String = r[s..s + len].iter().collect();
        if !out.contains(&q) {
            out.push(q);
        }
    }
    out
}

fn truth(docs: &[Doc], q: &str) -> Vec<u32> {
    docs.iter()
        .enumerate()
        .filter(|(_, d)| d.title.contains(q) || d.body.contains(q) || d.tags.iter().any(|t| t.contains(q)))
        .map(|(i, _)| i as u32)
        .collect()
}

fn file_size(dir: &Path, name: &str) -> u64 {
    std::fs::metadata(dir.join(name)).map(|m| m.len()).unwrap_or(0)
}

fn mb(n: u64) -> String {
    format!("{:.1}", n as f64 / (1 << 20) as f64)
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let file = args.get(1).expect("要給文件 JSONL");
    let per_len: usize = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(200);
    let docs = read_jsonl(Path::new(file))?;
    let text_bytes: u64 = docs.iter().map(|d| (d.title.len() + d.body.len()) as u64).sum();
    println!("{} 份文件，標題加內文 {} MB", docs.len(), mb(text_bytes));

    let mut rng = Rng(0x9E3779B97F4A7C15);
    let lens = [1usize, 2, 3, 4, 6];
    let queries: Vec<(usize, Vec<String>)> = lens
        .iter()
        .map(|&l| (l, sample_queries(&docs, l, per_len, &mut rng)))
        .collect();
    let truths: Vec<Vec<Vec<u32>>> = queries
        .iter()
        .map(|(_, qs)| qs.iter().map(|q| truth(&docs, q)).collect())
        .collect();

    println!(
        "\n| 切法 | 詞數 | terms.fst MB | postings.bin MB（含位置） | 合計 MB | 建索引秒 |"
    );
    println!("|---|---:|---:|---:|---:|---:|");
    let mut lat_rows = Vec::new();
    let mut rec_rows = Vec::new();
    for g in Grams::ALL {
        let tmp = tempfile::tempdir()?;
        let t0 = Instant::now();
        let idx = Index::create_with(tmp.path(), &docs, BodyMode::None, g)?;
        let build = t0.elapsed().as_secs_f64();
        let seg = tmp.path().join(&idx.manifest.segments[0].name);
        let dict = file_size(&seg, "terms.fst");
        let post = file_size(&seg, "postings.bin");
        let pos = 0u64;
        println!(
            "| {} | {} | {} | {} | {} | {:.2} |",
            g.name(),
            idx.num_terms().iter().sum::<u64>(),
            mb(dict),
            mb(post),
            mb(dict + post + pos),
            build
        );
        // 查詢
        let mut lat = Vec::new();
        let mut rec = Vec::new();
        for (k, (len, qs)) in queries.iter().enumerate() {
            let mut times = Vec::new();
            let (mut found, mut want, mut extra_nopos, mut exact) = (0usize, 0usize, 0usize, 0usize);
            for (qi, q) in qs.iter().enumerate() {
                let parsed = Query::parse(q, g);
                // 計時：取前 10 名，跑三次取最小
                let mut best = f64::MAX;
                for _ in 0..3 {
                    let t = Instant::now();
                    let out = search_query(&idx, &parsed, MatchMode::And, 0, 10);
                    std::hint::black_box(&out);
                    best = best.min(t.elapsed().as_secs_f64() * 1e3);
                }
                times.push(best);
                // 正確性：取全部結果
                let out = search_query(&idx, &parsed, MatchMode::And, 0, usize::MAX / 2);
                let mut got: Vec<u32> = out.hits.iter().map(|h| h.doc).collect();
                got.sort_unstable();
                let tr = &truths[k][qi];
                found += tr.iter().filter(|d| got.binary_search(d).is_ok()).count();
                want += tr.len();
                if got == *tr {
                    exact += 1;
                } else if std::env::var("DEBUG").is_ok() {
                    let extra: Vec<&u32> = got.iter().filter(|d| tr.binary_search(d).is_err()).take(2).collect();
                    let miss: Vec<&u32> = tr.iter().filter(|d| got.binary_search(d).is_err()).take(2).collect();
                    eprintln!("{} {q:?} 多 {:?} 少 {:?}", g.name(), extra.iter().map(|&&d| (&docs[d as usize].title, docs[d as usize].body.chars().take(80).collect::<String>())).collect::<Vec<_>>(), miss);
                }
                // 不用位置（不檢查片語）會多出幾份不含這個子字串的文件
                let mut np = parsed.clone();
                np.phrases.clear();
                let out2 = search_query(&idx, &np, MatchMode::And, 0, 1);
                extra_nopos += out2.total.saturating_sub(tr.len());
            }
            times.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let avg = times.iter().sum::<f64>() / times.len() as f64;
            let p99 = times[(times.len() * 99 / 100).min(times.len() - 1)];
            lat.push(format!("{avg:.2} / {p99:.2}"));
            rec.push(format!(
                "{:.1}% ({}/{} 完全相同), 不用位置多 {:.1}%",
                100.0 * found as f64 / want.max(1) as f64,
                exact,
                qs.len(),
                100.0 * extra_nopos as f64 / want.max(1) as f64
            ));
            let _ = len;
        }
        lat_rows.push((g, lat));
        rec_rows.push((g, rec));
    }
    let head: Vec<String> = queries.iter().map(|(l, _)| format!("{l} 字")).collect();
    println!("\n查詢時間（毫秒，平均 / p99，前 10 名）\n");
    println!("| 切法 | {} |", head.join(" | "));
    println!("|---|{}|", "---:|".repeat(head.len()));
    for (g, r) in &lat_rows {
        println!("| {} | {} |", g.name(), r.join(" | "));
    }
    println!("\n找得到的比例（召回率），以及不用位置時多出的錯誤結果\n");
    for (g, r) in &rec_rows {
        println!("{}:", g.name());
        for (k, x) in r.iter().enumerate() {
            println!("  {}: {}", head[k], x);
        }
    }
    Ok(())
}
