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
    run(&["index", jsonl.to_str().unwrap(), "-o", idx.to_str().unwrap()]);
    let out = run(&["search", "-i", idx.to_str().unwrap(), "--json", "雨"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hits"][0]["id"], "https://ex.jp/w/a.html");
}
