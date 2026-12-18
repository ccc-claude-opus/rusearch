# rusearch 格式

三種格式：文件 JSONL（輸入）、索引目錄（本機）、索引包（給網站）。
版本字串寫在索引裡，格式不合時程式會直接報錯叫你重建，不會默默讀錯。

## 文件 JSONL

一行一份文件（UTF-8 JSON），只有 `id` 必填：

```json
{"id": "github:leanprover/lean4", "url": "https://github.com/leanprover/lean4", "title": "lean4", "body": "…", "tags": ["lean4"], "meta": {"stars": 123}}
```

| 欄位 | 型別 | 說明 |
|---|---|---|
| `id` | 字串（必填、非空） | 文件的唯一編號。網頁用網址，GitHub repo 用 `github:owner/name`。同一個 id 出現多次（或 `--add` 加進已有索引）時以後面的為準，舊的作廢 |
| `url` | 字串 | 顯示與 `site:` 查詢用；可省略 |
| `title` | 字串 | 排名權重 3 |
| `body` | 字串 | 內文，全部索引，排名權重 1 |
| `tags` | 字串陣列 | 排名權重 2；`tag:` 查整個標籤（不分大小寫） |
| `meta` | 物件 | 任意 JSON。數字、布林、100 字以內的字串可以查（`stars:>=100`、`license:apache*`、`archived:true`）也可以 `--boost`；巢狀物件、陣列、長字串只存不查 |

- 空行和 `#` 開頭的行略過；欄位給 `null` 當作沒給。
- 格式和 leansearch 相同，兩邊的 JSONL 可以互餵。
- 匯出格式 `leansearch-export/1` 見 [api.md](api.md)。

## 索引目錄

`rusearch index 文件.jsonl -o idx` 產生的目錄，底層是
[Tantivy](https://github.com/quickwit-oss/tantivy) 0.27 的索引（分段、倒排索引、
fast field、文件庫），外加 rusearch 自己的設定。

- 格式版本：`rusearch-tantivy-2`（v0.9 起）。寫在 Tantivy commit 的 payload 裡，
  連同 n 字切法（`grams`）與內文存法（`body`）一起存；開索引時讀回來，
  版本不同就報錯（舊索引重建：重新跑 `index`）。
- `meta.json` 在目錄裡就是索引的標記；沒有它的目錄不當索引開。
- 欄位：

  | 欄位 | 索引 | 存起來 | 用途 |
  |---|---|---|---|
  | `id` | 原字串 | ✓ | 更新、刪除、`/api/doc?id=` |
  | `url` | – | ✓ | 顯示 |
  | `site` | 原字串 | – | 網址主機（小寫、去 `www.` 與埠），`site:` 查詢 |
  | `title` | 分詞＋位置 | ✓ | 排名權重 3 |
  | `tags` | 分詞＋位置 | – | 標籤合成一段文字，排名權重 2 |
  | `tag` | 原字串 | ✓ | 每個標籤一個值，取回文件用 |
  | `tagk` | 原字串 | – | 小寫後的標籤，`tag:` 查詢 |
  | `body` | 分詞＋位置 | – | 內文全文，排名權重 1 |
  | `text` | – | 看 `--body` | `full` 存全文、`summary` 存開頭 300 字、`none` 不存（摘要改用 `meta.description`）。內文一律全部索引，差別只在摘要與空間 |
  | `meta` | – | ✓ | 原始 JSON 物件 |
  | `metaf` | – | fast field | meta 的短值（數字、布林、≤100 字字串轉小寫），meta 條件與 `--boost` 用 |

- 分詞器是 rusearch 自己的 Unicode 分詞（見 [tokenize.md](tokenize.md)），
  建索引與查詢用同一套；n 字切法記在 payload，查詢自動照索引的切法走。
- 增量更新（`index --add`、`delete`）會產生新分段與刪除標記；
  `compact` 合併成一個分段，之後查詢結果（含分數）和整個重建一模一樣。
  合併前被刪／被取代的文件還會稍微影響分數。
- 本機讀取用 mmap；同一個目錄可以多個 process 同時讀，不要同時寫。

## 索引包（`RSPACK01`）

`rusearch pack -i idx -o index.pack` 把索引目錄打包成一個檔案，給
rucloud / Cloudflare Workers 的 wasm 整包載入記憶體（wasm 沒有 mmap）。

格式（little endian）：

```text
"RSPACK01"                      8 bytes magic
u32                             檔案數
每個檔案：
  u32                           檔名長度
  檔名（UTF-8，不含 / 與 ..）
  u32                           內容長度
  內容
```

- 只收目前有效的分段檔案與 `meta.json`；已合併掉、被刪掉的舊檔不進包。
- 載入時零複製：每個檔案是同一塊記憶體的切片（唯讀目錄），
  所以記憶體約等於包大小加查詢工作區。2 萬份文件（28 MB 文字）的包約
  23.7 MB，wasm 載入約 69 ms、記憶體約 49 MB（Node 22，v0.10 量測）。
- 包裡的索引格式同上（`rusearch-tantivy-2`）；wasm 與包的格式版本不合時
  載入直接報錯。
- 更新網站索引 = 重新 `pack` 後重新部署，或上傳到 R2 換掉物件
  （見 [deploy.md](deploy.md)）。包是唯讀的，不能在網站上增量更新。

## 版本對照

| rusearch | 索引格式 | 索引包 | 說明 |
|---|---|---|---|
| v0.3–v0.8 | `rusearch-tantivy-1` | `RSPACK01` | |
| v0.9 起 | `rusearch-tantivy-2` | `RSPACK01` | 新增 `tagk`、`metaf`；舊索引要重建 |
