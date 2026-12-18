# rusearch 部署

搜尋網站（`apps/search/`）跑在 [rucloud](https://github.com/ccc-claude-opus/rucloud) 上：
Worker（JS）載入 `rusearch.wasm` 與索引包，冷啟動載入一次，之後每個請求直接查。
索引在應用資料夾裡（`src/index.bin`），或放 R2（見下）。

## 本機驗收（rucloud.cc 的 docker compose）

v1.0 的驗收方式：在自己的機器上用
[rucloud.cc](https://github.com/ccc-site/rucloud.cc) 的 docker compose 把
rucloud 跑起來，再把搜尋網站部署上去，透過 rucloud 的網域分派測搜尋頁與 API。
不連正式主機。

```sh
deploy/vm/run-vm-test.sh <工作資料夾> [文件.jsonl… | -i 索引目錄]
```

腳本做的事：

1. 在工作資料夾 clone `ccc-site/rucloud.cc` 與 `ccc-claude-opus/rucloud`，
   排法和正式主機的 `/home/service` 一樣（`rucloud.cc/`、`rucloud/`、`state/`、`secrets/`）。
2. `rucloud.toml` 經 `make-vm-toml.py` 改成測試版：拿掉 HTTPS、邊緣埠改 8080；
   密鑰檔放假的測試值。
3. 映像 `rucloud-cc:v1.7.1`：rucloud 官方 release 執行檔（SHA-256 驗證）+ Node 24，
   和正式主機同版（`RUCLOUD_VERSION` 可改）。
4. `docker compose -f docker-compose.yml -f docker-compose.vm.yml up -d`，
   等管理 API（127.0.0.1:8799）的 `/health`。
5. `apps/search/build.sh` 建 wasm 與索引包（沒給文件時用 `data/sample.jsonl`），
   用管理 API 部署成應用 `search`（和正式上線的 `upload-site.sh` 同一條路）。
6. 對 `http://search.rucloud.cc:8080/`（`--resolve` 到 127.0.0.1，走網域分派）
   跑 `apps/search/test.sh` 整合測試，並確認 portal 首頁還是 200。
7. 測完 `docker compose down`（`KEEP=1` 保留容器自己看）。

需要：docker（含 compose）、git、curl、python3、cargo、`wasm32-unknown-unknown` target。

### 驗收結果（2026-12-18）

在雲端 VM（Ubuntu 24.04、1.5 CPU）跑 `deploy/vm/run-vm-test.sh` 全程，
腳本、compose 檔、Dockerfile、rucloud 設定都未修改：

- 映像 `rucloud-cc:v1.7.1` 建置成功（release tarball SHA-256 驗證通過，映像 260 MB）。
- compose up 後邊緣 8080、管理 8799 與各應用埠都起來，`/health` 輪詢通過。
- `build.sh` 建出 wasm（2,891,195 B，無 wasm-opt）與 sample 索引包；
  部署成應用 `search` 成功（打包 922.3 KB）。
- `apps/search/test.sh` 對 `http://search.rucloud.cc:8080/` **17 項全過**
  （health、stats、search、中文、查詢語法、doc、export、搜尋頁、跳脫、CORS、
  404／400／405 等），portal 首頁 200。腳本 exit 0，測完容器自動 down。

誠實註記：這台 VM 是 user namespace 裡的 sandbox，擋 `setns`，真的 Docker
跑不起來（`network_mode: host` 的 libnetwork 與 runc 都死在 setns）。
上面是用 podman + crun 等價執行同一份腳本與 compose 檔的結果，差異只有
compose 工具（podman-compose）與容器 uid（0，正式主機是 1003）；
podman-compose 合併 healthcheck 的語意和 docker compose 不同（陣列串接），
所以 healthcheck 那行在等價執行裡是壞的，靠腳本自己的 curl 輪詢確認健康。
在一般 Linux 機器上直接跑腳本就是真 docker compose，不需要這些調整。

## 上線到 search.rucloud.cc

只寫步驟；正式主機的操作照
[rucloud.cc 的維護指南](https://github.com/ccc-site/rucloud.cc)（記憶體只有 1 GB，
先看剩多少；不要開 Cloudflare Proxied；機密只放 `secret/`）。

search 是「上傳的網站」：不在 `rucloud.toml` 裡，部署是經 SSH 通道呼叫管理 API，
不停機、不必重開容器。DNS 的 `*.rucloud.cc` 已指到主機，不用新增記錄；
HTTPS 憑證在第一次有人連線時由 rucloud 向 Let's Encrypt 自動申請。

```sh
# 1. 先在 rusearch repo 建好要上線的索引（範例：GitHub Lean repo）
rusearch github config/github-lean.json -o repos.jsonl --state gh.state
rusearch index repos.jsonl -o idx
rusearch stats -i idx
rusearch bench -i idx            # 確認查詢速度
apps/search/build.sh -i idx      # 產生 apps/search/src/rusearch.wasm 與 src/index.bin

# 2. 本機先測一次
rucloud dev apps/search          # http://localhost:8787
apps/search/test.sh              # 索引不是 sample 時，17 項裡的筆數檢查會不同，逐項看

# 3. 看主機記憶體（每個 Worker 應用約多一個 Node 程序 20–60 MB，索引包另外算）
cd /Users/Shared/ccc/project/site/rucloud.cc
scripts/status.sh

# 4. 部署（新增或更新同一個指令）
scripts/upload-site.sh /Users/Shared/ccc/project/muse/rust/rusearch/apps/search search

# 5. 驗證（第一次連線會申請憑證，可能要等幾秒再試）
curl -fsS https://search.rucloud.cc/health
curl -fsS 'https://search.rucloud.cc/api/stats'
curl -fsS 'https://search.rucloud.cc/api/search?q=lean+proof'
apps/search/test.sh https://search.rucloud.cc   # 用 sample 索引時應 17 項全過
```

- 更新索引 = 重跑第 1、4 步（重新 pack、重新部署）。上傳的網站保留最近 10 個版本，
  出問題在主機上 `rucloud rollback search` 回上一版。
- 索引大到不適合放應用資料夾時改放 R2：打開 `apps/search/wrangler.jsonc` 的
  `r2_buckets`（綁定 `INDEX`），`src/index.bin` 留空檔，
  `rucloud r2 object put apps/search rusearch-index/index.pack --file index.pack`
  上傳索引包後再部署。之後換索引只要換 R2 物件並重新部署（或重啟應用）讓它重載。
  記憶體估算：索引包大小約等於常駐記憶體（零複製載入），2 萬份文件約 24 MB 包、
  49 MB 記憶體；1 GB 主機上先確認 `scripts/status.sh` 的可用記憶體夠。
- 搜尋頁標題是 `wrangler.jsonc` 的 `vars.SITE_TITLE`。

## 登記到 rupm（不發 crates.io）

rupm 登記的是 GitHub 上的公開 repo（程式碼留在 GitHub），沒有上傳套件檔這回事。
`apps/search/` 附預建的 `rusearch.wasm` 與範例 `index.bin`，所以
`rupm install app:rusearch` 裝下來就能直接部署（範例索引，換自己的索引照上面第 1 步）。

前提：v1.0 已 push 到 GitHub main；GitHub token 對 `ccc-claude-opus/rusearch`
有 push 權限（rupm 用 token 驗證身分後即丟棄，不保存）。

```sh
rupm login
cd /Users/Shared/ccc/project/muse/rust/rusearch/apps/search
rupm publish app --name rusearch    # 名稱必須明寫，否則登記成 app:search（資料夾名）
rupm info app:rusearch              # 驗證
```

等同的 API：`POST https://rupm.rucloud.cc/api/publish`，
body `{"eco":"app","repo":"ccc-claude-opus/rusearch","path":"apps/search","name":"rusearch"}`。

Rust 函式庫／命令列不登記、也不發 crates.io（名稱是別人的）：
`rupm install rust:ccc-claude-opus/rusearch` 直接從 GitHub 裝、釘在目前 commit，
repo 公開、根目錄 `Cargo.toml` 正常即可。
