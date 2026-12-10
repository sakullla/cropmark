#!/usr/bin/env bash
# 安装 minisign（updater 签名用）。发布签名只在 Linux 跑一次，三个平台的包
# 都由这里签名，因此只需要这一个 runner 具备 minisign。
set -euo pipefail

if command -v minisign >/dev/null 2>&1; then
  minisign -v
  exit 0
fi

sudo apt-get update
sudo apt-get install -y --no-install-recommends minisign
minisign -v
