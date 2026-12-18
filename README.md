# rusearch

用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋；網站跑在 [rucloud](https://github.com/ccc-claude-opus/rucloud)。

功能參考 [leansearch](https://github.com/ccc-lean/leansearch)（Lean 4 版），文件格式相同。索引和搜尋用
[Tantivy](https://github.com/quickwit-oss/tantivy)（Rust 的全文檢索函式庫），rusearch 自己做分詞（支援所有 Unicode 文字，
中日韓文用 n 字詞）、查詢轉換、摘要、爬蟲與 rucloud 網站。

規劃見 [doc/roadmap.md](doc/roadmap.md)，分詞的設計與量測見 [doc/tokenize.md](doc/tokenize.md)，
格式見 [doc/format.md](doc/format.md)，API 見 [doc/api.md](doc/api.md)，
部署與上線見 [doc/deploy.md](doc/deploy.md)，各版變更見 [CHANGELOG.md](CHANGELOG.md)。

## 建置

```sh
cargo build --release      # 建出 target/release/rusearch
cargo test
# wasm（給 rucloud 網站）
rustup target add wasm32-unknown-unknown
cargo build --profile wasm -p rusearch-wasm --target wasm32-unknown-unknown
```

## 使用

文件格式是 JSONL，一行一份文件，只有 `id` 必填：

```json
{"id": "github:leanprover/lean4", "url": "https://github.com/leanprover/lean4", "title": "lean4", "body": "…", "tags": ["lean4"], "meta": {"stars": 1}}
```

建索引再搜尋：

```sh
rusearch index data/sample.jsonl -o idx
rusearch search -i idx lean proof search
rusearch search -i idx -n 3 --json 搜尋引擎
rusearch stats -i idx
rusearch get -i idx github:leanprover-community/aesop
```

小資料也可以不建索引，直接搜 JSONL：

```sh
rusearch search data/sample.jsonl lean proof search
```

- 每個詞都要有；一份都沒有時改成有任一個詞就算（`--and` 不放寬、`--or` 一律任一個）。
- 排名是 BM25（標題 3、標籤 2、內文 1 加權），再把前 100 筆按「查詢詞照順序相連」（×1.3）
  和「詞靠得近」（最多 ×1.3）重排；摘要裡命中的詞用 `【】` 標出。
- 中文、日文、韓文、泰文等不用空白分詞的文字：一字、二字、三字以上都找得到，三字以上要整段相連出現才算
  （「自然數」不會配到「自然」和「然數」分開的文件）。
- 內文存多少：`--body full`（預設）、`summary`（開頭 300 字）、`none`（不存，摘要改用 `meta.description`）。
  內文一律全部索引，差別只在摘要和空間。
- n 字切法：`--grams biend`（預設）、`unibi`、`uni`、`unibitri`，見 [doc/tokenize.md](doc/tokenize.md)。

```sh
rusearch tokenize "東京ﾀﾜｰに行く Ｌｅａｎ４"     # 東京 | 京タ | タワ | ワー | ーに | に行 | 行く | く | lean4
rusearch tokenize --query "搜尋引擎 數"          # "搜尋@0 引擎@2" 數*
```

### 查詢語法

| 寫法 | 意思 |
|---|---|
| `a b` | 每個詞都要有（找不到時放寬成任一個） |
| `a OR b`、`a \| b`、`a\|b` | 有一個就好；`AND`、`&&` 可寫可不寫 |
| `+a`、`-b` | 一定要有、有就不要 |
| `"a b"`、`“a b”`、`「a b」`、`『a b』` | 片語，要照順序相連；`-"a b"` 不要這個片語 |
| `title:lean`、`title:"proof search"` | 詞（片語）在標題 |
| `tag:數學` | 有這個標籤（整個標籤比對，不分大小寫） |
| `site:github.com` | 網址主機是它或它的子網域（`www.` 不算） |
| `stars:>=100`、`stars:<10`、`year:=2024` | meta 數字比較（`>` `>=` `<` `<=` `=`） |
| `lean:4`、`license:apache*`、`archived:true` | meta 字串（不分大小寫，可用 `*` `?`）或布林 |

- 冒號前面要是英數、`_`、`-` 組成的名字；索引裡沒有這個 meta 欄位時整串當一般文字
  （`https://…`、`note: x` 也是一般文字）。
- 欄位條件都可以加 `-` 排除；只有欄位條件、沒有文字時，列出全部符合的文件。
- meta 欄位：數字、布林、100 字以內的字串可以查；巢狀物件、陣列、長字串只存不查。
- `--boost stars`、`--boost stars=0.5,forks=0.2`：分數乘上 `1 + 權重 × log10(1 + 值)`（權重預設 1），
  沒有這個欄位的文件不加分。

```sh
rusearch search -i idx 'tactic OR automation -tag:lean3 stars:>=100'
rusearch search -i idx --boost stars 'site:github.com "theorem prover"'
rusearch tokenize --query 'title:"build tool" +lean a|b'   # title:"build@0 tool@1" +lean (a | b)
```

v0.9 改了索引格式（`rusearch-tantivy-2`），舊索引要重建。

### 抓網頁

```sh
rusearch fetch https://example.org/ --links        # 標題、內文開頭、連結
rusearch fetch https://example.org/ --json >> docs.jsonl   # 一行文件 JSON，可以直接建索引
rusearch extract page.html --base https://example.org/page.html --json
```

- 編碼：BOM、`Content-Type` 的 charset、`<meta charset>`，都沒有當 UTF-8（Big5、GBK、Shift_JIS、EUC-KR 等都可以）。
- 逾時 20 秒（`--timeout`）、內文上限 5 MB、最多轉址 5 次、自動解 gzip；User-Agent 是 `rusearch/版本 (+專案網址)`。
- HTML 取標題、description（放在內文最前面）、lang、canonical、robots meta（noindex、nofollow）和連結；
  純文字和 Markdown 用第一行當標題，網址當連結。ETag、Last-Modified 記在 `meta`，之後更新用條件請求。
- `file://` 網址直接讀本機檔案。

### 爬網站

```sh
rusearch crawl config/example-site.json -o pages.jsonl --state crawl-state.json
rusearch index pages.jsonl -o idx
```

設定檔（JSON，欄位和 leansearch 相同，多了 `concurrency`）：

| 欄位 | 意思 | 預設 |
|---|---|---|
| `seeds` | 起始網址 | 必填 |
| `allowHosts` | 允許的主機（可用 `*`），空的話只爬起始網址的主機 | `[]` |
| `include` / `exclude` | 網址要符合其中一個樣式 / 符合就不收 | `[]` |
| `maxPages` / `maxDepth` / `maxQueue` | 最多抓幾頁、跟幾層連結、佇列多長 | 100 / 3 / 100000 |
| `delayMs` | 同一主機兩次請求的間隔（robots.txt 的 Crawl-delay 較長時用它） | 1000 |
| `concurrency` | 同時抓幾個網址；同一主機永遠一次一個 | 8 |
| `respectRobots` / `followNofollow` | 遵守 robots.txt / 跟 `rel=nofollow` 的連結 | `true` / `false` |
| `userAgent`、`timeoutSec`、`maxBytes` | User-Agent 名稱、逾時、內文上限 | `rusearch`、20、5000000 |

- 大致廣度優先；多個網站同時抓，每個網站照自己的間隔排隊，不會因為一個慢網站卡住別的。
- 有 `--state` 時每 20 頁存一次狀態（進行中的網址也記下來），中斷後再跑同一個指令接著爬，輸出附加到同一個檔案。
- `<meta name=robots>` 的 noindex 不收、nofollow 不跟連結；轉址後的網址也要符合條件。

### GitHub repo

用 GitHub 搜尋 API 列出 repo，再從 raw.githubusercontent.com 抓 README（同時抓好幾個），輸出 JSONL：

```sh
export GITHUB_TOKEN=...                       # 可省略，但沒有時搜尋每分鐘只能 10 次
rusearch github config/github-lean.json -o repos.jsonl --state gh.state --max-repos 500
rusearch github config/github-lean.json -o repos.jsonl --state gh2.state --since 2026-12-01   # 只看最近更新的
rusearch index repos.jsonl -o idx
```

一個查詢最多只拿得到 1000 筆，所以超過時把建立日期對半切，直到每段都在 1000 筆以內。
中途停掉（Ctrl-C、被限速太久）可以用同一個 `--state` 接著跑。

| 欄位 | 預設 | 意思 |
|---|---|---|
| `query` | （必填） | GitHub 搜尋語法，例如 `language:Lean stars:>=1` |
| `createdFrom` / `createdTo` | 2008-01-01 / 今天 | 建立日期範圍 |
| `maxRepos` | 1000000 | 最多收幾個 |
| `fetchReadme` / `readmeNames` / `readmeMaxChars` | true / README.md… / 100000 | README |
| `detectLean` | false | 看 `lean-toolchain`、`leanpkg.toml`，`meta.lean` 記 4 或 3 |
| `skipForks` / `skipArchived` | true / false | 略過 fork、封存的 repo |
| `searchDelayMs` / `rawDelayMs` | 2100 / 50 | 請求間隔（沒有 token 時搜尋間隔自動改成 6.5 秒） |
| `concurrency` | 4 | 同時抓幾個 README |
| `tokenEnv` | `GITHUB_TOKEN` | 從哪個環境變數讀 token（token 只送給 API） |
| `filter` | | 過濾條件，例如 `{"meta": {"lean": "4"}}` 只收 Lean 4 |

被限速時看 `Retry-After`、`x-ratelimit-reset` 等待後重試，伺服器錯誤用指數退避，最多 8 次。
每個 repo 的文件：id `github:owner/name`，內文是描述加 README，標籤是 topics 和語言，
`meta` 有 `stars`、`forks`、`language`、`license`、`createdAt`、`pushedAt`、`lean`、`toolchain` 等。

### 增量更新

索引不用每次重建。新抓到的文件用 `--add` 加進去，同 id 的舊文件自動作廢；也可以刪文件。
分段多了再合併：

```sh
# GitHub：只收某天以後有 push 的 repo，加進索引
rusearch github config/github-lean.json -o new.jsonl --since 2026-12-18
rusearch index new.jsonl -o idx --add

# 網頁：用 ETag / Last-Modified 重新檢查爬過的頁面，只輸出有變的，不見的列進刪除清單
rusearch refresh pages.jsonl -o changed.jsonl --deleted gone.txt
rusearch index changed.jsonl -o idx --add --delete-file gone.txt

rusearch delete -i idx https://example.org/old-page   # 直接刪（網頁的 id 就是網址）
rusearch compact -i idx                               # 合併成一個分段
```

- `--add` 用索引原本的內文存法和 n 字切法（給了不同的 `--body`、`--grams` 會提醒，不會改）。
- 合併直接用 Tantivy 的分段，不需要原始 JSONL，所以 `--body none` 的索引也能一直增量更新。
- 刪掉或被取代的文件在合併前還會稍微影響分數；`compact` 之後跟整個重建的結果一模一樣（有測試）。
- `refresh`：只檢查 id 是 http/https 網址的文件（`github:…` 略過）。304 或內容一樣是沒變；
  404、410、變成 noindex、robots.txt 現在不准算不見了；轉到別的網址時舊的算不見、新網址的文件算有變；
  逾時、5xx 等錯誤不動，下次再試。同一網站一次一個請求、間隔 `--delay-ms`（預設 1000），不同網站同時查
  （`--concurrency`，預設 8）。

### 過濾條件

爬的時候（設定檔的 `filter`）、事後（`filter` 指令）或建索引時（`index --filter`）都能用同一份條件：

```sh
rusearch filter config/filter-lean.json pages.jsonl -o kept.jsonl --verbose
rusearch index pages.jsonl more.jsonl -o idx --filter config/filter-lean.json
```

| 欄位 | 意思 |
|---|---|
| `minChars` / `maxChars` | 標題加內文的字數下限 / 上限 |
| `mustContainAny` / `mustContainAll` / `mustNotContain` | 至少一個詞 / 每個詞 / 任何一個就不收 |
| `include` / `exclude` | 網址樣式 |
| `languages` | 頁面語言（`meta.lang`），`zh` 也接受 `zh-TW`；沒有 lang 的照收 |
| `tagsAny` | 至少有其中一個標籤 |
| `meta` / `metaMin` | `meta` 欄位符合樣式（`{"language": "Lean*"}`）/ 數值下限（`{"stars": 10}`） |

詞的比對和搜尋一樣先正規化：英文以詞為單位（`lean` 不配 `leanprover`），中日韓等要整段連續出現
（「搜尋引擎」不配「搜尋。引擎」）。

### 匯出

```sh
rusearch export -i idx -o packages.jsonl --boost stars     # 全部，依星數排（leansearch-export/1）
rusearch export -i idx --max 200 tag:lean4 'stars:>=10'    # 印到標準輸出
```

一行一筆：`id`、`url`、`title`、`tags`、`description`（`meta.description`，沒有就取內文前 300 字）、
`stars`、`forks`、`lean`、`toolchain`、`license`（`meta` 同名欄位）、`updated`（`meta.pushedAt`）、`score`；沒有的值是 `null`。

### 量速度

```sh
rusearch bench -i idx                       # 內建混合查詢組（英文、中文、片語、tag、meta、單字）
rusearch bench -i idx 'lean proof' 數學      # 一個參數一個查詢
rusearch bench -i idx --rounds 50 --json --boost stars
```

每個查詢先暖身（預設 3 輪）再計時（預設 20 輪，回 10 筆），印平均、p50、p95、最慢（毫秒，
含摘要產生，不含開索引）。

### 搜尋網站（rucloud）

[`apps/search/`](apps/search/) 是 Cloudflare Workers 寫法的網站：Worker（JS）載入 rusearch-wasm 和索引包，
在 rucloud 上跑，也能 `wrangler deploy` 到 Cloudflare。

```sh
rustup target add wasm32-unknown-unknown
apps/search/build.sh 文件.jsonl…          # 產生 src/rusearch.wasm、src/index.bin（沒給檔案時用 data/sample.jsonl）
rucloud dev apps/search                   # http://localhost:8787
apps/search/test.sh                       # 整合測試
```

| 路徑 | 內容 |
|---|---|
| `/` | 搜尋頁（HTML，不用 JavaScript），`/?q=…&offset=…&boost=stars` |
| `/api/search?q=…&n=10&offset=0&mode=auto\|and\|or&boost=stars=0.3` | 搜尋結果 JSON |
| `/api/doc?id=…` | 一份文件；沒有時 404 |
| `/api/stats` | 文件數、分段、索引格式、索引從哪裡載入 |
| `/api/export?q=…&max=1000&boost=stars` | 匯出 JSONL（同上） |
| `/health` | `ok` |

`/search`、`/doc`、`/stats`、`/export` 也可以（同 leansearch）。索引大時放 R2：打開 `wrangler.jsonc` 裡的 `r2_buckets`
（綁定 `INDEX`，物件名稱 `INDEX_KEY`），`src/index.bin` 留空檔，再用 `rucloud r2 object put` 或 `wrangler r2 object put` 上傳。

只測 wasm：`node scripts/wasm-smoke.mjs apps/search/src/rusearch.wasm apps/search/src/index.bin 搜尋 lean`。

## 程式結構

| 位置 | 內容 |
|---|---|
| `crates/core/src/tokenize.rs` | Unicode 分詞：NFKC、大小寫折疊、不分詞文字的 n 字詞 |
| `crates/core/src/analyzer.rs` | 把分詞器接到 Tantivy |
| `crates/core/src/schema.rs` | 欄位、索引設定（n 字切法、內文存法） |
| `crates/core/src/query.rs` | 查詢語法 → Tantivy 查詢（一字前綴、多字片語、三欄加權、欄位與 meta 條件） |
| `crates/core/src/rank.rs` | 第二輪排名（片語、詞距） |
| `crates/core/src/engine.rs` | 開索引、搜尋、boost、匯出、取文件、統計 |
| `crates/core/src/writer.rs` | 建索引、同 id 取代、刪除、合併分段 |
| `crates/core/src/pack.rs` | 索引包（給 wasm） |
| `crates/core/src/snippet.rs`、`render.rs`、`doc.rs` | 摘要、輸出、文件 JSONL |
| `crates/core/src/glob.rs` | 網址、meta 字串的 `*` `?` 樣式 |
| `crates/wasm/src/lib.rs` | wasm 介面（`load`、`search`、`doc`、`export`、`stats`） |
| `apps/search/` | rucloud 搜尋網站（Worker、建置與測試腳本） |
| `src/main.rs` | 命令列 |
| `src/fetch.rs` | 抓網頁（reqwest）、編碼判斷、回應轉文件 |
| `src/crawl.rs`、`src/robots.rs` | 爬蟲、robots.txt |
| `src/filter.rs` | 過濾條件 |
| `src/github.rs` | GitHub 轉接器 |
| `src/refresh.rs` | 用條件請求重新檢查網頁 |
| `src/html.rs`、`src/urlx.rs`、`src/util.rs` | HTML 轉文字、URL 正規化、日期等工具 |

## 授權

MIT，見 [LICENSE](LICENSE)。
