//! 中文一字、二字、三字以上的查詢都要找得到，而且不會配到字分開出現的文件。

use rusearch::doc::Doc;
use rusearch::tantivy::directory::RamDirectory;
use rusearch::{BodyMode, Engine, Grams, MatchMode, SearchOptions, Writer};

fn docs() -> Vec<Doc> {
    vec![
        Doc::new("a", "", "加法", "自然數的加法交換律"),
        Doc::new("b", "", "分開", "自然科學與然數無關的句子"),
        Doc::new("c", "", "搜尋", "搜尋引擎包含爬蟲和倒排索引"),
        Doc::new("d", "", "引擎", "汽車引擎與搜尋演算法"),
        Doc::new("e", "", "數", "數學"),
        Doc::new("f", "", "Lean", "Lean 定理證明器入門"),
        Doc::new("g", "", "標點", "搜尋。引擎"),
    ]
}

fn engine(g: Grams, body: BodyMode) -> Engine {
    let mut w = Writer::create(RamDirectory::create(), g, body, 64 << 20).unwrap();
    for d in docs() {
        w.add(&d).unwrap();
    }
    w.commit().unwrap();
    Engine::from_index(w.finish().unwrap()).unwrap()
}

fn ids(e: &Engine, q: &str, mode: MatchMode) -> Vec<String> {
    let opts = SearchOptions {
        n: 100,
        offset: 0,
        mode,
        ..Default::default()
    };
    let mut v: Vec<String> = e
        .search(q, &opts)
        .unwrap()
        .hits
        .into_iter()
        .map(|h| h.id)
        .collect();
    v.sort();
    v
}

fn check(e: &Engine) {
    let and = |q| ids(e, q, MatchMode::And);
    // 一字
    assert_eq!(and("數"), vec!["a", "b", "e"]);
    assert_eq!(and("爬"), vec!["c"]);
    // 二字
    assert_eq!(and("自然"), vec!["a", "b"]);
    assert_eq!(and("引擎"), vec!["c", "d", "g"]);
    // 三字：b 有「自然」和「然數」但不相連，不算
    assert_eq!(and("自然數"), vec!["a"]);
    // 四字：d 有「搜尋」和「引擎」但不相連；g 中間隔著句號
    assert_eq!(and("搜尋引擎"), vec!["c"]);
    assert_eq!(and("定理證明器"), vec!["f"]);
    // 中英混合、大小寫
    assert_eq!(and("LEAN 證明"), vec!["f"]);
    // 沒有的
    assert!(and("交換數").is_empty());
}

#[test]
fn every_gram_scheme() {
    for g in Grams::ALL {
        let e = engine(g, BodyMode::None);
        assert_eq!(e.info.grams, g);
        check(&e);
    }
}

#[test]
fn relax_when_nothing_matches_all() {
    let e = engine(Grams::BiEnd, BodyMode::Full);
    let r = e.search("交換數 汽車", &SearchOptions::default()).unwrap();
    assert!(r.relaxed);
    assert!(r.total > 0);
    let r = e
        .search(
            "交換數 汽車",
            &SearchOptions {
                mode: MatchMode::And,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(r.total, 0);
}

#[test]
fn snippet_marks_cjk() {
    let e = engine(Grams::BiEnd, BodyMode::Full);
    let r = e.search("搜尋引擎", &SearchOptions::default()).unwrap();
    assert_eq!(r.hits[0].id, "c");
    assert!(
        r.hits[0].snippet.contains("【搜尋引擎】"),
        "{}",
        r.hits[0].snippet
    );
    // 標題權重大於內文
    let r = e.search("加法", &SearchOptions::default()).unwrap();
    assert_eq!(r.hits[0].id, "a");
}
