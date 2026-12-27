//! 原生设置窗口（R5/R13）。
//!
//! 七个分类、跨分类搜索、热键录入、主题/强调色、语言、开机启动、更新检查、
//! 日志与帮助入口都在这里渲染。视图只维护草稿与请求；持久化、主题/语言全局
//! 应用和窗口打开由 [`super::views`](crate::ui::views) 与运行时完成，因此
//! 与 legacy Tauri `settings.rs` 的写入语义保持一致又不依赖 `AppHandle`。

mod logs;
mod sections;

use std::time::{Duration, Instant};

use egui::{Align, Id, Key, Layout, RichText, Ui};

use crate::autostart::AutostartState;
use crate::hotkeys::{self, HotkeyErrors, Hotkeys};
use crate::i18n;
use crate::settings::StoredSettings;
use crate::ui::design::{self, BadgeTone};
use crate::ui::theme::Palette;

pub use logs::{log_display, open_directory, open_log_directory, open_url};

pub(crate) use sections::row_keys;

const SAVED_NOTICE: Duration = Duration::from_secs(2);
const QUIT_ARMED: Duration = Duration::from_secs(3);
pub const TEMPLATE_MAX: usize = 180;

/// 设置分类。顺序与 0.3.48 的左侧导航一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Section {
    #[default]
    Capture,
    Shortcuts,
    Recording,
    History,
    Export,
    General,
    About,
}

impl Section {
    pub const ALL: [Self; 7] = [
        Self::Capture,
        Self::Shortcuts,
        Self::Recording,
        Self::History,
        Self::Export,
        Self::General,
        Self::About,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Capture => "settings.capture.title",
            Self::Shortcuts => "settings.hotkeys.title",
            Self::Recording => "settings.recording.title",
            Self::History => "settings.history.title",
            Self::Export => "settings.group.export",
            Self::General => "settings.group.general",
            Self::About => "settings.about.title",
        }
    }

    pub fn lead_key(self) -> &'static str {
        match self {
            Self::Capture => "settings.capture.lead",
            Self::Shortcuts => "settings.hotkeys.hint",
            Self::Recording => "settings.recording.lead",
            Self::History => "settings.history.hint",
            Self::Export => "settings.export.lead",
            Self::General => "settings.general.lead",
            Self::About => "settings.about.lead",
        }
    }

    pub fn label(self) -> String {
        i18n::t(self.label_key())
    }
}

/// 可编辑的热键槽位。前三个是默认采集模式，后十个为可选全局效率热键（R6/R8/R11）；
/// 所有槽位均支持清空解绑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeySlot {
    Region,
    Window,
    Fullscreen,
    ClipboardPin,
    RepeatLastRegion,
    DirectOcr,
    LongCapture,
    Recording,
    TogglePins,
    RestoreClosedPin,
    ExitClickThrough,
    OpenHub,
    ColorPicker,
}

impl HotkeySlot {
    pub const ALL: [Self; 13] = [
        Self::Region,
        Self::Window,
        Self::Fullscreen,
        Self::ClipboardPin,
        Self::RepeatLastRegion,
        Self::DirectOcr,
        Self::LongCapture,
        Self::Recording,
        Self::TogglePins,
        Self::RestoreClosedPin,
        Self::ExitClickThrough,
        Self::OpenHub,
        Self::ColorPicker,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Region => "settings.mode.region",
            Self::Window => "settings.mode.window",
            Self::Fullscreen => "settings.mode.fullscreen",
            Self::ClipboardPin => "settings.hotkeys.clipboard_pin_label",
            Self::RepeatLastRegion => "settings.hotkeys.repeat_last_region_label",
            Self::DirectOcr => "settings.hotkeys.direct_ocr_label",
            Self::LongCapture => "settings.hotkeys.long_capture_label",
            Self::Recording => "settings.hotkeys.recording_label",
            Self::TogglePins => "settings.hotkeys.toggle_pins_label",
            Self::RestoreClosedPin => "settings.hotkeys.restore_closed_pin_label",
            Self::ExitClickThrough => "settings.hotkeys.exit_click_through_label",
            Self::OpenHub => "settings.hotkeys.open_hub_label",
            Self::ColorPicker => "settings.hotkeys.color_picker_label",
        }
    }

    pub fn optional(self) -> bool {
        !matches!(self, Self::Region | Self::Window | Self::Fullscreen)
    }

    pub fn get(self, hotkeys: &Hotkeys) -> &str {
        match self {
            Self::Region => &hotkeys.region,
            Self::Window => &hotkeys.window,
            Self::Fullscreen => &hotkeys.fullscreen,
            Self::ClipboardPin => hotkeys.pin_clipboard(),
            Self::RepeatLastRegion => hotkeys.repeat_last_region(),
            Self::DirectOcr => hotkeys.direct_ocr(),
            Self::LongCapture => hotkeys.long_capture(),
            Self::Recording => hotkeys.recording(),
            Self::TogglePins => hotkeys.toggle_pins(),
            Self::RestoreClosedPin => hotkeys.restore_closed_pin(),
            Self::ExitClickThrough => hotkeys.exit_click_through(),
            Self::OpenHub => hotkeys.open_hub(),
            Self::ColorPicker => hotkeys.color_picker(),
        }
    }

    pub fn set(self, hotkeys: &mut Hotkeys, accelerator: String) {
        match self {
            Self::Region => hotkeys.region = accelerator,
            Self::Window => hotkeys.window = accelerator,
            Self::Fullscreen => hotkeys.fullscreen = accelerator,
            Self::ClipboardPin => hotkeys.set_pin_clipboard(accelerator),
            Self::RepeatLastRegion => hotkeys.set_repeat_last_region(accelerator),
            Self::DirectOcr => hotkeys.set_direct_ocr(accelerator),
            Self::LongCapture => hotkeys.set_long_capture(accelerator),
            Self::Recording => hotkeys.set_recording(accelerator),
            Self::TogglePins => hotkeys.set_toggle_pins(accelerator),
            Self::RestoreClosedPin => hotkeys.set_restore_closed_pin(accelerator),
            Self::ExitClickThrough => hotkeys.set_exit_click_through(accelerator),
            Self::OpenHub => hotkeys.set_open_hub(accelerator),
            Self::ColorPicker => hotkeys.set_color_picker(accelerator),
        }
    }

    pub fn error(self, errors: &HotkeyErrors) -> Option<&String> {
        match self {
            Self::Region => errors.region.as_ref(),
            Self::Window => errors.window.as_ref(),
            Self::Fullscreen => errors.fullscreen.as_ref(),
            Self::ClipboardPin => errors.pin_clipboard.as_ref(),
            Self::RepeatLastRegion => errors.repeat_last_region.as_ref(),
            Self::DirectOcr => errors.direct_ocr.as_ref(),
            Self::LongCapture => errors.long_capture.as_ref(),
            Self::Recording => errors.recording.as_ref(),
            Self::TogglePins => errors.toggle_pins.as_ref(),
            Self::RestoreClosedPin => errors.restore_closed_pin.as_ref(),
            Self::ExitClickThrough => errors.exit_click_through.as_ref(),
            Self::OpenHub => errors.open_hub.as_ref(),
            Self::ColorPicker => errors.color_picker.as_ref(),
        }
    }
}

/// winit 原生键盘修饰键快照，供热键录制直通 `Win/Super` 修饰键（R8）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NativeModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub super_key: bool,
}

impl NativeModifiers {
    fn labels(self) -> Vec<String> {
        let mut labels = Vec::new();
        if self.ctrl {
            labels.push("Ctrl".to_string());
        }
        if self.alt {
            labels.push("Alt".to_string());
        }
        if self.shift {
            labels.push("Shift".to_string());
        }
        if self.super_key {
            labels.push("Super".to_string());
        }
        labels
    }
}

/// 视图要求运行时执行的副作用。所有设置写入都通过一次完整快照完成，
/// 运行时负责落盘、语言/主题全局应用与跨窗口同步。
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum SettingsCommand {
    Save(StoredSettings),
    Autostart(bool),
    PruneHistory(u32),
    /// R8: 清理历史目录中未被引用的失效/孤立缓存文件。
    CleanupHistoryOrphans,
    /// R6: 手动触发为旧历史记录补建本地离线 OCR 索引。
    RebuildHistoryOcrIndex,
    /// R6: 清空历史库已建立的本地离线 OCR 索引文本。
    ClearHistoryOcrIndex,
    /// R8: 异步弹出保存框导出当前配置文件 JSON。
    ExportSettings,
    /// R8: 异步弹出文件框导入并校验配置文件 JSON。
    ImportSettings,
    /// R8: 二次确认后恢复全部设置为默认值。
    ResetDefaults,
    /// R8: 异步弹出系统文件夹选择器设置默认导出目录。
    PickExportDirectory,
    /// 打开当前生效的导出/快速保存目录。
    OpenExportDirectory,
    /// R4: 异步弹出系统文件选择器挑选默认美化背景图片。
    PickBeautifyImage,
    Open(crate::ui::window::WindowKey),
    /// 触发统一状态机检查更新。
    CheckUpdates,
    /// 关于页内联二次确认后下载、验签并安装指定版本。
    InstallUpdate {
        version: String,
    },
    /// 取消进行中的更新下载。
    CancelUpdate,
    /// 使用系统浏览器打开本仓库发布页。
    OpenReleasePage {
        url: String,
    },
    /// 关闭上次更新重启失败提示条。
    DismissRelaunchNotice,
    Quit,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SettingsOutcome {
    None,
    Commands(Vec<SettingsCommand>),
    Close,
}

impl SettingsOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// 设置窗口状态。`settings` 是当前已保存值；控件先改本地副本，一帧结束时
/// 只回传一次 `Save`，避免多个字段各自落盘。
pub struct SettingsView {
    pub section: Section,
    pub search: String,
    pub settings: StoredSettings,
    pub autostart: AutostartState,
    autostart_rejection: Option<crate::autostart::AutostartRejection>,
    pub hotkey_errors: HotkeyErrors,
    /// 最近一次 OS 注册使用的热键与失败项。只在与当前草稿一致时展示，
    /// 用户改键后不会再看到旧组合的注册错误。
    registration: Option<AppliedHotkeys>,
    /// 托盘是否可用；不可用时页首常驻提示（legacy 的 `TrayState.available`）。
    tray_available: bool,
    pub dirty: bool,
    save_needed: bool,
    /// 滑块拖动期间只更新内存态预览，待 `drag_stopped()` 再统一落盘（R9）。
    pending_slider_save: bool,
    recording: Option<HotkeySlot>,
    held: Vec<String>,
    native_modifiers: Option<NativeModifiers>,
    delay_draft: String,
    delay_error: Option<String>,
    number_start_draft: String,
    number_start_error: Option<String>,
    history_draft: String,
    history_error: Option<String>,
    pub history_disk_stats: crate::history::HistoryDiskStats,
    template_draft: String,
    beautify_solid_draft: String,
    beautify_grad_start_draft: String,
    beautify_grad_end_draft: String,
    error: Option<String>,
    saved_until: Option<Instant>,
    quit_armed_at: Option<Instant>,
    pub(crate) confirming_reset_defaults: bool,
    pub(crate) update: crate::updates::UpdateSnapshot,
    pub(crate) confirming_update_install: bool,
    commands: Vec<SettingsCommand>,
    close_requested: bool,
    focus_search: bool,
    reset_results_scroll: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AppliedHotkeys {
    hotkeys: Hotkeys,
    errors: HotkeyErrors,
}

fn beautify_color_drafts(
    mode: &crate::beautify::BeautifyBackgroundMode,
) -> (String, String, String) {
    let mut solid = crate::beautify::DEFAULT_SOLID_COLOR.to_string();
    let mut start = crate::beautify::DEFAULT_GRADIENT_START.to_string();
    let mut end = crate::beautify::DEFAULT_GRADIENT_END.to_string();
    match mode {
        crate::beautify::BeautifyBackgroundMode::Solid { color } => solid = color.clone(),
        crate::beautify::BeautifyBackgroundMode::Gradient {
            start: s, end: e, ..
        } => {
            start = s.clone();
            end = e.clone();
        }
        _ => {}
    }
    (solid, start, end)
}

impl SettingsView {
    pub fn new(settings: StoredSettings, autostart: AutostartState) -> Self {
        let hotkey_errors = compute_hotkey_errors(&settings.hotkeys);
        let (beautify_solid_draft, beautify_grad_start_draft, beautify_grad_end_draft) =
            beautify_color_drafts(&settings.export.beautify.background_mode);
        Self {
            section: Section::default(),
            search: String::new(),
            delay_draft: settings.capture.delay_seconds.to_string(),
            number_start_draft: settings.annotation_defaults.number_start.to_string(),
            history_draft: settings.history.limit.to_string(),
            history_disk_stats: crate::history::HistoryDiskStats::default(),
            template_draft: settings.export.filename_template.clone(),
            beautify_solid_draft,
            beautify_grad_start_draft,
            beautify_grad_end_draft,
            settings,
            autostart_rejection: autostart.rejection.clone(),
            autostart,
            hotkey_errors,
            registration: None,
            tray_available: true,
            dirty: false,
            save_needed: false,
            pending_slider_save: false,
            recording: None,
            held: Vec::new(),
            native_modifiers: None,
            delay_error: None,
            number_start_error: None,
            history_error: None,
            error: None,
            saved_until: None,
            quit_armed_at: None,
            confirming_reset_defaults: false,
            update: crate::updates::snapshot(),
            confirming_update_install: false,
            commands: Vec::new(),
            close_requested: false,
            focus_search: false,
            reset_results_scroll: false,
        }
    }

    /// 运行时在设置写入成功后调用；失败时用 [`Self::set_error`]。
    pub fn set_saved(&mut self) {
        self.saved_until = Some(Instant::now() + SAVED_NOTICE);
        self.error = None;
        self.dirty = true;
    }

    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
        self.saved_until = None;
        self.dirty = true;
    }

    /// 同步进程级更新状态快照到关于页更新卡片（零轮询事件推送）。
    /// 返回是否改变了视图展示状态。
    pub fn set_update_snapshot(&mut self, snapshot: crate::updates::UpdateSnapshot) -> bool {
        if self.update == snapshot {
            return false;
        }
        if !matches!(snapshot.phase, crate::updates::UpdatePhase::Available(_)) {
            self.confirming_update_install = false;
        }
        self.update = snapshot;
        self.dirty = true;
        true
    }

    /// 展开应用内联更新二次确认栏（例如从托盘「下载新版本」直达关于页时）。
    pub fn arm_update_install_confirm(&mut self) {
        if matches!(
            &self.update.phase,
            crate::updates::UpdatePhase::Available(release) if release.can_install_in_app()
        ) {
            self.confirming_update_install = true;
            self.dirty = true;
        }
    }

    /// 关于页更新卡片当前是否处于无搜索遮挡的直显状态（供运行时判定是否压制后台失败 Toast）。
    pub fn is_about_card_visible(&self) -> bool {
        self.section == Section::About && self.search.trim().is_empty()
    }

    pub fn set_autostart(&mut self, state: AutostartState) {
        self.autostart_rejection = state.rejection.clone();
        self.autostart = state;
        self.dirty = true;
    }

    /// 运行时把 [`crate::hotkeys::NativeHotkeys::apply`] 的注册结果推进视图。
    /// `hotkeys` 是本次注册读取的快照：草稿未修改时显示 OS 注册失败，
    /// 修改后先按草稿的计划错误展示，保存并重新注册后再更新。
    pub fn set_hotkey_errors(&mut self, hotkeys: Hotkeys, errors: HotkeyErrors) {
        self.registration = Some(AppliedHotkeys { hotkeys, errors });
        self.refresh_hotkey_errors();
        self.dirty = true;
    }

    /// 托盘是否可用。不可用采用 legacy 同一份提示文案，页首常驻展示，
    /// 「关于」里的两步退出入口保持可用。
    pub fn set_tray_available(&mut self, available: bool) {
        if self.tray_available != available {
            self.tray_available = available;
            self.dirty = true;
        }
    }

    pub fn set_history_disk_stats(&mut self, stats: crate::history::HistoryDiskStats) {
        if self.history_disk_stats != stats {
            self.history_disk_stats = stats;
            self.dirty = true;
        }
    }

    pub fn tray_available(&self) -> bool {
        self.tray_available
    }

    fn refresh_hotkey_errors(&mut self) {
        let merged = self.merged_hotkey_errors();
        self.hotkey_errors = merged;
    }

    fn merged_hotkey_errors(&self) -> HotkeyErrors {
        let plan = compute_hotkey_errors(&self.settings.hotkeys);
        let Some(applied) = self.registration.as_ref() else {
            return plan;
        };
        if applied.hotkeys != self.settings.hotkeys {
            return plan;
        }
        merge_hotkey_errors(plan, &applied.errors)
    }

    /// 外部设置变更（语言、主题、其它窗口/托盘）同步到视图，并联动刷新输入草稿与清除过期错误（R8）。
    pub fn sync(&mut self, settings: &StoredSettings) {
        if self.settings == *settings {
            return;
        }
        let language_changed = self.settings.language != settings.language;
        self.settings = settings.clone();
        self.delay_draft = settings.capture.delay_seconds.to_string();
        self.delay_error = None;
        self.number_start_draft = settings.annotation_defaults.number_start.to_string();
        self.number_start_error = None;
        self.history_draft = settings.history.limit.to_string();
        self.history_error = None;
        self.template_draft = settings.export.filename_template.clone();
        match &settings.export.beautify.background_mode {
            crate::beautify::BeautifyBackgroundMode::Solid { color } => {
                self.beautify_solid_draft = color.clone();
            }
            crate::beautify::BeautifyBackgroundMode::Gradient { start, end, .. } => {
                self.beautify_grad_start_draft = start.clone();
                self.beautify_grad_end_draft = end.clone();
            }
            _ => {}
        }
        if language_changed {
            self.autostart = crate::autostart::merge_autostart_ui(
                crate::autostart::current_state(),
                self.autostart_rejection.clone(),
            );
        }
        self.refresh_hotkey_errors();
        self.dirty = true;
    }

    fn start_recording(&mut self, slot: HotkeySlot) {
        self.recording = Some(slot);
        self.held.clear();
        self.native_modifiers = None;
    }

    fn stop_recording(&mut self) {
        self.recording = None;
        self.held.clear();
        self.native_modifiers = None;
    }

    /// 当前是否处于热键录制态（供 runtime.rs 决定是否拦截 winit 原生键盘直通）。
    pub fn is_recording_hotkey(&self) -> bool {
        self.recording.is_some()
    }

    /// winit `ModifiersChanged` 直通更新录制态已按住的修饰键（含 Win/Super）。
    pub fn update_native_modifiers(&mut self, mods: NativeModifiers) {
        if self.recording.is_none() {
            return;
        }
        self.native_modifiers = Some(mods);
        let held = mods.labels();
        if held != self.held {
            self.held = held;
            self.dirty = true;
        }
    }

    /// winit 原生键盘事件直通热键录制（完整支持 Win/Super、PrintScreen、Insert、F13–F24）。
    /// 返回 `true` 表示已消费该按键，调用方不再转发给 egui。
    pub fn handle_native_hotkey_input(&mut self, mods: NativeModifiers, key_name: &str) -> bool {
        let Some(slot) = self.recording else {
            return false;
        };
        if key_name == "Esc" {
            self.stop_recording();
            self.dirty = true;
            return true;
        }
        let mut parts = mods.labels();
        parts.push(key_name.to_string());
        let accelerator = parts.join("+");
        slot.set(&mut self.settings.hotkeys, accelerator);
        self.stop_recording();
        self.refresh_hotkey_errors();
        self.mark_dirty();
        true
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.save_needed = true;
    }

    fn handle_keys(&mut self, ui: &mut Ui, embedded: bool) {
        self.expire_timers(ui);
        if self.recording.is_some() {
            self.capture_hotkey(ui);
            return;
        }
        // In compact/embedded mode the toolbar is drawn before the search box.
        let first_tab = ui.memory(|m| m.focused().is_none())
            && ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::Tab));
        if first_tab || ui.input(|input| input.modifiers.command && input.key_pressed(Key::F)) {
            self.focus_search = true;
        }
        if !ui.input(|input| input.key_pressed(Key::Escape)) {
            return;
        }
        let ime_active = ui.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Ime(_)))
        });
        if ime_active {
            return;
        }
        if self.confirming_update_install {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            self.confirming_update_install = false;
            self.dirty = true;
            return;
        }
        if self.confirming_reset_defaults {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            self.confirming_reset_defaults = false;
            self.dirty = true;
            return;
        }
        if self.quit_armed_at.take().is_some() {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            self.dirty = true;
            return;
        }
        if !self.search.is_empty() {
            let _ = ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            self.search.clear();
            self.dirty = true;
            return;
        }
        // 输入框内 Esc 先交给输入框（egui 会失焦），只有独立窗口且没有键盘焦点时才关窗。
        if !embedded && !ui.ctx().egui_wants_keyboard_input() {
            self.close_requested = true;
        }
    }

    fn expire_timers(&mut self, ui: &Ui) {
        let now = Instant::now();
        if let Some(until) = self.saved_until {
            if now >= until {
                self.saved_until = None;
                self.dirty = true;
            } else {
                ui.ctx().request_repaint_after(until - now);
            }
        }
        if let Some(armed) = self.quit_armed_at {
            let deadline = armed + QUIT_ARMED;
            if now >= deadline {
                self.quit_armed_at = None;
                self.dirty = true;
            } else {
                ui.ctx().request_repaint_after(deadline - now);
            }
        }
    }

    fn capture_hotkey(&mut self, ui: &Ui) {
        let modifiers = ui.input(|input| input.modifiers);
        let events = ui.input(|input| input.events.clone());
        for event in events {
            let egui::Event::Key {
                key,
                pressed,
                repeat,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if !pressed || repeat {
                continue;
            }
            if key == Key::Escape {
                let _ = ui.input_mut(|input| input.consume_key(modifiers, Key::Escape));
                self.stop_recording();
                self.dirty = true;
                return;
            }
            let Some(name) = key_name(key) else {
                continue;
            };
            if let Some(slot) = self.recording {
                let accelerator = match self.native_modifiers {
                    Some(native_mods) => {
                        let mut parts = native_mods.labels();
                        parts.push(name);
                        parts.join("+")
                    }
                    None => accelerator_from(modifiers, &name),
                };
                slot.set(&mut self.settings.hotkeys, accelerator);
                self.stop_recording();
                self.refresh_hotkey_errors();
                self.mark_dirty();
            }
            return;
        }
        // 已启用 winit 原生修饰键直通时不再用 egui::Modifiers 覆盖 self.held，
        // 避免 Windows/Linux 下 egui 抹除 Win/Super 录制提示。
        let held = self
            .native_modifiers
            .map(NativeModifiers::labels)
            .unwrap_or_else(|| modifier_labels(modifiers));
        if held != self.held {
            self.held = held;
            self.dirty = true;
        }
    }

    fn recording_label(&self) -> String {
        if self.held.is_empty() {
            i18n::t("settings.hotkey.recording")
        } else {
            i18n::tp(
                "settings.hotkey.recording_partial",
                &[("keys", &self.held.join("+"))],
            )
        }
    }

    fn finish(&mut self) -> SettingsOutcome {
        if self.close_requested {
            self.close_requested = false;
            return SettingsOutcome::Close;
        }
        if self.save_needed {
            self.save_needed = false;
            self.commands
                .insert(0, SettingsCommand::Save(self.settings.clone()));
        }
        if self.commands.is_empty() {
            return SettingsOutcome::None;
        }
        let commands = std::mem::take(&mut self.commands);
        SettingsOutcome::Commands(commands)
    }
}

/// 顶层入口：独立设置窗口（左侧导航 / 紧凑顶栏 + 右侧独立滚动面板）。
pub fn settings_ui(ui: &mut Ui, view: &mut SettingsView) -> SettingsOutcome {
    let palette = Palette::from_ui(ui);
    view.handle_keys(ui, false);

    // 热键错误按当前语言重新解析（计划错误 + 最近一次 OS 注册失败）。
    view.refresh_hotkey_errors();

    let compact = ui.available_width() < 810.0;
    if compact {
        egui::Panel::top("cropmark-settings-tools")
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                design::sidebar_wash(ui);
                let mut nav = Vec::new();
                ui.columns(Section::ALL.len(), |cells| {
                    for (cell, section) in cells.iter_mut().zip(Section::ALL) {
                        let response = design::tile(
                            cell,
                            &format!("tile-{}", section.icon()),
                            &section.label(),
                            section == view.section && view.search.is_empty(),
                            true,
                        );
                        select_section(view, section, &response);
                        nav.push((section, response));
                    }
                });
                navigate_sections(ui, view, &nav);
            });
    } else {
        egui::Panel::left("cropmark-settings-nav")
            .exact_size(212.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(palette.panel)
                    .inner_margin(egui::Margin::symmetric(13, 24)),
            )
            .show(ui, |ui| sidebar(ui, view));
    }
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(palette.bg)
                .inner_margin(egui::Margin::symmetric(
                    if compact { 22 } else { 32 },
                    if compact { 14 } else { 24 },
                )),
        )
        .show(ui, |ui| content(ui, view, compact, false));

    view.finish()
}

/// 可嵌入主中心的设置内容视图（内置顶部搜索与胶囊分类条，不创建外层独立面板）。
pub fn settings_content_ui(
    ui: &mut Ui,
    view: &mut SettingsView,
    embedded: bool,
) -> SettingsOutcome {
    view.handle_keys(ui, embedded);
    view.refresh_hotkey_errors();

    content(ui, view, embedded, embedded);
    view.finish()
}

fn section_tabs(ui: &mut Ui, view: &mut SettingsView) {
    let labels = Section::ALL.map(Section::label);
    let tab_width = (ui.available_width() - 6.0) / labels.len() as f32;
    let icons_fit = labels.iter().all(|label| {
        ui.painter()
            .layout_no_wrap(
                label.clone(),
                egui::FontId::proportional(13.0),
                egui::Color32::WHITE,
            )
            .size()
            .x
            + 30.0
            <= tab_width
    });
    let tabs: Vec<_> = Section::ALL
        .iter()
        .zip(&labels)
        .map(|(section, label)| (if icons_fit { section.icon() } else { "" }, label.as_str()))
        .collect();
    let active = Section::ALL
        .iter()
        .position(|&section| section == view.section && view.search.trim().is_empty());
    let responses = design::segmented_tabs(ui, &tabs, active);
    let nav: Vec<_> = Section::ALL.into_iter().zip(responses).collect();
    for (section, response) in &nav {
        select_section(view, *section, response);
    }
    navigate_sections(ui, view, &nav);
}

impl Section {
    fn icon(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Shortcuts => "keyboard",
            Self::Recording => "video",
            Self::History => "history",
            Self::Export => "export",
            Self::General => "general",
            Self::About => "about",
        }
    }
}
fn select_section(view: &mut SettingsView, section: Section, response: &egui::Response) {
    if response.clicked() {
        view.section = section;
        view.search.clear();
        view.dirty = true;
        response.request_focus();
    }
}
fn search_box(ui: &mut Ui, view: &mut SettingsView) {
    let search_id = Id::unique("cropmark-settings-search");
    let label = i18n::t("settings.search.placeholder");
    let search = design::search(ui, search_id, &mut view.search, label.clone(), label);
    if search.changed() {
        view.reset_results_scroll = true;
        view.dirty = true;
    }
    if view.focus_search {
        ui.memory_mut(|memory| memory.request_focus(search_id));
        view.focus_search = false;
    }
}
fn sidebar(ui: &mut Ui, view: &mut SettingsView) {
    design::sidebar_wash(ui);
    ui.horizontal(|ui| {
        ui.add_space(5.0);
        design::brand(ui);
    });
    ui.add_space(13.0);
    search_box(ui, view);
    ui.add_space(13.0);
    let row_height = if ui.available_height() < 405.0 {
        35.0
    } else {
        41.0
    };
    ui.spacing_mut().item_spacing.y = 3.0;
    let mut nav = Vec::new();
    for section in Section::ALL {
        if matches!(section, Section::History | Section::General) {
            ui.add_space(13.0);
        }
        let response = design::preference(
            ui,
            section.icon(),
            &section.label(),
            view.section == section && view.search.is_empty(),
            row_height,
        );
        select_section(view, section, &response);
        nav.push((section, response));
    }
    navigate_sections(ui, view, &nav);
}

fn navigate_sections(ui: &Ui, view: &mut SettingsView, nav: &[(Section, egui::Response)]) {
    let Some(index) = nav.iter().position(|(_, response)| response.has_focus()) else {
        return;
    };
    let len = nav.len();
    let next = ui.input(|input| {
        if input.key_pressed(Key::Home) {
            Some(0)
        } else if input.key_pressed(Key::End) {
            Some(len - 1)
        } else if input.key_pressed(Key::ArrowUp) || input.key_pressed(Key::ArrowLeft) {
            Some((index + len - 1) % len)
        } else if input.key_pressed(Key::ArrowDown) || input.key_pressed(Key::ArrowRight) {
            Some((index + 1) % len)
        } else {
            None
        }
    });
    let Some(next) = next else {
        return;
    };
    view.section = nav[next].0;
    view.search.clear();
    view.dirty = true;
    // We already moved within the group. Prevent a second, spatial focus move at end_pass.
    ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    nav[next].1.request_focus();
}

fn content(ui: &mut Ui, view: &mut SettingsView, compact: bool, embedded: bool) {
    let palette = Palette::from_ui(ui);
    ui.horizontal(|ui| {
        let title = if embedded {
            i18n::t("hub.nav.settings")
        } else if !view.search.trim().is_empty() {
            i18n::t("settings.search.placeholder")
        } else {
            view.section.label()
        };
        ui.label(
            RichText::new(title)
                .size(24.0)
                .strong()
                .variation("wght", 625.0)
                .color(palette.ink),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !embedded && design::icon_button(ui, "close", &i18n::t("settings.close")).clicked() {
                view.close_requested = true;
            }
            if compact || embedded {
                let search_w = ui
                    .available_width()
                    .clamp(140.0, if embedded { 300.0 } else { 220.0 });
                ui.allocate_ui_with_layout(
                    egui::vec2(search_w, 32.0),
                    Layout::top_down(Align::Min),
                    |ui| search_box(ui, view),
                );
            } else if design::icon_button(ui, "help", &i18n::t("guide.title")).clicked() {
                view.commands
                    .push(SettingsCommand::Open(crate::ui::WindowKey::Guide));
            }
            if let Some(until) = view.saved_until {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    view.saved_until = None;
                } else {
                    design::status_badge(ui, &i18n::t("settings.saved"), BadgeTone::Success);
                    ui.ctx().request_repaint_after(remaining);
                }
            }
        });
    });
    if embedded {
        ui.add_space(8.0);
        section_tabs(ui, view);
    }
    let searching = !view.search.trim().is_empty();
    ui.add_space(10.0);
    if let Some(error) = view.error.clone() {
        notice_banner(ui, &error, palette.danger_soft, palette.danger);
    }
    if !view.tray_available {
        // R6/R16:托盘不可用时应用继续运行，页首常驻提示；退出入口在「关于」。
        notice_banner(
            ui,
            &i18n::t("tray.unavailable"),
            palette.warning_soft,
            palette.warning,
        );
    }
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt((
            "cropmark-settings-scroll",
            view.section.label_key(),
            searching,
        ))
        .auto_shrink([false, false]);
    // Reset only when the query changes, preserving each section's scroll position.
    if std::mem::take(&mut view.reset_results_scroll) && searching {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(ui, |ui| {
        let query = view.search.trim().to_lowercase();
        if query.is_empty() {
            let filter = Filter::none();
            view.render_section(ui, view.section, &filter);
            return;
        }
        let mut hits = 0;
        for section in Section::ALL {
            let filter = Filter::new(&query, section);
            if filter.section_hit || filter.any(row_keys(section)) {
                view.render_section(ui, section, &filter);
                hits += 1;
            }
        }
        if hits == 0 {
            ui.add_space(34.0);
            ui.vertical_centered(|ui| {
                let (icon, _) =
                    ui.allocate_exact_size(egui::Vec2::splat(42.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(icon.center(), 21.0, palette.accent_soft);
                design::paint(
                    ui,
                    "search",
                    icon.center(),
                    egui::Vec2::splat(21.0),
                    palette.accent,
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(i18n::t("settings.search.empty"))
                        .strong()
                        .size(16.0),
                );
                ui.add_space(6.0);
                let label = i18n::tp(
                    "settings.search.open_section",
                    &[("section", &view.section.label())],
                );
                let open = design::action(ui, "left", &label, false);
                select_section(view, view.section, &open);
            });
        }
    });
}

fn notice_banner(ui: &mut Ui, message: &str, fill: egui::Color32, fg: egui::Color32) {
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(message).size(13.0).color(fg));
        });
    ui.add_space(8.0);
}

/// 搜索命中判断。分类标题命中时整节保留，行标题/说明按词条当前语言匹配。
pub(crate) struct Filter<'a> {
    pub query: &'a str,
    pub section_hit: bool,
}

impl<'a> Filter<'a> {
    fn none() -> Self {
        Self {
            query: "",
            section_hit: false,
        }
    }

    fn new(query: &'a str, section: Section) -> Self {
        let title = section.label().to_lowercase();
        let lead = i18n::t(section.lead_key()).to_lowercase();
        Self {
            section_hit: query.is_empty() || title.contains(query) || lead.contains(query),
            query,
        }
    }

    pub fn row(&self, label_key: &str, hint_key: &str) -> bool {
        self.row_with(&[label_key, hint_key])
    }

    /// 一行里有多个可选标签（主题、语言、格式、预设、工具）时，整行文本都参与搜索。
    pub fn row_with(&self, keys: &[&str]) -> bool {
        if self.query.is_empty() || self.section_hit {
            return true;
        }
        keys.iter()
            .filter(|key| !key.is_empty())
            .any(|key| i18n::t(key).to_lowercase().contains(self.query))
    }

    pub fn any(&self, keys: &[(&str, &str)]) -> bool {
        self.query.is_empty()
            || self.section_hit
            || keys.iter().any(|(label, hint)| self.row(label, hint))
    }
}

/// 把所有热键计划错误按当前语言解析成完整句子。纯函数，供 UI 与测试复用。
pub fn compute_hotkey_errors(hotkeys: &Hotkeys) -> HotkeyErrors {
    let mut errors = HotkeyErrors::default();
    for binding in hotkeys::plan_bindings(hotkeys) {
        if let Some(key) = binding.error {
            errors.set(binding.target, Some(i18n::t(&key)));
        }
    }
    errors
}

/// 合并计划错误与 OS 注册错误：语法/冲突/系统占用优先，注册失败只补空槽位。
/// 注册错误按当前语言解析，语言切换后不会残留旧文案。
fn merge_hotkey_errors(plan: HotkeyErrors, registration: &HotkeyErrors) -> HotkeyErrors {
    let registration = registration.localized();
    HotkeyErrors {
        region: plan.region.or(registration.region),
        window: plan.window.or(registration.window),
        fullscreen: plan.fullscreen.or(registration.fullscreen),
        pin_clipboard: plan.pin_clipboard.or(registration.pin_clipboard),
        repeat_last_region: plan.repeat_last_region.or(registration.repeat_last_region),
        direct_ocr: plan.direct_ocr.or(registration.direct_ocr),
        long_capture: plan.long_capture.or(registration.long_capture),
        recording: plan.recording.or(registration.recording),
        toggle_pins: plan.toggle_pins.or(registration.toggle_pins),
        restore_closed_pin: plan.restore_closed_pin.or(registration.restore_closed_pin),
        exit_click_through: plan.exit_click_through.or(registration.exit_click_through),
        open_hub: plan.open_hub.or(registration.open_hub),
        color_picker: plan.color_picker.or(registration.color_picker),
    }
}

/// 热键展示。窗口内统一使用可读的 `Ctrl+Alt+Shift+Super` 顺序，
/// 不依赖系统符号字体（托盘菜单仍由 `hotkeys::menu_shortcut` 输出 ⌃⌥⇧⌘）。
pub fn display_accelerator(accelerator: &str) -> String {
    let trimmed = accelerator.trim();
    if trimmed.is_empty() {
        return i18n::t("settings.hotkeys.unbound");
    }
    hotkeys::parse_hotkey(trimmed)
        .map(|parsed| parsed.to_display())
        .unwrap_or_else(|_| trimmed.to_string())
}

fn modifier_labels(modifiers: egui::Modifiers) -> Vec<String> {
    let mut labels = Vec::new();
    if modifiers.ctrl {
        labels.push("Ctrl".to_string());
    }
    if modifiers.alt {
        labels.push("Alt".to_string());
    }
    if modifiers.shift {
        labels.push("Shift".to_string());
    }
    if modifiers.mac_cmd {
        labels.push("Super".to_string());
    }
    labels
}

fn accelerator_from(modifiers: egui::Modifiers, key: &str) -> String {
    let mut parts = modifier_labels(modifiers);
    parts.push(key.to_string());
    parts.join("+")
}

/// egui 键位到存储用的加速键名。与 legacy `codeToKey` 保持同一套名称。
pub fn key_name(key: Key) -> Option<String> {
    use Key as K;
    let name = match key {
        K::A => "A",
        K::B => "B",
        K::C => "C",
        K::D => "D",
        K::E => "E",
        K::F => "F",
        K::G => "G",
        K::H => "H",
        K::I => "I",
        K::J => "J",
        K::K => "K",
        K::L => "L",
        K::M => "M",
        K::N => "N",
        K::O => "O",
        K::P => "P",
        K::Q => "Q",
        K::R => "R",
        K::S => "S",
        K::T => "T",
        K::U => "U",
        K::V => "V",
        K::W => "W",
        K::X => "X",
        K::Y => "Y",
        K::Z => "Z",
        K::Num0 => "0",
        K::Num1 => "1",
        K::Num2 => "2",
        K::Num3 => "3",
        K::Num4 => "4",
        K::Num5 => "5",
        K::Num6 => "6",
        K::Num7 => "7",
        K::Num8 => "8",
        K::Num9 => "9",
        K::F1 => "F1",
        K::F2 => "F2",
        K::F3 => "F3",
        K::F4 => "F4",
        K::F5 => "F5",
        K::F6 => "F6",
        K::F7 => "F7",
        K::F8 => "F8",
        K::F9 => "F9",
        K::F10 => "F10",
        K::F11 => "F11",
        K::F12 => "F12",
        K::F13 => "F13",
        K::F14 => "F14",
        K::F15 => "F15",
        K::F16 => "F16",
        K::F17 => "F17",
        K::F18 => "F18",
        K::F19 => "F19",
        K::F20 => "F20",
        K::F21 => "F21",
        K::F22 => "F22",
        K::F23 => "F23",
        K::F24 => "F24",
        K::Insert => "Insert",
        K::Escape => "Esc",
        K::Tab => "Tab",
        K::Enter => "Enter",
        K::Backspace => "Backspace",
        K::Delete => "Delete",
        K::Home => "Home",
        K::End => "End",
        K::PageUp => "PageUp",
        K::PageDown => "PageDown",
        K::ArrowUp => "Up",
        K::ArrowDown => "Down",
        K::ArrowLeft => "Left",
        K::ArrowRight => "Right",
        K::Space => "Space",
        K::Minus => "-",
        K::Equals | K::Plus => "=",
        K::OpenBracket => "[",
        K::CloseBracket => "]",
        K::Backslash => "\\",
        K::Semicolon => ";",
        K::Quote => "'",
        K::Comma => ",",
        K::Period => ".",
        K::Slash => "/",
        K::Backtick => "`",
        _ => return None,
    };
    Some(name.to_string())
}

pub(crate) fn error_label(ui: &mut Ui, message: &str) {
    let palette = Palette::from_ui(ui);
    egui::Frame::new()
        .fill(palette.danger_soft)
        .stroke(egui::Stroke::NONE)
        .corner_radius(egui::CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.label(RichText::new(message).size(12.5).color(palette.danger));
        });
}


