#!/usr/bin/env bash
# 在測試機上用 rucloud.cc 的 docker compose 架 rucloud，再把 rusearch 搜尋網站部署上去測試。
# 不連正式主機：所有東西都在 <工作資料夾> 裡，和主機的 /home/service 同樣排法：
#   <工作資料夾>/rucloud.cc   ccc-site/rucloud.cc 的 clone（docker compose 在這裡跑）
#   <工作資料夾>/rucloud      ccc-claude-opus/rucloud 的 clone（設定檔裡的應用）
#   <工作資料夾>/state        資料（admin-token、部署的網站…）
#   <工作資料夾>/secrets      測試用的密鑰檔（假的）
#
# 用法：deploy/vm/run-vm-test.sh <工作資料夾> [文件.jsonl… | -i 索引目錄]
# 環境變數：RUCLOUD_VERSION（預設 v1.7.1，同 rucloud.cc）、KEEP=1（測完不要停容器）
# 需要：docker（含 compose）、git、curl、python3、cargo、wasm32-unknown-unknown target。
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
[ $# -ge 1 ] || { sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
work=$(mkdir -p "$1" && cd "$1" && pwd); shift
ver=${RUCLOUD_VERSION:-v1.7.1}
say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

say "準備 $work"
[ -d "$work/rucloud.cc/.git" ] || git clone -q https://github.com/ccc-site/rucloud.cc "$work/rucloud.cc"
[ -d "$work/rucloud/.git" ] || git clone -q https://github.com/ccc-claude-opus/rucloud "$work/rucloud"
mkdir -p "$work/state" "$work/secrets"
for f in $(grep -o '/secrets/[A-Za-z0-9_.-]*\.env' "$work/rucloud.cc/rucloud.toml" | sort -u); do
  [ -f "$work$f" ] || printf 'AUTH_SECRET=vm-test-only\n' > "$work$f"
done
chmod 600 "$work"/secrets/*.env 2>/dev/null || true
uid=${SERVICE_UID:-1003}; gid=${SERVICE_GID:-1003}
chown -R "$uid:$gid" "$work/state" "$work/secrets" 2>/dev/null || sudo chown -R "$uid:$gid" "$work/state" "$work/secrets"

say "rucloud.vm.toml（拿掉 HTTPS、邊緣埠 8080）"
cd "$work/rucloud.cc"
python3 "$here/make-vm-toml.py" rucloud.toml > rucloud.vm.toml
cp "$here/docker-compose.vm.yml" .

say "映像 rucloud-cc:$ver（Dockerfile.vm）"
if ! docker image inspect "rucloud-cc:$ver" >/dev/null 2>&1; then
  b=$(mktemp -d)
  cp "$here/Dockerfile.vm" "$here/fetch-release.sh" "$b/"
  "$b/fetch-release.sh" "$ver"
  docker build -q -f "$b/Dockerfile.vm" --build-arg "RUCLOUD_VERSION=$ver" -t "rucloud-cc:$ver" "$b"
  rm -rf "$b"
fi

say "docker compose up"
export RUCLOUD_VERSION=$ver
compose=(docker compose -f docker-compose.yml -f docker-compose.vm.yml)
"${compose[@]}" up -d --no-build
for _ in $(seq 1 60); do curl -fs --noproxy '*' -o /dev/null http://127.0.0.1:8799/health && break; sleep 2; done
curl -fs --noproxy '*' -o /dev/null http://127.0.0.1:8799/health || { "${compose[@]}" logs --tail 50; exit 1; }

say "建 rusearch 網站（apps/search/build.sh $*）"
"$root/apps/search/build.sh" "$@"

say "部署成 search（和 upload-site.sh 一樣用 rucloud deploy 經過管理 API）"
token=$(cat "$work/state/admin-token")
docker run --rm --network host -e "RUCLOUD_ADMIN_TOKEN=$token" -v "$root/apps/search:/app:ro" "rucloud-cc:$ver" \
  deploy /app --app search --admin http://127.0.0.1:8799 -m "run-vm-test.sh"

say "測試 http://search.rucloud.cc:8080/（Host 分派，--resolve 到 127.0.0.1）"
status=0
CURL_EXTRA='--resolve search.rucloud.cc:8080:127.0.0.1' "$root/apps/search/test.sh" http://search.rucloud.cc:8080 || status=$?
code=$(curl -s --noproxy '*' -o /dev/null -w '%{http_code}' -H 'Host: rucloud.cc' http://127.0.0.1:8080/)
echo "其他應用：portal（rucloud.cc 首頁）$code"
[ "$code" = 200 ] || status=1

if [ "${KEEP:-0}" != 1 ]; then
  say "docker compose down"
  "${compose[@]}" down
fi
exit $status
