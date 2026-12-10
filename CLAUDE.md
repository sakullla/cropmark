# CLAUDE.md

Cropmark 是纯 Rust 桌面截图工具（`winit` + `egui` + `wgpu`），没有前端、WebView、Node 或 npm 构建链。完整的结构与发布约定见 [AGENTS.md](AGENTS.md)。

## 常用命令

在仓库根目录运行：

```bash
cargo run --manifest-path src-tauri/Cargo.toml
cargo check --locked --manifest-path src-tauri/Cargo.toml
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets
cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check
```

启动入口是 `src-tauri/src/main.rs`（包名 `cropmark`），库在 `src-tauri/src/lib.rs`。桌面 UI 在 `src-tauri/src/ui/`；抓取、标注、OCR、二维码、历史、贴图、录屏与更新器是独立核心模块。

## 边界

- 只改当前任务范围内的文件，保留兄弟任务的改动；不提交、不打标签、不发布。
- 保持 0.3.48 的配置、历史、贴图数据路径兼容；OCR/二维码必须离线可用。
- 平台相关行为放在现有 `cfg` 模块；不要引入运行时模型下载或新的 WebView 依赖。
- Rust 测试与实现放在同文件 `#[cfg(test)]`；修改行为时补针对性回归测试。
- 版本以 `src-tauri/Cargo.toml` 为源，`src-tauri/Cargo.lock` 的 `cropmark` 条目必须一致。
