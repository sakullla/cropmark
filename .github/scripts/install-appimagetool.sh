#!/usr/bin/env bash
# 安装 appimagetool（Linux 发布包用）。优先使用固定 tag，其次退回 continuous。
# 设置 APPIMAGETOOL 路径供 `xtask bundle --format appimage` 使用。
set -euo pipefail

work="${RUNNER_TEMP:-${TMPDIR:-/tmp}}/appimagetool"
rm -rf "$work"
mkdir -p "$work"
cd "$work"

version="${APPIMAGETOOL_VERSION:-continuous}"
urls=(
  "https://github.com/AppImage/appimagetool/releases/download/${version}/appimagetool-x86_64.AppImage"
  "https://github.com/AppImage/AppImageKit/releases/download/continuous/appimagetool-x86_64.AppImage"
)

downloaded=""
for url in "${urls[@]}"; do
  echo "Downloading ${url}"
  if curl -fsSL --retry 3 --retry-delay 2 "$url" -o appimagetool.AppImage; then
    downloaded="$url"
    break
  fi
done
if [[ -z "$downloaded" ]]; then
  echo "Unable to download appimagetool; set APPIMAGETOOL_URL/APPIMAGETOOL_VERSION to a pinned asset." >&2
  exit 1
fi
echo "Using ${downloaded}"

chmod +x appimagetool.AppImage
# --appimage-extract 不需要 FUSE，适合容器/CI。
./appimagetool.AppImage --appimage-extract >/dev/null
tool="$work/squashfs-root/AppRun"
"$tool" --version || true

if [[ -n "${GITHUB_ENV:-}" ]]; then
  printf 'APPIMAGETOOL=%s\n' "$tool" >> "$GITHUB_ENV"
fi
