//! Linux 原生托盘:StatusNotifierItem + DBusMenu（ksni）。
//!
//! `cropmark-native` 只跑 winit 事件循环,没有 GTK 主循环,`tray-icon` 的
//! libappindicator 后端在这个前提下无法工作;这里改用 [`ksni`]:托盘与菜单由
//! 独立的 D-Bus 服务线程维护,菜单结构仍来自 [`crate::system::menu`],动作按
//! 菜单 id 回到宿主。
//!
//! 与 Windows/macOS 的 tray-icon 实现逐项对应:
//! - [`ksni::Tray::MENU_ON_ACTIVATE`] 对应 `with_menu_on_left_click(true)`;
//! - 每个 [`MenuNode::Item`] 的 `activate` 调 [`menu::dispatch_id`],与 muda
//!   `MenuEvent` 的事件桥等价;
//! - 子菜单、分隔符、禁用项与动态重建（[`LinuxTrayHandle::refresh`]）一致。
//!
//! 桌面缺少 StatusNotifierWatcher（例如未安装扩展的 GNOME）时
//! [`install`] 返回 `Err`,调用方沿用既有「托盘不可用」降级路径:应用继续
//! 运行,设置窗口显示提示与退出入口。

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::{MenuItem, StandardItem, SubMenu};
use ksni::Tray;

use crate::system::menu::{self, MenuNode, MenuState};

/// ksni 托盘本体。持有最近一次菜单状态,`menu()` 按需展开成 D-Bus 菜单；
/// 录屏进行中时切换为带醒目红点的录制态图标（R8）。
pub struct LinuxTray {
    state: MenuState,
    idle_icons: Vec<ksni::Icon>,
    recording_icons: Vec<ksni::Icon>,
}

impl LinuxTray {
    fn new(
        state: &MenuState,
        idle_icons: Vec<ksni::Icon>,
        recording_icons: Vec<ksni::Icon>,
    ) -> Self {
        Self {
            state: state.clone(),
            idle_icons,
            recording_icons,
        }
    }

    fn set_state(&mut self, state: &MenuState) {
        self.state = state.clone();
    }
}

impl Tray for LinuxTray {
    /// 左键点击直接展开菜单,与 tray-icon 的 `show_menu_on_left_click` 一致。
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        menu::TRAY_ID.to_string()
    }

    fn title(&self) -> String {
        if self.state.recording_active {
            crate::i18n::t("tray.tooltip_recording")
        } else {
            "Cropmark".to_string()
        }
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        if self.state.recording_active {
            self.recording_icons.clone()
        } else {
            self.idle_icons.clone()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        menu_items(&menu::tray_menu(&self.state))
    }
}

/// 托盘服务句柄。`refresh` 在服务线程上替换整份菜单状态。
pub struct LinuxTrayHandle {
    handle: Handle<LinuxTray>,
}

impl LinuxTrayHandle {
    /// 用同一份菜单模型重建内容;服务已停止时返回 `Err` 交给调用方记为无托盘。
    /// 调用在主线程，D-Bus 菜单布局更新由 ksni 服务线程完成并回执。
    pub fn refresh(&self, state: &MenuState) -> Result<(), String> {
        let state = state.clone();
        self.handle
            .update(move |tray| tray.set_state(&state))
            .map(|_| ())
            .ok_or_else(|| "StatusNotifierItem service stopped".to_string())
    }
}

/// 启动 StatusNotifierItem 服务。缺少 watcher 或 D-Bus 不可用时返回错误。
pub fn install(state: &MenuState) -> Result<LinuxTrayHandle, String> {
    let idle_icons = tray_icons(false)?;
    let recording_icons = tray_icons(true)?;
    let tray = LinuxTray::new(state, idle_icons, recording_icons);
    let handle = tray
        .spawn()
        .map_err(|error| format!("StatusNotifierItem: {error}"))?;
    Ok(LinuxTrayHandle { handle })
}

fn menu_items(nodes: &[MenuNode]) -> Vec<MenuItem<LinuxTray>> {
    nodes.iter().map(menu_item).collect()
}

fn menu_item(node: &MenuNode) -> MenuItem<LinuxTray> {
    match node {
        MenuNode::Item(entry) => {
            let id = entry.id.clone();
            MenuItem::Standard(StandardItem {
                label: entry.label.clone(),
                enabled: entry.enabled,
                visible: true,
                activate: Box::new(move |_tray: &mut LinuxTray| {
                    menu::dispatch_id(&id);
                }),
                ..StandardItem::default()
            })
        }
        MenuNode::Separator => MenuItem::Separator,
        MenuNode::Submenu(submenu) => MenuItem::SubMenu(SubMenu {
            label: submenu.label.clone(),
            enabled: submenu.enabled,
            visible: true,
            submenu: menu_items(&submenu.items),
            ..SubMenu::default()
        }),
    }
}

/// 托盘图标。StatusNotifierItem 使用 ARGB32（网络字节序）;与 `tray::compose_tray_rgba`
/// 共享同一份常态/录制红点合成逻辑，再将每像素从 RGBA 旋转为 ARGB。
fn tray_icons(recording_active: bool) -> Result<Vec<ksni::Icon>, String> {
    let (mut rgba, width, height) = crate::tray::compose_tray_rgba(recording_active)?;
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.rotate_right(1);
    }
    Ok(vec![ksni::Icon {
        width: width as i32,
        height: height as i32,
        data: rgba,
    }])
}
