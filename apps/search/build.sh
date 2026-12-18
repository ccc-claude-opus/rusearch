#!/bin/sh
# 產生網站要的兩個檔案：
#   src/rusearch.wasm  rusearch-wasm（cargo build --profile wasm）
#   src/index.bin      索引包（rusearch pack）
# 用法：./build.sh [文件.jsonl… | -i 已建好的索引目錄]
# 沒給參數時用 data/sample.jsonl。需要 rustup target add wasm32-unknown-unknown。
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
# 參數裡的相對路徑以呼叫的位置為準
abs() { case "$1" in /*|-*) printf %s "$1" ;; *) printf %s "$PWD/$1" ;; esac; }
n=$#
while [ "$n" -gt 0 ]; do set -- "$@" "$(abs "$1")"; shift; n=$((n - 1)); done
cd "$root"

cargo build -q --release --bin rusearch
cargo build -q --profile wasm -p rusearch-wasm --target wasm32-unknown-unknown
wasm=target/wasm32-unknown-unknown/wasm/rusearch_wasm.wasm
if command -v wasm-opt >/dev/null 2>&1; then
  wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext "$wasm" -o "$here/src/rusearch.wasm"
else
  cp "$wasm" "$here/src/rusearch.wasm"
fi

if [ "${1:-}" = "-i" ]; then
  idx=$2
else
  idx=$(mktemp -d)/idx
  if [ $# -eq 0 ]; then set -- data/sample.jsonl; fi
  ./target/release/rusearch index "$@" -o "$idx"
fi
./target/release/rusearch pack -i "$idx" -o "$here/src/index.bin"
ls -l "$here/src/rusearch.wasm" "$here/src/index.bin"
