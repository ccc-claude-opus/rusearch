# 變更紀錄

## v1.0 — 驗收與發佈準備
- `rusearch bench -i 索引 [--rounds N] [--warmup N] [-n 筆數] [--boost …] [--json] [查詢…]`：
  每個查詢暖身後計時多輪，印平均／p50／p95／最慢（毫秒，含摘要）。
  沒給查詢用內建混合組（英文、中文、片語、`tag:`、meta、單字）。
  sample 索引（11 份）實測：多數查詢 0.015–0.051 ms，單字前綴查詢約 1.3 ms。
- 文件：`doc/deploy.md`（本機 docker compose 驗收、search.rucloud.cc 上線步驟、
  rupm 登記步驟）、`doc/format.md`（文件 JSONL、索引目錄、索引包 `RSPACK01`）、
  `doc/api.md`（HTTP API 與 wasm 介面）。
- 本機驗收：用 rucloud.cc 的 docker compose 排法跑 rucloud v1.7.1，
  部署搜尋網站成應用 `search`，經網域分派測 `apps/search/test.sh` 17 項全過、
  portal 200（`deploy/vm/run-vm-test.sh`；雲端 VM 的 sandbox 擋 setns，
  以 podman+crun 等價執行同一份腳本，差異見 doc/deploy.md）。
- `apps/search/` 附預建 `rusearch.wasm`（2,895,548 B）與範例 `index.bin`，
  `rupm install app:rusearch` 裝下來就能部署；`deploy/publish-rupm.sh`
  預設 dry-run 檢查登記條件，加 `--yes` 才真的登記（名稱必須是 `rusearch`，
  否則登記成 `app:search`）。不發 crates.io。
- wasm 索引包零複製載入（每個檔案是同一塊記憶體的切片）並 strip，約 2.9 MB。
- 版號 1.0.0。索引格式維持 `rusearch-tantivy-2`，v0.9 以後的索引不用重建。

## v0.10 — rucloud 搜尋網站
- `apps/search/`：Cloudflare Workers 寫法（`wrangler.jsonc` + `src/worker.js`），`import` 載入 `rusearch.wasm`
  （CompiledWasm）和索引包 `index.bin`（Data）；有 R2 綁定 `INDEX` 時改從 R2 讀。
- 路徑：`/`（搜尋頁，不用 JavaScript）、`/api/search`、`/api/doc`、`/api/stats`、`/api/export`、`/health`；
  `/search` 等不加 `/api` 也可以。錯誤是 `{"error":…}`（400、404、405、500），API 有 CORS。
- `rusearch export`、wasm `export`：`leansearch-export/1` JSONL；空查詢匯出全部，可以 `--boost`。
- `apps/search/build.sh`（建 wasm、索引包）、`apps/search/test.sh`（17 項整合測試）。
- 在 rucloud 1.8.0 `rucloud dev` 上跑過：內附索引、R2 索引兩種都全部通過。2 萬份文件（28 MB）的索引包 23.7 MB，
  wasm 載入 69 ms、記憶體 49 MB，查詢 4–23 ms（Node 22）。

## v0.9 — 查詢語法與排名
- 查詢語法：`OR`／`|`、`+詞`、`-詞`、片語（`""`、`“”`、`「」`、`『』`）、`title:`、`tag:`、`site:`、
  meta 條件（`stars:>=100`、`license:apache*`、`archived:true`）；索引裡沒有的 meta 欄位名當一般文字。
- `--boost 欄位[=權重]`（CLI、wasm 的 `boost`）：分數 × (1 + 權重 × log10(1 + 值))。
- 重排：前 100 筆依片語相連（×1.3）、詞的距離（最多 ×1.3）調整分數；分頁在重排之後。
- 索引格式 `rusearch-tantivy-2`：新增 `tagk`（整個標籤）、`metaf`（meta 的 JSON fast field：數字、布林、
  100 字以內的字串）。舊索引要重建。
- `tokenize --query` 印出解析後的查詢；`glob` 搬到 rusearch-core（wasm 也能用 `*` `?`）。
- 測試：每種語法、欄位、meta 比較、boost 換位、重排與分頁一致；wasm 用 Node 跑過語法查詢。

## v0.8 — 增量更新
- `rusearch index 文件… -o 索引 --add [--delete-file 清單]`：加進已有的索引，同 id 取代；索引不存在時新建。
  先刪清單裡的 id 再加文件。`--add` 沿用索引原本的內文存法、n 字切法。
- `rusearch delete -i 索引 id… [--file 清單]`、`rusearch compact -i 索引`（合併成一個分段、清掉舊檔）。
- `rusearch refresh 文件… -o 有變的.jsonl [--deleted 不見的.txt]`：用 `If-None-Match`、`If-Modified-Since` 重新檢查
  爬過的頁面。沒變、有變、不見（404、410、noindex、robots.txt 不准）、搬家（轉址：舊的刪、新的加）、錯誤（不動）、
  略過（不是網頁）。遵守 robots.txt（讀不到時整個網站這次不動），同一網站一次一個請求，不同網站同時查。
- 測試：分兩次加、改一份、加了再刪、`compact` 後，查詢結果（含分數）和整個重建一樣；
  假伺服器測 refresh 的每種結果和條件請求標頭。

## v0.7 — GitHub 轉接器
- `rusearch github 設定檔.json -o 輸出.jsonl [--state 狀態檔] [--max-repos N] [--query 查詢] [--since 日期] [--quiet]`。
- 設定檔欄位同 leansearch（`query`、`createdFrom`、`createdTo`、`maxRepos`、`fetchReadme`、`readmeNames`、`readmeMaxChars`、
  `detectLean`、`skipForks`、`skipArchived`、`searchDelayMs`、`rawDelayMs`、`concurrency`、`tokenEnv`、`filter`），
  加上 `apiBase`、`rawBase`、`maxRetries`、`maxPerQuery`（測試用）；拼錯欄位會報錯。
- 超過 1000 筆時把建立日期對半切；一頁的 README 同時抓（`concurrency`），收滿 `maxRepos` 就停，下次從同一頁接著。
- 限速：`Retry-After`、`x-ratelimit-remaining: 0` 等到 reset（最多 15 分鐘），伺服器錯誤指數退避；
  搜尋失敗時先存狀態再結束。沒有 token 時搜尋間隔改成 6.5 秒。token 只送給 API，不送給 raw。
- 狀態檔格式同 leansearch（`ranges`、`current`、`seen`、計數）。
- 測試用本機假 API：日期切段、fork 略過、限速重試、Lean 3/4 判斷、收滿後接著跑。
  實際對 GitHub 跑 `language:Lean`（沒有 token）收 3 個 Lean 4 repo 正常。
- 範例：`config/github-lean.json`、`config/github-lean4.json`。

## v0.6 — 過濾條件
- 條件欄位同 leansearch：`minChars`、`maxChars`、`mustContainAny`、`mustContainAll`、`mustNotContain`、`include`、
  `exclude`、`languages`、`tagsAny`、`meta`、`metaMin`；拼錯欄位會報錯。
- 詞的比對用同一個分詞器：英文等以詞為單位，中日韓泰等整段要連續出現（不跨標點）。
- 用在三個地方：爬蟲設定檔的 `filter`（不收但連結照跟）、`rusearch filter 條件 文件… -o 輸出 [--verbose]`
  （印出收幾份、不收的原因統計）、`rusearch index … --filter 條件`。
- `index` 可以一次給多個 JSONL 檔。
- 範例：`config/filter-lean.json`。

## v0.5 — 爬蟲
- `rusearch crawl 設定檔.json -o 輸出.jsonl [--state 狀態檔] [--max-pages N] [--concurrency N] [--quiet]`。
- 設定檔欄位同 leansearch（`seeds`、`allowHosts`、`include`、`exclude`、`maxPages`、`maxDepth`、`maxQueue`、`delayMs`、
  `respectRobots`、`followNofollow`、`userAgent`、`timeoutSec`、`maxBytes`），加上 `concurrency`（預設 8）；拼錯欄位會報錯。
- 用 tokio 同時抓多個網站：同一主機（含埠）一次一個請求、間隔 `delayMs` 或 robots.txt 的 Crawl-delay，
  主機在等的時候先抓別的主機。兩個網站同時爬的測試：時間沒有加倍，每個網站的請求間隔都夠。
- robots.txt（RFC 9309）：依 User-agent 分組、`*` 與 `$`、最長規則優先、Crawl-delay；4xx 全部允許，5xx 或連不上全部不爬。
- 狀態檔（JSON，格式同 leansearch）：佇列含進行中的網址、看過的網址、計數；每 20 頁存一次，先寫暫存檔再改名。
- 網址樣式比對（`*`、`?`）。
- 測試網站 `tests/fixtures/site`（robots.txt、noindex、nofollow、轉址、純文字、中文頁）。

## v0.4 — 抓網頁、HTML 轉文字、編碼
- `rusearch fetch 網址 [--links] [--json] [--timeout 秒]`：用 reqwest 抓一頁（rustls、HTTP/2、gzip），
  逾時、內文上限 5 MB（邊讀邊算，`Content-Length` 太大就不讀）、最多轉址 5 次，錯誤分成逾時、連不上、轉址太多、太大。
- `rusearch extract 檔案.html [--base 網址] [--links] [--json]`：本機 HTML 轉文件。
- 編碼判斷：BOM → `Content-Type` charset → HTML 開頭 1024 位元組的 `<meta charset>` → UTF-8，用 encoding_rs 解碼，
  壞位元組換成 U+FFFD。
- 回應轉文件：HTML 取標題、description、lang、canonical、robots meta、連結；Markdown、純文字取第一行當標題、
  抓 `[文字](網址)`、`<網址>`、裸網址；ETag、Last-Modified 記在 `meta`。其他內容型別略過。
- `file://` 網址讀本機檔案（內容型別看副檔名）。
- 測試用本機假伺服器：Big5、Shift_JIS、轉址、轉址迴圈、大小上限、逾時、User-Agent、If-None-Match。

## v0.3 — Unicode 分詞、改用 Tantivy、wasm
- 分詞器支援整個 Unicode（使用者要求，2026-12-18）：NFKC、大小寫折疊（含 ß、詞尾 ς）、去掉零寬字元與異體字選擇器；
  中日（漢字、假名、注音）、韓、泰、寮、高棉、緬甸等不用空白分詞的文字切 n 字詞，組合字元跟著前一個字；其他文字切詞。
  一段不分詞文字之後位置多跳一格，片語不會跨過標點。
- n 字切法四種（`--grams`），預設 `biend`：雙字詞加每段最後一字，一字查詢用前綴展開。實測一到六字查詢全部找得到，
  索引比單字＋雙字小 30%。類似 BPE 的詞表一字只找到 33%，不用。量測見 `doc/tokenize.md`。
- 索引與搜尋改用 Tantivy 0.27（使用者要求：好用又快就直接用）。和 v0.2 自己的引擎比，建索引快約 4 倍、查詢快 2–4 倍，
  找到的文件相同。v0.2 的分段格式、postings、文件庫拿掉（留在 git 紀錄）。
- 拆成三個 crate：`rusearch-core`（可以編成 wasm）、`rusearch`（命令列）、`rusearch-wasm`。
- 欄位：id、url、site、title、tags、tag、body、text（存的內文）、meta；n 字切法與內文存法記在 commit payload。
- 同 id 以後面的為準；`Writer::open_index` 可以再加、刪文件（命令列在 v0.8）。
- 命令列：`index`（建完合併成一個分段，`--heap-mb`）、`search`、`stats [--json]`、`get`、`pack`、`tokenize [--query]`。
- 索引包 `RSPACK01` 與 wasm 介面（`alloc`、`load`、`search`、`doc`、`stats`），wasm 3.5 MB。
- 量測（4 核心雲端容器，8.2 萬份中文文件、20 MB 文字）：建索引 4.3 秒，索引 54 MB（含全文）；
  wasm 在 Node 載入 0.12 秒、記憶體 110 MB，查詢多半 0.4–3 ms。
- 規劃書改寫：網站做成 rucloud 應用（v0.10），v1.0 用 rucloud.cc 的 docker compose 驗收。

## v0.2 — 磁碟索引
- 索引目錄：`index.json` 列出分段，每個分段是一個不再改動的目錄，所有檔案用 mmap 讀。
- 詞典用 fst；postings 128 份一塊，滿塊用 SIMD 位元壓縮（bitpacking），最後一塊用 varint；多塊時有跳躍表，記每塊最後的文件編號、各欄位最大詞頻與最短長度（之後剪枝用）。
- 詞的位置另存（差值 varint），片語和詞距不必重新讀內文。
- 文件庫用 zstd 分塊壓縮，內文另外存；`--body full / summary / none`。
- 建索引平行分詞、平行編 postings、平行壓縮文件塊。
- 命令列：`index 檔案 -o 目錄 [--body …]`、`search -i 目錄`、`stats -i 目錄`。
- 中文查詢一字、二字、三字以上都找得到：一字用單字、二字用雙字；三字以上的連續中文，它的雙字要在文件裡相鄰出現（用存好的位置判斷），所以「自然數」不會配到「自然」和「然數」分開出現的文件（使用者要求，2026-12-18）。
- 量測（4 核心雲端容器，合成的 37,800 份文件、95 MB JSONL）：建索引 2.3 秒、記憶體 690 MB；索引 full 75 MB、summary 44 MB、none 39 MB；查詢約 1 ms。

## v0.1 — 核心：分詞、文件、BM25F
- 分詞器直接掃 UTF-8：英數字（含帶重音的字母）轉小寫切詞；中日韓文字建索引時切單字加雙字，查詢時只用雙字。每個詞記位置，中英文用同一套片語規則。
- 文件 JSONL：平行解析、容許空行和 `#` 註解行、錯誤會指出行號、同 id 以後面的為準。
- 平行建記憶體內倒排索引（rayon 分塊分詞再依序合併），存各欄位詞頻與位置。
- BM25F 排名（標題 3、標籤 2、內文 1，各欄位各自做長度正規化）；稠密陣列累加分數，`select_nth_unstable` 取前 k 名。
- 摘要：找包含最多不同查詢詞的一段，命中處用 `【】` 標出。
- 命令列：`search`（`-n`、`--offset`、`--json`、`--and`、`--or`）、`stats`、`tokenize`。
- 規劃書 `doc/roadmap.md`。
