#!/usr/bin/env bash
# Windows NSIS 打包：优先复用 Tauri 已缓存的 makensis，避免联网下载超时。
# 用法：bash scripts/build-windows-installer.sh [bundle-type]

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BUNDLE="${1:-nsis}"
if [ "$#" -gt 0 ]; then
  shift
fi

if [ -z "${NSIS_PATH:-}" ]; then
  for candidate in \
    "$HOME/AppData/Local/tauri/NSIS/Bin" \
    "$HOME/AppData/Local/tauri/NSIS-3.13/Bin" \
    "$HOME/.tauri/NSIS/Bin" \
    "$HOME/.tauri/NSIS-3.13/Bin"
  do
    if [ -f "$candidate/makensis.exe" ]; then
      export NSIS_PATH="$candidate"
      echo "[installer] reuse NSIS at $NSIS_PATH"
      break
    fi
  done
fi

cd "$ROOT/apps/desktop-tauri"
exec node ../../web/node_modules/@tauri-apps/cli/tauri.js build --bundles "$BUNDLE" "$@"
