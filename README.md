<div align="center">

# Cropmark

**截图里的字，直接复制。要对照的图，贴在手边。**

[**下载 Cropmark**](https://github.com/sakullla/cropmark/releases/latest)　·　[安装指南](#下载安装)　·　[快捷键](#快捷键)　·　[反馈问题](https://github.com/sakullla/cropmark/issues)

[![Cropmark 截图编辑器，右侧可以调整背景、留白、圆角和阴影，下方可以选择标注工具](assets/readme/showcase.png)](https://github.com/sakullla/cropmark/releases/latest)

开源免费　·　无需注册　·　中英文离线取字　·　Windows / macOS / Linux

</div>

按下 **Alt + Shift + A**，框住屏幕上想留下的部分。接下来可以只复制一行文字，画个箭头发给同事，或把整张图钉在另一个窗口上方。

## 从图片里复制一段话

扫描件里的地址、视频里的字幕、错误弹窗里的代码，都可以框起来取字。点预览里的 **取字**，搜索关键词，选中需要的几行复制。中英文混排也可以一起识别。

![离线取字示意图，左侧选中便签里的中英文，右侧显示可复制的文字](assets/readme/offline-ocr.png)

模型随安装包提供，断网也能用。处理合同、账单或内部文档时，图片留在电脑上。

> 经常取字？在 **设置 → 热键** 里给「直接区域取字（OCR）」绑定一个快捷键，下次框选后就能直接看结果。

## 发一张看得懂的截图

提问题时，先用箭头指向出错的按钮，再用序号标出操作顺序。发教程时，给截图加一点留白，选个背景，调好圆角和阴影。最后直接复制到聊天框，或保存成 PNG、JPEG、WebP。

![标注示意图，用方框、箭头和高亮标出需要关注的两行文字](assets/readme/annotation.png)

## 边看边做，少切几次窗口

| 你正在做的事 | 试试这样用 |
| --- | --- |
| 一边看文档，一边改配置 | 把参数表**贴图置顶**，调低透明度。开启鼠标穿透后，可以直接操作下面的窗口。 |
| 分享一整段聊天或一张宽表格 | 用**长截图**纵向或横向拼接。接错一段就回退，保留前面已经截好的部分。 |
| 演示一个偶尔才出现的问题 | 框选区域**录屏**，在关键步骤加标注，保存为 MP4、GIF 或 WebP。 |
| 刚复制了新内容，又想找回上一张图 | 到**历史记录**里看缩略图，重新复制、标注或贴到桌面。 |
| 想打开电脑屏幕上的二维码 | 框住二维码，在预览里查看解析结果，再决定是否复制。 |

## 下载安装

在 [最新版下载页](https://github.com/sakullla/cropmark/releases/latest) 的 **Assets** 中选择对应文件。

| 系统 | 下载文件 | 首次使用 |
| --- | --- | --- |
| Windows x64 | `.exe` | 运行安装程序，启动后在任务栏通知区域找到 Cropmark。 |
| macOS 14+ · Apple 芯片 | `.dmg` | 将应用拖到「应用程序」，在「隐私与安全性」中授予屏幕录制权限。 |
| Linux x64 | `.deb` 或 `.AppImage` | Debian / Ubuntu 可安装 DEB。使用 AppImage 时，先给文件添加执行权限。 |

<details>
<summary>首次打开遇到问题？</summary>

- **macOS 提示无法验证开发者**　当前安装包使用自签名证书，未经过 Apple 公证。确认文件来自本项目的发布页后，可在「系统设置 → 隐私与安全性」中选择「仍要打开」。
- **Wayland 无法截图**　检查桌面环境对应的 `xdg-desktop-portal` 服务是否可用，并在系统弹窗中允许共享屏幕。
- **启动后找不到窗口**　Cropmark 会驻留在系统托盘或菜单栏。从图标菜单可以打开设置、查看历史或退出应用。

</details>

## 快捷键

| 操作 | 默认快捷键 |
| --- | --- |
| 框选区域 | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>A</kbd> |
| 截取窗口 | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>W</kbd> |
| 截取全屏 | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>S</kbd> |

在 Mac 上用 <kbd>Option</kbd> 代替 <kbd>Alt</kbd>。如果快捷键和其他应用冲突，可以从托盘打开 **设置 → 热键** 修改。取字、长截图、录屏、重复上次区域和隐藏全部贴图也可以单独绑定。

## 参与项目

欢迎在 [Issues](https://github.com/sakullla/cropmark/issues) 分享使用场景或反馈问题。遇到取字错误时，一小块脱敏后的原图和期望文字最有帮助。

<details>
<summary>从源码运行、测试与打包</summary>

安装 Rust stable 和对应平台的[桌面构建依赖](packaging/README.md)，在仓库根目录执行以下命令。

```sh
cargo run --locked --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets
cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check
```

| 平台 | 本机打包命令 |
| --- | --- |
| Windows · NSIS | `powershell -File scripts/package-windows.ps1` |
| macOS · Xcode Command Line Tools | `bash scripts/package-macos.sh` |
| Linux · dpkg-deb 和 appimagetool | `bash scripts/package-linux.sh` |

[离线模型](src-tauri/models/README.md) · [界面配图](assets/readme/README.md) · [打包指南](packaging/README.md) · [持续集成](.github/workflows/ci.yml)

</details>

[GNU GPL v3.0](LICENSE)
