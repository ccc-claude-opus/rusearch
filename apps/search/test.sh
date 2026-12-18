#!/bin/sh
# 對跑起來的網站做整合測試（索引用 data/sample.jsonl）。
# 用法：./test.sh [網址]，預設 http://127.0.0.1:8787
#   依網域分派時：CURL_EXTRA='--resolve search.rucloud.cc:8080:127.0.0.1' ./test.sh http://search.rucloud.cc:8080
set -eu
base=${1:-http://127.0.0.1:8787}
extra=${CURL_EXTRA:-}
fail=0
check() { # 說明 期望字串 curl 參數…
  name=$1; want=$2; shift 2
  got=$(curl -s --noproxy '*' $extra "$@" 2>&1 || true)
  case "$got" in
    *"$want"*) echo "ok   $name" ;;
    *) echo "FAIL $name：要有 $want"; echo "     得到：$(printf %s "$got" | head -c 300)"; fail=1 ;;
  esac
}
code() { curl -s --noproxy '*' $extra -o /dev/null -w '%{http_code}' "$@"; }
check health ok "$base/health"
check stats '"docs":11' "$base/api/stats"
check stats-leansearch-path '"format":"rusearch-tantivy-2"' "$base/stats"
check search '"id":"github:leanprover-community/aesop"' "$base/api/search?q=%22proof+search%22"
check search-chinese '"id":"web:zh-lean"' "$base/api/search?q=%E6%95%B8%E5%AD%B8"
check search-syntax '"total":4' "$base/api/search?q=tag:lean4+-title:lake"
check search-n '"count":1' "$base/search?q=lean&n=1"
check doc '"title":"lake"' "$base/api/doc?id=github:leanprover/lake"
check export '"description":' "$base/api/export?q=tag:lean4&max=2"
check page '<mark>' "$base/?q=lean+proof"
check page-escape '&#60;script&#62;' "$base/?q=%3Cscript%3E"
check cors 'access-control-allow-origin: *' -D - -o /dev/null "$base/api/stats"
[ "$(code "$base/api/doc?id=nope")" = 404 ] && echo "ok   doc-404" || { echo "FAIL doc-404"; fail=1; }
[ "$(code "$base/api/search?q=x&n=abc")" = 400 ] && echo "ok   bad-param-400" || { echo "FAIL bad-param-400"; fail=1; }
[ "$(code -X POST "$base/api/search")" = 405 ] && echo "ok   post-405" || { echo "FAIL post-405"; fail=1; }
[ "$(code "$base/api/nope")" = 404 ] && echo "ok   path-404" || { echo "FAIL path-404"; fail=1; }
[ "$(curl -s --noproxy '*' $extra "$base/api/export?max=100" | wc -l)" -eq 11 ] && echo "ok   export-all" || { echo "FAIL export-all"; fail=1; }
exit $fail
