# Repository Guidelines

## Project Structure & Module Organization

Cropmark is a desktop screenshot utility migrating from a Tauri 2 shell to a pure-Rust native app (`winit` + `egui` + `wgpu`). The native entry point is `src-tauri/src/bin/cropmark-native.rs`; the legacy Tauri shell (`src-tauri/src/main.rs`, TypeScript in `src/`) remains only for side-by-side comparison until cutover. Rust lives in `src-tauri/src/`: `capture/` owns capture sessions and platform implementations, `annotate/` rasterizes annotations, `ocr/` loads local models, and `ui/` owns the native windows. `src-tauri/xtask/` is an independent build/release package that must not depend on Tauri or WebKitGTK.

Legacy Tauri configuration and OS overrides live in `src-tauri/tauri*.conf.json`; capabilities are in `src-tauri/capabilities/`. Keep all three ONNX models in `src-tauri/models/` available to packaged apps. Active app icons are in `src-tauri/icons/v2/`; artwork and its exporter are in `assets/brand/`. `output/imagegen/` contains the generated source and prompt. Requirements live in `docs/requirements/` when present; `docs/` is currently ignored by Git, so check tracking before treating a document as a shared deliverable.

## Build, Test, and Development Commands

Run from the Cropmark repository root. Use Rust stable (1.85+) with the platform desktop build dependencies. Node.js 22+ is only needed to run the legacy Tauri shell during migration; the native app, tests, packaging and release checks do not use Node/npm, Vite, the Tauri CLI or WebView.

- `cargo run --manifest-path src-tauri/Cargo.toml --bin cropmark-native`: launch the native desktop app (tray-resident).
- `npm ci` / `npm run tauri -- dev`: legacy Tauri shell only, kept for side-by-side comparison until cutover.
- `npm run dev`: run only the legacy frontend on port 1420; native capture, clipboard, hotkeys, and OCR run in the native binary.
- `npm run build`: run strict TypeScript checks and produce `dist/` with Vite.
- `cargo check --locked --manifest-path src-tauri/Cargo.toml`: check the backend for the current host.
- `cargo test --locked --manifest-path src-tauri/Cargo.toml`: run Rust unit and documentation tests.
- `cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets`: run backend lint checks. Existing warnings are not promoted to errors in CI.
- `cargo fmt --manifest-path src-tauri/Cargo.toml -- --check`: inspect Rust formatting. The repository has pre-existing formatting differences; this is not currently a CI gate. Keep formatting edits scoped to touched code.
- `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check`: verify release versions, bundled OCR models and packaging assets (no Node/WebKitGTK).
- `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- bundle --format <app|dmg|nsis|deb|appimage>`: build platform installers with `hdiutil`/`codesign`, `makensis` or `dpkg-deb`/`appimagetool`; see `packaging/README.md`.
- `powershell -File scripts/package-windows.ps1`: build the native Windows NSIS installer; add `-Debug` for a debug build.
- `bash scripts/package-macos.sh`: build the native macOS app and DMG on macOS 14+ with Xcode Command Line Tools.
- `bash scripts/package-linux.sh`: build the native Linux AppImage and DEB with the documented system dependencies and `appimagetool`.
- `scripts/build-{windows.ps1,macos.sh,linux.sh}`: legacy Tauri builds, kept only until cutover.

Use this checkout and its `src-tauri/target` incremental cache. Do not redirect `CARGO_TARGET_DIR` to a sandbox or temporary copy without a concrete need. Frontend-only edits normally require a frontend rebuild or window reload, not a full Rust rebuild. Local helper scripts use `src-tauri/target/release/bundle/`; release CI passes an explicit Rust target and uses `src-tauri/target/<target>/release/bundle/`.

## Coding Style & Naming Conventions

Use strict TypeScript, ES modules, two-space indentation, semicolons, and double quotes, following the existing files. Use camelCase for variables/functions, PascalCase for types, and feature-owned modules instead of broad utility files. Rust follows snake_case names and rustfmt conventions. No frontend test runner, ESLint, or standalone frontend formatter is configured; `npm run build` is the frontend static check. Do not document or invoke nonexistent `npm test`, `tauri:dev`, or `tauri:build` scripts.

Keep platform-specific behavior behind the existing Rust modules and `cfg` boundaries. Preserve the tray-resident lifecycle, hide-before-capture behavior, monitor/DPI coordinate handling, and cancellation semantics. OCR must continue to work offline from bundled models. Do not introduce runtime model downloads. Keep user-facing names, installer metadata, and icons consistent with Cropmark.

## Testing Guidelines

Rust tests live beside implementation in `#[cfg(test)]` modules; xtask tests also live beside their modules and run from the `src-tauri` workspace default members. Add focused behavioral or regression tests when logic changes; run the relevant targeted tests before the full suite for changes across modules. `.github/workflows/ci.yml` checks release metadata/models/packaging assets with the standalone `xtask` package, runs Rust tests/Clippy on Windows, macOS, and Linux, and builds installers (Windows silently installs and verifies `DirectML.dll` plus `--help` startup; Linux unpacks and executes the DEB/AppImage). There is no frontend build or Node release-script test in CI.

Build success is not a screenshot or desktop integration test. For native UI changes, exercise the affected hotkey/tray flow, monitor scaling, cancellation, clipboard/export, or offline OCR on the relevant platform. Some OCR tests skip recognition when their local sample is unavailable; a passing suite does not establish OCR accuracy. Report what was actually tested and any platform verification still needed. Do not require a repository-wide formatting rewrite or `-D warnings` as part of an unrelated fix.

## Commit & Pull Request Guidelines

Use concise, scoped commit subjects with Conventional Commit prefixes such as `feat(capture):`, `fix(preview):`, `docs:`, or `ci:`. Release notes group `feat`/`perf`, `fix`, and other commits automatically. Pull requests should explain the resulting behavior, list meaningful validation, link relevant requirements, and include visual evidence for UI changes. Call out OS-specific behavior and material limitations. Preserve unrelated work in the working tree.

## Version Release Process

`src-tauri/Cargo.toml` is the release version source. While the legacy Tauri shell still exists, `package.json`, both root version entries in `package-lock.json`, the `cropmark` package in `src-tauri/Cargo.lock`, and `src-tauri/tauri.conf.json` must stay identical to it; `xtask check` enforces this (and the legacy `tauri` crate vs `@tauri-apps/api` major/minor match) and skips files that cutover has deleted. The `src-tauri/xtask` package is a separate workspace member, so release checks do not compile Tauri/WebKitGTK. Use SemVer such as `0.1.1` or `0.1.1-rc.1`, without build metadata. Run the release checker with the intended tag, for example `cargo run --locked --manifest-path src-tauri/Cargo.toml -p xtask -- check --tag v0.1.1`, plus Cargo tests and Clippy before tagging.

When a release is requested, commit the version change with a subject such as `chore(release): v0.1.1`, push `main`, create an annotated tag with `git tag -a v0.1.1 -m "Cropmark v0.1.1"`, and push it with `git push origin v0.1.1`. Preparing workflow files or documentation alone is not an instruction to tag or publish.

`.github/workflows/release.yml` owns Release creation, uploads, and publication. Do not manually publish a Release before the workflow completes. A `v*` tag triggers validation, creates or resumes one draft, builds Windows x64 / macOS ARM64 / Linux x64 installers, and publishes only after all platform jobs succeed and exactly one nonempty uploaded `.exe`, `.dmg`, `.deb`, `.AppImage`, updater artifact set, and `latest.json` have been verified. The Windows build silently installs the NSIS payload before upload and checks that `DirectML.dll` sits next to the exe and the installed binary starts; OCR still needs an interactive desktop pass. Tags with a SemVer prerelease suffix create GitHub prereleases. Cropmark currently ships NSIS on Windows, not MSI, and does not target Android.

macOS release bundles are signed with one long-lived self-signed certificate from CI secrets and are not notarized. A downloaded build still has to be allowed in Privacy & Security on first open. Local debug builds stay ad-hoc when those secrets are absent. The workflow verifies the signature before publication. A failed build leaves the draft unpublished; rerun the failed workflow jobs for the same unchanged tag. Never move a release tag or overwrite a published release; code fixes require a new patch version. Confirm the `publish` job succeeds after `sign` verifies every installer, updater signature and `latest.json`, and inspect the public download assets before calling the release complete.
