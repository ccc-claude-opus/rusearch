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
fn bench_reports_query_times() {
    let dir = tempfile::tempdir().unwrap();
    let idx = dir.path().join("idx");
    let idx = idx.to_str().unwrap();
    run(&["index", "data/sample.jsonl", "-o", idx]);
    let out = run(&[
        "bench", "-i", idx, "--rounds", "3", "--warmup", "1", "--json", "lean", "數學",
    ]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["docs"], 11);
    assert_eq!(v["queries"].as_array().unwrap().len(), 2);
    assert!(v["queries"][0]["total"].as_u64().unwrap() > 0);
    for q in v["queries"].as_array().unwrap() {
        assert_eq!(q["rounds"], 3);
        assert!(q["avgMs"].as_f64().unwrap() >= 0.0);
        assert!(q["p95Ms"].as_f64().unwrap() >= q["p50Ms"].as_f64().unwrap());
        assert!(q["maxMs"].as_f64().unwrap() >= q["p95Ms"].as_f64().unwrap());
    }
    // 沒給查詢用內建組；文字格式也要能跑
    let out = run(&["bench", "-i", idx, "--rounds", "1", "--warmup", "0"]);
    assert!(out.contains("搜尋引擎"), "{out}");
    assert!(out.contains("p95"), "{out}");
    // rounds 0 不接受
    let o = bin()
        .args(["bench", "-i", idx, "--rounds", "0"])
        .output()
        .unwrap();
    assert!(!o.status.success());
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

#[test]
fn incremental_add_delete_compact_matches_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let p = |n: &str| dir.path().join(n).to_str().unwrap().to_string();
    let text = std::fs::read_to_string("data/sample.jsonl").unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| l.starts_with('{')).collect();
    assert!(lines.len() > 6);
    let write = |n: &str, ls: &[String]| std::fs::write(p(n), ls.join("\n") + "\n").unwrap();
    let owned: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
    // 一份改過的文件、一份之後會刪的文件
    let mut changed: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    changed["body"] = "增量更新以後的新內文 proof".into();
    let extra = r#"{"id":"tmp:1","title":"暫時的 proof","body":"會被刪掉"}"#.to_string();
    write("part1.jsonl", &owned[..6]);
    write(
        "part2.jsonl",
        &[owned[6..].to_vec(), vec![changed.to_string(), extra]].concat(),
    );
    let mut final_set = owned.clone();
    final_set[0] = changed.to_string();
    write("all.jsonl", &final_set);
    std::fs::write(p("gone.txt"), "tmp:1\n").unwrap();

    let (inc, full) = (p("inc"), p("full"));
    run(&["index", &p("part1.jsonl"), "-o", &inc]);
    run(&["index", &p("part2.jsonl"), "-o", &inc, "--add"]);
    let stats = run(&["stats", "-i", &inc, "--json"]);
    let s: serde_json::Value = serde_json::from_str(&stats).unwrap();
    assert_eq!(s["docs"], lines.len() + 1);
    run(&[
        "index",
        "-o",
        &inc,
        "--add",
        "--delete-file",
        &p("gone.txt"),
    ]);
    run(&["delete", "-i", &inc, "no-such-id"]);
    run(&["compact", "-i", &inc]);
    let s: serde_json::Value =
        serde_json::from_str(&run(&["stats", "-i", &inc, "--json"])).unwrap();
    assert_eq!(s["docs"], lines.len());
    assert_eq!(s["segments"], 1);
    run(&["index", &p("all.jsonl"), "-o", &full]);
    for q in [&["proof"][..], &["lean", "search"], &["增量"], &["暫時"]] {
        let a = run(&[&["search", "-i", &inc, "--json"][..], q].concat());
        let b = run(&[&["search", "-i", &full, "--json"][..], q].concat());
        let (a, b): (serde_json::Value, serde_json::Value) = (
            serde_json::from_str(&a).unwrap(),
            serde_json::from_str(&b).unwrap(),
        );
        assert_eq!(a["hits"], b["hits"], "{q:?}");
    }
    // 不加 --add 的 --delete-file 不接受
    let out = bin()
        .args(["index", "-o", &inc, "--delete-file", &p("gone.txt")])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[test]
fn refresh_skips_non_web_docs() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("changed.jsonl");
    let gone = dir.path().join("gone.txt");
    let o = bin()
        .args(["refresh", "data/sample.jsonl", "-o"])
        .arg(&out)
        .arg("--deleted")
        .arg(&gone)
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("略過 11"));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "");
    assert_eq!(std::fs::read_to_string(&gone).unwrap(), "");
}
