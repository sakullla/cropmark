# Cropmark

**开源、全离线的跨平台截图套件**:区域 / 窗口 / 全屏截取、标注、贴图、长截图、录屏、离线 OCR,Windows / macOS / Linux 一套搞定。托盘常驻,热键即截,无账号、无云端、不上传任何数据。

![License](https://img.shields.io/badge/License-GPL--3.0-blue)
![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20macOS%20%7C%20Linux-success)
![Offline](https://img.shields.io/badge/OCR-100%25%20offline-orange)
[![Release](https://img.shields.io/github/v/release/sakullla/cropmark)](https://github.com/sakullla/cropmark/releases)

![Cropmark：截图、标注、贴图、长截图、录屏与中英文离线 OCR，支持 Windows、macOS 和 Linux](assets/readme/hero.png)

[**下载最新版本**](https://github.com/sakullla/cropmark/releases) · [查看功能图示](#功能图示) · [快速上手](#快速上手)

## 功能图示

### 截图、标注，再分享

用箭头、高亮和文字标出重点，添加留白、圆角与背景，再复制或导出。

![标注与美化功能示意：在虚构便签上添加边框、高亮和箭头，并以留白背景展示](assets/readme/annotation.png)

### 图片里的文字，离线提取

中文与英文模型随安装包提供，选中识别文字即可复制，全程在本机完成。

![离线 OCR 功能示意：从虚构中英文便签中选择文字并提取为可复制文本](assets/readme/offline-ocr.png)

*以上为使用虚构内容制作的功能示意图，非实机截图；界面以实际版本为准。*

## 为什么选 Cropmark

- **三大桌面平台全覆盖**:同一产品、同一交互,Windows、macOS、Linux 都有安装包。截图 + 贴图 + 长截图 + 录屏 + OCR 这一档功能里,同时支持三平台的选择几乎没有。
- **完全离线**:OCR 模型打进安装包,断网可用;没有账号体系,没有云端同步,没有任何遥测。识别、录制、导出全部在本机完成。
- **开源免费**:GPL-3.0,无广告、无功能订阅、无导出水印。
- **轻量常驻**:原生 Rust 构建,安装包小、内存占用低,平时只待在托盘里。

## 功能一览

### 截图

- 区域、窗口、全屏三种模式,默认热键 `Alt+Shift+A` / `Alt+Shift+W` / `Alt+Shift+S`,均可在设置中修改
- **元素级吸附**:自动识别并吸到窗口或界面控件边缘——Windows 走 UIA、macOS 走 AX、Linux X11 走窗口栈,三层命中自动降级
- 放大镜取色、选区键盘微调、延时截图、截图前自动隐藏自身窗口
- 保留原始物理像素:预览缩放只影响显示,复制与保存始终是原始分辨率无损 PNG
- 多显示器与 DPI 缩放感知的坐标处理

### 长截图

- 滚动拼接长图,支持纵向与横向两个方向
- 显式开始、逐段拼接、中途回退上一段、完成前逐段检视,不依赖不可控的自动滚动

### 录屏

- GIF / WebP / MP4 流式编码,输出即成品
- 录制 HUD:3-2-1 倒计时、空格暂停、Esc 停止,录制框可拖动、就绪态可缩放
- 录制中实时标注;片长与区域对齐所见即所得

### 贴图

- 截图钉在屏幕上置顶显示,支持缩放、透明度调节和鼠标穿透
- 对照资料、临时参考、多屏比较的常用姿势

### 标注

- 矩形、椭圆、箭头、画笔、荧光笔、文字、序号、气泡贴纸、马赛克、模糊、高亮聚焦、橡皮
- 裁剪、旋转,快照式撤销/重做

### OCR 与二维码

- 印刷体**中文 + 英文离线识别**,模型内置安装包,全程不联网
- 按坐标取字:在覆盖层和预览里直接选中识别结果复制
- 本地二维码识别与显式复制

### 导出与美化

- PNG / JPEG / WebP,质量可调,文件名模板化
- 一键美化:留白、圆角、阴影、渐变背景,直接产出适合分享的成品图

### 历史记录

- 截图历史带缩略图,可回看、重新复制、保存或删除
- 删除/清空有 8 秒限时撤销兜底

## 下载安装

从 [Releases](https://github.com/sakullla/cropmark/releases) 获取最新版本:

| 平台 | 格式 | 说明 |
| --- | --- | --- |
| Windows x64 | NSIS `.exe` | 安装包,显示名 Cropmark |
| macOS (Apple Silicon) | `.dmg` | macOS 14+;使用固定的自签证书,不提交 Apple 公证 |
| Linux x64 | `.AppImage` / `.deb` | X11 直接可用;Wayland 走 xdg-desktop-portal |

> **macOS 首次使用**:在「系统设置 › 隐私与安全性 › 屏幕录制」中允许 Cropmark;首次打开安装包如被拦,在「隐私与安全性」里点「仍要打开」。
> **Linux Wayland**:若桌面会话没有可用的截屏门户,产品内会说明原因;X11 会话不受影响。

## 与常见工具的对比

| | Cropmark | Snipaste | PixPin | ShareX | CleanShot X | Flameshot |
| --- | :---: | :---: | :---: | :---: | :---: | :---: |
| 平台 | Win + macOS + Linux | Win + macOS | Win + macOS | 仅 Windows | 仅 macOS | Win + macOS + Linux |
| 开源 | GPL-3.0 | 否 | 否 | 是 | 否 | 是 |
| 离线 OCR(中英) | 内置模型 | 无 | 有 | 有 | 有 | 无 |
| 长截图 | 纵向 + 横向 | 无 | 有 | 有 | 有 | 无 |
| 录屏 | GIF/WebP/MP4 | 无 | 有 | 有 | 有 | 无 |
| 贴图 | 有 | 有 | 有 | 有 | 有 | 有 |
| 授权 | 完全免费 | 免费(Pro 规划中) | 基础免费 + Pro 订阅 | 免费 | 付费 | 免费 |

*对比截至 2026-10,以各产品官方页面为准。*

Cropmark 的位置:**如果你只用一个平台,总有更强的单项工具;如果你要在多个平台间工作、或者在意数据不出本机,Cropmark 是目前唯一同时满足"三平台 + 全离线 + 开源 + 功能全"的选择。**

## 快速上手

1. 安装后启动,应用常驻托盘。macOS 上从 Dock、启动台或访达打开会显示设置,右键 Dock 图标可以截图、打开历史或设置。开机启动只留在菜单栏。关闭窗口不会退出
2. 按默认热键截取:`Alt+Shift+A` 区域 / `Alt+Shift+W` 窗口 / `Alt+Shift+S` 全屏
3. 截取成功进入预览:标注、取字、识别二维码、美化、复制或保存
4. 设置里可改热键、开机关联(默认关)、调整各功能开关;界面支持中文 / English

## 路线图

- [ ] 录屏声音录制(系统声音 + 麦克风)
- [ ] 应用内自动更新
- [ ] winget / Scoop / Homebrew / AUR 包管理器分发
- [ ] 更多界面语言

## 从源码构建

原生应用只需要 Rust stable(1.85+)与各平台桌面构建依赖,不需要 Node/npm、Vite、Tauri CLI 或 WebView。在对应主机上执行:

### Windows

```powershell
.\scripts\package-windows.ps1            # NSIS 安装包 -> src-tauri/target/release/bundle/nsis/
.\scripts\package-windows.ps1 -Debug     # debug 快速验证,产物在 src-tauri/target/debug/bundle/
```

需要 NSIS 3.x(`choco install nsis`)。安装器会把 OCR 用到的 `DirectML.dll` 与 exe 一起安装,发布前需验证它能随 exe 启动。

### macOS(macOS 14+,Xcode Command Line Tools)

```bash
bash scripts/package-macos.sh
# Cropmark.app 与 .dmg -> src-tauri/target/release/bundle/{macos,dmg}/
```

### Linux

Ubuntu 22.04 示例(原生构建不需要 WebKitGTK/GTK/AppIndicator 开发包):

```bash
sudo apt-get update
sudo apt-get install -y \
  build-essential curl wget file pkg-config libssl-dev patchelf \
  libx11-dev libxcb1-dev libxcb-randr0-dev
bash scripts/package-linux.sh
# AppImage 与 .deb -> src-tauri/target/release/bundle/{appimage,deb}/
```

AppImage 需要 `appimagetool`,可参考 `.github/scripts/install-appimagetool.sh`。日常开发用 `cargo run --manifest-path src-tauri/Cargo.toml` 启动原生应用（托盘常驻，可用 `--help` 查看调试窗口参数）。发布校验与打包使用独立的 `xtask` package:`cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check`。三平台配置与打包细节见 [`packaging/README.md`](packaging/README.md)。

启动计时沿用环境变量门控:`CROPMARK_STARTUP_TIMING=1 cargo run --manifest-path src-tauri/Cargo.toml` 在托盘/热键/窗口就绪后向 stderr 输出 `startup ready tray=<ready|unavailable> elapsed_ms=<n> epoch_ms=<unix-ms>`，用于同机比较迁移前后冷启动。

### 界面图标

[图标生成脚本](scripts/generate_ui_icons.py) 集中定义 24×24 矢量图形、设置分类图标和应用内品牌标志。执行 `python scripts/generate_ui_icons.py` 可更新 [SVG 文件](src-tauri/assets/icons) 和 Rust 索引。脚本仅使用 Python 标准库，构建应用时直接嵌入 SVG。可加 `--check` 校验文件是否同步，或加 `--sheet icons.svg` 导出图标总览。安装包、系统窗口和托盘沿用 `src-tauri/icons/v2/` 的平台资源。

### 离屏渲染与界面检查

原生窗口先将 egui 绘制到可复用的 wgpu 纹理，再由 GPU 合成到窗口。只有手动导出样图时才把像素读回内存。下面的命令直接生成 PNG，无需打开窗口、托盘或注册热键，可在有可用 wgpu 适配器的环境运行。

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui settings settings.png --section general
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui preview preview.png --theme dark --scale 1.5
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui guide guide.png --language en --size 760x600
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui history history.png
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui record-control recording.png
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui region-style tools.png --scale 1.5
cargo run --locked --manifest-path src-tauri/Cargo.toml -- --render-ui pin-menu pin.png
```

区域截图支持 `region-pick`、`region-drag`、`region`、`region-style` 和 `region-menu`，分别展示取色、拖选、选定、标注和更多菜单。它们使用真实选区引擎在内存中合成，操作图标和编辑器共用同一份 SVG，按物理尺寸以四倍边长采样并缓存。其他场景包括 `pin`、`pin-menu`、`ocr`、`qr`、`scroll`、`capture-delay`、`capture-error` 和 `toast`。

样图使用默认设置、空历史和内置示例图，不读取个人截图。输出目录须已存在，已存在的文件不会被覆盖。默认使用中文、浅色主题和窗口初始尺寸。设置页的 `--section` 支持 `capture`、`shortcuts`、`recording`、`history`、`export`、`general` 和 `about`。

`--size` 按逻辑像素指定宽高，最小为 320×96，倒计时和提示窗口分别允许 280×88 和 320×62。`--scale` 范围为 0.5 到 4，最终图像每边不超过 8192 像素且总计不超过 16,777,216 像素。窗口焦点、系统热键、屏幕采集和多屏缩放仍需桌面实测。

## 质量与发布

[CI 工作流](.github/workflows/ci.yml) 在 PR 和 `main` 推送时校验版本一致性、离线模型与打包资产,在 Windows / macOS / Linux 三平台运行 Rust 测试与 Clippy,并构建安装包(Windows 静默安装检查 `DirectML.dll` 与启动,Linux 解包执行 DEB/AppImage)。CI 不再运行前端构建、Node 发布脚本测试或 `npm ci`。

发布遵循:以 `src-tauri/Cargo.toml` 为唯一版本源（同步 `src-tauri/Cargo.lock` 的 `cropmark` 条目） → `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check --tag vX.Y.Z` 校验 → 提交并推送 `main` → 创建并推送 annotated tag。[发布工作流](.github/workflows/release.yml) 自动构建三平台安装包、校验 macOS 签名、updater 资产与 `latest.json` 完整性后发布 Release。详细研发与发布约定见 [AGENTS.md](AGENTS.md)。

## 许可

[GNU GPL-3.0](LICENSE)。界面、安装包、关于页和托盘只使用 **Cropmark** 名称与自有图标。
