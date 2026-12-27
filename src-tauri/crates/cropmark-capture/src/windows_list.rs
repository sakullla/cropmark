use serde::Serialize;

use super::geometry::LogicalRect;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListedWindow {
    pub id: String,
    pub app_name: String,
    pub title: String,
    pub pid: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub monitor_id: String,
    pub monitor_label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub logical_bounds: Option<LogicalRect>,
    pub visible: bool,
    pub owner_is_self: bool,
}

impl ListedWindow {
    /// 可读主名称：优先窗口标题，标题为空时回退应用名。
    pub fn display_name(&self) -> &str {
        let title = self.title.trim();
        if !title.is_empty() {
            title
        } else {
            self.app_name.trim()
        }
    }
}

/// 过滤出可截取的窗口(排除本进程/不可见/无标题且无应用名/零尺寸)。
/// 允许无标题但携带有效 `app_name` 的真实应用窗口通过（例如 Finder/Electron 窗）。
/// 契约:返回列表保持平台枚举的 z 序**自顶向下**,前端命中测试
/// 直接按序取首个命中(最上层窗口);X11 后端在 `_NET_CLIENT_LIST_STACKING`
/// (自底向上)处已反转,Windows EnumWindows 与 macOS CGWindowList 天然有序。
pub fn selectable_windows(windows: &[ListedWindow], self_pid: u32) -> Vec<ListedWindow> {
    windows
        .iter()
        .filter(|window| {
            window.visible
                && !window.owner_is_self
                && window.pid != self_pid
                && window.width > 0
                && window.height > 0
                && (!window.title.trim().is_empty() || !window.app_name.trim().is_empty())
        })
        .cloned()
        .collect()
}
