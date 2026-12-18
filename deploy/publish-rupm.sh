#!/bin/sh
# 把搜尋網站登記到 rupm（app:rusearch）。見 doc/deploy.md「登記到 rupm」。
# rupm 登記的是 GitHub 上的公開 repo，沒有上傳套件檔；apps/search 附的
# 預建 rusearch.wasm 與範例 index.bin 就是 install 下來能直接部署的本體。
#
# 預設 dry-run：只檢查（GitHub main 上檔案齊全、名稱未被佔用），不發布。
# 真的發布：RUPM_GITHUB_TOKEN=<對 ccc-claude-opus/rusearch 有 push 權限的 token> \
#             deploy/publish-rupm.sh --yes
# 或用 rupm CLI：rupm login && cd apps/search && rupm publish app --name rusearch
set -eu

REPO="ccc-claude-opus/rusearch"
PATH_IN_REPO="apps/search"
NAME="rusearch"

for f in wrangler.jsonc src/worker.js src/rusearch.wasm src/index.bin README.md; do
  printf '檢查 GitHub main 上有 %s/%s ... ' "$PATH_IN_REPO" "$f"
  curl -fsI --retry 2 --max-time 30 "https://raw.githubusercontent.com/$REPO/main/$PATH_IN_REPO/$f" >/dev/null \
    || { echo "找不到，先把 v1.0 push 到 GitHub main"; exit 1; }
  echo OK
done

printf '檢查名稱 app:%s ... ' "$NAME"
if curl -fs --retry 2 --max-time 30 "https://rupm.rucloud.cc/api/pkg/app/$NAME" >/dev/null 2>&1; then
  echo "已存在（可能是自己先前登記的，重跑 publish 會更新登記）"
else
  echo "名稱可用"
fi

BODY="{\"eco\":\"app\",\"repo\":\"$REPO\",\"path\":\"$PATH_IN_REPO\",\"name\":\"$NAME\"}"
echo "將送出：POST https://rupm.rucloud.cc/api/publish  $BODY"

if [ "${1:-}" != "--yes" ]; then
  echo "dry-run 結束（沒有發布）。要發布：RUPM_GITHUB_TOKEN=... $0 --yes"
  exit 0
fi

: "${RUPM_GITHUB_TOKEN:?需要 RUPM_GITHUB_TOKEN}"
curl -fsS -X POST "https://rupm.rucloud.cc/api/publish" \
  -H "Authorization: Bearer $RUPM_GITHUB_TOKEN" \
  -H "Content-Type: application/json" \
  -d "$BODY"
echo
echo "驗證：curl -fsS https://rupm.rucloud.cc/api/pkg/app/$NAME"
echo "安裝：rupm install app:$NAME"
