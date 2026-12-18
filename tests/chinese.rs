//! 中文一字、二字、三字以上的查詢都要找得到，而且不會配到字分開出現的文件。

use rusearch::build::MemIndex;
use rusearch::doc::Doc;
use rusearch::index::Index;
use rusearch::search::{IndexRead, MatchMode, Query, search_query};
use rusearch::segment::BodyMode;
use rusearch::tokenize::Grams;

fn docs() -> Vec<Doc> {
    vec![
        Doc::new("a", "", "加法", "自然數的加法交換律"),
        Doc::new("b", "", "分開", "自然科學與然數無關的句子"),
        Doc::new("c", "", "搜尋", "搜尋引擎包含爬蟲和倒排索引"),
        Doc::new("d", "", "引擎", "汽車引擎與搜尋演算法"),
        Doc::new("e", "", "數", "數學"),
        Doc::new("f", "", "Lean", "Lean 定理證明器入門"),
    ]
}

fn ids<I: IndexRead>(idx: &I, ds: &[Doc], q: &str) -> Vec<String> {
    let mut v: Vec<String> = search_query(idx, &Query::parse(q, idx.grams()), MatchMode::And, 0, 100)
        .hits
        .iter()
        .map(|h| ds[h.doc as usize].id.clone())
        .collect();
    v.sort();
    v
}

fn check<I: IndexRead>(idx: &I, ds: &[Doc]) {
    // 一字
    assert_eq!(ids(idx, ds, "數"), vec!["a", "b", "e"]);
    assert_eq!(ids(idx, ds, "爬"), vec!["c"]);
    // 二字
    assert_eq!(ids(idx, ds, "自然"), vec!["a", "b"]);
    assert_eq!(ids(idx, ds, "引擎"), vec!["c", "d"]);
    // 三字：b 有「自然」和「然數」但不相連，不算
    assert_eq!(ids(idx, ds, "自然數"), vec!["a"]);
    // 四字：d 有「搜尋」和「引擎」但不相連
    assert_eq!(ids(idx, ds, "搜尋引擎"), vec!["c"]);
    assert_eq!(ids(idx, ds, "定理證明器"), vec!["f"]);
    // 中英混合
    assert_eq!(ids(idx, ds, "Lean 證明"), vec!["f"]);
    // 沒有的
    assert!(ids(idx, ds, "交換數").is_empty());
}

#[test]
fn memory_index() {
    let ds = docs();
    for g in Grams::ALL {
        check(&MemIndex::build_with(&ds, g), &ds);
    }
}

#[test]
fn disk_index() {
    let ds = docs();
    for g in Grams::ALL {
        let dir = tempfile::tempdir().unwrap();
        let idx = Index::create_with(dir.path(), &ds, BodyMode::None, g).unwrap();
        assert_eq!(idx.grams(), g);
        check(&idx, &ds);
    }
}

#[test]
fn relax_ignores_phrase() {
    let ds = docs();
    let idx = MemIndex::build(&ds);
    // AND 找不到時放寬，但只在 Auto
    let out = search_query(&idx, &Query::parse("交換數", idx.grams), MatchMode::Auto, 0, 10);
    assert!(out.relaxed);
    assert!(out.total > 0);
}
