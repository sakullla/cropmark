//! 整合式「Cropmark 主中心」窗口（R2）。
//!
//! 将「历史记录」「设置」「使用引导」整合到单一主窗 `WindowKey::Hub` 中，
//! 左侧 216px 极简导航栏在窗口宽度低于 820px 时自动收起为顶部紧凑分段条；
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
const SIDEBAR_WIDTH: f32 = 216.0;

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

/// 主中心「活跃贴图」管理面板展示的单张贴图摘要（R5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubPinSummary {
    pub label: String,
    pub width: u32,
    pub height: u32,
    pub opacity_percent: u32,
    pub zoom_percent: u32,
    pub click_through: bool,
    pub collapsed: bool,
    pub locked: bool,
    pub hidden: bool,
    pub group_number: Option<u32>,
    pub grouped: bool,
}

/// 主中心「活跃贴图」面板发给运行时的管理动作（R5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HubPinAction {
    Focus(String),
    ToggleVisibility(String),
    ExitClickThrough(String),
    ExitAllClickThrough,
    ToggleAllVisibility,
    RestoreLastClosed,
    Close(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum HubOutcome {
    None,
    Capture(crate::hotkeys::CaptureMode),
    DirectOcr,
    ClipboardPin,
    PinAction(HubPinAction),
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
    pub active_pins: Vec<HubPinSummary>,
    pub has_closed_pins: bool,
    pub pins_panel_open: bool,
    pub hovered_file_drop: bool,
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
            active_pins: Vec::new(),
            has_closed_pins: false,
            pins_panel_open: false,
            hovered_file_drop: false,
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
            active_pins: Vec::new(),
            has_closed_pins: false,
            pins_panel_open: false,
            hovered_file_drop: false,
            tray_available,
            guide_shown: initial_tab == HubTab::Guide,
            had_keyboard_focus: false,
            dirty: true,
        }
    }

    pub fn set_hovered_file_drop(&mut self, hovering: bool) {
        if self.hovered_file_drop != hovering {
            self.hovered_file_drop = hovering;
            self.dirty = true;
        }
    }

    /// 同步当前活跃贴图与可恢复状态。
    pub fn sync_pins(&mut self, pins: Vec<HubPinSummary>, has_closed_pins: bool) {
        if self.active_pins != pins || self.has_closed_pins != has_closed_pins {
            if pins.iter().any(|p| p.click_through || p.hidden) {
                self.pins_panel_open = true;
            } else if pins.is_empty() {
                self.pins_panel_open = false;
            }
            self.active_pins = pins;
            self.has_closed_pins = has_closed_pins;
            self.dirty = true;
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
    let mut launch = HubOutcome::None;
    let mut pending_tab: Option<HubTab> = None;

    if compact {
        egui::Panel::top("cropmark-hub-topbar")
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(palette.panel)
                    .inner_margin(egui::Margin::symmetric(16, 10)),
            )
            .show(root, |ui| {
                top_navigation(ui, view, &mut pending_tab, &mut launch);
                let rect = ui.max_rect();
                let full = ui.clip_rect();
                let y = (rect.bottom() + 9.5).min(full.bottom() - 0.5);
                ui.painter().line_segment(
                    [egui::pos2(full.left(), y), egui::pos2(full.right(), y)],
                    Stroke::new(1.0, palette.line),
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
                sidebar_navigation(ui, view, &mut pending_tab, &mut launch);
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
        .show(root, |ui| {
            if !view.active_pins.is_empty() || view.has_closed_pins {
                if let Some(action) = active_pins_panel_ui(ui, view) {
                    launch = HubOutcome::PinAction(action);
                }
                ui.add_space(10.0);
            }
            match view.active_tab {
                HubTab::History => {
                    let history = view.ensure_history_mut();
                    match history::history_content_ui(ui, history, true) {
                        HistoryOutcome::None => {}
                        HistoryOutcome::Capture => {
                            outcome = HubOutcome::Capture(crate::hotkeys::CaptureMode::Region)
                        }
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
                    GuideOutcome::Capture(mode) => outcome = HubOutcome::Capture(mode),
                    GuideOutcome::DirectOcr => outcome = HubOutcome::DirectOcr,
                    GuideOutcome::Close => {
                        outcome = HubOutcome::FinishOnboarding;
                    }
                },
            }
        });

    let wants_keyboard_after = root.ctx().egui_wants_keyboard_input();
    view.had_keyboard_focus = wants_keyboard_after;

    if view.hovered_file_drop {
        let screen = root.ctx().content_rect();
        egui::Area::new(egui::Id::unique("cropmark-hub-drop-overlay"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .interactable(false)
            .show(root.ctx(), |ui| {
                ui.set_min_size(screen.size());
                let painter = ui.painter();
                painter.rect_filled(screen, 0.0, palette.accent.gamma_multiply(0.08));
                painter.rect_stroke(
                    screen.shrink(8.0),
                    12.0,
                    Stroke::new(2.0, palette.accent),
                    egui::StrokeKind::Inside,
                );
                let pill_size = Vec2::new(220.0, 44.0);
                let pill_rect = egui::Rect::from_center_size(screen.center(), pill_size);
                painter.rect_filled(pill_rect, 22.0, palette.elevated);
                painter.rect_stroke(
                    pill_rect,
                    22.0,
                    Stroke::new(1.5, palette.accent),
                    egui::StrokeKind::Inside,
                );
                painter.text(
                    pill_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    i18n::t("hub.drop_to_pin"),
                    egui::FontId::proportional(14.0),
                    palette.ink,
                );
            });
    }

    if launch != HubOutcome::None {
        return launch;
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

/// 轻量「活跃贴图」管理条与可展开列表（R5）：一览穿透/隐藏/缩略图/锁定状态，
/// 支持一键聚焦、退出穿透、切换显隐、关闭与恢复最近关闭贴图。
fn active_pins_panel_ui(ui: &mut Ui, view: &mut HubView) -> Option<HubPinAction> {
    let palette = Palette::from_ui(ui);
    let mut action: Option<HubPinAction> = None;
    let count = view.active_pins.len();
    let has_ct = view.active_pins.iter().any(|p| p.click_through);
    let all_hidden = count > 0 && view.active_pins.iter().all(|p| p.hidden);

    Frame::new()
        .fill(palette.panel)
        .stroke(Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), egui::Sense::hover());
                design::paint(ui, "pin", icon_rect.center(), Vec2::splat(15.0), palette.accent);
                ui.label(
                    RichText::new(i18n::tp(
                        "hub.pins.title",
                        &[
                            ("count", &count.to_string()),
                            ("max", &crate::pin::PIN_MAX.to_string()),
                        ],
                    ))
                    .size(13.0)
                    .strong()
                    .color(palette.ink),
                );

                if has_ct {
                    let btn = egui::Button::new(
                        RichText::new(i18n::t("hub.pins.exit_all_click_through"))
                            .size(12.0)
                            .color(palette.warning),
                    )
                    .fill(palette.warning_soft)
                    .corner_radius(8)
                    .min_size(Vec2::new(0.0, 24.0));
                    if ui.add(btn).clicked() {
                        action = Some(HubPinAction::ExitAllClickThrough);
                    }
                }
                if count > 0 {
                    let vis_label = i18n::t(if all_hidden {
                        "hub.pins.show_all"
                    } else {
                        "hub.pins.hide_all"
                    });
                    if ui
                        .add(
                            egui::Button::new(RichText::new(vis_label).size(12.0).color(palette.ink))
                                .corner_radius(8)
                                .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .clicked()
                    {
                        action = Some(HubPinAction::ToggleAllVisibility);
                    }
                }
                if view.has_closed_pins
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(i18n::t("hub.pins.restore_closed"))
                                    .size(12.0)
                                    .color(palette.accent),
                            )
                            .fill(palette.accent_soft)
                            .corner_radius(8)
                            .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .clicked()
                {
                    action = Some(HubPinAction::RestoreLastClosed);
                }
                if count > 0 {
                    let toggle_label = i18n::t(if view.pins_panel_open {
                        "hub.pins.collapse_list"
                    } else {
                        "hub.pins.expand_list"
                    });
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new(toggle_label).size(12.0).color(palette.muted),
                            )
                            .corner_radius(8)
                            .min_size(Vec2::new(0.0, 24.0)),
                        )
                        .clicked()
                    {
                        view.pins_panel_open = !view.pins_panel_open;
                        view.dirty = true;
                    }
                }
            });

            if view.pins_panel_open && count > 0 {
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("hub-active-pins-scroll")
                    .max_height(156.0)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for pin in &view.active_pins {
                            ui.push_id(&pin.label, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 3.0);
                                    let slot_tag = pin
                                        .label
                                        .strip_prefix(crate::pin::PIN_LABEL_PREFIX)
                                        .map(|n| format!("#{n}"))
                                        .unwrap_or_else(|| pin.label.clone());
                                    let mut meta = vec![
                                        format!("{}×{}", pin.width, pin.height),
                                        format!("{}%", pin.zoom_percent),
                                        format!("{}%", pin.opacity_percent),
                                    ];
                                    if pin.grouped {
                                        meta.push(match pin.group_number {
                                            Some(n) => format!("G{n}"),
                                            None => i18n::t("pin.badge.grouped"),
                                        });
                                    }
                                    if pin.locked {
                                        meta.push(i18n::t("pin.badge.locked"));
                                    }
                                    if pin.collapsed {
                                        meta.push(i18n::t("hub.pins.badge_collapsed"));
                                    }
                                    ui.label(
                                        RichText::new(slot_tag)
                                            .font(egui::FontId::monospace(12.0))
                                            .strong()
                                            .color(palette.ink),
                                    );
                                    ui.label(
                                        RichText::new(meta.join(" · "))
                                            .size(12.0)
                                            .color(palette.muted),
                                    );
                                    if pin.click_through {
                                        design::status_badge(
                                            ui,
                                            &i18n::t("pin.badge.click_through"),
                                            BadgeTone::Warning,
                                        );
                                    }
                                    if pin.hidden {
                                        design::status_badge(
                                            ui,
                                            &i18n::t("hub.pins.badge_hidden"),
                                            BadgeTone::Neutral,
                                        );
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui
                                            .small_button(i18n::t("pin.toolbar.close"))
                                            .clicked()
                                        {
                                            action = Some(HubPinAction::Close(pin.label.clone()));
                                        }
                                        let vis_text = i18n::t(if pin.hidden {
                                            "hub.pins.show"
                                        } else {
                                            "hub.pins.hide"
                                        });
                                        if ui.small_button(vis_text).clicked() {
                                            action = Some(HubPinAction::ToggleVisibility(
                                                pin.label.clone(),
                                            ));
                                        }
                                        if pin.click_through
                                            && ui
                                                .small_button(i18n::t(
                                                    "hub.pins.exit_click_through",
                                                ))
                                                .clicked()
                                        {
                                            action = Some(HubPinAction::ExitClickThrough(
                                                pin.label.clone(),
                                            ));
                                        }
                                        if ui
                                            .small_button(i18n::t("hub.pins.focus"))
                                            .clicked()
                                        {
                                            action = Some(HubPinAction::Focus(pin.label.clone()));
                                        }
                                    });
                                });
                            });
                        }
                    });
            }
        });
    action
}

fn sidebar_navigation(
    ui: &mut Ui,
    view: &HubView,
    pending_tab: &mut Option<HubTab>,
    launch: &mut HubOutcome,
) {
    let short = ui.available_height() < 560.0;
    design::sidebar_wash(ui);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        design::brand(ui);
    });
    ui.add_space(if short { 6.0 } else { 14.0 });

    let palette = Palette::from_ui(ui);
    let hotkey = &view.settings_snapshot.hotkeys.region;
    let label = i18n::t("tray.capture");
    let (rect, button) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), if short { 36.0 } else { 44.0 }),
        egui::Sense::click(),
    );
    button.widget_info(|| {
        egui::WidgetInfo::labeled(egui::accesskit::Role::Button, ui.is_enabled(), &label)
    });
    let fill = if button.is_pointer_button_down_on() {
        palette.accent_active()
    } else if button.hovered() {
        palette.accent_hover()
    } else {
        palette.accent
    };
    ui.painter().rect_filled(rect, 11, fill);
    if button.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            12,
            Stroke::new(1.5, palette.accent),
            egui::StrokeKind::Outside,
        );
    }
    design::paint(
        ui,
        "capture",
        rect.left_center() + egui::vec2(21.0, 0.0),
        Vec2::splat(18.0),
        palette.on_accent,
    );
    ui.painter().text(
        rect.left_center() + egui::vec2(40.0, 0.0),
        egui::Align2::LEFT_CENTER,
        i18n::t("hub.capture_region"),
        egui::FontId::proportional(14.0),
        palette.on_accent,
    );
    if button
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(quick_tip(&i18n::t("settings.mode.region"), hotkey))
        .clicked()
    {
        *launch = HubOutcome::Capture(crate::hotkeys::CaptureMode::Region);
    }

    ui.add_space(if short { 4.0 } else { 12.0 });
    ui.spacing_mut().item_spacing.y = if short { 2.0 } else { 4.0 };
    let tab_height = if short { 32.0 } else { 40.0 };
    for tab in HubTab::ALL {
        let selected = tab == view.active_tab;
        if design::nav(ui, tab.icon(), &tab.label(), selected, tab_height).clicked() {
            *pending_tab = Some(tab);
        }
    }

    ui.add_space(if short { 4.0 } else { 12.0 });
    ui.separator();
    ui.add_space(if short { 2.0 } else { 8.0 });
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        ui.label(
            RichText::new(i18n::t("hub.quick.title"))
                .size(12.0)
                .strong()
                .color(palette.muted),
        );
    });
    let footer = if view.tray_available { 8.0 } else { 72.0 };
    let row_h =
        ((ui.available_height() - footer) / 6.0 - ui.spacing().item_spacing.y).clamp(27.0, 38.0);
    quick_launch(ui, view, launch, Some(row_h));

    if !view.tray_available {
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            let quit = egui::Button::new(
                RichText::new(i18n::t("hub.quit"))
                    .size(13.0)
                    .color(palette.danger),
            )
            .fill(palette.danger_soft)
            .corner_radius(9)
            .min_size(egui::vec2(ui.available_width(), 32.0));
            if ui.add(quit).clicked() {
                *launch = HubOutcome::Quit;
            }
            design::status_badge(ui, &i18n::t("hub.tray.unavailable"), BadgeTone::Warning);
        });
    }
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

/// The top bar and sidebar share the same actions, visibility and shortcut labels.
fn quick_launch(ui: &mut Ui, view: &HubView, launch: &mut HubOutcome, row_height: Option<f32>) {
    use crate::hotkeys::CaptureMode;
    let settings = &view.settings_snapshot;
    let keys = &settings.hotkeys;
    let mut item = |icon: &str, label_key: &str, title: &str, shortcut: &str, action| {
        let label = i18n::t(label_key);
        let tip = quick_tip(&i18n::t(title), shortcut);
        let response = if let Some(height) = row_height {
            design::nav(ui, icon, &label, false, height).on_hover_text(tip)
        } else {
            design::icon_button_with_tip(ui, icon, &label, &tip)
        };
        if response.clicked() {
            *launch = action;
        }
    };
    item(
        "window",
        "hub.quick.window",
        "settings.mode.window",
        &keys.window,
        HubOutcome::Capture(CaptureMode::Window),
    );
    item(
        "screen",
        "hub.quick.fullscreen",
        "settings.mode.fullscreen",
        &keys.fullscreen,
        HubOutcome::Capture(CaptureMode::Fullscreen),
    );
    item(
        "ocr",
        "hub.quick.ocr",
        "tray.direct_ocr",
        keys.direct_ocr(),
        HubOutcome::DirectOcr,
    );
    item(
        "pin",
        "hub.quick.pin_clipboard",
        "tray.pin_from_clipboard",
        keys.pin_clipboard(),
        HubOutcome::ClipboardPin,
    );
    if settings.capture.long_capture {
        item(
            "long",
            "hub.quick.long_capture",
            "tray.long_capture",
            keys.long_capture(),
            HubOutcome::Capture(CaptureMode::LongCapture),
        );
    }
    if settings.recording.enabled {
        item(
            "video",
            "hub.quick.recording",
            "tray.record",
            keys.recording(),
            HubOutcome::Capture(CaptureMode::Recording),
        );
    }
}

fn top_navigation(
    ui: &mut Ui,
    view: &HubView,
    pending_tab: &mut Option<HubTab>,
    launch: &mut HubOutcome,
) {
    let palette = Palette::from_ui(ui);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = if view.tray_available { 6.0 } else { 2.0 };
        if view.tray_available {
            let (logo, _) = ui.allocate_exact_size(Vec2::splat(26.0), egui::Sense::hover());
            design::paint(
                ui,
                "brand",
                logo.center(),
                logo.size(),
                egui::Color32::WHITE,
            );
        }
        for tab in HubTab::ALL {
            let selected = tab == view.active_tab;
            if design::pill_filter(ui, &tab.label(), selected, None).clicked() {
                *pending_tab = Some(tab);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let capture_tip = quick_tip(
                &i18n::t("settings.mode.region"),
                &view.settings_snapshot.hotkeys.region,
            );
            if design::action(ui, "capture", &i18n::t("tray.capture"), true)
                .on_hover_text(capture_tip)
                .clicked()
            {
                *launch = HubOutcome::Capture(crate::hotkeys::CaptureMode::Region);
            }
            if !view.tray_available {
                let quit = egui::Button::new(
                    RichText::new(i18n::t("hub.quit"))
                        .size(12.5)
                        .color(palette.danger),
                )
                .fill(palette.danger_soft)
                .corner_radius(9)
                .min_size(egui::vec2(72.0, 28.0));
                if ui
                    .add(quit)
                    .on_hover_text(i18n::t("hub.tray.unavailable"))
                    .clicked()
                {
                    *launch = HubOutcome::Quit;
                }
            }
            ui.separator();
            ui.spacing_mut().item_spacing.x = 2.0;
            let count = 4
                + usize::from(view.settings_snapshot.capture.long_capture)
                + usize::from(view.settings_snapshot.recording.enabled);
            ui.allocate_ui_with_layout(
                egui::vec2(32.0 * count as f32 - 2.0, 30.0),
                Layout::left_to_right(Align::Center),
                |ui| quick_launch(ui, view, launch, None),
            );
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
        let version = format!("v{}", crate::updates::current_version());

        // 正常托盘态：侧栏底部移除托盘正常态文案与版本号。
        let mut normal = build_harness(test_hub(HubTab::Settings, true), [1080.0, 700.0]);
        normal.run();
        assert!(normal.query_by_label(&i18n::t("hub.tray.ready")).is_none());
        assert!(normal.query_by_label(&version).is_none());
        assert!(normal.query_by_label(&i18n::t("hub.quit")).is_none());
        normal.check_accessibility();

        // 无托盘降级态：保留警告与退出入口，同样不渲染版本号。
        let mut harness = build_harness(test_hub(HubTab::Settings, false), [1080.0, 700.0]);
        harness.run();
        assert!(!harness.state().0.should_finish_onboarding());
        assert!(harness
            .query_by_label(&i18n::t("hub.tray.unavailable"))
            .is_some());
        assert!(harness.query_by_label(&version).is_none());
        harness.check_accessibility();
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
            file_size: Some(42_000),
            ocr_text: None,
            ocr_indexed: false,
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

        // 选中条目打开详情抽屉，并通过顶栏「更多」菜单点击「清空全部」弹出二次确认条。
        harness.key_press(Key::ArrowRight);
        harness.run();
        assert_eq!(
            harness.state().0.history().unwrap().selected.as_deref(),
            Some("shot-1")
        );

        harness.get_by_label(&i18n::t("history.more")).click();
        harness.run();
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
    fn compact_launch_actions_are_reachable_and_follow_settings() {
        for tray in [true, false] {
            let mut harness = build_harness(test_hub(HubTab::History, tray), [720.0, 520.0]);
            harness.run();
            let capture = harness.get_by_label(&i18n::t("tray.capture")).rect();
            let mut right = harness
                .get_by_label(&i18n::t("hub.nav.guide"))
                .rect()
                .right();
            for key in [
                "hub.quick.window",
                "hub.quick.fullscreen",
                "hub.quick.ocr",
                "hub.quick.pin_clipboard",
                "hub.quick.long_capture",
                "hub.quick.recording",
            ] {
                let rect = harness
                    .get_by_role_and_label(egui::accesskit::Role::Button, &i18n::t(key))
                    .rect();
                assert!(
                    rect.left() >= right && rect.right() <= capture.left(),
                    "{key}: {rect:?}"
                );
                right = rect.right();
            }
            if !tray {
                assert!(right <= harness.get_by_label(&i18n::t("hub.quit")).rect().left());
            }
            harness.get_by_label(&i18n::t("hub.quick.ocr")).click();
            harness.run();
            assert!(harness.state().1.contains(&HubOutcome::DirectOcr));

            let settings = &mut harness.state_mut().0.settings_snapshot;
            settings.capture.long_capture = false;
            settings.recording.enabled = false;
            harness.run();
            for key in ["hub.quick.long_capture", "hub.quick.recording"] {
                assert!(harness
                    .query_by_role_and_label(egui::accesskit::Role::Button, &i18n::t(key))
                    .is_none());
            }
            harness.check_accessibility();
        }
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

    #[test]
    fn active_pins_panel_supports_focus_exit_click_through_visibility_and_restore() {
        let mut hub = test_hub(HubTab::History, true);
        hub.sync_pins(
            vec![
                HubPinSummary {
                    label: "pin-1".into(),
                    width: 400,
                    height: 300,
                    opacity_percent: 50,
                    zoom_percent: 120,
                    click_through: true,
                    collapsed: true,
                    locked: true,
                    hidden: false,
                    group_number: Some(1),
                    grouped: true,
                },
                HubPinSummary {
                    label: "pin-2".into(),
                    width: 320,
                    height: 240,
                    opacity_percent: 100,
                    zoom_percent: 100,
                    click_through: false,
                    collapsed: false,
                    locked: false,
                    hidden: true,
                    group_number: None,
                    grouped: false,
                },
            ],
            true,
        );
        let mut harness = build_harness(hub, [1080.0, 700.0]);
        harness.run();
        harness.check_accessibility();

        // 仅异常态（穿透/隐藏）保留独立角标，普通属性整合至摘要文本而不堆叠独立角标。
        assert!(harness
            .query_by_label(&i18n::t("pin.badge.click_through"))
            .is_some());
        assert!(harness
            .query_by_label(&i18n::t("hub.pins.badge_hidden"))
            .is_some());
        assert!(harness
            .query_by_label(&i18n::t("pin.badge.locked"))
            .is_none());
        assert!(harness
            .query_by_label(&i18n::t("hub.pins.badge_collapsed"))
            .is_none());
        assert!(harness.query_by_label("G1").is_none());

        harness
            .get_all_by_label(&i18n::t("hub.pins.focus"))
            .next()
            .unwrap()
            .click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&HubOutcome::PinAction(HubPinAction::Focus("pin-1".into()))));

        harness
            .get_by_label(&i18n::t("hub.pins.exit_click_through"))
            .click();
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::PinAction(
            HubPinAction::ExitClickThrough("pin-1".into())
        )));

        harness
            .get_by_label(&i18n::t("hub.pins.exit_all_click_through"))
            .click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&HubOutcome::PinAction(HubPinAction::ExitAllClickThrough)));

        harness.get_by_label(&i18n::t("hub.pins.hide")).click();
        harness.run();
        assert!(harness.state().1.contains(&HubOutcome::PinAction(
            HubPinAction::ToggleVisibility("pin-1".into())
        )));

        harness.get_by_label(&i18n::t("hub.pins.hide_all")).click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&HubOutcome::PinAction(HubPinAction::ToggleAllVisibility)));

        harness
            .get_by_label(&i18n::t("hub.pins.restore_closed"))
            .click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&HubOutcome::PinAction(HubPinAction::RestoreLastClosed)));

        harness
            .get_all_by_label(&i18n::t("pin.toolbar.close"))
            .next()
            .unwrap()
            .click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&HubOutcome::PinAction(HubPinAction::Close("pin-1".into()))));
    }

    #[test]
    fn hovered_file_drop_flag_toggles_dirty_and_renders_cleanly() {
        let mut hub = test_hub(HubTab::History, true);
        let _ = hub.take_dirty();
        hub.set_hovered_file_drop(true);
        assert!(hub.hovered_file_drop);
        assert!(hub.take_dirty());
        let mut harness = build_harness(hub, [960.0, 640.0]);
        harness.run();
        harness.check_accessibility();
        harness.state_mut().0.set_hovered_file_drop(false);
        assert!(!harness.state().0.hovered_file_drop);
    }

    fn collect_rect_shapes(
        shapes: &[egui::epaint::ClippedShape],
        out: &mut Vec<egui::epaint::RectShape>,
    ) {
        for clipped in shapes {
            match &clipped.shape {
                egui::Shape::Rect(rect) => out.push(rect.clone()),
                egui::Shape::Vec(nested) => {
                    for shape in nested {
                        if let egui::Shape::Rect(rect) = shape {
                            out.push(rect.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn no_tray_quit_and_active_pin_buttons_stay_borderless_at_rest_and_show_focus_stroke() {
        for dark in [false, true] {
            let palette = Palette::new(crate::ui::theme::Accent::Cobalt, dark);
            for size in [[1080.0, 700.0], [720.0, 520.0]] {
                let mut hub = test_hub(HubTab::History, false);
                hub.sync_pins(
                    vec![HubPinSummary {
                        label: "pin-1".into(),
                        width: 400,
                        height: 300,
                        opacity_percent: 100,
                        zoom_percent: 100,
                        click_through: true,
                        collapsed: false,
                        locked: false,
                        hidden: false,
                        group_number: None,
                        grouped: false,
                    }],
                    true,
                );
                let mut theme_applied = false;
                let mut harness = Harness::builder()
                    .with_size(size)
                    .with_context_setup(|ctx| {
                        ctx.set_fonts(test_fonts());
                    })
                    .build_ui_state(
                        move |ui, state: &mut HubView| {
                            if !theme_applied {
                                crate::ui::theme::Theme::with(
                                    if dark {
                                        crate::ui::theme::ThemeMode::Dark
                                    } else {
                                        crate::ui::theme::ThemeMode::Light
                                    },
                                    crate::ui::theme::Accent::Cobalt,
                                )
                                .apply(ui.ctx(), dark);
                                theme_applied = true;
                            }
                            hub_ui(ui, state);
                        },
                        hub,
                    );
                harness.run();

                let quit_label = i18n::t("hub.quit");
                let exit_ct_label = i18n::t("hub.pins.exit_all_click_through");
                let restore_label = i18n::t("hub.pins.restore_closed");

                // 静止无焦点态：继承 Palette::visuals() 无框静止样式。
                let mut resting_rects = Vec::new();
                collect_rect_shapes(&harness.output().shapes, &mut resting_rects);
                for label in [&quit_label, &exit_ct_label, &restore_label] {
                    let rect = harness.get_by_label(label).rect();
                    assert!(
                        !resting_rects.iter().any(|shape| {
                            shape.rect.intersects(rect)
                                && (shape.rect.width() - rect.width()).abs() <= 2.0
                                && (shape.rect.height() - rect.height()).abs() <= 2.0
                                && shape.stroke.width > 0.0
                        }),
                        "resting button '{label}' (dark={dark}, size={size:?}) must not paint a border"
                    );
                }

                // 键盘聚焦态：继承 Palette::visuals().widgets.active.bg_stroke（accent 焦点描边）。
                for label in [&quit_label, &exit_ct_label, &restore_label] {
                    let node = harness.get_by_label(label);
                    let rect = node.rect();
                    node.focus();
                    harness.run();
                    harness.step();
                    let mut focused_rects = Vec::new();
                    collect_rect_shapes(&harness.output().shapes, &mut focused_rects);
                    assert!(
                        focused_rects.iter().any(|shape| {
                            shape.rect.intersects(rect)
                                && (shape.rect.width() - rect.width()).abs() <= 4.0
                                && (shape.rect.height() - rect.height()).abs() <= 4.0
                                && shape.stroke == Stroke::new(1.0, palette.accent)
                        }),
                        "focused button '{label}' (dark={dark}, size={size:?}) must draw accent focus stroke"
                    );
                }
            }
        }
    }
}
