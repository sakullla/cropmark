# Repository Guidelines

## Project Structure & Module Organization

Cropmark is a pure-Rust desktop screenshot utility (`winit` + `egui` + `wgpu`). The single application binary is `src-tauri/src/main.rs` (package `cropmark`); it links the library in `src-tauri/src/lib.rs`. Rust lives in `src-tauri/src/`: `capture/` owns capture sessions, selection shells and platform implementations, `annotate/` rasterizes annotations, `ocr/` loads local models, `record/` owns the offline recording engine, `updater/` implements signed updates, and `ui/` owns the native windows, settings, history, pins, preview and tray. `src-tauri/xtask/` is an independent build/release package that must not depend on the desktop UI stack.

There is no frontend, WebView, Node or npm build chain. Keep all three ONNX models in `src-tauri/models/` available to packaged apps. Active app icons are in `src-tauri/icons/v2/`; artwork and its exporter are in `assets/brand/`. `output/imagegen/` contains the generated source and prompt. Requirements live in `docs/requirements/` when present; `docs/` is currently ignored by Git, so check tracking before treating a document as a shared deliverable.

## Build, Test, and Development Commands

Run from the Cropmark repository root. Use Rust stable (1.85+) with the platform desktop build dependencies.

- `cargo run --manifest-path src-tauri/Cargo.toml`: launch the native desktop app (tray-resident).
- `cargo check --locked --manifest-path src-tauri/Cargo.toml`: check the application for the current host.
- `cargo test --locked --manifest-path src-tauri/Cargo.toml`: run Rust unit and documentation tests for the app and `xtask`.
- `cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets`: run lint checks. Existing warnings are not promoted to errors in CI.
- `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check`: inspect Rust formatting. The repository has pre-existing formatting differences; this is not currently a CI gate. Keep formatting edits scoped to touched code.
- `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check`: verify release versions, bundled OCR models and packaging assets.
- `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- bundle --format <app|dmg|nsis|deb|appimage>`: build platform installers with `hdiutil`/`codesign`, `makensis` or `dpkg-deb`/`appimagetool`; see `packaging/README.md`.
- `powershell -File scripts/package-windows.ps1`: build the native Windows NSIS installer; add `-Debug` for a debug build.
- `bash scripts/package-macos.sh`: build the native macOS app and DMG on macOS 14+ with Xcode Command Line Tools.
- `bash scripts/package-linux.sh`: build the native Linux AppImage and DEB with the documented system dependencies and `appimagetool`.

Use this checkout and its configured Cargo target cache. Do not redirect `CARGO_TARGET_DIR` without a concrete need. Local helper scripts use `src-tauri/target/release/bundle/`; release CI passes an explicit Rust target and uses `src-tauri/target/<target>/release/bundle/`.

## Coding Style & Naming Conventions

Rust follows snake_case names, PascalCase types, rustfmt conventions and feature-owned modules instead of broad utility files. Keep platform-specific behavior behind existing `cfg` boundaries. Preserve the tray-resident lifecycle, hide-before-capture behavior, monitor/DPI coordinate handling, single-instance semantics and cancellation paths. OCR and QR decoding must continue to work offline from bundled models. Do not introduce runtime model downloads. Keep user-facing names, installer metadata, and icons consistent with Cropmark.

## Testing Guidelines

Rust tests live beside implementation in `#[cfg(test)]` modules; xtask tests also live beside their modules and run from the `src-tauri` workspace default members. Add focused behavioral or regression tests when logic changes; run the relevant targeted tests before the full suite for changes across modules. `.github/workflows/ci.yml` checks release metadata/models/packaging assets with the standalone `xtask` package, runs Rust tests/Clippy on Windows, macOS, and Linux, and builds installers (Windows silently installs and verifies `DirectML.dll` plus `--help` startup; Linux unpacks and executes the DEB/AppImage). The Linux jobs do not install WebKitGTK/GTK/AppIndicator development packages and assert that the dependency graph has no `tauri`/`wry`/`webkit2gtk` and that the packaged binary does not link `libwebkit*`/`libgtk*`/`libappindicator*`.

Build success is not a screenshot or desktop integration test. For native UI changes, exercise the affected hotkey/tray flow, monitor scaling, cancellation, clipboard/export, recording or offline OCR on the relevant platform. Some OCR tests skip recognition when their local sample is unavailable; a passing suite does not establish OCR accuracy. Report what was actually tested and any platform verification still needed. Do not require a repository-wide formatting rewrite or `-D warnings` as part of an unrelated fix.

## Commit & Pull Request Guidelines

Use concise, scoped commit subjects with Conventional Commit prefixes such as `feat(capture):`, `fix(preview):`, `docs:`, or `ci:`. Release notes group `feat`/`perf`, `fix`, and other commits automatically. Pull requests should explain the resulting behavior, list meaningful validation, link relevant requirements, and include visual evidence for UI changes. Call out OS-specific behavior and material limitations. Preserve unrelated work in the working tree.

## Version Release Process

`src-tauri/Cargo.toml` is the release version source; the `cropmark` entry in `src-tauri/Cargo.lock` must match it and `xtask check` enforces this. The `src-tauri/xtask` package is a separate workspace member, so release checks do not compile the desktop UI stack. Use SemVer such as `0.1.1` or `0.1.1-rc.1`, without build metadata. Run the release checker with the intended tag, for example `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check --tag v0.1.1`, plus Cargo tests and Clippy before tagging.

When a release is requested, commit the version change with a subject such as `chore(release): v0.1.1`, push `main`, create an annotated tag with `git tag -a v0.1.1 -m "Cropmark v0.1.1"`, and push it with `git push origin v0.1.1`. Preparing workflow files or documentation alone is not an instruction to tag or publish.

`.github/workflows/release.yml` owns Release creation, uploads, and publication. Do not manually publish a Release before the workflow completes. A `v*` tag triggers validation, creates or resumes one draft, builds Windows x64 / macOS ARM64 / Linux x64 installers, and publishes only after all platform jobs succeed and exactly one nonempty uploaded `.exe`, `.dmg`, `.deb`, `.AppImage`, updater artifact set, and `latest.json` have been verified. The Windows build silently installs the NSIS payload before upload and checks that `DirectML.dll` sits next to the exe and the installed binary starts; OCR still needs an interactive desktop pass. Tags with a SemVer prerelease suffix create GitHub prereleases. Cropmark currently ships NSIS on Windows, not MSI, and does not target Android.

macOS release bundles are signed with one long-lived self-signed certificate from CI secrets and are not notarized. A downloaded build still has to be allowed in Privacy & Security on first open. Local debug builds stay ad-hoc when those secrets are absent. The workflow verifies the signature before publication. A failed build leaves the draft unpublished; rerun the failed workflow jobs for the same unchanged tag. Never move a release tag or overwrite a published release; code fixes require a new patch version. Confirm the `publish` job succeeds after `sign` verifies every installer, updater signature and `latest.json`, and inspect the public download assets before calling the release complete.
