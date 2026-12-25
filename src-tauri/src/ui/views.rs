//! 原生窗口骨架内容。
//!
//! 这不是最终设置/历史/预览视图，而是 native-shell 的可运行验收入口：
//! 每个窗口共享同一套标题、主题切换、快捷键可达的按钮与确认对话框，用来
//! 验证多窗口、AccessKit 语义、键盘焦点与主题即时应用。后续视图任务替换
//! `shell_ui` 即可，窗口管理接口不变。

use std::time::Instant;

use egui::{Id, RichText, Ui, Vec2};

use crate::i18n::{self, Language};
use crate::settings::StoredSettings;

use super::delay::{self, DelayOutcome, DelayView};
use super::error::{ErrorOutcome, ErrorView};
use super::guide::{self, GuideOutcome, GuideView};
use super::history::{self, HistoryCommand, HistoryOutcome, HistoryView};
use super::hub::{self, HubOutcome, HubPinAction, HubTab, HubView};
use super::icons::{Icon, IconCache};
use super::pin::{self as pin_view, PinCommand, PinMenuOutcome, PinMenuView, PinOutcome, PinView};
use super::preview::{self as preview_view, PreviewCommand, PreviewOutcome, PreviewView};
use super::quick_access::{QuickAccessCommand, QuickAccessOutcome, QuickAccessView};
use super::record::border::{self as record_border, BorderView};
use super::record::{self as record_view, RecordCommand, RecordOutcome, RecordView};
use super::scroll::{self as scroll_view, ScrollCommand, ScrollOutcome, ScrollView};
use super::settings::{self, SettingsCommand, SettingsOutcome, SettingsView};
use super::theme::{Accent, Theme, ThemeMode};
use super::toast::{ToastOutcome, ToastView};
use super::window::WindowKey;

#[derive(Debug, Clone, PartialEq)]
pub enum ViewRequest {
    Open(WindowKey),
    Close(WindowKey),
    Capture(crate::hotkeys::CaptureMode),
    DirectOcr,
    ClipboardPin,
    HubPinAction(HubPinAction),
    FinishOnboarding,
    Quit,
    ApplyAppearance { mode: ThemeMode, accent: Accent },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellText {
    OpenSettings,
    OpenHistory,
    OpenGuide,
    Appearance,
    ApplyAppearance,
    Apply,
    Cancel,
    CloseWindow,
    Quit,
    NativeSkeleton,
    Intro,
    Ready,
    DialogTitle,
    DialogBody,
}

/// 骨架期文案。已有词条走 i18n catalog，新增的少量说明按当前语言回退。
pub fn text(text: ShellText) -> String {
    let zh = matches!(i18n::current(), Language::ZhCn);
    match text {
        ShellText::OpenSettings => i18n::t("tray.settings"),
        ShellText::OpenHistory => i18n::t("history.title"),
        ShellText::OpenGuide => {
            if zh {
                "打开使用帮助".to_owned()
            } else {
                "Open guide".to_owned()
            }
        }
        ShellText::Appearance => i18n::t("settings.appearance.title"),
        ShellText::ApplyAppearance => {
            if zh {
                "应用外观".to_owned()
            } else {
                "Apply appearance".to_owned()
            }
        }
        ShellText::Apply => {
            if zh {
                "应用".to_owned()
            } else {
                "Apply".to_owned()
            }
        }
        ShellText::Cancel => {
            if zh {
                "取消".to_owned()
            } else {
                "Cancel".to_owned()
            }
        }
        ShellText::CloseWindow => {
            if zh {
                "关闭当前窗口".to_owned()
            } else {
                "Close window".to_owned()
            }
        }
        ShellText::Quit => i18n::t("tray.quit"),
        ShellText::NativeSkeleton => {
            if zh {
                "原生窗口骨架".to_owned()
            } else {
                "Native window skeleton".to_owned()
            }
        }
        ShellText::Intro => {
            if zh {
                "winit + egui + wgpu 已就绪。打开其它窗口会唤出已有实例，关闭后按窗口用途销毁或隐藏。"
                    .to_owned()
            } else {
                "winit + egui + wgpu are ready. Opening another window reveals the existing instance; closing destroys or hides it per window purpose."
                    .to_owned()
            }
        }
        ShellText::Ready => {
            if zh {
                "原生窗口骨架已就绪".to_owned()
            } else {
                "Native window skeleton ready".to_owned()
            }
        }
        ShellText::DialogTitle => {
            if zh {
                "应用外观".to_owned()
            } else {
                "Apply appearance".to_owned()
            }
        }
        ShellText::DialogBody => {
            if zh {
                "将主题切换到".to_owned()
            } else {
                "Switch theme to".to_owned()
            }
        }
    }
}

pub fn icon_for(key: WindowKey) -> Icon {
    match key {
        WindowKey::Hub | WindowKey::Settings => Icon::Settings,
        WindowKey::History => Icon::History,
        WindowKey::Guide => Icon::Guide,
        WindowKey::Preview
        | WindowKey::Scroll
        | WindowKey::RecordControl
        | WindowKey::RecordOverlay => Icon::Capture,
        WindowKey::Toast
        | WindowKey::QuickAccess
        | WindowKey::CaptureDelay
        | WindowKey::CaptureError
        | WindowKey::PinMenu
        | WindowKey::Pin(_) => Icon::Alert,
    }
}

/// 每个原生窗口的轻量状态（主题草稿、状态行、图标纹理缓存）。
#[derive(Debug, Default)]
pub struct ShellView {
    pub theme_mode: ThemeMode,
    pub accent: Accent,
    pub pending: Option<(ThemeMode, Accent)>,
    pub status: String,
    pub focused: Option<Id>,
    pub dirty: bool,
    pub icons: IconCache,
}

impl ShellView {
    pub fn new(theme_mode: ThemeMode, accent: Accent) -> Self {
        Self {
            theme_mode,
            accent,
            status: text(ShellText::Ready),
            ..Self::default()
        }
    }

    pub fn set_status(&mut self, status: impl Into<String>) {
        self.status = status.into();
        self.dirty = true;
    }
}

/// 每个原生窗口的内容状态。设置与帮助使用各自视图，其余窗口暂时沿用骨架。
/// 一次只存在有限个窗口，枚举体积差异比拆 Box 更直接。
#[allow(clippy::large_enum_variant)]
pub enum WindowView {
    Shell(ShellView),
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
    RecordBorder(BorderView),
}

impl WindowView {
    pub fn new(key: WindowKey, settings: &StoredSettings, theme: Theme) -> Self {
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
            WindowKey::RecordOverlay => Self::RecordBorder(BorderView::new()),
            // 所有现有窗口都有专属视图；保留骨架兜底，新增窗口键时默认可用。
            #[allow(unreachable_patterns)]
            _ => Self::Shell(ShellView::new(theme.mode, theme.accent)),
        }
    }

    /// 设置/主题/语言变化后同步所有窗口的本地快照。
    pub fn sync(&mut self, settings: &StoredSettings, theme: Theme) {
        match self {
            Self::Shell(view) => {
                if view.theme_mode != theme.mode || view.accent != theme.accent {
                    view.theme_mode = theme.mode;
                    view.accent = theme.accent;
                    view.dirty = true;
                }
            }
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
            Self::Scroll(_) | Self::RecordBorder(_) => {}
            // 提示窗口的文案每帧从 i18n 解析，不需要快照；主题由 egui 上下文提供。
            Self::Toast(_) | Self::Delay(_) | Self::Error(_) => {}
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        match self {
            Self::Shell(view) => std::mem::take(&mut view.dirty),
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

    pub fn record_border(&mut self) -> Option<&mut BorderView> {
        match self {
            Self::RecordBorder(view) => Some(view),
            _ => None,
        }
    }
}

/// 顶层窗口内容：设置/帮助使用各自布局，其它窗口沿用骨架占位。
pub fn window_ui(root: &mut Ui, key: WindowKey, view: &mut WindowView) -> Option<ViewRequest> {
    if key.is_compact() {
        let spacing = root.spacing_mut();
        spacing.interact_size.y = 22.0;
        spacing.button_padding = egui::vec2(6.0, 3.0);
        spacing.item_spacing = egui::vec2(5.0, 4.0);
    }
    match view {
        WindowView::Shell(shell) => {
            egui::CentralPanel::default()
                .show(root, |ui| {
                    if key.is_compact() {
                        compact_ui(ui, key, shell)
                    } else {
                        shell_ui(ui, key, shell)
                    }
                })
                .inner
        }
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
        WindowView::RecordBorder(view) => egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(root, |ui| record_border::border_ui(ui, view))
            .inner
            .map(ViewRequest::Record),
    }
}

/// 可嵌入任意 `Ui` 的骨架内容；kittest 直接调用它，不需要窗口系统。
pub fn shell_ui(ui: &mut Ui, key: WindowKey, view: &mut ShellView) -> Option<ViewRequest> {
    if key.is_compact() {
        return compact_ui(ui, key, view);
    }
    let mut request = None;

    ui.horizontal(|ui| {
        if let Ok(texture) = view.icons.texture(ui.ctx(), icon_for(key), 28) {
            let tint = ui.visuals().selection.bg_fill;
            ui.add(
                egui::Image::from_texture(&texture)
                    .fit_to_exact_size(Vec2::splat(28.0))
                    .tint(tint),
            );
        }
        ui.vertical(|ui| {
            ui.heading(key.title());
            ui.label(format!(
                "{} · {}",
                text(ShellText::NativeSkeleton),
                key.label()
            ));
        });
    });

    ui.add_space(8.0);
    ui.label(text(ShellText::Intro));
    ui.add_space(8.0);
    ui.separator();

    ui.horizontal_wrapped(|ui| {
        if ui.button(text(ShellText::OpenSettings)).clicked() {
            request = Some(ViewRequest::Open(WindowKey::Settings));
        }
        if ui.button(text(ShellText::OpenHistory)).clicked() {
            request = Some(ViewRequest::Open(WindowKey::History));
        }
        if ui.button(text(ShellText::OpenGuide)).clicked() {
            request = Some(ViewRequest::Open(WindowKey::Guide));
        }
    });

    ui.separator();
    ui.heading(text(ShellText::Appearance));
    ui.horizontal(|ui| {
        for mode in [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark] {
            ui.radio_value(&mut view.theme_mode, mode, mode.label());
        }
    });
    ui.horizontal_wrapped(|ui| {
        for accent in Accent::ALL {
            ui.selectable_value(&mut view.accent, accent, accent.label());
        }
    });
    if ui.button(text(ShellText::ApplyAppearance)).clicked() {
        view.pending = Some((view.theme_mode, view.accent));
        view.dirty = true;
    }

    ui.separator();
    ui.horizontal(|ui| {
        if ui.button(text(ShellText::CloseWindow)).clicked() {
            request = Some(ViewRequest::Close(key));
        }
        if ui.button(text(ShellText::Quit)).clicked() {
            request = Some(ViewRequest::Quit);
        }
    });

    ui.add_space(8.0);
    ui.label(RichText::new(&view.status).color(ui.visuals().weak_text_color()));

    if let Some((mode, accent)) = view.pending {
        let modal =
            egui::Modal::new(Id::unique("cropmark-appearance-dialog")).show(ui.ctx(), |ui| {
                ui.set_width(340.0);
                ui.heading(text(ShellText::DialogTitle));
                ui.label(format!(
                    "{} {} / {}?",
                    text(ShellText::DialogBody),
                    mode.label(),
                    accent.label()
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(text(ShellText::Apply)).clicked() {
                        view.pending = None;
                        view.dirty = true;
                        request = Some(ViewRequest::ApplyAppearance { mode, accent });
                    }
                    if ui.button(text(ShellText::Cancel)).clicked() {
                        view.pending = None;
                        view.dirty = true;
                    }
                });
            });
        if modal.should_close() {
            view.pending = None;
            view.dirty = true;
        }
    }

    view.focused = ui.ctx().memory(|memory| memory.focused());
    request
}

fn compact_ui(ui: &mut Ui, key: WindowKey, view: &mut ShellView) -> Option<ViewRequest> {
    let mut request = None;
    ui.horizontal(|ui| {
        if let Ok(texture) = view.icons.texture(ui.ctx(), icon_for(key), 20) {
            let tint = ui.visuals().selection.bg_fill;
            ui.add(
                egui::Image::from_texture(&texture)
                    .fit_to_exact_size(Vec2::splat(20.0))
                    .tint(tint),
            );
        }
        ui.vertical(|ui| {
            ui.label(RichText::new(key.title()).strong());
            ui.label(RichText::new(&view.status).color(ui.visuals().weak_text_color()));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(i18n::t("settings.close")).clicked() {
                request = Some(ViewRequest::Close(key));
            }
        });
    });
    view.focused = ui.ctx().memory(|memory| memory.focused());
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Key;
    use egui_kittest::{kittest::Queryable, Harness};

    type TestState = (ShellView, Vec<ViewRequest>);

    fn test_fonts() -> egui::FontDefinitions {
        static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
        FONTS
            .get_or_init(|| crate::ui::fonts::font_definitions().0)
            .clone()
    }

    fn harness(key: WindowKey) -> Harness<'static, TestState> {
        Harness::builder()
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                move |ui, state: &mut TestState| {
                    if let Some(request) = shell_ui(ui, key, &mut state.0) {
                        state.1.push(request);
                    }
                },
                (ShellView::default(), Vec::new()),
            )
    }

    #[test]
    fn every_interactive_widget_has_an_accessible_name() {
        let mut harness = harness(WindowKey::Settings);
        harness.run();
        harness.check_accessibility();
    }

    #[test]
    fn navigation_buttons_emit_open_requests() {
        let mut harness = harness(WindowKey::Settings);
        harness.run();
        harness.get_by_label(&text(ShellText::OpenHistory)).click();
        harness.run();
        assert_eq!(
            harness.state().1.last(),
            Some(&ViewRequest::Open(WindowKey::History))
        );

        harness.get_by_label(&text(ShellText::OpenGuide)).click();
        harness.run();
        assert_eq!(
            harness.state().1.last(),
            Some(&ViewRequest::Open(WindowKey::Guide))
        );
    }

    #[test]
    fn appearance_dialog_apply_emits_theme_request() {
        let mut harness = harness(WindowKey::History);
        harness.run();
        harness
            .get_by_label(&text(ShellText::ApplyAppearance))
            .click();
        harness.run();
        assert!(harness.state().0.pending.is_some());

        harness.get_by_label(&text(ShellText::Apply)).click();
        harness.run();
        assert_eq!(
            harness.state().1.last(),
            Some(&ViewRequest::ApplyAppearance {
                mode: ThemeMode::System,
                accent: Accent::Cobalt,
            })
        );
        assert_eq!(harness.state().0.pending, None);
    }

    #[test]
    fn appearance_dialog_cancel_keeps_theme_and_emits_nothing() {
        let mut harness = harness(WindowKey::Guide);
        harness.run();
        let before = harness.state().0.theme_mode;
        harness
            .get_by_label(&text(ShellText::ApplyAppearance))
            .click();
        harness.run();
        harness.get_by_label(&text(ShellText::Cancel)).click();
        harness.run();
        assert_eq!(harness.state().0.theme_mode, before);
        assert_eq!(harness.state().0.pending, None);
        assert!(harness.state().1.is_empty());
    }

    #[test]
    fn tab_moves_keyboard_focus_between_controls() {
        let mut harness = harness(WindowKey::Settings);
        harness.run();
        let first = harness.state().0.focused;
        harness.key_press(Key::Tab);
        harness.run();
        let second = harness.state().0.focused;
        assert!(second.is_some(), "Tab should focus a control");
        assert_ne!(first, second, "Tab should move focus");
    }

    #[test]
    fn compact_floating_window_only_offers_status_and_close() {
        let mut harness = harness(WindowKey::RecordControl);
        harness.run();
        harness.check_accessibility();
        assert!(harness
            .query_by_label(&text(ShellText::ApplyAppearance))
            .is_none());
        harness
            .get_by_label(&crate::i18n::t("settings.close"))
            .click();
        harness.run();
        assert_eq!(
            harness.state().1.last(),
            Some(&ViewRequest::Close(WindowKey::RecordControl))
        );
    }

    #[test]
    fn feedback_windows_use_dedicated_views() {
        let settings = StoredSettings::default();
        let theme = Theme::with(ThemeMode::Light, Accent::Cobalt);
        assert!(matches!(
            WindowView::new(WindowKey::Toast, &settings, theme),
            WindowView::Toast(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::QuickAccess, &settings, theme),
            WindowView::QuickAccess(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::CaptureDelay, &settings, theme),
            WindowView::Delay(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::CaptureError, &settings, theme),
            WindowView::Error(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::Preview, &settings, theme),
            WindowView::Preview(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::PinMenu, &settings, theme),
            WindowView::PinMenu(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::Pin(2), &settings, theme),
            WindowView::Pin(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::Scroll, &settings, theme),
            WindowView::Scroll(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::RecordControl, &settings, theme),
            WindowView::Record(_)
        ));
        assert!(matches!(
            WindowView::new(WindowKey::RecordOverlay, &settings, theme),
            WindowView::RecordBorder(_)
        ));
    }

    #[test]
    fn window_view_syncs_shared_settings_and_theme() {
        let settings = StoredSettings::default();
        let theme = Theme::with(ThemeMode::Light, Accent::Cobalt);
        let mut settings_view = WindowView::new(WindowKey::Settings, &settings, theme);
        let mut next = settings.clone();
        next.language = "en".into();
        next.theme = "dark".into();
        next.accent = "jade".into();
        settings_view.sync(&next, Theme::with(ThemeMode::Dark, Accent::Jade));
        match &settings_view {
            WindowView::Settings(view) => {
                assert_eq!(view.settings.language, "en");
                assert_eq!(view.settings.theme, "dark");
                assert_eq!(view.settings.accent, "jade");
            }
            _ => panic!("settings window should use the settings view"),
        }
        assert!(settings_view.take_dirty());

        let mut guide = WindowView::new(WindowKey::Guide, &settings, theme);
        guide.sync(&next, Theme::with(ThemeMode::Dark, Accent::Jade));
        match &guide {
            WindowView::Guide(view) => assert_eq!(view.settings.language, "en"),
            _ => panic!("guide window should use the guide view"),
        }
    }

    #[test]
    fn close_button_targets_the_current_window_only() {
        let mut harness = harness(WindowKey::RecordOverlay);
        harness.run();
        harness
            .get_by_label(&crate::i18n::t("settings.close"))
            .click();
        harness.run();
        assert_eq!(
            harness.state().1.last(),
            Some(&ViewRequest::Close(WindowKey::RecordOverlay))
        );
    }
}
