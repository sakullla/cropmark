# Cropmark 打包与发布

构建与发布链完全由 Rust 完成，不依赖 Node/npm、Vite 或 WebView 工具链（R16 / ADR-10）。版本以
`src-tauri/Cargo.toml` 为唯一来源，全部打包动作由 Rust 的 `xtask` 完成：

```bash
cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check
cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- bundle --format dmg
cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- sign --artifacts <dir> --tag v0.3.48
```

`xtask bundle` 默认编译唯一入口 `cropmark`（`src-tauri/src/main.rs`）；
`--binary` 仍可显式覆盖，供特殊调试使用。

## 子命令

| 命令 | 作用 |
| --- | --- |
| `xtask check [--tag vX.Y.Z]` | 版本一致性（Cargo.toml → Cargo.lock）、发布标签、OCR 模型（非 LFS 指针）、图标/字体/i18n/贴纸与打包模板 |
| `xtask notes <tag> [--output <file>]` | 从 git 提交生成发布说明（新特性/修复/其他） |
| `xtask verify <release.json> <tag>` | 草稿发布必须含唯一且非空的 NSIS/DMG/DEB/AppImage、updater 资产与 `latest.json` |
| `xtask sign --artifacts <dir> --tag <tag>` | 用 minisign 生成 `.sig`，写 `latest.json`；签名后立即用生产公钥自检 |
| `xtask bundle --format <app\|dmg\|app-tar\|nsis\|deb\|appimage>` | 编译并生成平台安装包 |

`bundle` 默认 `--release`，并把完整 `--remap-path-prefix` 参数写进
`CARGO_ENCODED_RUSTFLAGS`（当前 Cargo 不展开 `.cargo/config.toml` 里的
`${VAR:default}` 占位符，直接导出变量并不会真正脱敏）。`--debug` 只用于 CI
快速验证打包路径，`--no-build` 复用已编译二进制，`--output` 覆盖默认输出路径。

本地验证签名时可以用自己的 minisign 密钥：`xtask sign --secret-key my.key
--public-key my.pub`。`--public-key` 只用于自检；CI 从不传它，始终使用内嵌的
生产公钥，`xtask check` 还会确认该公钥与 `src/updater/mod.rs` 一致。

## 平台工具

| 平台 | 产物 | 工具 |
| --- | --- | --- |
| macOS | `Cropmark.app`、`Cropmark_<version>_<arch>.dmg`、`.app.tar.gz` | `hdiutil`、`codesign`（系统自带） |
| Windows | `Cropmark_<version>_x64-setup.exe` | `makensis`（NSIS 3.x） |
| Linux | `Cropmark_<version>_amd64.deb`、`.AppImage` | `dpkg-deb`、`appimagetool` |
| 签名 | `.sig`、`latest.json` | `minisign`（Linux 发布任务安装） |

输出仍放在 `target/<triple?>/<profile>/bundle/` 下，与既有发布 bundle 布局和资产
命名一致，`latest.json` 的 URL 不需要改动。OCR 模型都放在可执行文件的相邻目录，
供 `ocr::resolve_model_dir` 的兜底查找使用：`.app/Contents/Resources/models`
（另有 `Contents/MacOS/models` 相对链接）、DEB/AppImage 的
`usr/lib/cropmark/models`（可执行文件也在该目录，`/usr/bin/cropmark` 只是链接）、
NSIS 的 `$INSTDIR\models`。

Windows 还必须把 `DirectML.dll` 放在 exe 同目录：`ort` 的 DirectML provider 是
加载期导入，Windows 在 PATH 之前从 exe 目录解析。`src-tauri/build.rs` 会把 ort
下载/缓存里的 DLL 放到 `target/<profile>/`，`xtask bundle --format nsis` 先检查
该文件存在，再通过 `-DDIRECTML_DLL` 让 `cropmark.nsi` 安装到 `$INSTDIR`（卸载时
一并删除）。缺 DLL 时打包直接失败，不会发布启动即崩溃或 OCR 不可用的安装包。

Windows 安装包发布前必须完成以下验证（CI 的 packaging/release Windows 任务已自动
执行静默安装、`DirectML.dll` 相邻检查与 `--help` 启动冒烟；`dumpbin` 依赖检查与
OCR 需要 Windows 桌面会话，作为 Windows CI/验收前置条件记录）：

```powershell
# 1. 依赖检查：输出必须包含 DirectML.dll
dumpbin /dependents "$env:LOCALAPPDATA\Cropmark\cropmark.exe"
# 2. 启动冒烟：静默安装后 exe 能启动（证明 DirectML.dll 可解析）
Start-Process "$env:LOCALAPPDATA\Cropmark\cropmark.exe" -ArgumentList '--help' -Wait
# 3. OCR 冒烟：在真实桌面会话截一张中英文文本图，确认离线识别成功
```

AppImage 与 DEB 在 `ci.yml` 的 Linux packaging 任务里解包后执行
`usr/lib/cropmark/cropmark --help`，作为安装包内容的启动证据。

AppImage 只打包二进制、模型与桌面集成文件，不内置系统库（与旧配置
`bundleMediaFramework: false` 一致）；目标系统需具备 libssl3、X11/XCB 等运行库。
CI 的 Linux Rust/打包任务不再安装 WebKitGTK/GTK/AppIndicator 开发包，并额外断言
依赖图中没有 `tauri`/`wry`/`webkit2gtk`，且 DEB/AppImage 内的二进制经 `ldd`
不链接 `libwebkit*`/`libgtk*`/`libappindicator*`；安装包解包后仍执行 `--help`
作为启动冒烟。

## 发布流程

`.github/workflows/release.yml`：`validate`（复用 ci.yml）→ `prepare`（`xtask check`
+ `xtask notes` + 建草稿）→ 三平台 `bundle` 并上传安装包 → `sign`（统一下载、
签名、写 `latest.json`、`xtask verify`）→ `publish`。任何一步失败都保持草稿。

macOS 仍使用固定的自签证书、不提交 Apple 公证；证书由
`APPLE_CERTIFICATE`/`APPLE_CERTIFICATE_PASSWORD`/`APPLE_SIGNING_IDENTITY` 提供。
updater 私钥继续使用 `TAURI_SIGNING_PRIVATE_KEY`（base64 或 minisign 文本）；
CI 支持无口令和空口令密钥。签名通过生产公钥验证后，`.sig` 文件和
`latest.json` 中的签名均以 Base64 编码，兼容旧版客户端。
