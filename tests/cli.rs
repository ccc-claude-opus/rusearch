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
