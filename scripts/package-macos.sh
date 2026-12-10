#!/usr/bin/env bash
# 构建 Cropmark 原生 macOS 安装包（.app + DMG）。
# 旧 Tauri 构建仍可用 scripts/build-macos.sh，cutover 删除前端后再移除。
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "scripts/package-macos.sh must run on macOS." >&2
  exit 1
fi

identity="${APPLE_SIGNING_IDENTITY:--}"
xtask() {
  cargo run --locked --manifest-path src-tauri/Cargo.toml --bin xtask -- "$@"
}

app="$(xtask bundle --format app --sign-identity "$identity" | tail -n 1)"
dmg="$(xtask bundle --format dmg --sign-identity "$identity" | tail -n 1)"

echo "Cropmark.app: $app"
echo "Cropmark DMG: $dmg"
