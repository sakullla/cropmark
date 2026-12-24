//! 窗口键与创建规格。
//!
//! 键名沿用 0.3.48 的 Tauri window label（`settings`、`preview`、`history`、
//! `pin-*` 等），迁移期 legacy 与 native 共用同一套去重/生命周期语义：
//! 同一个键最多一个窗口，重复打开走唤出而不是创建副本。

use std::borrow::Cow;
use std::fmt;

use crate::i18n;

/// 贴图窗口标签前缀，与 `crate::pin::PIN_LABEL_PREFIX` 保持一致。
pub const PIN_LABEL_PREFIX: &str = "pin-";

/// 原生窗口键。`Pin(slot)` 对应 `pin-<slot>`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WindowKey {
    Hub,
    Settings,
    Preview,
    History,
    Guide,
    Scroll,
    RecordControl,
    RecordOverlay,
    Toast,
    QuickAccess,
    CaptureDelay,
    CaptureError,
    PinMenu,
    Pin(u32),
}

impl WindowKey {
    /// 非贴图窗口，按现有入口顺序排列。
    pub const STANDARD: [Self; 13] = [
        Self::Hub,
        Self::Settings,
        Self::Preview,
        Self::History,
        Self::Guide,
        Self::Scroll,
        Self::RecordControl,
        Self::RecordOverlay,
        Self::Toast,
        Self::QuickAccess,
        Self::CaptureDelay,
        Self::CaptureError,
        Self::PinMenu,
    ];

    /// 与旧 Tauri label 完全一致的稳定标识。
    pub fn label(self) -> Cow<'static, str> {
        match self {
            Self::Hub => Cow::Borrowed("hub"),
            Self::Settings => Cow::Borrowed("settings"),
            Self::Preview => Cow::Borrowed("preview"),
            Self::History => Cow::Borrowed("history"),
            Self::Guide => Cow::Borrowed("guide"),
            Self::Scroll => Cow::Borrowed("scroll"),
            Self::RecordControl => Cow::Borrowed("record-control"),
            Self::RecordOverlay => Cow::Borrowed("record-overlay"),
            Self::Toast => Cow::Borrowed("toast"),
            Self::QuickAccess => Cow::Borrowed("quick-access"),
            Self::CaptureDelay => Cow::Borrowed("capture-delay"),
            Self::CaptureError => Cow::Borrowed("capture-error"),
            Self::PinMenu => Cow::Borrowed("pin-menu"),
            Self::Pin(slot) => Cow::Owned(format!("{PIN_LABEL_PREFIX}{slot}")),
        }
    }

    /// 从旧 label 还原窗口键；未知 label 返回 `None`。
    pub fn from_label(label: &str) -> Option<Self> {
        let key = match label {
            "hub" => Self::Hub,
            "settings" => Self::Settings,
            "preview" => Self::Preview,
            "history" => Self::History,
            "guide" => Self::Guide,
            "scroll" => Self::Scroll,
            "record-control" => Self::RecordControl,
            "record-overlay" => Self::RecordOverlay,
            "toast" => Self::Toast,
            "quick-access" => Self::QuickAccess,
            "capture-delay" => Self::CaptureDelay,
            "capture-error" => Self::CaptureError,
            "pin-menu" => Self::PinMenu,
            _ => {
                let slot = label.strip_prefix(PIN_LABEL_PREFIX)?;
                return slot.parse().ok().map(Self::Pin);
            }
        };
        Some(key)
    }

    /// 标题沿用现有文案；骨架期只有旧词条可用的窗口走 i18n。
    pub fn title(self) -> String {
        match self {
            Self::Hub => i18n::t("hub.title"),
            Self::Settings => i18n::t("tray.settings"),
            Self::History => i18n::t("history.title"),
            Self::Guide => i18n::t("guide.title"),
            Self::Scroll => i18n::t("scroll.title"),
            Self::PinMenu => i18n::t("pin.menu_label"),
            Self::Preview
            | Self::RecordControl
            | Self::RecordOverlay
            | Self::Toast
            | Self::QuickAccess
            | Self::CaptureDelay
            | Self::CaptureError
            | Self::Pin(_) => "Cropmark".to_owned(),
        }
    }

    /// 窗口创建与关闭策略。尺寸/标志沿用 0.3.48 的窗口创建参数。
    pub fn spec(self) -> WindowSpec {
        match self {
            Self::Hub => WindowSpec {
                initial_size: (1080.0, 700.0),
                min_size: Some((720.0, 520.0)),
                resizable: true,
                decorations: true,
                transparent: false,
                always_on_top: false,
                skip_taskbar: false,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Settings => WindowSpec {
                initial_size: (960.0, 640.0),
                min_size: Some((720.0, 520.0)),
                resizable: true,
                decorations: true,
                transparent: false,
                always_on_top: false,
                skip_taskbar: false,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Preview => WindowSpec {
                initial_size: (960.0, 640.0),
                // 编辑器有工具条、样式栏与 OCR 面板；比旧 WebView 预览的最小
                // 尺寸略大，避免主操作在最小窗口里折行到不可点。
                min_size: Some((640.0, 480.0)),
                resizable: true,
                decorations: true,
                transparent: false,
                always_on_top: true,
                skip_taskbar: false,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::History => WindowSpec {
                initial_size: (1000.0, 700.0),
                min_size: Some((560.0, 420.0)),
                resizable: true,
                decorations: true,
                transparent: false,
                always_on_top: false,
                skip_taskbar: false,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Guide => WindowSpec {
                initial_size: (760.0, 600.0),
                min_size: Some((520.0, 480.0)),
                resizable: true,
                decorations: true,
                transparent: false,
                always_on_top: false,
                skip_taskbar: false,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Scroll => WindowSpec {
                // 与 `capture::scroll` 的控制窗逻辑尺寸一致；旧壳的放置结果会
                // 再次覆盖内尺寸，这里只是初始值/独立打开时的兜底。
                initial_size: (320.0, 232.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: false,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::RecordControl => WindowSpec {
                initial_size: (
                    crate::ui::record::CONTROL_WIDTH,
                    crate::ui::record::RECORDING_COMPACT_HEIGHT,
                ),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: false,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::RecordOverlay => WindowSpec {
                initial_size: (1.0, 1.0),
                min_size: None,
                resizable: false,
                decorations: false,
                // 只画边框与标注；透明背景让录制区域本身保持可见。
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: true,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Toast => WindowSpec {
                initial_size: (320.0, 62.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::QuickAccess => WindowSpec {
                initial_size: (308.0, 168.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::CaptureDelay => WindowSpec {
                initial_size: (280.0, 88.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: false,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::CaptureError => WindowSpec {
                initial_size: (420.0, 268.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: true,
                visible_on_all_workspaces: false,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::PinMenu => WindowSpec {
                initial_size: (256.0, 460.0),
                min_size: None,
                resizable: false,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: true,
                visible_on_all_workspaces: true,
                close_behavior: CloseBehavior::Destroy,
            },
            Self::Pin(_) => WindowSpec {
                initial_size: (1.0, 1.0),
                // 贴图最小尺寸由核心按 1x 逻辑尺寸 × MIN_ZOOM 动态计算（见
                // `pin::pin_min_size`），不能固定成 80×60：小图会被系统放大，
                // 菜单里的「重置缩放」就永远回不到 1:1。
                min_size: None,
                // 贴图窗口按内容尺寸创建，用户可拖动右下角手柄或窗口边缘改变
                // 显示尺寸（缩放比例随之变化）；内容本身仍按窗口拉伸。
                resizable: true,
                decorations: false,
                transparent: true,
                always_on_top: true,
                skip_taskbar: true,
                focus_on_create: true,
                visible_on_all_workspaces: true,
                close_behavior: CloseBehavior::Hide,
            },
        }
    }

    /// 小型浮层窗口只显示状态与关闭按钮，避免把完整设置骨架塞进 64px 高窗口。
    pub fn is_compact(self) -> bool {
        matches!(
            self,
            Self::Scroll
                | Self::RecordControl
                | Self::RecordOverlay
                | Self::Toast
                | Self::QuickAccess
                | Self::CaptureDelay
                | Self::PinMenu
                | Self::Pin(_)
        )
    }

    /// 标题/图标选择用；贴图与提示窗共用应用图标。
    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Hub | Self::Settings => "settings",
            Self::History => "history",
            Self::Guide => "guide",
            Self::Preview | Self::CaptureDelay | Self::CaptureError => "capture",
            Self::Scroll | Self::RecordControl | Self::RecordOverlay => "capture",
            Self::Toast | Self::QuickAccess | Self::PinMenu | Self::Pin(_) => "alert",
        }
    }
}

impl fmt::Display for WindowKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.label())
    }
}

/// 关闭窗口时销毁还是隐藏复用。贴图池按需保留，其余窗口关闭即销毁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseBehavior {
    Destroy,
    Hide,
}

/// 创建原生窗口所需的稳定规格（逻辑像素）。
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSpec {
    pub initial_size: (f32, f32),
    pub min_size: Option<(f32, f32)>,
    pub resizable: bool,
    pub decorations: bool,
    pub transparent: bool,
    pub always_on_top: bool,
    pub skip_taskbar: bool,
    pub focus_on_create: bool,
    pub visible_on_all_workspaces: bool,
    pub close_behavior: CloseBehavior,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_standard_label_round_trips() {
        for key in WindowKey::STANDARD {
            let label = key.label();
            assert_eq!(WindowKey::from_label(&label), Some(key));
        }
    }

    #[test]
    fn pin_labels_follow_existing_prefix_and_slot() {
        assert_eq!(WindowKey::Pin(3).label(), "pin-3");
        assert_eq!(WindowKey::from_label("pin-3"), Some(WindowKey::Pin(3)));
        assert_eq!(WindowKey::from_label("pin-x"), None);
        assert_eq!(WindowKey::from_label("pin-"), None);
        assert_eq!(WindowKey::from_label("settings-old"), None);
    }

    #[test]
    fn window_specs_match_legacy_window_flags() {
        let hub = WindowKey::Hub.spec();
        assert_eq!(hub.initial_size, (1080.0, 700.0));
        assert_eq!(hub.min_size, Some((720.0, 520.0)));
        assert!(hub.resizable);
        assert!(hub.decorations);
        assert!(!hub.always_on_top);
        assert_eq!(hub.close_behavior, CloseBehavior::Destroy);

        let settings = WindowKey::Settings.spec();
        assert_eq!(settings.initial_size, (960.0, 640.0));
        assert_eq!(settings.min_size, Some((720.0, 520.0)));
        assert!(settings.resizable);
        assert!(!settings.always_on_top);
        assert!(!hub.skip_taskbar);
        assert!(!settings.skip_taskbar);
        assert!(!WindowKey::History.spec().skip_taskbar);
        assert!(!WindowKey::Guide.spec().skip_taskbar);
        assert!(!WindowKey::Preview.spec().skip_taskbar);

        let record = WindowKey::RecordControl.spec();
        assert_eq!(
            record.initial_size,
            (
                crate::ui::record::CONTROL_WIDTH,
                crate::ui::record::RECORDING_COMPACT_HEIGHT,
            )
        );
        assert_eq!(record.initial_size, (420.0, 140.0));
        assert!(!record.resizable);
        assert!(!record.decorations);
        assert!(record.always_on_top);
        assert!(record.skip_taskbar);

        let toast = WindowKey::Toast.spec();
        assert!(!toast.focus_on_create);
        assert!(toast.always_on_top);
        assert!(!toast.decorations);
        assert!(toast.transparent);
        assert!(WindowKey::CaptureDelay.spec().transparent);
        assert!(WindowKey::CaptureError.spec().transparent);
        assert!(WindowKey::PinMenu.spec().transparent);
        let qa = WindowKey::QuickAccess.spec();
        assert!(!qa.focus_on_create);
        assert!(qa.always_on_top);
        assert!(!qa.decorations);
        assert!(qa.transparent);
        assert!(qa.skip_taskbar);
        assert_eq!(qa.close_behavior, CloseBehavior::Destroy);

        let pin = WindowKey::Pin(1).spec();
        assert_eq!(pin.close_behavior, CloseBehavior::Hide);
        assert!(pin.visible_on_all_workspaces);
        assert!(pin.skip_taskbar);
        assert!(pin.transparent);
        // 最小尺寸随 1x 逻辑尺寸动态计算，固定 80×60 会破坏小图 1:1。
        assert_eq!(pin.min_size, None);
        assert_eq!(
            WindowKey::Toast.spec().close_behavior,
            CloseBehavior::Destroy
        );
    }

    #[test]
    fn labels_match_the_0438_window_constants() {
        assert_eq!(WindowKey::Hub.label().as_ref(), crate::capture::ui::HUB);
        assert_eq!(
            WindowKey::Settings.label().as_ref(),
            crate::capture::ui::SETTINGS
        );
        assert_eq!(
            WindowKey::Preview.label().as_ref(),
            crate::capture::ui::PREVIEW
        );
        assert_eq!(
            WindowKey::History.label().as_ref(),
            crate::capture::ui::HISTORY
        );
        assert_eq!(WindowKey::Guide.label().as_ref(), crate::capture::ui::GUIDE);
        assert_eq!(WindowKey::Toast.label().as_ref(), crate::capture::ui::TOAST);
        assert_eq!(
            WindowKey::QuickAccess.label().as_ref(),
            crate::capture::ui::QUICK_ACCESS
        );
        assert_eq!(
            WindowKey::CaptureDelay.label().as_ref(),
            crate::capture::ui::DELAY
        );
        assert_eq!(
            WindowKey::CaptureError.label().as_ref(),
            crate::capture::ui::ERROR
        );
        assert_eq!(
            WindowKey::Scroll.label().as_ref(),
            crate::capture::scroll::WINDOW
        );
        assert_eq!(
            WindowKey::RecordControl.label().as_ref(),
            crate::record::hud::CONTROL
        );
        assert_eq!(
            WindowKey::RecordOverlay.label().as_ref(),
            crate::record::hud::OVERLAY
        );
        let pin_label = format!("{}{}", crate::pin::PIN_LABEL_PREFIX, 4);
        assert_eq!(WindowKey::Pin(4).label().as_ref(), pin_label.as_str());
    }

    #[test]
    fn titles_are_never_empty() {
        for key in WindowKey::STANDARD {
            assert!(!key.title().trim().is_empty(), "{key:?}");
        }
    }
}
