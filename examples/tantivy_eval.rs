//! 拿同一份資料比較 rusearch 自己的引擎和 Tantivy：索引大小、建索引時間、查詢時間、找得到的比例。
//! 兩邊用同一個分詞器（rusearch 的 Unicode 分詞，中文雙字加段尾單字）。
//!
//! 用法：cargo run --release --example tantivy_eval -- 文件.jsonl [每種長度的查詢數] [英文查詢檔]

use rusearch::doc::{Doc, read_jsonl};
use rusearch::index::Index as RsIndex;
use rusearch::search::{Clause, MatchMode, Query as RsQuery, search_query};
use rusearch::segment::BodyMode;
use rusearch::tokenize::{Grams, for_each_token, is_gram_char};
use std::path::Path;
use std::time::Instant;
use tantivy::collector::{Count, DocSetCollector, TopDocs};
use tantivy::query::{BooleanQuery, BoostQuery, Occur, PhraseQuery, Query, RegexQuery, TermQuery};
use tantivy::schema::{
    FAST, Field, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing, TextOptions,
};
use tantivy::tokenizer::{Token, TokenStream, Tokenizer};
use tantivy::{Index, IndexReader, Term, doc};

#[derive(Clone)]
struct RsTok;
struct RsStream {
    toks: Vec<Token>,
    i: usize,
}
impl Tokenizer for RsTok {
    type TokenStream<'a> = RsStream;
    fn token_stream<'a>(&'a mut self, text: &'a str) -> RsStream {
        let mut toks = Vec::new();
        for_each_token(text, Grams::BiEnd, |t, s| {
            toks.push(Token {
                offset_from: s.start,
                offset_to: s.end,
                position: s.pos as usize,
                text: t.to_string(),
                position_length: 1,
            })
        });
        RsStream { toks, i: 0 }
    }
}
impl TokenStream for RsStream {
    fn advance(&mut self) -> bool {
        self.i += 1;
        self.i <= self.toks.len()
    }
    fn token(&self) -> &Token {
        &self.toks[self.i - 1]
    }
    fn token_mut(&mut self) -> &mut Token {
        &mut self.toks[self.i - 1]
    }
}

struct Ty {
    index: Index,
    reader: IndexReader,
    fields: [Field; 3],
    ord: Field,
}

const BOOST: [f32; 3] = [3.0, 2.0, 1.0];

fn build_tantivy(dir: &Path, docs: &[Doc]) -> tantivy::Result<Ty> {
    let mut sb = Schema::builder();
    let opts = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer("rs")
            .set_index_option(IndexRecordOption::WithFreqsAndPositions),
    );
    let title = sb.add_text_field("title", opts.clone());
    let tags = sb.add_text_field("tags", opts.clone());
    let body = sb.add_text_field("body", opts);
    let id = sb.add_text_field("id", STRING | STORED);
    let ord = sb.add_u64_field("ord", FAST);
    let schema = sb.build();
    let index = Index::create_in_dir(dir, schema)?;
    index.tokenizers().register("rs", RsTok);
    let mut w: tantivy::IndexWriter = index.writer(1 << 30)?;
    for (i, d) in docs.iter().enumerate() {
        w.add_document(doc!(
            title => d.title.as_str(),
            tags => d.tags.join(" "),
            body => d.body.as_str(),
            id => d.id.as_str(),
            ord => i as u64,
        ))?;
    }
    w.commit()?;
    w.wait_merging_threads()?;
    let reader = index.reader()?;
    Ok(Ty {
        index,
        reader,
        fields: [title, tags, body],
        ord,
    })
}

/// rusearch 的查詢 → Tantivy 查詢：每個條件在三個欄位擇一（加權），條件之間 AND；
/// 片語用 PhraseQuery（有片語時取代組成它的詞）。
fn to_tantivy(ty: &Ty, q: &RsQuery) -> Box<dyn Query> {
    let per_field = |mk: &dyn Fn(Field) -> Box<dyn Query>| -> Box<dyn Query> {
        let subs: Vec<(Occur, Box<dyn Query>)> = ty
            .fields
            .iter()
            .zip(BOOST)
            .map(|(&f, b)| (Occur::Should, Box::new(BoostQuery::new(mk(f), b)) as Box<dyn Query>))
            .collect();
        Box::new(BooleanQuery::new(subs))
    };
    let in_phrase: std::collections::HashSet<&str> =
        q.phrases.iter().flatten().map(|(t, _)| t.as_str()).collect();
    let mut must: Vec<(Occur, Box<dyn Query>)> = Vec::new();
    for c in &q.clauses {
        match c {
            Clause::Term(t) if in_phrase.contains(t.as_str()) => {}
            Clause::Term(t) => {
                let t = t.clone();
                must.push((
                    Occur::Must,
                    per_field(&|f| {
                        Box::new(TermQuery::new(
                            Term::from_field_text(f, &t),
                            IndexRecordOption::WithFreqs,
                        ))
                    }),
                ));
            }
            Clause::Prefix(p) => {
                let pat = format!("{}.*", regex_escape(p));
                must.push((
                    Occur::Must,
                    per_field(&|f| Box::new(RegexQuery::from_pattern(&pat, f).unwrap())),
                ));
            }
        }
    }
    for ph in &q.phrases {
        must.push((
            Occur::Must,
            per_field(&|f| {
                Box::new(PhraseQuery::new_with_offset(
                    ph.iter()
                        .map(|(t, p)| (*p as usize, Term::from_field_text(f, t)))
                        .collect(),
                ))
            }),
        ));
    }
    Box::new(BooleanQuery::new(must))
}

fn regex_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if "\\.+*?()|[]{}^$".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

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

fn sample_cjk(docs: &[Doc], len: usize, count: usize, rng: &mut Rng) -> Vec<String> {
    let mut out = Vec::new();
    let mut tries = 0;
    while out.len() < count && tries < count * 1000 {
        tries += 1;
        let d = &docs[rng.below(docs.len())];
        let mut runs: Vec<Vec<char>> = Vec::new();
        let mut cur = Vec::new();
        for c in d.body.chars() {
            if is_gram_char(c) && ('\u{4E00}'..='\u{9FFF}').contains(&c) {
                cur.push(c);
            } else if !cur.is_empty() {
                runs.push(std::mem::take(&mut cur));
            }
        }
        if !cur.is_empty() {
            runs.push(cur);
        }
        runs.retain(|r| r.len() >= len);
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

fn sample_words(docs: &[Doc], nwords: usize, count: usize, rng: &mut Rng) -> Vec<String> {
    let mut out = Vec::new();
    while out.len() < count {
        let d = &docs[rng.below(docs.len())];
        let w: Vec<&str> = d.body.split_whitespace().filter(|w| w.chars().all(|c| c.is_ascii_alphabetic()) && w.len() > 2).collect();
        if w.len() < nwords {
            continue;
        }
        let q: Vec<&str> = (0..nwords).map(|_| w[rng.below(w.len())]).collect();
        out.push(q.join(" "));
    }
    out
}

fn dir_size(dir: &Path, filter: &dyn Fn(&str) -> bool) -> u64 {
    let mut n = 0;
    for e in walk(dir) {
        let name = e.file_name().unwrap().to_string_lossy().to_string();
        if filter(&name) {
            n += std::fs::metadata(&e).map(|m| m.len()).unwrap_or(0);
        }
    }
    n
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            v.extend(walk(&p));
        } else {
            v.push(p);
        }
    }
    v
}

fn mb(n: u64) -> String {
    format!("{:.1}", n as f64 / (1 << 20) as f64)
}

fn pct(v: &mut [f64]) -> (f64, f64) {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = v.iter().sum::<f64>() / v.len().max(1) as f64;
    (avg, v[(v.len() * 99 / 100).min(v.len().saturating_sub(1))])
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let docs = read_jsonl(Path::new(&args[1]))?;
    let per: usize = args.get(2).map(|s| s.parse().unwrap()).unwrap_or(200);
    let cjk = args.get(3).map(|s| s != "en").unwrap_or(true);
    println!("{} 份文件", docs.len());

    let rs_dir = tempfile::tempdir()?;
    let t0 = Instant::now();
    let rs = RsIndex::create_with(rs_dir.path(), &docs, BodyMode::None, Grams::BiEnd)?;
    let rs_build = t0.elapsed().as_secs_f64();
    let seg = rs_dir.path().join(&rs.manifest.segments[0].name);
    let rs_size = dir_size(&seg, &|n| matches!(n, "terms.fst" | "postings.bin" | "norms.bin"));

    let ty_dir = tempfile::tempdir()?;
    let t0 = Instant::now();
    let ty = build_tantivy(ty_dir.path(), &docs)?;
    let ty_build = t0.elapsed().as_secs_f64();
    let ty_size = dir_size(ty_dir.path(), &|n| {
        n.ends_with(".idx") || n.ends_with(".pos") || n.ends_with(".term") || n.ends_with(".fieldnorm")
    });
    let ty_all = dir_size(ty_dir.path(), &|_| true);
    let searcher = ty.reader.searcher();
    println!("\n| 引擎 | 建索引秒 | 倒排索引 MB（詞典+postings+位置+欄位長度） |");
    println!("|---|---:|---:|");
    println!("| rusearch | {rs_build:.2} | {} |", mb(rs_size));
    println!("| Tantivy | {ty_build:.2} | {}（整個目錄 {}，含 id 與 ord） |", mb(ty_size), mb(ty_all));
    println!("Tantivy 分段數：{}", searcher.segment_readers().len());

    let mut rng = Rng(0x9E3779B97F4A7C15);
    let groups: Vec<(String, Vec<String>)> = if cjk {
        [1usize, 2, 3, 4, 6]
            .iter()
            .map(|&l| (format!("{l} 字"), sample_cjk(&docs, l, per, &mut rng)))
            .collect()
    } else {
        [1usize, 2, 3]
            .iter()
            .map(|&l| (format!("{l} 詞"), sample_words(&docs, l, per, &mut rng)))
            .collect()
    };
    println!("\n| 查詢 | rusearch 毫秒（平均 / p99） | Tantivy 毫秒（平均 / p99） | 符合文件數相同 | 前 10 名重疊 |");
    println!("|---|---:|---:|---:|---:|");
    for (name, qs) in &groups {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        let (mut same, mut overlap, mut tot) = (0, 0usize, 0usize);
        for q in qs {
            let rq = RsQuery::parse(q, Grams::BiEnd);
            let tq = to_tantivy(&ty, &rq);
            let mut best = (f64::MAX, f64::MAX);
            let mut rs_out = None;
            let mut ty_out = None;
            for _ in 0..3 {
                let t = Instant::now();
                let o = search_query(&rs, &rq, MatchMode::And, 0, 10);
                best.0 = best.0.min(t.elapsed().as_secs_f64() * 1e3);
                rs_out = Some(o);
                let t = Instant::now();
                let o = searcher.search(&tq, &(TopDocs::with_limit(10).order_by_score(), Count))?;
                best.1 = best.1.min(t.elapsed().as_secs_f64() * 1e3);
                ty_out = Some(o);
            }
            a.push(best.0);
            b.push(best.1);
            let ro = rs_out.unwrap();
            let (top, cnt) = ty_out.unwrap();
            if ro.total == cnt {
                same += 1;
            }
            // 前 10 名用 ord 比
            let ff = |addr: tantivy::DocAddress| -> u32 {
                let sr = searcher.segment_reader(addr.segment_ord);
                sr.fast_fields().u64("ord").unwrap().first(addr.doc_id).unwrap() as u32
            };
            let tset: Vec<u32> = top.iter().map(|(_, a)| ff(*a)).collect();
            overlap += ro.hits.iter().filter(|h| tset.contains(&h.doc)).count();
            tot += ro.hits.len().max(tset.len());
            if std::env::var("DEBUG").is_ok() && ro.total != cnt {
                let all = searcher.search(&tq, &DocSetCollector)?;
                eprintln!("{q}: rusearch {} tantivy {} ({})", ro.total, cnt, all.len());
            }
        }
        let (x, y) = (pct(&mut a), pct(&mut b));
        println!(
            "| {name} | {:.3} / {:.2} | {:.3} / {:.2} | {}/{} | {:.0}% |",
            x.0, x.1, y.0, y.1, same, qs.len(), 100.0 * overlap as f64 / tot.max(1) as f64
        );
    }
    let _ = ty.index;
    let _ = ty.ord;
    Ok(())
}
