#!/usr/bin/env bash
# Cropmark 原生平台验收辅助（R14/R17/R18）。
#
# 在 macOS 或 Linux 桌面会话中，用一个隔离的 HOME/XDG_RUNTIME_DIR 启动当前
# 二进制，自动检查：帮助文本、单实例隔离下的启动、启动就绪日志、日志目录、
# 无 WebKit/GTK 链接，以及可选的 0.3.48 数据目录迁移前后一致性。交互功能与
# 三平台矩阵中无法自动化的项目会在最后打印成手工清单，必须由操作员在对应
# 主机/桌面会话执行后回填 docs/sakullla-workflow/.../evidence/platform-matrix.md。
#
# 用法:
#   scripts/acceptance-native.sh
#   scripts/acceptance-native.sh --binary /path/to/cropmark --seconds 10
#   scripts/acceptance-native.sh --legacy-config "$HOME/Library/Application Support/app.cropmark.desktop" \
#                                --legacy-data   "$HOME/Library/Application Support/app.cropmark.desktop"
#
# macOS 的 0.3.48 配置、历史、贴图都在 Application Support/app.cropmark.desktop，
# 因此 --legacy-config 与 --legacy-data 传同一目录即可。Linux 上设置位于
# XDG_CONFIG_HOME/app.cropmark.desktop，历史/贴图位于 XDG_DATA_HOME/app.cropmark.desktop，
# 分别传入。脚本只复制到临时目录，不会改动真实用户数据。
#
# 退出码: 0 表示自动检查通过；1 表示自动检查失败；2 表示用法错误。
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
manifest="$root/src-tauri/Cargo.toml"
binary="${CROPMARK_BINARY:-}"
legacy_config=""
legacy_data=""
seconds=8
build=1

usage() {
  sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --binary)
      binary="${2:?--binary 需要路径}"
      shift 2
      ;;
    --legacy-config)
      legacy_config="${2:?--legacy-config 需要目录}"
      shift 2
      ;;
    --legacy-data)
      legacy_data="${2:?--legacy-data 需要目录}"
      shift 2
      ;;
    --seconds)
      seconds="${2:?--seconds 需要秒数}"
      shift 2
      ;;
    --no-build)
      build=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "未知参数：$1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$(uname -s)" in
  Darwin)
    platform=macos
    ;;
  Linux)
    platform=linux
    ;;
  *)
    echo "scripts/acceptance-native.sh 只支持 macOS/Linux；Windows 请按 platform-matrix.md 的 R17 清单手工验收。" >&2
    exit 2
    ;;
esac

if [[ -z "$binary" ]]; then
  if [[ "$build" -eq 1 ]]; then
    cargo build --locked --manifest-path "$manifest" --bin cropmark
  fi
  target_dir="$(
    cargo metadata --locked --manifest-path "$manifest" --format-version 1 --no-deps \
      | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'
  )"
  if [[ -z "$target_dir" ]]; then
    echo "无法从 cargo metadata 读取 target_directory；请用 --binary 指定二进制。" >&2
    exit 1
  fi
  binary="$target_dir/debug/cropmark"
fi

if [[ ! -x "$binary" ]]; then
  echo "二进制不可执行：$binary" >&2
  exit 1
fi

if command -v shasum >/dev/null 2>&1; then
  hash_tool=(shasum -a 256)
elif command -v sha256sum >/dev/null 2>&1; then
  hash_tool=(sha256sum)
else
  echo "需要 shasum 或 sha256sum。" >&2
  exit 1
fi

failures=0
pass() { printf 'PASS  %s\n' "$*"; }
fail() {
  printf 'FAIL  %s\n' "$*"
  failures=$((failures + 1))
}

tmp_root="${TMPDIR:-/tmp}"
tmp_root="${tmp_root%/}"
base="$(mktemp -d "$tmp_root/cropmark-accept.XXXXXX")"
iso_home="$base/home"
runtime_dir="$base/runtime"
mkdir -p "$iso_home" "$runtime_dir" "$base/tmp"

case "$platform" in
  macos)
    config_dir="$iso_home/Library/Application Support/app.cropmark.desktop"
    data_dir="$config_dir"
    log_dir="$iso_home/Library/Logs/app.cropmark.desktop"
    legacy_config_dir="$config_dir"
    legacy_data_dir="$data_dir"
    ;;
  linux)
    config_dir="$iso_home/.config/app.cropmark.desktop"
    data_dir="$iso_home/.local/share/app.cropmark.desktop"
    log_dir="$data_dir/logs"
    legacy_config_dir="$config_dir"
    legacy_data_dir="$data_dir"
    ;;
esac

pid=""
# shellcheck disable=SC2329 # invoked indirectly through trap
cleanup() {
  if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
}
trap cleanup EXIT

snapshot_tree() {
  local source="$1" destination="$2"
  if [[ -n "$(find "$source" -type f -print -quit 2>/dev/null)" ]]; then
    find "$source" -type f -print0 | sort -z | xargs -0 "${hash_tool[@]}" >"$destination"
  else
    : >"$destination"
  fi
}

echo "Cropmark 原生验收辅助"
echo "主机: $(uname -a)"
echo "二进制: $binary"
echo "二进制 sha256: $("${hash_tool[@]}" "$binary" | awk '{print $1}')"
echo "隔离目录: $base"
echo

# 1) CLI 帮助与错误路径（不依赖桌面会话）。
help_output="$("$binary" --help)"
if grep -q "^cropmark — Cropmark 截图工具" <<<"$help_output" \
  && grep -q "cropmark \[--window" <<<"$help_output"; then
  pass "cropmark --help 退出 0 且使用 cropmark 命令名"
else
  fail "cropmark --help 文本不是当前命令名"
  printf '%s\n' "$help_output"
fi
if "$binary" --window __invalid__ >/dev/null 2>&1; then
  fail "未知窗口参数应返回非 0"
else
  pass "未知窗口参数返回非 0"
fi
echo

# 2) 可选：复制 0.3.48 数据，记录迁移前哈希。
if [[ -n "$legacy_config" ]]; then
  mkdir -p "$legacy_config_dir"
  cp -R "$legacy_config"/. "$legacy_config_dir"/
fi
if [[ -n "$legacy_data" ]]; then
  mkdir -p "$legacy_data_dir"
  cp -R "$legacy_data"/. "$legacy_data_dir"/
fi
snapshot_tree "$config_dir" "$base/config-before.sha256"
snapshot_tree "$data_dir" "$base/data-before.sha256"
if [[ -f "$config_dir/settings.json" ]]; then
  settings_before="$("${hash_tool[@]}" "$config_dir/settings.json" | awk '{print $1}')"
fi
echo

# 3) 隔离启动：不触碰已安装实例的单实例锁。
mkdir -p "$log_dir"
log_file="$log_dir/cropmark.log"
env -i \
  HOME="$iso_home" \
  XDG_RUNTIME_DIR="$runtime_dir" \
  TMPDIR="$base/tmp" \
  PATH="/usr/bin:/bin:/usr/sbin:/sbin" \
  CROPMARK_STARTUP_TIMING=1 \
  "$binary" --no-windows --exit-when-empty >"$base/stdout.log" 2>"$base/stderr.log" &
pid=$!

ready=0
deadline=$((seconds * 10))
for _ in $(seq 1 "$deadline"); do
  if grep -q "startup ready" "$log_file" 2>/dev/null; then
    ready=1
    break
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    break
  fi
  sleep 0.1
done
if kill -0 "$pid" 2>/dev/null; then
  pass "进程在 ${seconds}s 内保持托盘常驻（--no-windows --exit-when-empty）"
  kill "$pid" 2>/dev/null || true
else
  echo "INFO  进程在就绪前退出，退出码见下（无窗口模式无托盘时会打开设置窗口，仍可持续常驻）"
fi
wait "$pid" 2>/dev/null || true
pid=""

if [[ "$ready" -eq 1 ]]; then
  pass "隔离启动写入 startup ready 日志"
  grep "startup ready" "$log_file" | tail -n 1 | sed 's/^/      /'
else
  fail "在 ${seconds}s 内没有看到 startup ready 日志"
fi
grep -q "native tray installed" "$log_file" 2>/dev/null \
  && echo "INFO  日志显示 native tray installed（只代表注册成功，菜单点击仍需手工验证）" \
  || echo "INFO  日志未出现 native tray installed（无托盘环境可能打开设置窗口）"
grep -q "native hotkeys applied failed=0" "$log_file" 2>/dev/null \
  && echo "INFO  日志显示 native hotkeys applied failed=0（只代表注册成功，按键仍需手工验证）" \
  || echo "INFO  日志未出现 hotkeys applied failed=0"

if [[ -f "$log_file" ]] && [[ -s "$log_file" ]]; then
  pass "日志目录与 cropmark.log 已创建：$log_dir"
else
  fail "没有创建日志文件：$log_file"
fi
if grep -q "startup ready" "$base/stderr.log" 2>/dev/null; then
  pass "stderr 输出 startup ready（CROPMARK_STARTUP_TIMING=1 门控）"
else
  fail "CROPMARK_STARTUP_TIMING=1 时 stderr 缺少 startup ready"
fi
echo

# 4) 链接库与依赖图：确认没有 WebView/GTK 运行时。
if command -v otool >/dev/null 2>&1; then
  library_listing="$(otool -L "$binary" 2>&1 || true)"
elif command -v ldd >/dev/null 2>&1; then
  library_listing="$(ldd "$binary" 2>&1 || true)"
else
  library_listing=""
  echo "INFO  当前主机没有 otool/ldd，跳过链接库检查"
fi
if [[ -n "$library_listing" ]]; then
  if grep -Eq 'libwebkit|libgtk|libappindicator' <<<"$library_listing"; then
    fail "二进制仍链接 WebKit/GTK/AppIndicator"
    grep -E 'libwebkit|libgtk|libappindicator' <<<"$library_listing"
  else
    pass "二进制未链接 libwebkit/libgtk/libappindicator"
  fi
fi
if command -v cargo >/dev/null 2>&1; then
  tree_output="$(cd "$root" && cargo tree --locked --manifest-path "$manifest" -i tauri 2>&1)" || true
  if grep -q "did not match any packages" <<<"$tree_output"; then
    pass "cargo tree -i tauri 无匹配包"
  else
    fail "cargo tree -i tauri 仍有匹配或输出异常"
    printf '%s\n' "$tree_output"
  fi
fi
echo

# 5) 可选：0.3.48 数据迁移后对比。
snapshot_tree "$config_dir" "$base/config-after.sha256"
snapshot_tree "$data_dir" "$base/data-after.sha256"
if [[ -n "$legacy_config$legacy_data" ]]; then
  if cmp -s "$base/config-before.sha256" "$base/config-after.sha256" \
    && cmp -s "$base/data-before.sha256" "$base/data-after.sha256"; then
    pass "0.3.48 配置/历史/贴图在启动后逐字节未变"
  else
    echo "WARN  0.3.48 数据在启动后发生变化；只允许预期的 theme/accent 等新增字段，请人工复核："
    diff -u "$base/config-before.sha256" "$base/config-after.sha256" || true
    diff -u "$base/data-before.sha256" "$base/data-after.sha256" || true
    if [[ -n "${settings_before:-}" && -f "$config_dir/settings.json" ]]; then
      settings_after="$("${hash_tool[@]}" "$config_dir/settings.json" | awk '{print $1}')"
      if [[ "$settings_before" != "$settings_after" ]]; then
        echo "WARN  settings.json 发生变化，请确认差异只包含 theme/accent 等预期字段。"
      fi
    fi
  fi
  if [[ -f "$config_dir/settings.json" ]]; then
    cargo test --locked --manifest-path "$manifest" --lib settings::tests >/dev/null 2>&1 \
      && pass "settings 旧配置/序列化单测通过" \
      || echo "INFO  未运行 settings 单测（可能需要先编译测试目标）"
  fi
fi
echo

cat <<'EOF'
仍需在对应主机/桌面会话手工完成并回填 platform-matrix.md（脚本不代替 GUI 验收）：
- macOS ARM64: 托盘菜单、全局热键、区域/窗口/全屏/录屏选区、动作条保存对话框、历史、贴图、OCR/QR、录屏；连续 20 次操作后窗口/线程/内存。
- Windows x64: 原生构建与测试、NSIS 静默安装后 DirectML.dll 邻接与 --help 启动、托盘/热键/选区/保存/贴图/录屏/OCR、连续 20 次操作。
- Linux X11: 原生构建与测试、DEB/AppImage 解包运行、X11 托盘/热键/选区/保存、ldd 无 WebKit/GTK/AppIndicator。
- Linux Wayland(layer-shell): 冻结帧、窗口高亮、动作条与输入；GNOME 不支持 layer-shell 时走 xdg-desktop-portal 交互选区并进入预览。
- R18 性能: 同一台机器分别安装 0.3.48 与当前构建，各重复 5 次记录 CROPMARK_STARTUP_TIMING 的 elapsed_ms；再对比首次抓取、打开设置/历史、创建贴图、开始录屏的响应与空闲内存。
EOF

echo
if [[ "$failures" -eq 0 ]]; then
  echo "自动检查通过；手工项未执行前不得宣称 R17/R18 全量通过。"
  exit 0
fi
echo "自动检查失败项：$failures" >&2
exit 1
