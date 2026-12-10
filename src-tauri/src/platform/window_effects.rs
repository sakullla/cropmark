//! 贴图等置顶浮窗的平台窗口效果（R7）。
//!
//! 三种平台各有一条原生路径：
//!
//! - Windows：`WS_EX_TRANSPARENT`（winit `set_cursor_hittest`）、
//!   `WS_EX_TOOLWINDOW`（跳过任务栏，创建期由 winit 属性设置）。
//! - macOS：`setIgnoresMouseEvents:`（winit `set_cursor_hittest`）与
//!   `NSWindowCollectionBehaviorCanJoinAllSpaces`（切换空间仍可见）。
//! - X11：X Shape 输入区域（winit `set_cursor_hittest`）。
//!
//! Wayland 没有等价的输入区改写接口，winit 也未实现 `set_cursor_hittest`；
//! 此时 [`click_through_supported`] 返回 false，界面必须把入口置灰而不是
//! 进入无法退出的穿透状态。托盘「退出贴图穿透」始终是全局退出路径。

use winit::window::Window;

/// 窗口效果失败的可读原因（平台返回的错误或能力缺失）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowEffectError(pub String);

impl std::fmt::Display for WindowEffectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WindowEffectError {}

/// Wayland 会话检测（纯函数，便于在任意平台单测）。
///
/// `XDG_SESSION_TYPE` 与实际 `WAYLAND_DISPLAY` 任一指向 Wayland 即视为
/// Wayland：嵌套合成器里环境变量常常只设置其中一个。
pub fn wayland_session(xdg_session_type: Option<&str>, wayland_display: bool) -> bool {
    wayland_display
        || xdg_session_type.is_some_and(|value| value.trim().eq_ignore_ascii_case("wayland"))
}

/// 当前会话是否支持点击穿透。
///
/// Windows 与 macOS 走原生窗口属性；Linux 仅在 X11 会话下可用。未知平台
/// 保守返回 false，让入口保持禁用而不是制造无法退出的窗口。
pub fn click_through_supported() -> bool {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        !wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        )
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// 点击穿透不可用时给用户的原因；可用时返回 `None`。
pub fn click_through_unsupported_reason() -> Option<String> {
    if click_through_supported() {
        None
    } else {
        Some(crate::i18n::t("pin.click_through.unsupported"))
    }
}

/// 切换窗口是否忽略指针事件。
///
/// `enabled = true` 表示点击穿透（指针事件落到下面的窗口/桌面），
/// `enabled = false` 恢复可交互。窗口不存在或平台不支持时返回错误，
/// 调用方不得把状态改成「已穿透」。
pub fn set_click_through(window: &Window, enabled: bool) -> Result<(), WindowEffectError> {
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    {
        if !click_through_supported() {
            return Err(WindowEffectError(
                click_through_unsupported_reason().unwrap_or_else(|| "unsupported".to_owned()),
            ));
        }
        // winit 语义：`set_cursor_hittest(false)` 才是点击穿透。
        window
            .set_cursor_hittest(!enabled)
            .map_err(|error| WindowEffectError(error.to_string()))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = (window, enabled);
        Err(WindowEffectError(
            click_through_unsupported_reason().unwrap_or_else(|| "unsupported".to_owned()),
        ))
    }
}

/// 让贴图窗口不占任务栏/Dock 切换器。Windows 由创建属性完成；这里补
/// 运行期重建窗口（例如恢复贴图池）的情况。其它平台无对应接口时 no-op。
pub fn set_skip_taskbar(window: &Window, skip: bool) {
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::WindowExtWindows;
        window.set_skip_taskbar(skip);
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, skip);
    }
}

/// 切换到 macOS 其它空间时仍保持可见。其它平台 no-op。
pub fn set_visible_on_all_workspaces(window: &Window, enabled: bool) {
    #[cfg(target_os = "macos")]
    {
        macos::set_visible_on_all_workspaces(window, enabled);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, enabled);
    }
}

/// 贴图窗口创建后的统一效果：跳过任务栏、所有空间可见、初始可交互。
///
/// 置顶由窗口创建属性（`WindowLevel::AlwaysOnTop`）负责；这里只补 winit
/// 创建属性覆盖不到的部分。
pub fn apply_pin_effects(window: &Window) {
    set_skip_taskbar(window, true);
    set_visible_on_all_workspaces(window, true);
    let _ = window.set_cursor_hittest(true);
}

#[cfg(target_os = "macos")]
mod macos {
    use objc2_app_kit::{NSView, NSWindowCollectionBehavior};
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::Window;

    /// AppKit 的 `CanJoinAllSpaces | FullScreenAuxiliary`：贴图跟随用户
    /// 切换空间，并且不因为进入全屏应用而消失。
    pub fn set_visible_on_all_workspaces(window: &Window, enabled: bool) {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return;
        };
        // SAFETY: winit 在主线程把 NSView 交给 AppKit 管理；这里只读取
        // 它的 window 并在主线程（winit 事件循环）设置 collectionBehavior。
        let view: &NSView = unsafe { &*(appkit.ns_view.as_ptr() as *const NSView) };
        let Some(ns_window) = view.window() else {
            return;
        };
        let mut behavior = ns_window.collectionBehavior();
        if enabled {
            behavior |= NSWindowCollectionBehavior::CanJoinAllSpaces;
            behavior |= NSWindowCollectionBehavior::FullScreenAuxiliary;
        } else {
            behavior &= !NSWindowCollectionBehavior::CanJoinAllSpaces;
            behavior &= !NSWindowCollectionBehavior::FullScreenAuxiliary;
        }
        ns_window.setCollectionBehavior(behavior);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_detection_accepts_either_signal() {
        assert!(wayland_session(None, true));
        assert!(wayland_session(Some("wayland"), false));
        assert!(wayland_session(Some(" Wayland "), false));
        assert!(!wayland_session(Some("x11"), false));
        assert!(!wayland_session(None, false));
    }

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    #[test]
    fn windows_and_macos_support_click_through() {
        assert!(click_through_supported());
        assert!(click_through_unsupported_reason().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_capability_follows_the_current_session() {
        // 测试进程通常没有 WAYLAND_DISPLAY；只断言两者一致，不在 X11 会话的
        // CI 上把 Wayland 行为写死。
        let wayland = wayland_session(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var_os("WAYLAND_DISPLAY").is_some(),
        );
        assert_eq!(click_through_supported(), !wayland);
    }

    #[test]
    fn unsupported_reason_is_stable_when_capable() {
        // 与平台无关的契约：可用时没有原因文案，不可用时有非空说明。
        if click_through_supported() {
            assert!(click_through_unsupported_reason().is_none());
        } else {
            assert!(
                click_through_unsupported_reason().is_some_and(|reason| !reason.trim().is_empty())
            );
        }
    }
}
