# rusearch 規劃書

用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。功能參考 [leansearch](https://github.com/ccc-lean/leansearch)（Lean 4 版），
架構不照抄，照 Rust 的長處設計。網站跑在 [rucloud](https://github.com/ccc-claude-opus/rucloud)（自架、和 Cloudflare Workers 相容的平台），
最後在 search.rucloud.cc 這類網址提供搜尋頁和 API。

這份規劃隨時可以改。每一版是一個小版本號，做完就附測試、寫 CHANGELOG、commit 並推上 main。

## 使用者的要求（依時間）

1. 參考 leansearch 的 README，用 Rust 寫 rusearch。
2. 架構不用相同，要發揮 Rust 的效能。可以用套件，不完全合用就自己寫。
3. 中文一字、二字、三字都要找得到；中文不分詞，用 n 字詞建索引，n 要仔細選，找得到、索引又小、又快。
4. Unicode 裡的文字都要支援，包含中日韓。
5. 網站部分要寫成 Cloudflare 的應用模式，能在 rucloud 上跑。
6. Tantivy 好用又快就直接用，不重新打造。
7. 最後要有一個 rucloud 能跑的 search.rucloud.cc 網站；驗收方式是在自己的機器上用
   [rucloud.cc](https://github.com/ccc-site/rucloud.cc) 的 docker compose 把 rucloud＋rusearch 跑起來，測到搜尋正常。
8. 不發到 crates.io，名稱維持 rusearch；之後發到 rupm.rucloud.cc。

## 架構

```
                 本機（原生，多核心）                                     rucloud / Cloudflare Workers
來源 ─> 文件 JSONL ─> rusearch index ─> 索引目錄 ─> rusearch pack ─> 索引包 ─> Worker（JS）＋ rusearch-wasm ─> 搜尋頁、API
 ├─ 網頁爬蟲（tokio）
 ├─ GitHub 轉接器
 └─ 重新檢查
```

三個 crate（一個 workspace）：

| crate | 內容 | 目標 |
|---|---|---|
| `rusearch-core`（`crates/core`） | Unicode 分詞、Tantivy 的 schema 與分詞器、查詢、搜尋、摘要、索引包 | 原生與 wasm |
| `rusearch`（根目錄） | 命令列：建索引、搜尋、抓網頁、爬蟲、過濾、GitHub 轉接器 | 原生 |
| `rusearch-wasm`（`crates/wasm`） | 給 Worker 呼叫的幾個 `extern "C"` 函式（不用 wasm-bindgen） | wasm32 |

網站在 `apps/search/`：標準 wrangler 專案（`wrangler.jsonc`、`src/worker.js`、`public/`），`rucloud dev` / `rucloud deploy` 可以直接跑，
也可以 `wrangler deploy` 到 Cloudflare。

### 為什麼用 Tantivy

[Tantivy](https://github.com/quickwit-oss/tantivy) 是 Rust 的全文檢索函式庫（類似 Java 的 Lucene）。
v0.2 自己寫的引擎和它用同一個分詞器比較（8.2 萬份中文文件、2,050 萬字）：

| | rusearch v0.2 | Tantivy 0.27 |
|---|---|---|
| 建索引 | 6.2 秒 | 1.5 秒 |
| 倒排索引大小 | 38.5 MB | 43.2 MB |
| 查詢（二到六字，平均） | 0.06–0.08 ms | 0.014–0.026 ms |
| 找到的文件 | 相同 | 相同 |

英文資料也是 Tantivy 快約兩倍。所以 v0.3 起索引和搜尋交給 Tantivy，rusearch 自己做的是：分詞（[doc/tokenize.md](tokenize.md)）、
查詢的轉換、摘要、爬蟲、過濾、GitHub 轉接器、查詢語法、rucloud 網站。

### 在 rucloud 上怎麼跑

- rucloud 的 Worker 跑在 Node.js，能 `import` `.wasm`（`WebAssembly.Module`）和 `.bin`（`ArrayBuffer`）。
- Tantivy 不開 mmap、只用 `lz4-compression` 時可以編成 `wasm32-unknown-unknown`（約 3.5 MB）。wasm 沒有 mmap，
  索引包整個放進記憶體（`RamDirectory`）。8.2 萬份中文文件的索引包 54 MB：載入約 0.12 秒、記憶體約 110 MB，
  查詢多半 0.4–3 ms，最常見的單字（「月」，2 萬份）約 18 ms。
- Worker 冷啟動時載入一次索引包，之後每個請求直接查。索引包放在應用資料夾（`import`）或 R2。
- 建索引、爬蟲都在本機跑（多核心、檔案系統、網路）；更新網站就是重新 `pack` 再部署或上傳到 R2。

## 版本

### v0.1 核心：分詞、文件、BM25F ✅
自己寫的記憶體內倒排索引與 BM25F；命令列 `search`、`stats`、`tokenize`。

### v0.2 磁碟索引 ✅
自己寫的分段格式（fst 詞典、分塊 postings、mmap）。v0.3 起由 Tantivy 取代，程式留在 git 紀錄裡。

### v0.3 Unicode 分詞、Tantivy、wasm ✅
- 分詞器支援整個 Unicode：NFKC、大小寫折疊；中日、韓、泰、寮、高棉、緬甸等不用空白分詞的文字切 n 字詞，其他文字切詞。
- n 字切法實測四種，預設 `biend`（雙字＋每段最後一字）：一到六字查詢全部找得到、索引最小、查詢快。詳見 [doc/tokenize.md](tokenize.md)。
- 索引和搜尋改用 Tantivy；拆成 core / 命令列 / wasm 三個 crate。
- 命令列：`index`、`search`、`stats`、`get`、`pack`、`tokenize`。
- 索引包（`RSPACK01`）與 wasm 介面，用 Node 實測。

### v0.4 URL、HTML、抓網頁 ✅
- URL 正規化、HTML 轉文字（掃位元組，取 title、description、lang、連結、nofollow、robots meta、canonical、編碼）。
- 用 reqwest 抓網頁：逾時、大小上限、User-Agent、轉址、Content-Type、gzip。
- 命令列：`fetch 網址 [--links] [--json]`、`extract page.html --base 網址 [--json]`。

### v0.5 爬蟲 ✅
- 設定檔欄位同 leansearch（`seeds`、`allowHosts`、`include`、`exclude`、`maxPages`、`maxDepth`、`delayMs`、`respectRobots`、`followNofollow`、`filter`），加 `concurrency`。
- tokio：每個主機一條佇列、遵守延遲與 robots.txt（含 Crawl-delay），不同主機同時抓；廣度優先、去重、`--state` 續爬。
- 用測試裡的本機假網站測。

### v0.6 過濾條件 ✅
- `minChars`、`maxChars`、`mustContainAny`、`mustContainAll`、`mustNotContain`、`include`、`exclude`、`languages`、`tagsAny`、`meta`、`metaMin`。
- 用在爬蟲的 `filter`、`filter` 指令、`index --filter`。

### v0.7 GitHub 轉接器 ✅
- 搜尋 API 列 repo，超過 1000 筆時把建立日期對半切；README、`lean-toolchain` 從 raw.githubusercontent.com 抓。
- `GITHUB_TOKEN`、限速時等待重試、`--state`、`--since`；輸出同 leansearch（`github:owner/name`、meta 有 stars、license…）。

### v0.8 增量更新 ✅
- `index --add`（同 id 取代）、`delete`、`compact`（合併分段）。
- `refresh`：用 ETag / Last-Modified 重新檢查爬過的頁面。

### v0.9 查詢語法與排名 ✅
- `OR`、`+詞`、`-詞`、`"片語"`、`title:`、`tag:`、`site:`、meta 條件（`stars:>=100`、`license:apache*`）、`--boost 欄位=權重`。
- meta 改成可查的 JSON 欄（fast field）。

### v0.10 rucloud 網站 ✅
- `apps/search/`：Worker（JS）＋ rusearch-wasm；`/`（搜尋頁）、`/api/search`、`/api/doc`、`/api/stats`、`/api/export`（leansearch-export/1）、`/health`。
- 索引包放應用資料夾或 R2（`rusearch pack` 產生）。
- `rucloud dev` 跑整合測試；同一份程式也能 `wrangler deploy`。

### v1.0 驗收與發佈準備 ✅
- 用 rucloud.cc 的 docker compose 在本機把 rucloud＋rusearch 跑起來，透過 rucloud 測搜尋頁與 API，記錄步驟與結果（[deploy.md](deploy.md)）。2026-12-18 驗收：`deploy/vm/run-vm-test.sh` 全程跑通，`apps/search/test.sh` 17 項全過、portal 200（雲端 VM 的 sandbox 擋 setns，以 podman+crun 等價執行同一份腳本與 compose 檔，差異見 deploy.md）。
- search.rucloud.cc 的部署設定與步驟（只寫文件，不動正式主機）：[deploy.md](deploy.md)。search 是「上傳的網站」，`scripts/upload-site.sh apps/search search` 部署，DNS 萬用字元已存在、憑證第一次連線自動申請。
- rupm：網站以 `app` 登記到 rupm.rucloud.cc 的步驟（[deploy.md](deploy.md)、`deploy/publish-rupm.sh` 預設 dry-run，名稱必須明寫 `rusearch`）；Rust 函式庫用 `rupm install rust:ccc-claude-opus/rusearch` 從 GitHub 裝。登記本身等 v1.0 push 後再做（本次不發布）。
- `bench` 指令、[format.md](format.md)、[api.md](api.md)。
