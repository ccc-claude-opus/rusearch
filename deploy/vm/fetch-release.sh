#!/bin/sh
# 在主機上下載 rucloud 官方 release（給 Dockerfile.vm）：./fetch-release.sh v1.7.1 [x86_64-unknown-linux-musl]
set -eu
v=$1; target=${2:-x86_64-unknown-linux-musl}
name="rucloud-$v-$target"
base="https://github.com/ccc-claude-opus/rucloud/releases/download/$v"
mkdir -p "$(dirname "$0")/release"; cd "$(dirname "$0")/release"
curl -fsSLO "$base/$name.tar.gz"
curl -fsSLO "$base/$name.tar.gz.sha256"
sha256sum -c "$name.tar.gz.sha256"
