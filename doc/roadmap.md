# rusearch 規劃書

用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。功能參考 [leansearch](https://github.com/ccc-lean/leansearch)（Lean 4 版），
但架構不照抄，而是從頭照 Rust 的長處設計：零複製讀檔、多核心、非同步網路、緊湊的二進位格式。

這份規劃隨時可以改。每一版是一個小版本號，做完就附測試、寫 CHANGELOG、commit 並推上 main。

## 設計原則

- **效能優先**：索引檔用 mmap 直接讀，不先載入記憶體；建索引用全部核心；網路用非同步 I/O 同時抓很多主機。
- **可以用套件，不完全合用就自己寫**。目前選的套件：

  | 用途 | 套件 | 為什麼 |
  |---|---|---|
  | 詞典 | `fst` | 有限狀態轉換器，詞典壓得很小、可直接 mmap、支援前綴與範圍掃描 |
  | 讀索引 | `memmap2` | 索引檔 mmap，作業系統負責快取，開索引幾乎不花時間 |
  | 平行 | `rayon` | 分詞與建 postings 分給所有核心 |
  | 文件庫壓縮 | `zstd` | 文件塊壓縮率高、解壓快，空間預算（約 1 GB）內放得下全文 |
  | 雜湊 | `rustc-hash` | 建索引時的雜湊表比預設的 SipHash 快 |
  | JSON | `serde` / `serde_json` | 文件 JSONL、設定檔、API |
  | 網路 | `tokio` + `reqwest`（rustls） | 爬蟲和 GitHub 轉接器同時抓多個主機 |
  | HTTP 伺服器 | `axum` | 多執行緒、非同步的搜尋 API |
  | 熱換索引 | `arc-swap` | 索引更新時無鎖換新，查詢不中斷 |
  | URL | `url` | WHATWG 標準的 URL 解析 |
  | 命令列 | `clap` | 子指令與參數 |

  自己寫的部分：分詞（直接掃 UTF-8）、BM25F 排名與 top-k、postings 編碼、HTML 轉文字（掃位元組，不建 DOM）、
  robots.txt、網址樣式比對、查詢語法、過濾條件、文件庫格式。

- **文件格式**和 leansearch 相同（JSONL，一行一份文件：`id`、`url`、`title`、`body`、`tags`、`meta`），
  兩邊的爬蟲輸出、設定檔、匯出格式都可以互通。
- **測試不依賴網路**：爬蟲、GitHub 轉接器都用測試裡啟動的本機假伺服器測。

## 架構

```
來源 ──> 文件 JSONL ──> 索引器（rayon 平行）──> 分段索引（mmap）──> 搜尋（CLI / HTTP API）
 │
 ├─ 網頁爬蟲（tokio，每主機一條禮貌佇列、robots.txt、條件、續爬）
 ├─ GitHub 轉接器（搜尋 API、切日期、README、Lean 版本）
 └─ 重新檢查（ETag / Last-Modified）
```

### 分段的檔案（和 leansearch 不同的地方）

| 檔案 | 內容 |
|---|---|
| `terms.fst` | 詞 → 詞編號（fst，mmap） |
| `terms.bin` | 每個詞固定長度的一筆：df、postings 位置、positions 位置、這個詞能拿到的最高分 |
| `postings.bin` | 每個詞的文件編號差值與三個欄位的次數，128 筆一塊，塊頭記最後一個編號與塊內最高分，可以跳塊 |
| `positions.bin` | 詞在文件裡的位置（差值編碼），片語和詞距直接用，不必重新讀內文分詞 |
| `norms.bin` | 每份文件三個欄位的長度（固定寬度，mmap 直接索引） |
| `ids.fst` | 文件 id → 文件編號，刪除和 `/doc?id=` 用 |
| `store/head.*` | 文件的 id、url、title、tags、meta，zstd 壓縮的塊 |
| `store/body.*` | 內文，另外存，看 `--body full / summary / none` |
| `fast/` | `meta` 的欄位存成「欄」：數字欄（f64）和字串欄，`stars:>=100`、`--boost stars` 不必解壓文件 |
| `meta.json` | 格式版本、文件數、詞數、內文存法、各欄位總長度；最後寫，有它才算完整 |

搜尋時：
1. 查詢詞在 fst 裡找到詞編號，讀 `terms.bin` 拿 postings 位置。
2. 用 BM25F（標題 3、標籤 2、內文 1）累加分數。詞多時用 MaxScore 跳過不可能進前 k 名的文件。
3. 片語、詞距用 `positions.bin` 判斷，條件（`stars:>=100`）用 `fast/` 的欄，都不讀內文。
4. 只有前 n 名才解壓文件塊做摘要。

## 版本

### v0.1 核心：分詞、文件、BM25F ✅
- 分詞器：直接掃 UTF-8；英數字（含帶重音的字母）轉小寫切詞；中日韓文字切單字加雙字（bigram）。
- 讀入文件 JSONL（容許 `#` 開頭的註解行和空行），同 id 以後面的為準。
- 記憶體內倒排索引，BM25F 排名（標題 3、標籤 2、內文 1），前 k 名用堆積選。
- 摘要：找命中最密的一段內文，命中詞用 `【】` 標出。
- CLI：`search <docs.jsonl> 查詢`、`stats`、`tokenize`，`-n`、`--json`。
- 每個詞都要有；一份都沒有時放寬成有任一個詞就算（`--and` / `--or`）。

### v0.2 磁碟索引 ✅
- 上面列的分段格式：fst 詞典、分塊 postings、positions、norms、zstd 文件庫、`--body full / summary / none`。
- 建索引用 rayon 平行分詞，每個執行緒建一部分 postings 再合併。
- CLI：`index docs.jsonl -o idx [--body ...]`、`search -i idx`、`stats -i idx`。
- 量測索引大小與建索引速度。

### v0.3 URL、HTML、抓網頁
- URL 正規化（小寫主機、去預設埠、去 `#`、解相對路徑、排序不動查詢字串）。
- HTML 轉文字：掃位元組，略過 script/style，取 title、meta description、`<html lang>`、連結、`rel=nofollow`、robots meta、canonical。
- 用 reqwest 抓網頁：逾時、大小上限、User-Agent、轉址、Content-Type、gzip。
- CLI：`fetch 網址 [--links] [--json]`、`extract page.html --base 網址 [--json]`。

### v0.4 爬蟲
- 設定檔欄位同 leansearch（`seeds`、`allowHosts`、`include`、`exclude`、`maxPages`、`maxDepth`、`delayMs`、`respectRobots`、`followNofollow`、`filter`），
  加上 `concurrency`（同時抓幾個主機）。
- tokio：每個主機一條佇列、各自遵守延遲和 robots.txt 的 Crawl-delay，不同主機同時抓。
- 廣度優先、深度與頁數上限、去重；`--state` 中斷後可以接著爬，輸出附加。
- 用測試裡啟動的本機假網站測。

### v0.5 過濾條件
- 欄位同 leansearch：`minChars`、`maxChars`、`mustContainAny`、`mustContainAll`、`mustNotContain`、`include`、`exclude`、`languages`、`tagsAny`、`meta`、`metaMin`。
- 用在爬蟲設定的 `filter`、`filter` 指令、`index --filter`。

### v0.6 GitHub 轉接器
- 搜尋 API 列 repo，超過 1000 筆時把建立日期對半切；README 和 `lean-toolchain` 從 raw.githubusercontent.com 同時抓。
- `GITHUB_TOKEN`、限速時等待重試、`--state` 續抓、`--since`。
- 輸出和 leansearch 相同的文件（`github:owner/name`，`meta` 有 stars、forks、license、pushedAt、lean、toolchain…）。
- API 和 raw 的網址可以設定，測試指到本機假伺服器。

### v0.7 增量更新
- `index.json` 列出分段；`--add` 加新分段，同 id 的舊文件作廢（每個分段一個刪除位元圖）。
- `delete`、`--delete-file`、`compact`（直接合併 postings 和壓縮好的文件塊，不需原始 JSONL）。
- `refresh`：用 ETag / Last-Modified 條件請求重新檢查爬過的頁面，同時檢查多個主機。
- 跨分段搜尋時用全部有效文件的統計算分，結果和整個重建一樣。

### v0.8 查詢語法與排名
- `OR`、`+詞`、`-詞`、`"片語"`、`-"片語"`、`title:`、`tag:`、`site:`、`meta` 條件（`stars:>=100`、`lean:4`、`license:apache*`）。
- 片語（用 positions，看全文，不受 `--body` 影響）、詞距加分、`--boost 欄位=權重`。
- MaxScore 動態剪枝：只算有機會進前 k 名的文件。

### v0.9 HTTP 搜尋 API
- `serve`：axum，`/search`、`/doc`、`/export`（`leansearch-export/1` 格式，給 rupm）、`/stats`、`/health`、搜尋頁 `/`。
- 索引目錄更新後自動換新（arc-swap，不擋正在進行的查詢）。
- `export` 指令。

### v1.0 穩定版
- `bench` 指令：開索引、一組查詢的時間（平均、中位數、p95）與記憶體。
- 用真實資料（GitHub 上的 Lean repo）量測，和 leansearch 的數字對照。
- 文件：`doc/format.md`（格式固定，之後改格式要加版本號）、`doc/api.md`。
