//! 整合式「Cropmark 主中心」窗口（R2）。
//!
//! 将「历史记录」「设置」「使用引导」整合到单一主窗 `WindowKey::Hub` 中，
//! 左侧 200px 极简导航栏在窗口宽度低于 820px 时自动收起为顶部紧凑分段条；
//! 内部按需初始化历史视图并在切离历史页或关窗时及时释放缩略图 GPU 纹理，
//! 保留系统原生标题栏与明暗标题栏同步。

use std::sync::Arc;

use egui::{Align, Frame, Key, Layout, RichText, Stroke, Ui, Vec2};

use crate::autostart::AutostartState;
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design::{self, BadgeTone};
use crate::ui::guide::{self, GuideOutcome, GuideView};
use crate::ui::history::{self, HistoryCommand, HistoryOutcome, HistoryView};
use crate::ui::settings::{self, SettingsCommand, SettingsOutcome, SettingsView};
use crate::ui::theme::Palette;
use crate::ui::window::WindowKey;

/// 左侧导航自动收起为顶部紧凑分段条的逻辑宽度阈值。
pub const COMPACT_BREAKPOINT: f32 = 820.0;
const SIDEBAR_WIDTH: f32 = 200.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HubTab {
    #[default]
    History,
    Settings,
    Guide,
}

impl HubTab {
    pub const ALL: [Self; 3] = [Self::History, Self::Settings, Self::Guide];

    /// 将逻辑窗口入口（Settings / History / Guide）映射到主中心对应页签。
    pub fn from_window_key(key: WindowKey) -> Option<Self> {
        match key {
            WindowKey::History => Some(Self::History),
            WindowKey::Settings => Some(Self::Settings),
            WindowKey::Guide => Some(Self::Guide),
            _ => None,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::History => "hub.nav.history",
            Self::Settings => "hub.nav.settings",
            Self::Guide => "hub.nav.guide",
        }
    }

    pub fn label(self) -> String {
        i18n::t(self.label_key())
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Settings => "settings",
            Self::Guide => "guide",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum HubOutcome {
    None,
    Capture(crate::hotkeys::CaptureMode),
    DirectOcr,
    ClipboardPin,
    Settings(Vec<SettingsCommand>),
    History(Vec<HistoryCommand>),
    /// 用户在引导页点击完成按钮：持久化 `onboarding_done = true`。
    FinishOnboarding,
    Close,
    Quit,
}

/// 整合式「Cropmark 主中心」视图状态。
pub struct HubView {
    pub active_tab: HubTab,
    pub settings: SettingsView,
    pub guide: GuideView,
    history: Option<HistoryView>,
    settings_snapshot: StoredSettings,
    history_waker: Option<Arc<dyn Fn() + Send + Sync>>,
    pub tray_available: bool,
    guide_shown: bool,
    had_keyboard_focus: bool,
    pub dirty: bool,
}

impl HubView {
    pub fn new(
        initial_tab: HubTab,
        settings: StoredSettings,
        autostart: AutostartState,
        tray_available: bool,
    ) -> Self {
        let mut settings_view = SettingsView::new(settings.clone(), autostart);
        settings_view.set_tray_available(tray_available);
        let guide = GuideView::new(settings.clone());
        let history = (initial_tab == HubTab::History).then(|| HistoryView::new(&settings));
        Self {
            active_tab: initial_tab,
            settings: settings_view,
            guide,
            history,
            settings_snapshot: settings,
            history_waker: None,
            tray_available,
            guide_shown: initial_tab == HubTab::Guide,
            had_keyboard_focus: false,
            dirty: true,
        }
    }

    /// 使用预设历史画廊构造（用于无头测试与 `--render-ui` 离线视觉回归）。
    pub fn with_history(
        initial_tab: HubTab,
        settings: StoredSettings,
        autostart: AutostartState,
        history: HistoryView,
        tray_available: bool,
    ) -> Self {
        let mut settings_view = SettingsView::new(settings.clone(), autostart);
        settings_view.set_tray_available(tray_available);
        let guide = GuideView::new(settings.clone());
        Self {
            active_tab: initial_tab,
            settings: settings_view,
            guide,
            history: Some(history),
            settings_snapshot: settings,
            history_waker: None,
            tray_available,
            guide_shown: initial_tab == HubTab::Guide,
            had_keyboard_focus: false,
            dirty: true,
        }
    }

    /// 切换主中心页签：
    /// - 切离历史页时及时释放缩略图 GPU 纹理；
    /// - 切入或重复选中历史页时按需初始化并请求刷新索引；
    /// - 切入引导页时记录已展示，真实关闭主中心时才写入 `onboarding_done`。
    pub fn select_tab(&mut self, tab: HubTab) {
        let previous = self.active_tab;
        if previous == HubTab::History && tab != HubTab::History {
            if let Some(history) = self.history.as_mut() {
                history.release_textures();
            }
        }
        self.active_tab = tab;
        if tab == HubTab::History {
            let history = self.ensure_history_mut();
            history.request_reload();
        }
        if tab == HubTab::Guide {
            self.guide_shown = true;
        }
        self.dirty = true;
    }

    /// 切到主中心的「设置」页签并直达指定子分组（例如托盘「检查更新」直达「关于」）。
    pub fn open_settings_section(&mut self, section: crate::ui::settings::Section) {
        self.select_tab(HubTab::Settings);
        self.settings.section = section;
        self.settings.search.clear();
        self.dirty = true;
    }

    /// 当前是否曾在本窗口展示过首次引导页，供销毁窗口时判定是否写 `onboarding_done`。
    pub fn should_finish_onboarding(&self) -> bool {
        self.guide_shown
    }

    pub fn set_tray_available(&mut self, available: bool) {
        if self.tray_available != available {
            self.tray_available = available;
            self.dirty = true;
        }
        self.settings.set_tray_available(available);
    }

    pub fn set_history_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        if let Some(history) = self.history.as_mut() {
            history.set_wake_callback(Arc::clone(&waker));
        }
        self.history_waker = Some(waker);
    }

    pub fn history(&self) -> Option<&HistoryView> {
        self.history.as_ref()
    }

    pub fn history_mut(&mut self) -> Option<&mut HistoryView> {
        self.history.as_mut()
    }

    pub fn ensure_history_mut(&mut self) -> &mut HistoryView {
        if self.history.is_none() {
            let mut history = HistoryView::new(&self.settings_snapshot);
            if let Some(waker) = self.history_waker.as_ref() {
                history.set_wake_callback(Arc::clone(waker));
            }
            self.history = Some(history);
        }
        self.history.as_mut().expect("history view initialized")
    }

    pub fn request_history_reload_if_active(&mut self) {
        if self.active_tab == HubTab::History {
            self.ensure_history_mut().request_reload();
            self.dirty = true;
        }
    }

    pub fn sync(&mut self, settings: &StoredSettings) {
        self.settings_snapshot = settings.clone();
        self.settings.sync(settings);
        self.guide.sync(settings);
        if let Some(history) = self.history.as_mut() {
            history.sync(settings);
        }
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        let mut dirty = std::mem::take(&mut self.dirty);
        dirty |= std::mem::take(&mut self.settings.dirty);
        dirty |= std::mem::take(&mut self.guide.dirty);
        if let Some(history) = self.history.as_mut() {
            dirty |= history.take_dirty();
        }
        dirty
    }
}

/// 渲染整合式主中心界面。
pub fn hub_ui(root: &mut Ui, view: &mut HubView) -> HubOutcome {
    let palette = Palette::from_ui(root);
    let compact = root.available_width() < COMPACT_BREAKPOINT;
    let mut quit_requested = false;
    let mut capture_requested: Option<crate::hotkeys::CaptureMode> = None;
    let mut direct_ocr_requested = false;
    let mut clipboard_pin_requested = false;
    let mut pending_tab: Option<HubTab> = None;

    if compact {
        egui::Panel::top("cropmark-hub-topbar")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.line))
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(root, |ui| {
                top_navigation(
                    ui,
                    view,
                    &mut pending_tab,
                    &mut capture_requested,
                    &mut quit_requested,
                );
            });
    } else {
        egui::Panel::left("cropmark-hub-sidebar")
            .resizable(false)
            .exact_size(SIDEBAR_WIDTH)
            .frame(
                Frame::new()
                    .fill(palette.panel)
                    .inner_margin(egui::Margin::symmetric(14, 18)),
            )
            .show(root, |ui| {
                sidebar_navigation(
                    ui,
                    view,
                    &mut pending_tab,
                    &mut capture_requested,
                    &mut direct_ocr_requested,
                    &mut clipboard_pin_requested,
                    &mut quit_requested,
                );
                let rect = ui.max_rect();
                let x = rect.right() + 14.0;
                let full = ui.clip_rect();
                ui.painter().line_segment(
                    [egui::pos2(x, full.top()), egui::pos2(x, full.bottom())],
                    Stroke::new(1.0, palette.line),
                );
            });
    }

    if let Some(tab) = pending_tab {
        if tab != view.active_tab {
            view.select_tab(tab);
        }
    }

    let had_keyboard_focus = view.had_keyboard_focus || root.ctx().egui_wants_keyboard_input();
    let mut outcome = HubOutcome::None;
    let margin = if compact {
        egui::Margin::symmetric(16, 14)
    } else {
        egui::Margin::symmetric(24, 18)
    };
    egui::CentralPanel::default()
        .frame(Frame::new().fill(palette.bg).inner_margin(margin))
        .show(root, |ui| match view.active_tab {
            HubTab::History => {
                let history = view.ensure_history_mut();
                match history::history_content_ui(ui, history, true) {
                    HistoryOutcome::None => {}
                    HistoryOutcome::Commands(commands) => {
                        outcome = HubOutcome::History(commands);
                    }
                    HistoryOutcome::Close => {
                        outcome = HubOutcome::Close;
                    }
                }
            }
            HubTab::Settings => match settings::settings_content_ui(ui, &mut view.settings, true) {
                SettingsOutcome::None => {}
                SettingsOutcome::Commands(commands) => {
                    outcome = HubOutcome::Settings(commands);
                }
                SettingsOutcome::Close => {
                    outcome = HubOutcome::Close;
                }
            },
            HubTab::Guide => match guide::guide_content_ui(ui, &mut view.guide, true) {
                GuideOutcome::None => {}
                GuideOutcome::Close => {
                    outcome = HubOutcome::FinishOnboarding;
                }
            },
        });

    let wants_keyboard_after = root.ctx().egui_wants_keyboard_input();
    view.had_keyboard_focus = wants_keyboard_after;

    if quit_requested {
        return HubOutcome::Quit;
    }
    if direct_ocr_requested {
        return HubOutcome::DirectOcr;
    }
    if clipboard_pin_requested {
        return HubOutcome::ClipboardPin;
    }
    if let Some(mode) = capture_requested {
        return HubOutcome::Capture(mode);
    }

    if matches!(outcome, HubOutcome::None)
        && !had_keyboard_focus
        && !wants_keyboard_after
        && root.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape))
    {
        return HubOutcome::Close;
    }

    outcome
}

#[allow(clippy::too_many_arguments)]
fn sidebar_navigation(
    ui: &mut Ui,
    view: &HubView,
    pending_tab: &mut Option<HubTab>,
    capture_requested: &mut Option<crate::hotkeys::CaptureMode>,
    direct_ocr_requested: &mut bool,
    clipboard_pin_requested: &mut bool,
    quit_requested: &mut bool,
) {
    design::sidebar_wash(ui);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        design::brand(ui);
    });
    ui.add_space(14.0);

    // 高频快捷截图主按钮（显示当前生效的区域截图热键提示），让主中心可直接起截。
    let hotkey_hint = crate::ui::settings::display_accelerator(&view.settings_snapshot.hotkeys.region);
    let capture_tip = format!("{} · {}", i18n::t("settings.mode.region"), hotkey_hint);
    let capture_label = i18n::t("tray.capture");
    let (btn_rect, btn_resp) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::click());
    btn_resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            capture_label.clone(),
        )
    });
    let palette = Palette::from_ui(ui);
    let hover_t = ui
        .ctx()
        .animate_bool(btn_resp.id.with("hub-capture-hover"), btn_resp.hovered());
    let fill = palette
        .accent
        .lerp_to_gamma(palette.accent.gamma_multiply(0.88), hover_t);
    ui.painter().rect(
        btn_rect,
        egui::CornerRadius::same(10),
        fill,
        if btn_resp.has_focus() {
            Stroke::new(1.5, palette.ink)
        } else {
            Stroke::NONE
        },
        egui::StrokeKind::Inside,
    );
    let galley = ui.painter().layout_no_wrap(
        capture_label,
        egui::FontId::proportional(14.0),
        palette.on_accent,
    );
    let content_w = 17.0 + 7.0 + galley.size().x;
    let start_x = btn_rect.center().x - content_w * 0.5;
    design::paint(
        ui,
        "capture",
        egui::pos2(start_x + 8.5, btn_rect.center().y),
        Vec2::splat(17.0),
        palette.on_accent,
    );
    ui.painter().galley(
        egui::pos2(start_x + 24.0, btn_rect.center().y - galley.size().y * 0.5),
        galley,
        palette.on_accent,
    );
    if btn_resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(capture_tip)
        .clicked()
    {
        *capture_requested = Some(crate::hotkeys::CaptureMode::Region);
    }

    ui.add_space(12.0);

    ui.spacing_mut().item_spacing.y = 4.0;
    for tab in HubTab::ALL {
        let selected = tab == view.active_tab;
        if design::nav(ui, tab.icon(), &tab.label(), selected, 40.0).clicked() {
            *pending_tab = Some(tab);
        }
    }

    // R8: 高频快捷启动入口（窗口、全屏、区域取字、长截图、录屏、剪贴板贴图）。
    if ui.available_height() > 190.0 {
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(6.0);
        ui.label(
            RichText::new(i18n::t("hub.quick.title"))
                .size(11.5)
                .strong()
                .color(palette.muted),
        );
        ui.add_space(4.0);
        let hotkeys = &view.settings_snapshot.hotkeys;
        enum QuickKind {
            Capture(crate::hotkeys::CaptureMode),
            DirectOcr,
            ClipboardPin,
        }
        let mut quick_items: Vec<(&str, String, String, QuickKind)> = vec![
            (
                "window",
                i18n::t("hub.quick.window"),
                quick_tip(&i18n::t("settings.mode.window"), &hotkeys.window),
                QuickKind::Capture(crate::hotkeys::CaptureMode::Window),
            ),
            (
                "screen",
                i18n::t("hub.quick.fullscreen"),
                quick_tip(&i18n::t("settings.mode.fullscreen"), &hotkeys.fullscreen),
                QuickKind::Capture(crate::hotkeys::CaptureMode::Fullscreen),
            ),
            (
                "ocr",
                i18n::t("hub.quick.ocr"),
                quick_tip(&i18n::t("tray.direct_ocr"), hotkeys.direct_ocr()),
                QuickKind::DirectOcr,
            ),
            (
                "pin",
                i18n::t("hub.quick.pin_clipboard"),
                quick_tip(&i18n::t("tray.pin_from_clipboard"), hotkeys.pin_clipboard()),
                QuickKind::ClipboardPin,
            ),
        ];
        if view.settings_snapshot.capture.long_capture {
            quick_items.push((
                "long",
                i18n::t("hub.quick.long_capture"),
                quick_tip(&i18n::t("tray.long_capture"), hotkeys.long_capture()),
                QuickKind::Capture(crate::hotkeys::CaptureMode::LongCapture),
            ));
        }
        if view.settings_snapshot.recording.enabled {
            quick_items.push((
                "video",
                i18n::t("hub.quick.recording"),
                quick_tip(&i18n::t("tray.record"), hotkeys.recording()),
                QuickKind::Capture(crate::hotkeys::CaptureMode::Recording),
            ));
        }
        let gap = 6.0;
        let cell_w = ((ui.available_width() - gap) * 0.5).max(60.0);
        for row in quick_items.chunks(2) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for (icon, label, tip, kind) in row {
                    if quick_launch_button(ui, icon, label, tip, cell_w).clicked() {
                        match kind {
                            QuickKind::Capture(mode) => *capture_requested = Some(*mode),
                            QuickKind::DirectOcr => *direct_ocr_requested = true,
                            QuickKind::ClipboardPin => *clipboard_pin_requested = true,
                        }
                    }
                }
            });
            ui.add_space(2.0);
        }
    }

    ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        if !view.tray_available {
            let quit = egui::Button::new(
                RichText::new(i18n::t("hub.quit"))
                    .size(13.0)
                    .color(palette.danger),
            )
            .fill(palette.danger_soft)
            .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.35)))
            .corner_radius(9)
            .min_size(egui::vec2(ui.available_width(), 32.0));
            if ui.add(quit).clicked() {
                *quit_requested = true;
            }
            design::status_badge(ui, &i18n::t("hub.tray.unavailable"), BadgeTone::Warning);
        } else {
            ui.horizontal(|ui| {
                ui.add_space(4.0);
                let (dot, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, palette.success);
                ui.label(
                    RichText::new(i18n::t("hub.tray.ready"))
                        .small()
                        .color(palette.muted),
                );
            });
        }
        ui.label(
            RichText::new(format!("v{}", crate::updates::current_version()))
                .small()
                .color(palette.muted),
        );
    });
}

fn quick_tip(title: &str, shortcut: &str) -> String {
    if shortcut.trim().is_empty() {
        title.to_string()
    } else {
        format!(
            "{title} · {}",
            crate::ui::settings::display_accelerator(shortcut)
        )
    }
}

fn quick_launch_button(
    ui: &mut Ui,
    icon: &str,
    label: &str,
    tip: &str,
    width: f32,
) -> egui::Response {
    let palette = Palette::from_ui(ui);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 30.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::accesskit::Role::Button,
            ui.is_enabled(),
            label.to_owned(),
        )
    });
    let hovered = response.hovered() || response.has_focus();
    let fill = if response.is_pointer_button_down_on() {
        palette.accent_soft
    } else if hovered {
        palette.hover
    } else {
        palette.card
    };
    let stroke = if response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else if hovered {
        Stroke::new(1.0, palette.line_strong)
    } else {
        Stroke::new(1.0, palette.line)
    };
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(8),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    let fg = if hovered { palette.accent } else { palette.ink };
    design::paint(
        ui,
        icon,
        egui::pos2(rect.left() + 14.0, rect.center().y),
        Vec2::splat(14.0),
        fg,
    );
    let text_max_w = (rect.width() - 30.0).max(16.0);
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        egui::FontId::proportional(12.0),
        fg,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_max_w);
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(
        egui::pos2(rect.left() + 24.0, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
}

fn top_navigation(
    ui: &mut Ui,
    view: &HubView,
    pending_tab: &mut Option<HubTab>,
    capture_requested: &mut Option<crate::hotkeys::CaptureMode>,
    quit_requested: &mut bool,
) {
    let palette = Palette::from_ui(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let (logo, _) = ui.allocate_exact_size(Vec2::splat(26.0), egui::Sense::hover());
        design::paint(ui, "brand", logo.center(), logo.size(), egui::Color32::WHITE);
        for tab in HubTab::ALL {
            let selected = tab == view.active_tab;
            if design::pill_filter(ui, &tab.label(), selected, None).clicked() {
                *pending_tab = Some(tab);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let hotkey_hint =
                crate::ui::settings::display_accelerator(&view.settings_snapshot.hotkeys.region);
            let capture_tip = format!("{} · {}", i18n::t("settings.mode.region"), hotkey_hint);
            if design::action(ui, "capture", &i18n::t("tray.capture"), true)
                .on_hover_text(capture_tip)
                .clicked()
            {
                *capture_requested = Some(crate::hotkeys::CaptureMode::Region);
            }
            if !view.tray_available {
                let quit = egui::Button::new(
                    RichText::new(i18n::t("hub.quit"))
                        .size(12.5)
                        .color(palette.danger),
                )
                .fill(palette.danger_soft)
                .stroke(Stroke::new(1.0, palette.danger.gamma_multiply(0.35)))
                .corner_radius(9)
                .min_size(egui::vec2(72.0, 28.0));
                if ui.add(quit).clicked() {
                    *quit_requested = true;
                }
                design::status_badge(ui, &i18n::t("hub.tray.unavailable"), BadgeTone::Warning);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::HistoryListPayload;
    use egui_kittest::{kittest::Queryable, Harness};

    fn test_fonts() -> egui::FontDefinitions {
        static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
        FONTS
            .get_or_init(|| crate::ui::fonts::font_definitions().0)
            .clone()
    }

    fn test_hub(tab: HubTab, tray_available: bool) -> HubView {
        let settings = StoredSettings::default();
        let history = HistoryView::from_payload(
            HistoryListPayload {
                entries: Vec::new(),
                notice: None,
                tools_enabled: true,
                pending_undo: None,
            },
            settings.history.limit,
        );
        HubView::with_history(
            tab,
            settings,
            AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
            history,
            tray_available,
        )
    }

    fn build_harness(
        view: HubView,
        size: [f32; 2],
    ) -> Harness<'static, (HubView, Vec<HubOutcome>)> {
        Harness::builder()
            .with_size(size)
            .with_context_setup(|ctx| {
                ctx.set_fonts(test_fonts());
                crate::ui::theme::Theme::from_settings(&StoredSettings::default())
                    .apply(ctx, false);
            })
            .build_ui_state(
                |ui, state: &mut (HubView, Vec<HubOutcome>)| {
                    let outcome = hub_ui(ui, &mut state.0);
                    if outcome != HubOutcome::None {
                        state.1.push(outcome);
                    }
                },
                (view, Vec::new()),
            )
    }

    #[test]
    fn hub_tab_maps_legacy_window_keys() {
        assert_eq!(
            HubTab::from_window_key(WindowKey::History),
            Some(HubTab::History)
        );
        assert_eq!(
            HubTab::from_window_key(WindowKey::Settings),
            Some(HubTab::Settings)
        );
        assert_eq!(
            HubTab::from_window_key(WindowKey::Guide),
            Some(HubTab::Guide)
        );
        assert_eq!(HubTab::from_window_key(WindowKey::Preview), None);
        assert_eq!(HubTab::from_window_key(WindowKey::Hub), None);
    }

    #[test]
    fn wide_and_compact_layouts_pass_accessibility_and_switch_tabs() {
        for size in [[1080.0, 700.0], [720.0, 520.0]] {
            let mut harness = build_harness(test_hub(HubTab::History, true), size);
            harness.run();
            harness.check_accessibility();

            harness.get_by_label(&i18n::t("hub.nav.settings")).click();
            harness.run();
            assert_eq!(harness.state().0.active_tab, HubTab::Settings);
            harness.check_accessibility();

            harness.get_by_label(&i18n::t("hub.nav.guide")).click();
            harness.run();
            assert_eq!(harness.state().0.active_tab, HubTab::Guide);
            assert!(harness.state().0.should_finish_onboarding());
            harness.check_accessibility();
        }
    }

    #[test]
    fn no_tray_mode_shows_warning_and_quit_button() {
        let mut harness = build_harness(test_hub(HubTab::Settings, false), [1080.0, 700.0]);
        harness.run();
        assert!(!harness.state().0.should_finish_onboarding());
        harness.get_by_label(&i18n::t("hub.quit")).click();
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Quit));
    }

    #[test]
    fn guide_done_button_emits_finish_onboarding() {
        let mut harness = build_harness(test_hub(HubTab::Guide, true), [1080.0, 700.0]);
        harness.run();
        harness.get_by_label(&i18n::t("guide.done")).click();
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::FinishOnboarding));
    }

    #[test]
    fn switching_away_from_history_releases_cached_textures() {
        let mut harness = build_harness(test_hub(HubTab::History, true), [1080.0, 700.0]);
        harness.run();
        let ctx = harness.ctx.clone();
        let sample = crate::capture::buffer::Frame {
            width: 4,
            height: 4,
            rgba: vec![120u8; 4 * 4 * 4],
            scale: 1.0,
        };
        harness
            .state_mut()
            .0
            .history_mut()
            .unwrap()
            .inject_sample_thumb(&ctx, "sample-1", &sample);
        harness.state_mut().0.select_tab(HubTab::Settings);
        assert_eq!(harness.state().0.active_tab, HubTab::Settings);
        // 切回历史页可继续正常工作且不会 panic。
        harness.state_mut().0.select_tab(HubTab::History);
        assert_eq!(harness.state().0.active_tab, HubTab::History);
    }

    fn hub_with_sample_history_entry() -> HubView {
        let settings = StoredSettings::default();
        let entry = crate::history::HistoryEntryView {
            id: "shot-1".to_owned(),
            created_at: 1_700_000_000_000,
            width: 800,
            height: 600,
            thumb_missing: true,
            image_missing: false,
            mode: Some("region".to_owned()),
            favorite: false,
            note: String::new(),
        };
        let history = HistoryView::from_payload(
            HistoryListPayload {
                entries: vec![entry],
                notice: None,
                tools_enabled: true,
                pending_undo: None,
            },
            settings.history.limit,
        );
        HubView::with_history(
            HubTab::History,
            settings,
            AutostartState {
                enabled: false,
                message: None,
                rejection: None,
            },
            history,
            true,
        )
    }

    #[test]
    fn escape_in_history_dismisses_confirm_and_detail_before_closing_hub() {
        let mut harness = build_harness(hub_with_sample_history_entry(), [1080.0, 700.0]);
        harness.run();

        // 选中条目打开详情抽屉，并点击「清空全部」弹出二次确认条。
        harness.key_press(Key::ArrowRight);
        harness.run();
        assert_eq!(
            harness.state().0.history().unwrap().selected.as_deref(),
            Some("shot-1")
        );

        harness.get_by_label(&i18n::t("history.clear")).click();
        harness.run();

        // 第一次 Esc 只取消清空确认条，不关闭主中心，且详情抽屉仍打开。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc canceling history confirm must not close Hub"
        );
        assert_eq!(
            harness.state().0.history().unwrap().selected.as_deref(),
            Some("shot-1")
        );

        // 第二次 Esc 只关闭详情抽屉，不关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc closing history detail drawer must not close Hub"
        );
        assert_eq!(
            harness.state().0.history().unwrap().selected.as_deref(),
            None
        );

        // 第三次 Esc 在无内部弹层/抽屉时关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn escape_while_text_edit_focused_surrenders_focus_without_closing_hub() {
        let mut harness = build_harness(hub_with_sample_history_entry(), [1080.0, 700.0]);
        harness.run();

        // 聚焦历史页搜索输入框，验证按 Esc 退出输入焦点时不会误关主中心。
        harness
            .get_by_label(&i18n::t("history.filter.note_label"))
            .click();
        harness.run();
        assert!(harness.ctx.egui_wants_keyboard_input());

        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc leaving focused TextEdit must not close Hub"
        );
        assert!(!harness.ctx.egui_wants_keyboard_input());

        // 失去输入焦点后再次按 Esc 才关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn escape_in_settings_cancels_quit_confirm_without_closing_hub() {
        let mut hub = test_hub(HubTab::Settings, false);
        hub.settings.section = crate::ui::settings::Section::About;
        let mut harness = build_harness(hub, [1080.0, 700.0]);
        harness.run();

        // 首次点击「退出 Cropmark」进入二次确认态，并模拟运行时消费 dirty。
        harness
            .get_by_label(&i18n::t("settings.about.quit_button"))
            .click();
        harness.run();
        let _ = harness.state_mut().0.take_dirty();
        assert!(
            harness
                .query_by_label(&i18n::t("settings.about.quit_confirm"))
                .is_some(),
            "quit button should enter armed confirmation state"
        );

        // 第一次 Esc 仅取消退出二次确认并标脏重绘，不关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc canceling Settings quit confirmation must not close Hub"
        );
        assert!(
            harness.state_mut().0.take_dirty(),
            "canceling quit confirmation should mark view dirty for redraw"
        );
        assert!(
            harness
                .query_by_label(&i18n::t("settings.about.quit_button"))
                .is_some(),
            "quit button should return to unarmed label after Esc"
        );

        // 第二次 Esc 在无确认态时正常关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn escape_in_settings_clears_search_or_blurs_input_before_closing_hub() {
        // 1) 非空搜索（未聚焦输入框）：第一次 Esc 清空搜索不关主中心，第二次 Esc 关闭主中心。
        let mut hub = test_hub(HubTab::Settings, true);
        hub.settings.search = "ocr".to_owned();
        let mut harness = build_harness(hub, [1080.0, 700.0]);
        harness.run();
        let _ = harness.state_mut().0.take_dirty();

        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().0.settings.search.is_empty());
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc clearing Settings search must not close Hub"
        );

        let _ = harness.state_mut().0.take_dirty();
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));

        // 2) 空搜索框处于输入焦点：第一次 Esc 退出输入焦点不关主中心，第二次 Esc 关闭主中心。
        let mut harness = build_harness(test_hub(HubTab::Settings, true), [1080.0, 700.0]);
        harness.run();
        harness
            .get_by_label(&i18n::t("settings.search.placeholder"))
            .click();
        harness.run();
        assert!(harness.ctx.egui_wants_keyboard_input());
        let _ = harness.state_mut().0.take_dirty();

        harness.key_press(Key::Escape);
        harness.run();
        assert!(!harness.ctx.egui_wants_keyboard_input());
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc blurring Settings search box must not close Hub"
        );

        let _ = harness.state_mut().0.take_dirty();
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn escape_in_settings_cancels_hotkey_recording_without_closing_hub() {
        let mut hub = test_hub(HubTab::Settings, true);
        hub.settings.section = crate::ui::settings::Section::Shortcuts;
        let mut harness = build_harness(hub, [1080.0, 700.0]);
        harness.run();

        let region_key = crate::ui::settings::display_accelerator(
            &harness.state().0.settings.settings.hotkeys.region,
        );
        harness.get_by_label(&region_key).click();
        harness.run();
        let _ = harness.state_mut().0.take_dirty();
        assert!(
            harness
                .query_by_label(&i18n::t("settings.hotkey.recording"))
                .is_some(),
            "clicking hotkey button should enter recording mode"
        );

        // 第一次 Esc 仅取消热键录制，不关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc canceling hotkey recording must not close Hub"
        );
        assert!(
            harness
                .query_by_label(&i18n::t("settings.hotkey.recording"))
                .is_none(),
            "Esc should exit hotkey recording mode"
        );

        // 第二次 Esc 关闭主中心。
        let _ = harness.state_mut().0.take_dirty();
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn open_settings_about_and_escape_cancels_update_confirm_before_closing_hub() {
        let mut hub = test_hub(HubTab::History, true);
        hub.settings.search = "old-query".into();
        hub.open_settings_section(crate::ui::settings::Section::About);
        assert_eq!(hub.active_tab, HubTab::Settings);
        assert_eq!(hub.settings.section, crate::ui::settings::Section::About);
        assert!(hub.settings.search.is_empty());

        hub.settings
            .set_update_snapshot(crate::updates::UpdateSnapshot {
                generation: 1,
                phase: crate::updates::UpdatePhase::Available(crate::updates::ReleaseInfo {
                    current: "0.4.2".into(),
                    latest: "0.5.0".into(),
                    url: "https://github.com/sakullla/cropmark/releases/tag/v0.5.0".into(),
                    pub_date: Some("2026-12-20T00:00:00Z".into()),
                    notes: Some("Inline confirmation test".into()),
                    install_form: crate::updater::InstallForm::WindowsNsis,
                }),
                relaunch_notice: None,
            });
        hub.settings.arm_update_install_confirm();

        let mut harness = build_harness(hub, [1080.0, 700.0]);
        harness.run();
        assert!(
            harness
                .query_by_label(&i18n::t("settings.update.confirm_button"))
                .is_some(),
            "inline update confirmation should be visible"
        );

        // 第一次 Esc 仅收起更新内联确认栏，不关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(
            !harness.state().1.contains(&HubOutcome::Close),
            "Esc canceling inline update confirm must not close Hub"
        );
        assert!(
            harness
                .query_by_label(&i18n::t("settings.update.confirm_button"))
                .is_none(),
            "inline update confirmation should close on Esc"
        );

        // 第二次 Esc 关闭主中心。
        harness.key_press(Key::Escape);
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::Close));
    }

    #[test]
    fn quick_capture_button_in_sidebar_requests_region_capture() {
        let mut harness = build_harness(test_hub(HubTab::History, true), [1080.0, 700.0]);
        harness.run();
        harness.get_by_label(&i18n::t("tray.capture")).click();
        harness.run();
        assert!(
            harness
                .state()
                .1
                .contains(&HubOutcome::Capture(crate::hotkeys::CaptureMode::Region))
        );
    }

    #[test]
    fn sidebar_quick_launch_entries_emit_high_frequency_actions() {
        let mut harness = build_harness(test_hub(HubTab::History, true), [1080.0, 700.0]);
        harness.run();

        let click_btn = |h: &Harness<'static, (HubView, Vec<HubOutcome>)>, key: &str| {
            h.get_by_role_and_label(egui::accesskit::Role::Button, &i18n::t(key))
                .click();
        };
        click_btn(&harness, "hub.quick.window");
        click_btn(&harness, "hub.quick.fullscreen");
        click_btn(&harness, "hub.quick.ocr");
        click_btn(&harness, "hub.quick.pin_clipboard");
        click_btn(&harness, "hub.quick.long_capture");
        click_btn(&harness, "hub.quick.recording");
        harness.run();

        let outcomes = &harness.state().1;
        assert!(outcomes.contains(&HubOutcome::Capture(crate::hotkeys::CaptureMode::Window)));
        assert!(outcomes.contains(&HubOutcome::Capture(
            crate::hotkeys::CaptureMode::Fullscreen
        )));
        assert!(outcomes.contains(&HubOutcome::DirectOcr));
        assert!(outcomes.contains(&HubOutcome::ClipboardPin));
        assert!(outcomes.contains(&HubOutcome::Capture(
            crate::hotkeys::CaptureMode::LongCapture
        )));
        assert!(outcomes.contains(&HubOutcome::Capture(
            crate::hotkeys::CaptureMode::Recording
        )));
        harness.check_accessibility();
    }
}
