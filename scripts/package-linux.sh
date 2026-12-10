#!/usr/bin/env bash
# 构建 Cropmark 原生 Linux 安装包（DEB + AppImage）。
# AppImage 需要 appimagetool：设置 APPIMAGETOOL，或参考
# .github/scripts/install-appimagetool.sh。
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

if [[ "$(uname -s)" != "Linux" ]]; then
  echo "scripts/package-linux.sh must run on Linux." >&2
  exit 1
fi

xtask() {
  cargo run --locked --manifest-path src-tauri/Cargo.toml --bin xtask -- "$@"
}

deb="$(xtask bundle --format deb | tail -n 1)"
appimage="$(xtask bundle --format appimage | tail -n 1)"

echo "Cropmark DEB: $deb"
echo "Cropmark AppImage: $appimage"
