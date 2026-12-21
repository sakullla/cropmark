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

#[cfg(test)]
mod tests {
    use super::*;

    fn win(
        id: &str,
        pid: u32,
        self_owned: bool,
        visible: bool,
        app_name: &str,
        title: &str,
    ) -> ListedWindow {
        ListedWindow {
            id: id.into(),
            app_name: app_name.into(),
            title: title.into(),
            pid,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            monitor_id: "display-1".into(),
            monitor_label: "Display 1".into(),
            logical_bounds: None,
            visible,
            owner_is_self: self_owned,
        }
    }

    #[test]
    fn excludes_own_process_and_hidden_windows() {
        let listed = vec![
            win("a", 11, false, true, "Notes", "Notes"),
            win("b", 22, true, true, "Cropmark", "Cropmark"),
            win("c", 22, false, true, "Cropmark", "Preview"),
            win("d", 33, false, false, "HiddenApp", "Background"),
            win("e", 44, false, true, "", ""),
            win("f", 55, false, true, "Terminal", "Terminal"),
        ];
        let selected = selectable_windows(&listed, 22);
        let ids: Vec<_> = selected.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["a", "f"]);
    }

    #[test]
    fn retains_untitled_windows_with_app_name_and_preserves_z_order() {
        let listed = vec![
            win("top", 10, false, true, "Finder", ""),
            win("blank", 11, false, true, "   ", "   "),
            win("mid", 12, false, true, "Code", "main.rs"),
            win("title-only", 13, false, true, "", "Utility"),
            ListedWindow {
                width: 0,
                ..win("zero", 14, false, true, "Ghost", "Zero")
            },
        ];
        let selected = selectable_windows(&listed, 99);
        let ids: Vec<_> = selected.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(ids, ["top", "mid", "title-only"]);
        assert_eq!(selected[0].display_name(), "Finder");
        assert_eq!(selected[1].display_name(), "main.rs");
        assert_eq!(selected[2].display_name(), "Utility");
    }

    #[test]
    fn serializes_new_metadata_fields_in_camel_case() {
        let mut window = win("w1", 10, false, true, "Safari", "Docs");
        window.logical_bounds = Some(LogicalRect {
            x: 100.0,
            y: 50.0,
            width: 800.0,
            height: 600.0,
        });
        let value = serde_json::to_value(&window).unwrap();
        assert_eq!(value["appName"], "Safari");
        assert_eq!(value["monitorId"], "display-1");
        assert_eq!(value["monitorLabel"], "Display 1");
        assert_eq!(value["logicalBounds"]["x"], 100.0);
    }
}
