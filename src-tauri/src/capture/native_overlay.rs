//! 平台原生覆盖层的分发入口(ADR-2/ADR-6:区域与工作区选择)。
//!
//! 各平台壳实现位于 `capture/selection/shell/`,`#[path]` 挂入本模块参与
//! 编译,`selection/mod.rs`(引擎所有)不感知平台模块树。所有壳共享同一套
//! 导出契约:
//!
//! - `pick_workspace(frame, monitor, request, flags, hooks)` 驱动一次原生
//!   覆盖层会话。`WorkspaceRequest` 决定是区域框选、窗口选择还是整帧工作区;
//! - `request_shell_close()` 供会话层在 stale 重置时让旧壳退出(壳结果按
//!   会话代际丢弃,ADR-16);
//! - `WorkspaceOutcome` 把结果交回会话层:区域/整帧动作沿用现有
//!   `RegionOutcome` 契约,窗口选择返回窗口 id,由会话层按既有
//!   `confirm_window` 契约重新抓取。
//!
//! 副作用(色值复制、录屏格式说明)经 `ShellHooks` 由会话层注入。壳职责:
//! 置顶全屏窗、事件泵、事件转发(物理像素坐标)与合成位图呈现
//! (Windows: Win32+StretchDIBits;macOS: NSWindow+CG;Linux X11:
//! override-redirect + MIT-SHM/XPutImage;Wayland: wlr-layer-shell + SHM)。
//!
//! Wayland 会话由本模块按合成器能力分流:支持 `zwlr_layer_shell_v1` 时走
//! layer-shell 自绘壳;GNOME 等不支持时走 xdg-desktop-portal 交互截图
//! (`portal_interactive_screenshot`),拿到图像后由会话层进入 Cropmark
//! 预览。任何路径都不打开 WebView。

use crate::annotate::Annotation;
use crate::capture::buffer::Frame;
use crate::capture::error::CaptureError;
use crate::capture::geometry::{MonitorGeom, PhysicalRect};
use crate::capture::scroll::CaptureAxis;
use crate::capture::selection::{AnnotationOptions, FeatureFlags};
use crate::capture::session::QuietAction;

#[cfg(windows)]
#[path = "selection/shell/windows.rs"]
mod imp;
#[cfg(target_os = "macos")]
#[path = "selection/shell/macos.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "selection/shell/linux.rs"]
mod imp;
#[cfg(target_os = "linux")]
#[path = "selection/shell/linux_wayland.rs"]
mod imp_wayland;

#[allow(unused_imports)]
pub use crate::capture::selection::{WindowExit, WorkspaceMode, WorkspaceRequest, WorkspaceWindow};

/// 区域/整帧工作区的最终结果:会话层据此选择完成路径。R21 起携带即时
/// 标注图元(坐标相对冻结帧物理像素,由会话层平移到裁剪坐标系)。
#[derive(Debug, Clone, PartialEq)]
pub enum RegionOutcome {
    /// Enter 确认:rect 交给工作区/预览,壳本身不结束截图也不写剪贴板。
    Preview(PhysicalRect, Vec<Annotation>),
    /// 操作条/菜单的「标注」动作:rect 强制走预览编辑器,不受静默完成配置影响。
    Annotate(PhysicalRect, Vec<Annotation>),
    /// 操作条/菜单的「取字」动作:rect 提交工作区覆盖层并在打开后自动进入
    /// 取字(R2);不在壳上写剪贴板。
    Ocr(PhysicalRect, Vec<Annotation>),
    /// 操作条/菜单的「识别二维码」动作(R4):rect 提交工作区覆盖层并在打开
    /// 后自动开始本地识别;不自动复制、不打开链接。
    Qr(PhysicalRect, Vec<Annotation>),
    /// 操作条/菜单的 copy/save/pin 动作:rect 走 Quiet 完成路径并执行动作。
    Quiet(PhysicalRect, QuietAction, Vec<Annotation>),
    /// R1/R5 操作条/菜单的长截图动作:rect 交给会话层开始滚动会话;轴为
    /// 初始方向(默认纵向,控制窗在首个内容变化前可切换)。
    LongCapture(PhysicalRect, Vec<Annotation>, CaptureAxis),
    /// R3 操作条/菜单的录屏动作:rect 交给会话层开始录制会话(设置开关门控)。
    Recording(PhysicalRect, Vec<Annotation>),
    /// Esc 或菜单「取消」:整个会话取消。
    Cancelled,
}

/// 窗口截图最终确认请求：携带目标窗口 id、出口类型与阴影开关（R4 / R5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowCaptureRequest {
    pub window_id: String,
    pub exit: WindowExit,
    pub include_shadow: bool,
}

/// 一次原生覆盖层会话的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum WorkspaceOutcome {
    /// 区域/整帧工作区结果(沿用会话层现有 `RegionOutcome` 契约)。
    Region(RegionOutcome),
    /// 窗口选择结果：携带窗口 id、出口类型与阴影开关；会话层据此执行独立单窗
    /// 抓取与多出口分发，避免把冻结帧上的遮挡物当成窗口内容。
    Window(WindowCaptureRequest),
}

/// 壳侧回调:色值复制、窗口懒加载与阴影开关持久化由会话层注入,壳不直接触碰
/// 宿主运行时(在壳内实例化完整宿主方法会把多余模块链入测试二进制)。
#[derive(Debug, Clone, Copy)]
pub struct ShellHooks {
    /// 复制色值文本并给出反馈;参数为完整文本与 HEX 简写。
    pub copy_color: fn(text: &str, hex: &str),
    /// 录屏区域放不进格式时的说明。壳保持打开,由会话层提示。
    pub notify: fn(message: &str),
    /// R6:区域空闲态按 Space 切入窗口模式时懒加载全显示器窗口候选。
    pub load_windows: fn() -> Vec<WorkspaceWindow>,
    /// R4:窗口阴影开关（`S` 快捷键或动作条按钮）切换时的即时持久化回调。
    pub set_window_shadow: fn(enabled: bool),
    /// R2:读取系统剪贴板纯文本（供覆盖层内联文本编辑 Ctrl/Cmd+V 粘贴）；无文本或失败返回 None。
    pub read_clipboard_text: fn() -> Option<String>,
}

/// 从引擎最近一次 `WindowSelected(index)` 构造 `WindowCaptureRequest`。
pub(crate) fn window_capture_request(
    engine: &mut crate::capture::selection::SelectionEngine,
    index: usize,
) -> Option<WindowCaptureRequest> {
    let action = engine.take_window_action();
    let window = engine.workspace_windows().get(index)?;
    let (exit, include_shadow) = match action {
        Some(action) if action.index == index => (action.exit, action.include_shadow),
        _ => (WindowExit::Preview, engine.window_shadow()),
    };
    Some(WindowCaptureRequest {
        window_id: window.id.clone(),
        exit,
        include_shadow,
    })
}

/// 驱动一次原生覆盖层会话。区域模式等价于既有 `pick_region` 行为;窗口/
/// 整帧工作区由 `request` 决定。三平台壳保持同一签名。
pub fn pick_workspace(
    frame: &Frame,
    monitor: &MonitorGeom,
    request: WorkspaceRequest,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<WorkspaceOutcome, CaptureError> {
    #[cfg(target_os = "linux")]
    {
        match linux_workspace_shell() {
            LinuxWorkspaceShell::X11 => {
                imp::pick_workspace(frame, monitor, request, flags, annotation_options, hooks)
            }
            LinuxWorkspaceShell::LayerShell => {
                imp_wayland::pick_workspace(frame, monitor, request, flags, annotation_options, hooks)
            }
            LinuxWorkspaceShell::Portal => Err(CaptureError::unavailable(
                "error.capture.platform_no_interface",
            )),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        imp::pick_workspace(frame, monitor, request, flags, annotation_options, hooks)
    }
}

/// 区域选区入口(会话层现有调用点):`pick_workspace` 的 Region 包装,
/// 保证既有调用方与结果契约不变。
pub fn pick_region(
    frame: &Frame,
    monitor: &MonitorGeom,
    flags: FeatureFlags,
    annotation_options: AnnotationOptions,
    hooks: ShellHooks,
) -> Result<RegionOutcome, CaptureError> {
    match pick_workspace(
        frame,
        monitor,
        WorkspaceRequest::region(),
        flags,
        annotation_options,
        hooks,
    )? {
        WorkspaceOutcome::Region(outcome) => Ok(outcome),
        // Region 请求不会产生窗口结果;若平台壳行为异常,按取消处理而不是
        // 伪造一个区域。
        WorkspaceOutcome::Window(_) => Ok(RegionOutcome::Cancelled),
    }
}

/// 请求关闭当前原生壳(线程安全,可从任意线程调用)。无活动壳时为 no-op;
/// 壳返回的结果由会话层代际校验丢弃(ADR-16)。
pub fn request_shell_close() {
    imp::request_shell_close();
    #[cfg(target_os = "linux")]
    imp_wayland::request_shell_close();
}

pub fn shell_is_active() -> bool {
    if imp::shell_is_active() {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        imp_wayland::shell_is_active()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Linux 会话的原生覆盖层后端。会话层在冻结帧之前先查询:只有 X11/
/// layer-shell 需要冻结帧 + 原生壳;Portal 直接交互截图进入预览。
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxWorkspaceShell {
    X11,
    LayerShell,
    Portal,
}

#[cfg(target_os = "linux")]
pub fn linux_workspace_shell() -> LinuxWorkspaceShell {
    use crate::capture::platform::{linux_capture_backend, LinuxCaptureBackend};
    let wayland = std::env::var("WAYLAND_DISPLAY")
        .ok()
        .filter(|value| !value.is_empty());
    if linux_capture_backend(wayland.as_deref()) == LinuxCaptureBackend::X11 {
        return LinuxWorkspaceShell::X11;
    }
    if imp_wayland::layer_shell_available() {
        LinuxWorkspaceShell::LayerShell
    } else {
        LinuxWorkspaceShell::Portal
    }
}

/// `zwlr_layer_shell_v1` 是否可用(不建立会话,只探测全局)。
#[allow(dead_code)]
pub fn layer_shell_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        imp_wayland::layer_shell_available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// GNOME 等不支持 layer-shell 的会话:xdg-desktop-portal 交互截图。成功时
/// 返回已解码帧,由会话层直接进入 Cropmark 预览/后续流程;不打开 WebView。
#[cfg(target_os = "linux")]
pub fn portal_interactive_screenshot() -> Result<Frame, CaptureError> {
    crate::capture::platform::portal_interactive_screenshot()
}

#[cfg(windows)]
pub use imp::show_scroll_control_unfocused;

#[cfg(all(target_os = "macos", not(test)))]
pub use imp::restore_scroll_focus;
#[cfg(target_os = "macos")]
pub use imp::{disarm_scroll_focus_restore, raise_scroll_control, show_scroll_control_unfocused};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_request_wraps_existing_outcome() {
        let request = WorkspaceRequest::region();
        assert_eq!(request.mode, WorkspaceMode::Region);
        let outcome = WorkspaceOutcome::Region(RegionOutcome::Cancelled);
        match outcome {
            WorkspaceOutcome::Region(RegionOutcome::Cancelled) => {}
            _ => panic!("region outcome must stay unchanged"),
        }
    }

    #[test]
    fn window_outcome_carries_capture_request() {
        let req = WindowCaptureRequest {
            window_id: "0x2a".into(),
            exit: WindowExit::Copy,
            include_shadow: false,
        };
        let outcome = WorkspaceOutcome::Window(req.clone());
        assert_eq!(outcome, WorkspaceOutcome::Window(req));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_is_the_fallback_but_reports_a_distinct_type() {
        // 纯类型断言:Portal 不是原生壳,调用方必须走交互截图入口。
        assert_ne!(LinuxWorkspaceShell::Portal, LinuxWorkspaceShell::X11);
    }
}
