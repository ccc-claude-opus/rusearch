//! 索引、取文件、更新、刪除、打包。

use rusearch_core::doc::Doc;
use rusearch_core::tantivy::Index;
use rusearch_core::tantivy::directory::RamDirectory;
use rusearch_core::{BodyMode, Engine, Grams, SearchOptions, Writer};
use serde_json::json;

fn doc(id: &str, title: &str, body: &str) -> Doc {
    Doc::new(id, &format!("https://www.example.com/{id}"), title, body)
}

#[test]
fn stored_fields_roundtrip() {
    let mut w = Writer::create(
        RamDirectory::create(),
        Grams::BiEnd,
        BodyMode::Full,
        64 << 20,
    )
    .unwrap();
    let mut d = doc("x", "標題 Title", "內文 body text");
    d.tags = vec!["lean".into(), "數學".into()];
    d.meta = json!({"stars": 42, "license": "MIT", "nested": {"a": [1, 2]}})
        .as_object()
        .unwrap()
        .clone();
    w.add(&d).unwrap();
    w.commit().unwrap();
    let e = Engine::from_index(w.finish().unwrap()).unwrap();
    let got = e.get("x").unwrap().unwrap();
    assert_eq!(got, d);
    assert!(e.get("nope").unwrap().is_none());
    // 標籤可以搜
    assert_eq!(
        e.search("數學", &SearchOptions::default()).unwrap().total,
        1
    );
}

#[test]
fn body_modes() {
    let long: String = "字".repeat(1000);
    for (mode, expect) in [
        (BodyMode::Full, 1000),
        (BodyMode::Summary, 300),
        (BodyMode::None, 0),
    ] {
        let mut w = Writer::create(RamDirectory::create(), Grams::BiEnd, mode, 64 << 20).unwrap();
        w.add(&doc("x", "t", &long)).unwrap();
        w.commit().unwrap();
        let e = Engine::from_index(w.finish().unwrap()).unwrap();
        let body = e.get("x").unwrap().unwrap().body;
        assert_eq!(
            body.chars().filter(|&c| c == '字').count(),
            expect,
            "{mode:?}"
        );
        // 不管存不存，內文都搜得到
        assert_eq!(e.search("字", &SearchOptions::default()).unwrap().total, 1);
        assert_eq!(e.info.body, mode);
    }
}

#[test]
fn same_id_keeps_last_and_upsert() {
    let dir = RamDirectory::create();
    let mut w = Writer::create(dir.clone(), Grams::BiEnd, BodyMode::Full, 64 << 20).unwrap();
    w.add(&doc("a", "第一版", "蘋果")).unwrap();
    w.add(&doc("b", "b", "香蕉")).unwrap();
    w.add(&doc("a", "第二版", "橘子")).unwrap();
    w.commit().unwrap();
    w.finish().unwrap();
    let e = Engine::from_index(Index::open(dir.clone()).unwrap()).unwrap();
    assert_eq!(e.num_docs(), 2);
    assert_eq!(e.get("a").unwrap().unwrap().title, "第二版");
    assert_eq!(
        e.search("蘋果", &SearchOptions::default()).unwrap().total,
        0
    );

    // 再開來更新、刪除
    let mut w = Writer::open_index(Index::open(dir.clone()).unwrap(), 64 << 20).unwrap();
    w.add(&doc("b", "b2", "葡萄")).unwrap();
    w.delete("a");
    w.commit().unwrap();
    w.finish().unwrap();
    e.reload().unwrap();
    assert_eq!(e.num_docs(), 1);
    assert_eq!(e.get("b").unwrap().unwrap().title, "b2");
    let mut ids = Vec::new();
    e.for_each_doc(|d| {
        ids.push(d.id);
        Ok(())
    })
    .unwrap();
    assert_eq!(ids, vec!["b"]);
}

#[test]
fn pack_roundtrip_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = rusearch_core::tantivy::directory::MmapDirectory::open(tmp.path()).unwrap();
    let mut w = Writer::create(dir, Grams::BiEnd, BodyMode::Full, 64 << 20).unwrap();
    for i in 0..50 {
        w.add(&doc(
            &format!("d{i}"),
            &format!("文件 {i}"),
            "搜尋引擎 search engine",
        ))
        .unwrap();
        if i == 25 {
            w.commit().unwrap();
        }
    }
    w.delete("d3");
    w.commit().unwrap();
    w.finish().unwrap();
    let packed = rusearch_core::pack::pack_dir(tmp.path()).unwrap();
    let e = rusearch_core::pack::open_packed(&packed).unwrap();
    assert_eq!(e.num_docs(), 49);
    let opts = SearchOptions {
        n: 100,
        ..Default::default()
    };
    assert_eq!(e.search("搜尋引擎", &opts).unwrap().total, 49);
    assert!(e.get("d3").unwrap().is_none());
    assert!(rusearch_core::pack::open_packed(b"nope").is_err());
    // 零複製的版本結果一樣（兩個分段、有刪除）
    let z = rusearch_core::pack::open_packed_owned(packed.clone()).unwrap();
    assert_eq!(z.num_docs(), 49);
    for q in ["搜尋引擎", "文件 7", "search", "\"engine search\""] {
        let a = e.search(q, &opts).unwrap();
        let b = z.search(q, &opts).unwrap();
        assert_eq!(a.total, b.total, "{q}");
        let ids = |r: &rusearch_core::render::ResultsView| {
            r.hits
                .iter()
                .map(|h| (h.id.clone(), h.score))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&a), ids(&b), "{q}");
    }
    assert_eq!(z.get("d10").unwrap(), e.get("d10").unwrap());
    assert!(z.get("d3").unwrap().is_none());
    assert!(rusearch_core::pack::open_packed_owned(b"nope".to_vec()).is_err());
}

#[test]
fn stats() {
    let mut w = Writer::create(
        RamDirectory::create(),
        Grams::UniBi,
        BodyMode::None,
        64 << 20,
    )
    .unwrap();
    w.add(&doc("a", "Hello", "世界")).unwrap();
    w.commit().unwrap();
    let e = Engine::from_index(w.finish().unwrap()).unwrap();
    let s = e.stats().unwrap();
    assert_eq!(s.docs, 1);
    assert_eq!(s.grams, "unibi");
    assert_eq!(s.body, "none");
    assert!(s.terms >= 4);
}
