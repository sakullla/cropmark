use serde::{Deserialize, Serialize};

use super::geometry::{LogicalRect, MonitorGeom};
use crate::RegionSelection;

/// 截图来源窗口的应用名与窗口标题元数据（供 R10 `{app}` / `{title}` 文件名模板消费）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceWindowMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl SourceWindowMeta {
    /// 从窗口条目提取已规整首尾空白的元数据；空串统一归一为 `None`。
    pub fn from_window(window: &ListedWindow) -> Self {
        let app_name = {
            let trimmed = window.app_name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let title = {
            let trimmed = window.title.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        Self { app_name, title }
    }

    pub fn is_empty(&self) -> bool {
        self.app_name.is_none() && self.title.is_none()
    }
}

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

    /// 提取供导出文件名模板使用的源窗口元数据（应用名 + 标题）。
    pub fn source_meta(&self) -> SourceWindowMeta {
        SourceWindowMeta::from_window(self)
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

/// 将窗口外接矩形投影到目标显示器的物理像素坐标系 `[left, top, right, bottom)`。
fn project_window_on_monitor(
    window: &ListedWindow,
    monitor: &MonitorGeom,
) -> Option<(i64, i64, i64, i64)> {
    let mw = i64::from(monitor.physical_width);
    let mh = i64::from(monitor.physical_height);
    if mw <= 0 || mh <= 0 {
        return None;
    }
    let (left, top, right, bottom) = if let Some(bounds) = window.logical_bounds {
        let mon = monitor.top_origin_logical_rect();
        if !mon.width.is_finite()
            || !mon.height.is_finite()
            || mon.width <= 0.0
            || mon.height <= 0.0
        {
            return None;
        }
        let sx = monitor.physical_width as f64 / mon.width;
        let sy = monitor.physical_height as f64 / mon.height;
        let l = ((bounds.x - mon.x) * sx).floor() as i64;
        let t = ((bounds.y - mon.y) * sy).floor() as i64;
        let r = ((bounds.x + bounds.width - mon.x) * sx).ceil() as i64;
        let b = ((bounds.y + bounds.height - mon.y) * sy).ceil() as i64;
        (l.max(0), t.max(0), r.min(mw), b.min(mh))
    } else {
        let l = i64::from(window.x) - i64::from(monitor.physical_x);
        let t = i64::from(window.y) - i64::from(monitor.physical_y);
        let r = l + i64::from(window.width);
        let b = t + i64::from(window.height);
        (l.max(0), t.max(0), r.min(mw), b.min(mh))
    };
    (right > left && bottom > top).then_some((left, top, right, bottom))
}

/// 在自顶向下 z 序的窗口列表中查找落于选区下方的来源窗口：
/// 1. 优先命中包含选区中心点的最上层非自身可见窗口；
/// 2. 否则回退到与选区交集面积最大的窗口（面积相同时保持最上层优先）。
pub fn window_at_region<'a>(
    windows: &'a [ListedWindow],
    monitor: &MonitorGeom,
    region: &RegionSelection,
) -> Option<&'a ListedWindow> {
    if region.width == 0 || region.height == 0 {
        return None;
    }
    let rx0 = i64::from(region.x);
    let ry0 = i64::from(region.y);
    let rx1 = rx0 + i64::from(region.width);
    let ry1 = ry0 + i64::from(region.height);
    let cx = rx0 + i64::from(region.width) / 2;
    let cy = ry0 + i64::from(region.height) / 2;

    let mut best_overlap: Option<(i128, &'a ListedWindow)> = None;
    for window in windows {
        if !window.visible
            || window.owner_is_self
            || (window.title.trim().is_empty() && window.app_name.trim().is_empty())
        {
            continue;
        }
        let Some((wl, wt, wr, wb)) = project_window_on_monitor(window, monitor) else {
            continue;
        };
        if cx >= wl && cx < wr && cy >= wt && cy < wb {
            return Some(window);
        }
        let ix = wr.min(rx1) - wl.max(rx0);
        let iy = wb.min(ry1) - wt.max(ry0);
        if ix > 0 && iy > 0 {
            let area = i128::from(ix) * i128::from(iy);
            if best_overlap.is_none_or(|(best_area, _)| area > best_area) {
                best_overlap = Some((area, window));
            }
        }
    }
    best_overlap.map(|(_, window)| window)
}

/// 为区域截图推导来源窗口的 `{app}` / `{title}` 元数据。
pub fn source_meta_for_region(
    windows: &[ListedWindow],
    monitor: &MonitorGeom,
    region: &RegionSelection,
) -> Option<SourceWindowMeta> {
    let window = window_at_region(windows, monitor, region)?;
    let meta = window.source_meta();
    (!meta.is_empty()).then_some(meta)
}

/// 为整屏截图推导该显示器上的最上层来源窗口元数据。
pub fn source_meta_for_monitor(
    windows: &[ListedWindow],
    monitor: &MonitorGeom,
) -> Option<SourceWindowMeta> {
    let full = RegionSelection {
        x: 0,
        y: 0,
        width: monitor.physical_width,
        height: monitor.physical_height,
    };
    source_meta_for_region(windows, monitor, &full)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor(scale: f64) -> MonitorGeom {
        MonitorGeom {
            id: "m1".into(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 1440,
            logical_height: 900,
            physical_x: 0,
            physical_y: 0,
            physical_width: (1440.0 * scale) as u32,
            physical_height: (900.0 * scale) as u32,
            scale,
        }
    }

    fn make_window(
        id: &str,
        app_name: &str,
        title: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> ListedWindow {
        ListedWindow {
            id: id.into(),
            app_name: app_name.into(),
            title: title.into(),
            pid: 100,
            x,
            y,
            width,
            height,
            monitor_id: "m1".into(),
            monitor_label: "Display 1".into(),
            logical_bounds: None,
            visible: true,
            owner_is_self: false,
        }
    }

    #[test]
    fn source_meta_picks_topmost_center_hit_and_skips_self() {
        let mon = sample_monitor(1.0);
        let mut own = make_window("0", "Cropmark", "Overlay", 0, 0, 1440, 900);
        own.owner_is_self = true;
        let front = make_window("1", "VS Code", "main.rs", 200, 100, 600, 500);
        let back = make_window("2", "Safari", "Docs", 0, 0, 1440, 900);
        let region = RegionSelection {
            x: 250,
            y: 150,
            width: 300,
            height: 200,
        };
        let meta = source_meta_for_region(&[own, front, back], &mon, &region).expect("meta");
        assert_eq!(meta.app_name.as_deref(), Some("VS Code"));
        assert_eq!(meta.title.as_deref(), Some("main.rs"));
    }

    #[test]
    fn source_meta_handles_retina_logical_bounds_and_overlap_fallback() {
        let mon = sample_monitor(2.0);
        let mut finder = make_window("1", "Finder", "   ", 0, 0, 400, 400);
        finder.logical_bounds = Some(LogicalRect {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 200.0,
        });
        let mut notes = make_window("2", "Notes", "Sprint", 0, 0, 400, 400);
        notes.logical_bounds = Some(LogicalRect {
            x: 420.0,
            y: 100.0,
            width: 500.0,
            height: 400.0,
        });
        // 选区中心 (820, 300) 落于两窗之间空隙 (410pt)，右侧与 Notes 交集远大于左侧
        let region = RegionSelection {
            x: 760,
            y: 220,
            width: 240,
            height: 200,
        };
        let meta = source_meta_for_region(&[finder.clone(), notes], &mon, &region).expect("meta");
        assert_eq!(meta.app_name.as_deref(), Some("Notes"));
        assert_eq!(meta.title.as_deref(), Some("Sprint"));

        // 命中无标题的 Finder 时，title 应规整为 None 且保留 app_name
        let left_region = RegionSelection {
            x: 240,
            y: 240,
            width: 100,
            height: 100,
        };
        let finder_meta = source_meta_for_region(&[finder], &mon, &left_region).expect("finder");
        assert_eq!(finder_meta.app_name.as_deref(), Some("Finder"));
        assert_eq!(finder_meta.title, None);
    }
}
