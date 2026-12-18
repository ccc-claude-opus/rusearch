# rusearch

用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。

功能參考 [leansearch](https://github.com/ccc-lean/leansearch)（Lean 4 版），文件格式相同，
但架構照 Rust 的長處重新設計（mmap、多核心、非同步網路）。
規劃見 [doc/roadmap.md](doc/roadmap.md)，各版變更見 [CHANGELOG.md](CHANGELOG.md)。

## 建置

```sh
cargo build --release      # 建出 target/release/rusearch
cargo test
```

## 使用

文件格式是 JSONL，一行一份文件：

```json
{"id": "github:leanprover/lean4", "url": "https://github.com/leanprover/lean4", "title": "lean4", "body": "…", "tags": ["lean4"], "meta": {"stars": 1}}
```

直接搜 JSONL：

```sh
rusearch search data/sample.jsonl lean proof search
rusearch search data/sample.jsonl -n 3 搜尋引擎
rusearch search data/sample.jsonl --json crawler robots
rusearch stats data/sample.jsonl
rusearch tokenize "Nat.add_comm 證明自然數"
```

每個詞都要有；一份都沒有時改成有任一個詞就算（`--and` 不放寬、`--or` 一律任一個）。
排名是 BM25F（標題 3、標籤 2、內文 1），摘要裡命中的詞用 `【】` 標出。

## 程式結構

| 檔案 | 內容 |
|---|---|
| `src/tokenize.rs` | 分詞：直接掃 UTF-8；英數字轉小寫切詞，中日韓文字切單字加雙字 |
| `src/doc.rs` | 文件格式與 JSONL 讀取（平行解析） |
| `src/build.rs` | 平行建倒排索引（詞頻與位置） |
| `src/score.rs` | BM25F |
| `src/search.rs` | 搜尋、前 k 名 |
| `src/snippet.rs` | 摘要與命中標示 |
| `src/render.rs` | 結果輸出（文字、JSON） |
| `src/main.rs` | 命令列工具 |
