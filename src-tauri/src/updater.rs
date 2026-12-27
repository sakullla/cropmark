//! 更新器根包薄适配：复导出 `cropmark_updater`，并以根包 `cropmark` 版本作为 `current_version()`。

pub use cropmark_updater::*;

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
