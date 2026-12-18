//! 命令列的端到端測試。

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rusearch"))
}

fn run(args: &[&str]) -> String {
    let out = bin().args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn index_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("idx");
    let idx = idx.to_str().unwrap();
    run(&["index", "data/sample.jsonl", "-o", idx]);
    let out = run(&[
        "search", "-i", idx, "--json", "-n", "3", "lean", "proof", "search",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hits"][0]["id"], "github:leanprover-community/aesop");
    assert!(
        v["hits"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("【proof】")
    );
    // 直接搜 JSONL 的結果一樣
    let out2 = run(&[
        "search",
        "data/sample.jsonl",
        "--json",
        "-n",
        "3",
        "lean",
        "proof",
        "search",
    ]);
    let v2: serde_json::Value = serde_json::from_str(&out2).unwrap();
    assert_eq!(v["hits"], v2["hits"]);
    let stats = run(&["stats", "-i", idx]);
    assert!(stats.contains("文件數：11"));
    // 重建同一個目錄
    run(&["index", "data/sample.jsonl", "-o", idx, "--body", "none"]);
    let stats = run(&["stats", "-i", idx]);
    assert!(stats.contains("內文存法：none"));
    // 打包
    let pack = dir.path().join("idx.pack");
    run(&["pack", "-i", idx, "-o", pack.to_str().unwrap()]);
    assert!(std::fs::metadata(&pack).unwrap().len() > 1000);
    // 取文件
    let got = run(&["get", "-i", idx, "github:leanprover-community/aesop"]);
    assert!(got.contains("\"id\":\"github:leanprover-community/aesop\""));
}

#[test]
fn refuses_non_index_dir() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("x.txt"), "hi").unwrap();
    let out = bin()
        .args([
            "index",
            "data/sample.jsonl",
            "-o",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn extract_then_index() {
    let dir = tempfile::tempdir().unwrap();
    let html = dir.path().join("p.html");
    std::fs::write(
        &html,
        r#"<html lang="ja"><head><title>東京の天気</title>
<meta name="description" content="今日は晴れ"></head>
<body><nav>menu</nav><p>明日は雨。<a href="b.html">次へ</a></p><script>var x=1</script></body></html>"#,
    )
    .unwrap();
    let out = run(&[
        "extract",
        html.to_str().unwrap(),
        "--base",
        "https://ex.jp/w/a.html",
        "--json",
        "--links",
    ]);
    let mut lines = out.lines();
    let doc: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(doc["id"], "https://ex.jp/w/a.html");
    assert_eq!(doc["title"], "東京の天気");
    assert_eq!(doc["meta"]["lang"], "ja");
    assert!(!doc["body"].as_str().unwrap().contains("var x"));
    assert_eq!(lines.next().unwrap(), "https://ex.jp/w/b.html\t次へ");

    let jsonl = dir.path().join("d.jsonl");
    std::fs::write(&jsonl, format!("{doc}\n")).unwrap();
    let idx = dir.path().join("idx");
    run(&[
        "index",
        jsonl.to_str().unwrap(),
        "-o",
        idx.to_str().unwrap(),
    ]);
    let out = run(&["search", "-i", idx.to_str().unwrap(), "--json", "雨"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hits"][0]["id"], "https://ex.jp/w/a.html");
}

#[test]
fn filter_and_index_filter() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    std::fs::write(
        p("f.json"),
        r#"{"mustContainAny": ["搜尋引擎", "rust"], "exclude": ["*/skip/*"]}"#,
    )
    .unwrap();
    std::fs::write(
        p("a.jsonl"),
        r#"{"id": "1", "url": "https://a.org/1", "title": "Rust 筆記", "body": "x"}
{"id": "2", "url": "https://a.org/2", "title": "搜尋。引擎", "body": "y"}
"#,
    )
    .unwrap();
    std::fs::write(
        p("b.jsonl"),
        r#"{"id": "3", "url": "https://a.org/skip/3", "title": "rust", "body": ""}
{"id": "4", "url": "https://a.org/4", "title": "做一個搜尋引擎", "body": ""}
"#,
    )
    .unwrap();
    let out = run(&[
        "filter",
        &p("f.json"),
        &p("a.jsonl"),
        &p("b.jsonl"),
        "-o",
        &p("kept.jsonl"),
    ]);
    assert!(out.starts_with("收 2 份，不收 2 份"), "{out}");
    let kept = std::fs::read_to_string(p("kept.jsonl")).unwrap();
    let ids: Vec<String> = kept
        .lines()
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(ids, ["1", "4"]);

    run(&[
        "index",
        &p("a.jsonl"),
        &p("b.jsonl"),
        "-o",
        &p("idx"),
        "--filter",
        &p("f.json"),
    ]);
    let s: serde_json::Value =
        serde_json::from_str(&run(&["stats", "-i", &p("idx"), "--json"])).unwrap();
    assert_eq!(s["docs"], 2);
}
