#!/usr/bin/env bash
# 构建 IM 服务端镜像。
# Cargo.toml 用 path = "../drafftink-contracts"，独立仓库后需把契约 crate 放进 build context。
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ ! -f .ci-contracts/Cargo.toml ]; then
  echo "准备 build context：拉取 drafftink-contracts 到 .ci-contracts/"
  if [ -f "../drafftink-contracts/Cargo.toml" ]; then
    cp -R ../drafftink-contracts .ci-contracts
  else
    git clone --depth 1 https://github.com/gqxx408/drafftink-contracts.git .ci-contracts
  fi
fi

exec docker build -t drafftink-im-server:local .
