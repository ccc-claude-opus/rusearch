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

建索引再搜尋：

```sh
rusearch index data/sample.jsonl -o idx
rusearch search -i idx lean proof search
rusearch search -i idx -n 3 --json 搜尋引擎
rusearch stats -i idx
```

建索引時可以選內文存多少（搜尋結果都一樣，因為索引一律用全文建；差別在摘要和空間）：

```sh
rusearch index docs.jsonl -o idx --body full      # 保留全文（預設），摘要會標出命中處
rusearch index docs.jsonl -o idx --body summary   # 只留內文開頭 300 字當摘要
rusearch index docs.jsonl -o idx --body none      # 不留內文，摘要改用 meta.description
```

也可以不建索引，直接搜 JSONL（小資料用）：

```sh
rusearch search data/sample.jsonl lean proof search
rusearch search data/sample.jsonl -n 3 搜尋引擎
rusearch search data/sample.jsonl --json crawler robots
rusearch stats data/sample.jsonl
rusearch tokenize "Nat.add_comm 證明自然數"
```

每個詞都要有；一份都沒有時改成有任一個詞就算（`--and` 不放寬、`--or` 一律任一個）。

中文沒有空白，建索引時切成單字加雙字。查詢時一字用單字、二字用雙字；三字以上的連續中文
（例如「自然數」「搜尋引擎」）要整段相連出現才算，不會配到字分開出現的文件。
排名是 BM25F（標題 3、標籤 2、內文 1），摘要裡命中的詞用 `【】` 標出。

## 程式結構

| 檔案 | 內容 |
|---|---|
| `src/tokenize.rs` | 分詞：直接掃 UTF-8；英數字轉小寫切詞，中日韓文字切單字加雙字 |
| `src/doc.rs` | 文件格式與 JSONL 讀取（平行解析） |
| `src/build.rs` | 平行建倒排索引（詞頻與位置） |
| `src/varint.rs` | varint 與定長整數 |
| `src/postings.rs` | postings 編碼：128 份一塊的 SIMD 位元壓縮、跳躍表、位置 |
| `src/store.rs` | zstd 分塊壓縮的文件庫、mmap |
| `src/segment.rs` | 分段的寫入與讀取（fst 詞典、postings、欄位長度、文件庫） |
| `src/index.rs` | 索引目錄（`index.json` 與多個分段） |
| `src/engine.rs` | 查詢、讀文件、做摘要（命令列與伺服器共用） |
| `src/score.rs` | BM25F |
| `src/search.rs` | 搜尋、前 k 名 |
| `src/snippet.rs` | 摘要與命中標示 |
| `src/render.rs` | 結果輸出（文字、JSON） |
| `src/main.rs` | 命令列工具 |
