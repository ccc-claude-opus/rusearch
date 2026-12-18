use rusearch::build::MemIndex;
use rusearch::doc::read_jsonl;
use rusearch::search::{MatchMode, search_terms};
use rusearch::tokenize::tokenize_query;
use std::path::Path;

fn ids(q: &str, mode: MatchMode) -> (Vec<String>, bool) {
    let docs = read_jsonl(Path::new("data/sample.jsonl")).unwrap();
    let idx = MemIndex::build(&docs);
    let out = search_terms(&idx, &tokenize_query(q), mode, 0, 10);
    (
        out.hits
            .iter()
            .map(|h| docs[h.doc as usize].id.clone())
            .collect(),
        out.relaxed,
    )
}

#[test]
fn and_query() {
    let (r, relaxed) = ids("proof search", MatchMode::Auto);
    assert!(!relaxed);
    assert_eq!(r[0], "github:leanprover-community/aesop");
}

#[test]
fn relax_to_or() {
    let (r, relaxed) = ids("tomato mathlib", MatchMode::Auto);
    assert!(relaxed);
    assert_eq!(r.len(), 3); // cooking, mathlib4, lean3-old-project
    let (r, _) = ids("tomato mathlib", MatchMode::And);
    assert!(r.is_empty());
}

#[test]
fn chinese() {
    let (r, _) = ids("倒排索引", MatchMode::Auto);
    assert_eq!(r, vec!["web:zh-search"]);
    let (r, _) = ids("自然數", MatchMode::Auto);
    assert_eq!(r, vec!["web:zh-lean"]);
}

#[test]
fn title_weight() {
    // "lake" 在 lake 的標題，也出現在 lean4 的內文
    let (r, _) = ids("lake", MatchMode::Auto);
    assert_eq!(r[0], "github:leanprover/lake");
}
