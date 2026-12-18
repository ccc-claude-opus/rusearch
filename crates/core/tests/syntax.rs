//! v0.9：查詢語法、欄位、meta 比較、boost、重排。

use rusearch_core::doc::Doc;
use rusearch_core::tantivy::directory::RamDirectory;
use rusearch_core::{BodyMode, Engine, Grams, MatchMode, SearchOptions, Writer, parse_boost};
use serde_json::{Value, json};

fn d(id: &str, url: &str, title: &str, body: &str, tags: &[&str], meta: Value) -> Doc {
    let mut x = Doc::new(id, url, title, body);
    x.tags = tags.iter().map(|s| s.to_string()).collect();
    x.meta = meta.as_object().unwrap().clone();
    x
}

fn engine() -> Engine {
    let docs = vec![
        d(
            "a",
            "https://github.com/x/aesop",
            "aesop",
            "Proof search tactic for Lean 4. Best-first search over rules.",
            &["lean4", "tactic"],
            json!({"stars": 900, "license": "Apache-2.0", "archived": false}),
        ),
        d(
            "b",
            "https://www.example.org/lake/",
            "lake build tool",
            "Lake is the build system and package manager for Lean 4.",
            &["lean4", "build-tool"],
            json!({"stars": 300, "license": "MIT", "archived": false}),
        ),
        d(
            "c",
            "https://blog.example.org/search",
            "全文檢索入門",
            "中文全文檢索使用二字詞索引。檢索 search 的時候要考慮排序。",
            &["中文", "search"],
            json!({"stars": 5, "license": "MIT", "archived": true}),
        ),
        d(
            "d",
            "https://github.com/x/scatter",
            "notes",
            "search engines rank pages. later we discuss proof and tactic ideas.",
            &["notes"],
            json!({"stars": 50000, "license": "GPL-3.0"}),
        ),
        d(
            "e",
            "https://github.com/x/mathlib",
            "mathlib",
            "Library of formalized mathematics with tactic proof automation.",
            &["lean4", "mathematics"],
            json!({"stars": 2000, "license": "Apache-2.0", "lang": "lean"}),
        ),
    ];
    let mut w = Writer::create(
        RamDirectory::create(),
        Grams::BiEnd,
        BodyMode::Full,
        64 << 20,
    )
    .unwrap();
    for x in &docs {
        w.add(x).unwrap();
    }
    w.commit().unwrap();
    Engine::from_index(w.finish().unwrap()).unwrap()
}

fn ids(e: &Engine, q: &str) -> Vec<String> {
    ids_with(e, q, &SearchOptions::default())
}

fn ids_with(e: &Engine, q: &str, o: &SearchOptions) -> Vec<String> {
    e.search(q, o)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.id)
        .collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

#[test]
fn boolean_operators() {
    let e = engine();
    // 預設 AND，結果為空就放寬
    assert_eq!(sorted(ids(&e, "lake rules")), ["a", "b"]);
    assert!(
        e.search("lake rules", &SearchOptions::default())
            .unwrap()
            .relaxed
    );
    // OR
    assert_eq!(sorted(ids(&e, "aesop OR lake")), ["a", "b"]);
    assert_eq!(sorted(ids(&e, "aesop | mathlib")), ["a", "e"]);
    // 必要 / 排除
    assert_eq!(sorted(ids(&e, "+tactic -aesop")), ["d", "e"]);
    assert_eq!(sorted(ids(&e, "tactic -tag:lean4")), ["d"]);
    // 片語：要相鄰
    assert_eq!(ids(&e, "\"proof search\""), ["a"]);
    assert_eq!(ids(&e, "「全文檢索」"), ["c"]);
    assert!(ids(&e, "\"search proof\"").is_empty());
    // 中文 1/2/3 字照樣找得到
    assert_eq!(ids(&e, "檢"), ["c"]);
    assert_eq!(ids(&e, "排序"), ["c"]);
    assert_eq!(ids(&e, "二字詞"), ["c"]);
}

#[test]
fn field_filters() {
    let e = engine();
    assert_eq!(ids(&e, "title:lake"), ["b"]);
    assert_eq!(ids(&e, "title:\"build tool\""), ["b"]);
    assert!(ids(&e, "title:proof").is_empty());
    assert_eq!(sorted(ids(&e, "tag:lean4")), ["a", "b", "e"]);
    assert_eq!(ids(&e, "tag:中文 search"), ["c"]);
    assert_eq!(ids(&e, "tag:Build-Tool"), ["b"]);
    assert_eq!(sorted(ids(&e, "site:github.com")), ["a", "d", "e"]);
    assert_eq!(ids(&e, "site:example.org lake"), ["b"]);
    assert_eq!(ids(&e, "site:blog.example.org"), ["c"]);
    assert!(ids(&e, "site:hub.com").is_empty());
}

#[test]
fn meta_filters() {
    let e = engine();
    assert_eq!(sorted(ids(&e, "stars:>=2000")), ["d", "e"]);
    assert_eq!(ids(&e, "stars:<100"), ["c"]);
    assert_eq!(sorted(ids(&e, "stars:>100 stars:<=900")), ["a", "b"]);
    assert_eq!(sorted(ids(&e, "license:mit")), ["b", "c"]);
    assert_eq!(sorted(ids(&e, "license:apache*")), ["a", "e"]);
    assert_eq!(sorted(ids(&e, "-license:mit tactic")), ["a", "d", "e"]);
    assert_eq!(ids(&e, "archived:true"), ["c"]);
    assert_eq!(sorted(ids(&e, "archived:false")), ["a", "b"]);
    assert_eq!(ids(&e, "lang:lean"), ["e"]);
    // 不認識的欄位名就當一般文字
    assert_eq!(ids(&e, "notakey:aesop"), ["a"]);
}

#[test]
fn boost_orders_by_meta() {
    let e = engine();
    // a 的標籤也有 tactic，文字分數遠高；d 與 e 接近，靠 stars 換位
    assert_eq!(ids(&e, "tactic"), ["a", "e", "d"]);
    let o = SearchOptions {
        boost: parse_boost("stars=2").unwrap(),
        ..Default::default()
    };
    assert_eq!(ids_with(&e, "tactic", &o), ["a", "d", "e"]);
    // 只有過濾條件也能用 boost 排序
    let o = SearchOptions {
        boost: parse_boost("stars").unwrap(),
        ..Default::default()
    };
    assert_eq!(ids_with(&e, "tag:lean4", &o), ["e", "a", "b"]);
    assert!(parse_boost("stars=abc").is_err());
}

#[test]
fn rerank_prefers_phrase_and_proximity() {
    let e = engine();
    // a 的 "proof search" 相鄰；d 相隔很遠
    let got = ids(&e, "proof search");
    assert_eq!(got[0], "a");
    assert!(got.contains(&"d".to_string()));
    let off = SearchOptions {
        rerank: false,
        ..Default::default()
    };
    assert_eq!(
        sorted(ids_with(&e, "proof search", &off)),
        sorted(got.clone())
    );
    // 分頁跟重排一致
    let page2 = SearchOptions {
        n: 1,
        offset: 1,
        ..Default::default()
    };
    assert_eq!(ids_with(&e, "proof search", &page2), [got[1].clone()]);
}

#[test]
fn match_modes_still_work() {
    let e = engine();
    let any = SearchOptions {
        mode: MatchMode::Or,
        ..Default::default()
    };
    assert_eq!(sorted(ids_with(&e, "aesop lake", &any)), ["a", "b"]);
}

#[test]
fn site_covers_subdomains() {
    let e = engine();
    assert_eq!(sorted(ids(&e, "site:example.org")), ["b", "c"]);
}
