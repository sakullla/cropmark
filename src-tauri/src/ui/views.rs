//! 原生窗口视图分发：把每个 `WindowKey` 映射到专属视图状态与绘制入口。

use std::time::Instant;

use egui::Ui;

use crate::settings::StoredSettings;

use super::delay::{self, DelayOutcome, DelayView};
use super::error::{ErrorOutcome, ErrorView};
use super::guide::{self, GuideOutcome, GuideView};
use super::history::{self, HistoryCommand, HistoryOutcome, HistoryView};
use super::hub::{self, HubOutcome, HubPinAction, HubTab, HubView};
use super::pin::{self as pin_view, PinCommand, PinMenuOutcome, PinMenuView, PinOutcome, PinView};
use super::preview::{self as preview_view, PreviewCommand, PreviewOutcome, PreviewView};
use super::quick_access::{QuickAccessCommand, QuickAccessOutcome, QuickAccessView};
use super::record::border::{self as record_border, BorderView};
use super::record::{
    self as record_view, RecordCommand, RecordOutcome, RecordPreviewView, RecordView,
};
use super::scroll::{self as scroll_view, ScrollCommand, ScrollOutcome, ScrollView};
use super::settings::{self, SettingsCommand, SettingsOutcome, SettingsView};
use super::toast::{ToastOutcome, ToastView};
use super::window::WindowKey;

#[derive(Debug, Clone, PartialEq)]
pub enum ViewRequest {
    Close(WindowKey),
    Capture(crate::hotkeys::CaptureMode),
    DirectOcr,
    ClipboardPin,
    HubPinAction(HubPinAction),
    FinishOnboarding,
    Quit,
    Settings(Vec<SettingsCommand>),
    History(Vec<HistoryCommand>),
    Pin(Vec<PinCommand>),
    PinMenuCommand {
        target_label: String,
        command: PinCommand,
    },
    Preview(Vec<PreviewCommand>),
    Scroll(Vec<ScrollCommand>),
    Record(Vec<RecordCommand>),
    QuickAccess(Vec<QuickAccessCommand>),
    ToastAction(super::toast::ToastAction),
    RetryCapture(crate::capture::error::RetryRequest),
    OpenSystemPermissions,
}

/// 每个原生窗口的内容状态。
/// 一次只存在有限个窗口，枚举体积差异比拆 Box 更直接。
#[allow(clippy::large_enum_variant)]
pub enum WindowView {
    Hub(HubView),
    Settings(SettingsView),
    History(HistoryView),
    Guide(GuideView),
    Toast(ToastView),
    QuickAccess(QuickAccessView),
    Delay(DelayView),
    Error(ErrorView),
    Pin(PinView),
    PinMenu(PinMenuView),
    Preview(PreviewView),
    Scroll(ScrollView),
    Record(RecordView),
    RecordPreview(RecordPreviewView),
    RecordBorder(BorderView),
}

impl WindowView {
    pub fn new(key: WindowKey, settings: &StoredSettings) -> Self {
        match key {
            WindowKey::Hub => Self::Hub(HubView::new(
                HubTab::History,
                settings.clone(),
                crate::autostart::current_state(),
                crate::context::tray_available(),
            )),
            WindowKey::Settings => Self::Settings(SettingsView::new(
                settings.clone(),
                crate::autostart::current_state(),
            )),
            WindowKey::History => Self::History(HistoryView::new(settings)),
            WindowKey::Guide => Self::Guide(GuideView::new(settings.clone())),
            WindowKey::Toast => Self::Toast(ToastView::new()),
            WindowKey::QuickAccess => Self::QuickAccess(QuickAccessView::new(settings.quick_access)),
            WindowKey::CaptureDelay => Self::Delay(DelayView::new()),
            WindowKey::CaptureError => Self::Error(ErrorView::new()),
            WindowKey::PinMenu => Self::PinMenu(PinMenuView::empty(crate::pin::native_options(
                &settings.pin,
                crate::context::tray_available(),
            ))),
            WindowKey::Pin(slot) => Self::Pin(PinView::placeholder(
                WindowKey::Pin(slot).label().into_owned(),
                crate::pin::native_options(&settings.pin, crate::context::tray_available()),
            )),
            WindowKey::Preview => Self::Preview(PreviewView::new(settings)),
            WindowKey::Scroll => Self::Scroll(ScrollView::new()),
            WindowKey::RecordControl => Self::Record(RecordView::new(settings.recording)),
            WindowKey::RecordPreview => Self::RecordPreview(RecordPreviewView::new()),
            WindowKey::RecordOverlay => Self::RecordBorder(BorderView::new()),
        }
    }

    /// 设置/主题/语言变化后同步所有窗口的本地快照。
    pub fn sync(&mut self, settings: &StoredSettings) {
        match self {
            Self::Hub(view) => view.sync(settings),
            Self::Settings(view) => view.sync(settings),
            Self::History(view) => view.sync(settings),
            Self::Guide(view) => view.sync(settings),
            Self::Pin(view) => view.set_options(crate::pin::native_options(
                &settings.pin,
                crate::context::tray_available(),
            )),
            Self::PinMenu(view) => view.set_options(crate::pin::native_options(
                &settings.pin,
                crate::context::tray_available(),
            )),
            Self::Preview(view) => view.sync(settings),
            Self::Record(view) => view.set_settings(settings.recording),
            Self::QuickAccess(view) => view.sync(settings.quick_access),
            Self::Scroll(_) | Self::RecordPreview(_) | Self::RecordBorder(_) => {}
            // 提示窗口的文案每帧从 i18n 解析，不需要快照；主题由 egui 上下文提供。
            Self::Toast(_) | Self::Delay(_) | Self::Error(_) => {}
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        match self {
            Self::Hub(view) => view.take_dirty(),
            Self::Settings(view) => std::mem::take(&mut view.dirty),
            Self::History(view) => view.take_dirty(),
            Self::Guide(view) => std::mem::take(&mut view.dirty),
            Self::Toast(view) => view.take_dirty(),
            Self::QuickAccess(view) => view.take_dirty(),
            Self::Delay(view) => view.take_dirty(),
            Self::Error(view) => view.take_dirty(),
            Self::Pin(view) => view.take_dirty(),
            Self::PinMenu(view) => view.take_dirty(),
            Self::Preview(view) => view.take_dirty(),
            Self::Scroll(view) => view.take_dirty(),
            Self::Record(view) => view.take_dirty(),
            Self::RecordPreview(view) => view.take_dirty(),
            Self::RecordBorder(view) => view.take_dirty(),
        }
    }

    pub fn hub(&mut self) -> Option<&mut HubView> {
        match self {
            Self::Hub(view) => Some(view),
            _ => None,
        }
    }

    pub fn settings(&mut self) -> Option<&mut SettingsView> {
        match self {
            Self::Hub(view) => Some(&mut view.settings),
            Self::Settings(view) => Some(view),
            _ => None,
        }
    }

    pub fn history(&mut self) -> Option<&mut HistoryView> {
        match self {
            Self::Hub(view) => view.history_mut(),
            Self::History(view) => Some(view),
            _ => None,
        }
    }

    pub fn toast(&mut self) -> Option<&mut ToastView> {
        match self {
            Self::Toast(view) => Some(view),
            _ => None,
        }
    }

    pub fn quick_access(&mut self) -> Option<&mut QuickAccessView> {
        match self {
            Self::QuickAccess(view) => Some(view),
            _ => None,
        }
    }

    pub fn delay(&mut self) -> Option<&mut DelayView> {
        match self {
            Self::Delay(view) => Some(view),
            _ => None,
        }
    }

    pub fn error(&mut self) -> Option<&mut ErrorView> {
        match self {
            Self::Error(view) => Some(view),
            _ => None,
        }
    }

    pub fn pin(&mut self) -> Option<&mut PinView> {
        match self {
            Self::Pin(view) => Some(view),
            _ => None,
        }
    }

    pub fn pin_menu(&mut self) -> Option<&mut PinMenuView> {
        match self {
            Self::PinMenu(view) => Some(view),
            _ => None,
        }
    }

    pub fn preview(&mut self) -> Option<&mut PreviewView> {
        match self {
            Self::Preview(view) => Some(view),
            _ => None,
        }
    }

    pub fn scroll(&mut self) -> Option<&mut ScrollView> {
        match self {
            Self::Scroll(view) => Some(view),
            _ => None,
        }
    }

    pub fn record(&mut self) -> Option<&mut RecordView> {
        match self {
            Self::Record(view) => Some(view),
            _ => None,
        }
    }

    pub fn record_preview(&mut self) -> Option<&mut RecordPreviewView> {
        match self {
            Self::RecordPreview(view) => Some(view),
            _ => None,
        }
    }

    pub fn record_border(&mut self) -> Option<&mut BorderView> {
        match self {
            Self::RecordBorder(view) => Some(view),
            _ => None,
        }
    }
}

/// 顶层窗口内容分发入口。
pub fn window_ui(root: &mut Ui, key: WindowKey, view: &mut WindowView) -> Option<ViewRequest> {
    if key.is_compact() {
        let spacing = root.spacing_mut();
        spacing.interact_size.y = 22.0;
        spacing.button_padding = egui::vec2(6.0, 3.0);
        spacing.item_spacing = egui::vec2(5.0, 4.0);
    }
    match view {
        WindowView::Hub(hub) => match hub::hub_ui(root, hub) {
            HubOutcome::None => None,
            HubOutcome::Capture(mode) => Some(ViewRequest::Capture(mode)),
            HubOutcome::DirectOcr => Some(ViewRequest::DirectOcr),
            HubOutcome::ClipboardPin => Some(ViewRequest::ClipboardPin),
            HubOutcome::PinAction(action) => Some(ViewRequest::HubPinAction(action)),
            HubOutcome::Settings(commands) => Some(ViewRequest::Settings(commands)),
            HubOutcome::History(commands) => Some(ViewRequest::History(commands)),
            HubOutcome::FinishOnboarding => Some(ViewRequest::FinishOnboarding),
            HubOutcome::Close => Some(ViewRequest::Close(WindowKey::Hub)),
            HubOutcome::Quit => Some(ViewRequest::Quit),
        },
        WindowView::Settings(settings) => match settings::settings_ui(root, settings) {
            SettingsOutcome::None => None,
            SettingsOutcome::Commands(commands) => Some(ViewRequest::Settings(commands)),
            SettingsOutcome::Close => Some(ViewRequest::Close(WindowKey::Settings)),
        },
        WindowView::History(history) => match history::history_ui(root, history) {
            HistoryOutcome::None => None,
            HistoryOutcome::Capture => {
                Some(ViewRequest::Capture(crate::hotkeys::CaptureMode::Region))
            }
            HistoryOutcome::Commands(commands) => Some(ViewRequest::History(commands)),
            HistoryOutcome::Close => Some(ViewRequest::Close(WindowKey::History)),
        },
        WindowView::Guide(guide) => match guide::guide_ui(root, guide) {
            GuideOutcome::None => None,
            GuideOutcome::Capture(mode) => Some(ViewRequest::Capture(mode)),
            GuideOutcome::DirectOcr => Some(ViewRequest::DirectOcr),
            GuideOutcome::Close => Some(ViewRequest::Close(WindowKey::Guide)),
        },
        WindowView::Toast(view) => match view.ui(root, Instant::now()) {
            ToastOutcome::None => None,
            ToastOutcome::Hide => Some(ViewRequest::Close(WindowKey::Toast)),
            ToastOutcome::Action(action) => Some(ViewRequest::ToastAction(action)),
        },
        WindowView::QuickAccess(view) => match view.ui(root, Instant::now()) {
            QuickAccessOutcome::None => None,
            QuickAccessOutcome::Commands(commands) => Some(ViewRequest::QuickAccess(commands)),
            QuickAccessOutcome::Close => Some(ViewRequest::Close(WindowKey::QuickAccess)),
        },
        WindowView::Delay(view) => match view.ui(root, Instant::now()) {
            DelayOutcome::None => None,
            DelayOutcome::Cancel => {
                delay::request_cancel();
                Some(ViewRequest::Close(WindowKey::CaptureDelay))
            }
            DelayOutcome::Elapsed => Some(ViewRequest::Close(WindowKey::CaptureDelay)),
        },
        WindowView::Error(view) => match view.ui(root) {
            ErrorOutcome::None => None,
            ErrorOutcome::Close => Some(ViewRequest::Close(WindowKey::CaptureError)),
            ErrorOutcome::Retry(request) => Some(ViewRequest::RetryCapture(request)),
            ErrorOutcome::OpenPermissions => Some(ViewRequest::OpenSystemPermissions),
        },
        WindowView::Pin(view) => match pin_view::pin_ui(root, view) {
            PinOutcome::None => None,
            PinOutcome::Commands(commands) => Some(ViewRequest::Pin(commands)),
        },
        WindowView::PinMenu(view) => match pin_view::pin_menu_ui(root, view) {
            PinMenuOutcome::None => None,
            PinMenuOutcome::Command {
                target_label,
                command,
            } => Some(ViewRequest::PinMenuCommand {
                target_label,
                command,
            }),
            PinMenuOutcome::Close => Some(ViewRequest::Close(WindowKey::PinMenu)),
        },
        WindowView::Preview(view) => match preview_view::preview_ui(root, view) {
            PreviewOutcome::None => None,
            PreviewOutcome::Commands(commands) => Some(ViewRequest::Preview(commands)),
            PreviewOutcome::Close => Some(ViewRequest::Close(WindowKey::Preview)),
        },
        WindowView::Scroll(view) => {
            match egui::CentralPanel::default()
                .frame(
                    egui::Frame::new()
                        .fill(root.visuals().window_fill)
                        .inner_margin(egui::Margin::symmetric(14, 12)),
                )
                .show(root, |ui| scroll_view::scroll_ui(ui, view))
                .inner
            {
                ScrollOutcome::None => None,
                ScrollOutcome::Commands(commands) => Some(ViewRequest::Scroll(commands)),
            }
        }
        WindowView::Record(view) => {
            match egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(root, |ui| record_view::record_ui(ui, view))
                .inner
            {
                RecordOutcome::None => None,
                RecordOutcome::Commands(commands) => Some(ViewRequest::Record(commands)),
                RecordOutcome::Close => Some(ViewRequest::Close(WindowKey::RecordControl)),
            }
        }
        WindowView::RecordPreview(view) => {
            match egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(root, |ui| record_view::record_preview_ui(ui, view))
                .inner
            {
                RecordOutcome::None => None,
                RecordOutcome::Commands(commands) => Some(ViewRequest::Record(commands)),
                RecordOutcome::Close => Some(ViewRequest::Close(WindowKey::RecordPreview)),
            }
        }
        WindowView::RecordBorder(view) => egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(root, |ui| record_border::border_ui(ui, view))
            .inner
            .map(ViewRequest::Record),
    }
}
