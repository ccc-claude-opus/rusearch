# rusearch API

搜尋網站（`apps/search/`，跑在 rucloud 或 Cloudflare Workers）的 HTTP API，
以及它底下的 wasm 介面。查詢語法見 README「查詢語法」；格式見 [format.md](format.md)。

## HTTP

所有路徑只接受 `GET`、`HEAD`（`OPTIONS` 回 CORS 預檢）；其他方法回 405。
`/api/x` 與 leansearch 的 `/x` 都可以（`/search`、`/doc`、`/stats`、`/export`），
尾巴多餘的 `/` 會被忽略。API 回應帶
`access-control-allow-origin: *` 與 `cache-control: public, max-age=60`。

錯誤一律是 JSON：`{"error": "…"}`，狀態碼 400（參數不對）、404（沒有這份文件／路徑）、
405（方法不對）、500（索引載入失敗等）。

### `GET /`

搜尋頁（HTML，不用 JavaScript）。參數：`q`、`offset`（預設 0）、`mode`、`boost`。
每頁 10 筆，摘要裡命中的詞用 `<mark>` 標出；沒給 `q` 時顯示索引文件數。

### `GET /api/search`

| 參數 | 預設 | 說明 |
|---|---|---|
| `q` | （空） | 查詢（語法見 README） |
| `n` | 10 | 回幾筆，上限 100 |
| `offset` | 0 | 從第幾筆開始，上限 10000 |
| `mode` | `auto` | `auto`（全部符合找不到時放寬成任一個）、`and`、`or` |
| `boost` | | meta 數字欄位加權：`stars`、`stars=0.3,forks=0.1`（分數 × (1 + 權重 × log10(1 + 值))） |

回應（和命令列 `search --json` 相同）：

```json
{
"query": "lean proof",
"total": 42,
"relaxed": false,
"offset": 0,
"count": 10,
"tookMs": 1.23,
"hits": [
{"id": "github:…", "url": "https://…", "title": "…", "score": 12.34,
"snippet": "……", "tags": ["lean4"], "meta": {"stars": 123}}
]
}
```

- `total` 是全部符合的筆數，`count` 是這一頁的筆數。
- `relaxed` 為 true 表示沒有文件包含全部的詞，改列包含任一個詞的（`mode=auto` 時）。
- `snippet` 裡命中的詞用 `` 包住；內文沒存（`--body none`）時用 `meta.description`。
- `score` 是 BM25（標題 3、標籤 2、內文 1）乘上 boost，再經第二輪
片語／詞距重排（前 100 名，片語相連 ×1.3、詞距最多 ×1.3）後的值，四捨五入到小數兩位。
- `tookMs` 在 wasm 裡量不到時鐘時為 0。

### `GET /api/doc?id=…`

一份文件的完整 JSON（`id`、`url`、`title`、`body`、`tags`、`meta`；
`body` 是索引裡存的內文，`--body summary` 時只有開頭 300 字、`none` 時是空字串）。
沒給 `id` 回 400，沒有這份文件回 404。

### `GET /api/stats`

```json
{"docs": 11, "segments": 1, "terms": 1234, "grams": "biend", "body": "full",
"format": "rusearch-tantivy-2", "source": "bundled", "loadMs": 12}
```

`source` 是索引包從哪裡載入：`bundled`（應用裡的 `src/index.bin`）或
`r2:<物件名稱>`；`loadMs` 是冷啟動載入索引包花的毫秒。

### `GET /api/export`

匯出 JSONL（`leansearch-export/1`），一行一筆。參數：`q`（空 = 全部）、
`max`（預設 1000，上限 100000）、`boost`。內容型別 `application/x-ndjson`。

```json
{"id": "github:…", "url": "https://…", "title": "…", "tags": ["lean4"],
"description": "…", "stars": 123, "forks": 4, "lean": "4", "toolchain": "…",
"license": "Apache-2.0", "updated": "2026-12-18T…", "score": 1.234}
```

欄位取自文件的 `meta` 同名欄位（`updated` 取 `meta.pushedAt`，
`description` 取 `meta.description`，沒有就取內文前 300 字）；沒有的值是 `null`。
命令列 `rusearch export -i idx` 產生同樣的格式。

### `GET /health`

純文字 `ok`。注意它不載入索引，只證明 Worker 活著；
要確認索引正常用 `/api/stats`。

## wasm 介面

`crates/wasm` 編出的 `rusearch.wasm`（`wasm32-unknown-unknown`，不用 wasm-bindgen）。
JavaScript 透過線性記憶體傳字串與位元組：

```text
p = alloc(n) 配置 n 位元組，JS 把資料寫進 memory[p..p+n]（所有權交給 wasm）
load(p, n) 載入索引包（RSPACK01）；成功回 0，失敗看 out
search(p, n) 參數 JSON：{"q":"…","n":10,"offset":0,"mode":"auto|and|or","boost":"stars=0.3"}
doc(p, n) 參數是文件 id（UTF-8）；沒有時結果是 null
export(p, n) 參數 JSON：{"q":"…","max":1000,"boost":"stars"}；結果是 JSONL
stats() 索引統計 JSON
out_ptr(), out_len() 上一個呼叫的結果（UTF-8）
```

- `search`／`doc`／`export`／`stats` 回傳結果長度；錯誤時結果是
`{"error":"…"}`，回傳值加上最高位元（`0x80000000`）。
- `search` 的 `n` 上限 100、`offset` 上限 10000；`export` 的 `max` 上限 100000。
- 一個 wasm 實例只載一份索引；`load` 再呼叫一次會換掉。
- 只測 wasm：`node scripts/wasm-smoke.mjs apps/search/src/rusearch.wasm apps/search/src/index.bin 搜尋 lean`。
