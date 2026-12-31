//! 原生贴图窗口（R7）。
//!
//! 状态、几何、变换、编组与磁盘落盘都由 [`crate::pin`] 核心维护；本模块只
//! 负责把当前快照画成 egui 画面，并把用户动作转成 [`PinCommand`]。窗口移动、
//! 缩放、剪贴板、导出与再标注由 `ui::runtime` 执行，视图不直接接触 winit 或
//! 文件系统，因此可以用 `egui_kittest` 无头验证工具条、菜单与禁用状态。
//!
//! 纯净画面优先：自适应双层细描边保证亮/暗图在任意壁纸下边界清晰；鼠标移入
//! 渐显半透明胶囊工具条（窄贴图自动收拢），移出隐去；滚轮缩放或透明度变更时
//! 短暂浮现胶囊浮标；右键/菜单键打开分组清晰的操作菜单；Esc 或双击关闭。

use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Frame, Id, Key, Margin, Modifiers, Order,
    Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::capture::buffer::Frame as CaptureFrame;
use crate::capture::selection::{composer, ColorFormat};
use crate::i18n;
use crate::pin::{PinCopyKind, PinOptions, PinState};
use crate::pin_store::PinSourceKind;
use crate::settings::{PinDoubleClickAction, PinPixelMode, PinTextSize, PinTextTheme};

use super::design::{self, BadgeTone};
use super::theme::Palette;

#[cfg(test)]
mod tests;

/// 结果提示自动隐藏时长，与设置/历史/覆盖层共享（ADR-2）。
const NOTICE_HIDE: Duration = Duration::from_millis(3_600);
/// 缩放/透明度临时胶囊浮标自动隐藏时长。
const BADGE_HIDE: Duration = Duration::from_millis(1_200);
/// 临时胶囊浮标末尾淡出时长。
const BADGE_FADE: Duration = Duration::from_millis(200);
/// 工具条/提示与窗口边缘的留白。
const EDGE_MARGIN: f32 = 8.0;
/// 右下角缩放手柄边长。
const RESIZE_HANDLE: f32 = 14.0;
/// 滚轮累计阈值与空闲清零时间：一格滚轮（±100）恰好一步缩放。
const WHEEL_STEP: f32 = 100.0;
const WHEEL_IDLE: Duration = Duration::from_millis(250);
/// 与 `crate::pin::ZOOM_STEP` 对齐的单步缩放倍率，用于即时浮标预估。
const ZOOM_STEP_FACTOR: f64 = 1.1;
/// 贴图视口小于此阈值时右键/更多唤出独立浮层 `WindowKey::PinMenu`，避免菜单被压扁裁切。
pub(crate) const EXTERNAL_MENU_MIN_WIDTH: f32 = 250.0;
pub(crate) const EXTERNAL_MENU_MIN_HEIGHT: f32 = 380.0;
/// 无法切双列（宽度 < 300px）时单列菜单所需的最小高度。
pub(crate) const EXTERNAL_MENU_SINGLE_COL_MIN_HEIGHT: f32 = 620.0;
/// 独立右键菜单浮层默认宽度（逻辑像素）。
pub(crate) const EXTERNAL_MENU_WIDTH: f32 = 256.0;
/// 透明度档位，与旧壳 1 → 0.75 → 0.5 → 0.25 循环一致。
pub const OPACITY_STEPS: [f32; 4] = [1.0, 0.75, 0.5, 0.25];

/// 当前贴图视口是否过小、需要唤出独立菜单浮层 `WindowKey::PinMenu`。
pub(crate) fn needs_external_menu(screen: Rect) -> bool {
    if screen.width() < EXTERNAL_MENU_MIN_WIDTH || screen.height() < EXTERNAL_MENU_MIN_HEIGHT {
        return true;
    }
    screen.width() < 300.0 && screen.height() < EXTERNAL_MENU_SINGLE_COL_MIN_HEIGHT
}

/// 视图发给运行时的副作用。运行时负责窗口、剪贴板、导出与再标注。
#[derive(Debug, Clone, PartialEq)]
pub enum PinCommand {
    Copy,
    CopyFile,
    DragOut,
    Save,
    QuickSave,
    Ocr,
    /// R6: 贴图原地 OCR 划词/点击复制文本（不跳预览窗）。
    CopyOcrText(String),
    ToggleColorPicker,
    CopyColor(String),
    ToggleThumbnail,
    RestoreLastClosed,
    OpenExternalMenu {
        local_pos: Pos2,
    },
    Rotate,
    RotateCcw,
    FlipHorizontal,
    FlipVertical,
    SetOpacity(f32),
    SetClickThrough(bool),
    ToggleLock,
    TogglePixelGrid,
    Nudge {
        dx: f32,
        dy: f32,
    },
    GroupAll,
    JoinGroup(u32),
    ToggleGroupVisibility,
    Ungroup,
    SetTextTheme(PinTextTheme),
    SetTextSize(PinTextSize),
    Annotate,
    ResetZoom,
    /// 滚轮缩放一步；`anchor` 是窗口内逻辑坐标（点击点保持不动）。
    Zoom {
        zoom_in: bool,
        anchor: Vec2,
    },
    /// 用户拖动右下角手柄后的目标窗口逻辑尺寸。
    Resize {
        size: Vec2,
    },
    /// R6: 单张关闭默认（Esc / 双击 / 菜单「关闭贴图」）。
    Close,
    /// R6: 显式「关闭整组」菜单项（仅在已编组贴图上展示）。
    CloseGroup,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum PinOutcome {
    #[default]
    None,
    Commands(Vec<PinCommand>),
}

impl PinOutcome {
    pub fn is_empty(&self) -> bool {
        matches!(self, Self::None)
    }
}

/// 独立贴图右键菜单浮层（`WindowKey::PinMenu`）的交互结果。
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PinMenuOutcome {
    #[default]
    None,
    Command {
        target_label: String,
        command: PinCommand,
    },
    Close,
}

/// 贴图窗口的结果提示。错误常驻到下一次提示覆盖，普通提示自动隐藏。
#[derive(Debug, Clone)]
pub struct PinNotice {
    pub text: String,
    pub is_error: bool,
    pub until: Option<Instant>,
}

/// 滚轮缩放与透明度变更时的短暂胶囊浮标。
#[derive(Debug, Clone)]
struct PinBadge {
    text: String,
    until: Instant,
}

/// 菜单内「拖出文件」项的拖拽手势状态：记录主鼠标键按下起点，达到阈值即在按住状态下触发原生文件拖出。
#[derive(Debug, Clone, Copy, Default)]
struct DragOutState {
    origin: Option<Pos2>,
    triggered: bool,
}

/// 一张贴图窗口的展示状态。真实状态由运行时光标处从核心快照灌入。
pub struct PinView {
    pub state: PinState,
    pub options: PinOptions,
    /// 当前打开的贴图数量（编组入口需要 ≥ 2）。
    pub pin_count: usize,
    /// 是否存在可恢复的最近关闭贴图。
    pub has_closed_pins: bool,
    pub menu_open: bool,
    pub menu_pos: Option<Pos2>,
    /// 贴图像素取色模式（按键 `C` 或菜单开关）。
    pub color_picker_active: bool,
    pub color_format: ColorFormat,
    pub last_picked_color: Option<String>,
    /// R6: 贴图原地离线 OCR 划词模式（不跳预览窗）。
    pub ocr_active: bool,
    pub ocr_loading: bool,
    pub ocr_doc: Option<crate::ocr::OcrDocument>,
    ocr_drag_start: Option<Pos2>,
    ocr_drag_current: Option<Pos2>,
    ocr_selected_indices: Vec<usize>,
    pub notice: Option<PinNotice>,
    pub focused: Option<Id>,
    texture: Option<egui::TextureHandle>,
    texture_nearest: bool,
    /// 当前窗口交换链是否启用了 GPU 表面透明（为 true 时在绘制期按 `state.opacity` 透明合成）。
    surface_alpha: bool,
    source_frame: Option<CaptureFrame>,
    pending_frame: Option<CaptureFrame>,
    badge: Option<PinBadge>,
    hover_pinned: bool,
    toolbar_focused: bool,
    /// 右下角缩放手柄持续拖拽态：跨帧窗口尺寸变化导致手柄矩形位移时保持不中断。
    resizing_handle: bool,
    drag_out: DragOutState,
    wheel: f32,
    wheel_at: Option<Instant>,
    dirty: bool,
}

impl PinView {
    pub fn new(state: PinState, options: PinOptions) -> Self {
        Self {
            state,
            options,
            pin_count: 1,
            has_closed_pins: false,
            menu_open: false,
            menu_pos: None,
            color_picker_active: false,
            color_format: ColorFormat::Hex,
            last_picked_color: None,
            ocr_active: false,
            ocr_loading: false,
            ocr_doc: None,
            ocr_drag_start: None,
            ocr_drag_current: None,
            ocr_selected_indices: Vec::new(),
            notice: None,
            focused: None,
            texture: None,
            texture_nearest: false,
            surface_alpha: true,
            source_frame: None,
            pending_frame: None,
            badge: None,
            hover_pinned: false,
            toolbar_focused: false,
            resizing_handle: false,
            drag_out: DragOutState::default(),
            wheel: 0.0,
            wheel_at: None,
            dirty: true,
        }
    }

    /// 窗口刚创建、核心状态尚未灌入时的占位视图。
    pub fn placeholder(label: String, options: PinOptions) -> Self {
        Self::new(
            PinState {
                label,
                rotation: 0,
                flip_h: false,
                flip_v: false,
                opacity: 1.0,
                grouped: false,
                group_size: 0,
                group: None,
                group_number: None,
                click_through: false,
                collapsed: false,
                locked: false,
                pixel_grid: None,
                source_kind: PinSourceKind::Image,
                text_theme: options.text_theme,
                text_size: options.text_size,
                copy_kind: PinCopyKind::Image,
                logical_width: 1.0,
                logical_height: 1.0,
                window_width: 1.0,
                window_height: 1.0,
            },
            options,
        )
    }

    pub fn set_surface_alpha(&mut self, supported: bool) {
        if self.surface_alpha != supported {
            self.surface_alpha = supported;
            self.dirty = true;
        }
    }

    /// 当前是否应使用最近邻清晰像素渲染（手动覆盖优先，否则按设置：默认缩放 >= 200% 自动启用）。
    pub fn effective_nearest(&self) -> bool {
        if let Some(override_nearest) = self.state.pixel_grid {
            return override_nearest;
        }
        match self.options.pixel_mode {
            PinPixelMode::Nearest => true,
            PinPixelMode::Smooth => false,
            PinPixelMode::Auto => self.zoom_percent() >= 199.5,
        }
    }

    pub fn state(&self) -> &PinState {
        &self.state
    }

    /// 核心状态变化（旋转/缩放/编组/穿透/缩略图）后同步显示，并在缩放或透明度变化时触发临时浮标。
    pub fn set_state(&mut self, state: PinState) {
        let initialized = self.state.logical_width > 1.0 || self.state.logical_height > 1.0;
        let was_collapsed = self.state.collapsed;
        let old_zoom = self.zoom_percent().round() as i32;
        let old_opacity = (self.state.opacity * 100.0).round() as i32;
        self.state = state;
        if self.state.collapsed {
            self.color_picker_active = false;
            self.ocr_active = false;
            self.ocr_loading = false;
            self.ocr_drag_start = None;
            self.ocr_drag_current = None;
            self.menu_open = false;
            self.resizing_handle = false;
        }
        if initialized && !self.state.collapsed && !was_collapsed {
            let new_opacity = (self.state.opacity * 100.0).round() as i32;
            let new_zoom = self.zoom_percent().round() as i32;
            if new_opacity != old_opacity {
                self.show_opacity_badge(self.state.opacity);
            } else if new_zoom != old_zoom {
                self.show_zoom_badge(new_zoom);
            }
        }
        self.dirty = true;
    }

    pub fn set_options(&mut self, options: PinOptions) {
        self.options = options;
        self.dirty = true;
    }

    pub fn set_pin_count(&mut self, count: usize) {
        self.pin_count = count;
        self.dirty = true;
    }

    pub fn set_has_closed_pins(&mut self, has_closed: bool) {
        self.has_closed_pins = has_closed;
        self.dirty = true;
    }

    pub fn toggle_color_picker(&mut self) {
        if self.state.collapsed {
            self.color_picker_active = false;
            self.resizing_handle = false;
        } else {
            self.color_picker_active = !self.color_picker_active;
            if self.color_picker_active {
                self.ocr_active = false;
                self.ocr_drag_start = None;
                self.ocr_drag_current = None;
                self.menu_open = false;
                self.resizing_handle = false;
            }
        }
        self.dirty = true;
    }

    /// R6: 进入贴图原地离线 OCR 取字态（正在识别中或复用已缓存结果）。
    pub fn start_in_place_ocr(&mut self) {
        if self.state.collapsed {
            return;
        }
        self.color_picker_active = false;
        self.menu_open = false;
        self.resizing_handle = false;
        self.ocr_active = true;
        self.ocr_loading = self.ocr_doc.is_none();
        self.ocr_drag_start = None;
        self.ocr_drag_current = None;
        self.ocr_selected_indices.clear();
        self.dirty = true;
    }

    /// R6: 写入后台离线 OCR 识别结果（空结果给出明确提示并退出取字态）。
    pub fn apply_ocr_result(&mut self, doc: crate::ocr::OcrDocument) {
        self.ocr_loading = false;
        if doc.spans.is_empty() {
            self.ocr_doc = None;
            self.ocr_active = false;
            self.note(i18n::t("pin.ocr.empty"), false);
        } else {
            self.ocr_doc = Some(doc);
        }
        self.dirty = true;
    }

    /// R6: 后台离线 OCR 失败时回退至正常贴图态并提示原因。
    pub fn fail_ocr(&mut self, message: impl Into<String>) {
        self.ocr_loading = false;
        self.ocr_active = false;
        self.ocr_drag_start = None;
        self.ocr_drag_current = None;
        self.note(message, true);
    }

    /// R6: 退出贴图原地取字态，恢复正常拖动、缩放与双击行为。
    pub fn exit_in_place_ocr(&mut self) {
        self.ocr_active = false;
        self.ocr_loading = false;
        self.ocr_drag_start = None;
        self.ocr_drag_current = None;
        self.ocr_selected_indices.clear();
        self.dirty = true;
    }

    /// 供离屏样图或测试固定工具条悬停显隐状态。
    #[allow(dead_code)]
    pub fn set_hover_pinned(&mut self, pinned: bool) {
        self.hover_pinned = pinned;
        self.dirty = true;
    }

    /// 换图：下一次绘制时上传为纹理并保留像素副本供贴图取色与原地 OCR 采样；
    /// 内容变换后清空旧 OCR 坐标缓存避免错位。
    pub fn set_frame(&mut self, frame: CaptureFrame) {
        self.source_frame = Some(frame.clone());
        self.pending_frame = Some(frame);
        self.ocr_doc = None;
        self.ocr_active = false;
        self.ocr_loading = false;
        self.ocr_drag_start = None;
        self.ocr_drag_current = None;
        self.ocr_selected_indices.clear();
        self.dirty = true;
    }

    pub fn note(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(PinNotice {
            text: text.into(),
            is_error,
            until: (!is_error).then(|| Instant::now() + NOTICE_HIDE),
        });
        self.dirty = true;
    }

    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_str())
    }

    pub fn open_menu(&mut self) {
        self.menu_open = true;
        self.color_picker_active = false;
        self.drag_out = DragOutState::default();
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn show_zoom_badge(&mut self, percent: i32) {
        let clamped = percent.clamp(
            (crate::pin::MIN_ZOOM * 100.0).round() as i32,
            (crate::pin::MAX_ZOOM * 100.0).round() as i32,
        );
        self.badge = Some(PinBadge {
            text: i18n::tp("pin.badge.zoom", &[("percent", &clamped.to_string())]),
            until: Instant::now() + BADGE_HIDE,
        });
        self.dirty = true;
    }

    fn show_opacity_badge(&mut self, opacity: f32) {
        let percent = (opacity * 100.0).round().clamp(1.0, 100.0) as i32;
        self.badge = Some(PinBadge {
            text: i18n::tp("pin.badge.opacity", &[("percent", &percent.to_string())]),
            until: Instant::now() + BADGE_HIDE,
        });
        self.dirty = true;
    }

    fn upload_pending(&mut self, ctx: &egui::Context) {
        let desired_nearest = self.effective_nearest();
        let frame_to_upload = if let Some(frame) = self.pending_frame.take() {
            Some(frame)
        } else if self.texture.is_some() && self.texture_nearest != desired_nearest {
            self.source_frame.clone()
        } else {
            None
        };
        let Some(frame) = frame_to_upload else {
            return;
        };
        let expected = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != expected {
            return;
        }
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        let tex_opts = if desired_nearest {
            egui::TextureOptions::NEAREST
        } else {
            egui::TextureOptions::LINEAR
        };
        self.texture_nearest = desired_nearest;
        self.texture = Some(ctx.load_texture(
            format!("pin-image-{}", self.state.label),
            image,
            tex_opts,
        ));
    }

    fn zoom_percent(&self) -> f64 {
        self.state.window_width / self.state.logical_width.max(f64::EPSILON) * 100.0
    }

    fn is_default_zoom(&self) -> bool {
        !self.state.collapsed && (self.zoom_percent() - 100.0).abs() < 1.0
    }

    fn click_through_blocked(&self) -> bool {
        !self.options.enhance
            || !self.options.click_through_supported
            || !self.options.tray_available
    }

    fn click_through_disabled_reason(&self) -> Option<String> {
        self.options.click_through_reason.clone().or_else(|| {
            (!self.options.tray_available).then(|| i18n::t("pin.click_through.no_tray"))
        })
    }
}

/// 独立小贴图右键菜单浮层（`WindowKey::PinMenu`）的状态视图。
pub struct PinMenuView {
    pub target_label: String,
    pub state: PinState,
    pub options: PinOptions,
    pub pin_count: usize,
    pub color_picker_active: bool,
    pub ocr_active: bool,
    pub has_closed_pins: bool,
    drag_out: DragOutState,
    requested_size: Option<Vec2>,
    dirty: bool,
}

impl PinMenuView {
    pub fn empty(options: PinOptions) -> Self {
        Self {
            target_label: String::new(),
            state: PinState {
                label: String::new(),
                rotation: 0,
                flip_h: false,
                flip_v: false,
                opacity: 1.0,
                grouped: false,
                group_size: 0,
                group: None,
                group_number: None,
                click_through: false,
                collapsed: false,
                locked: false,
                pixel_grid: None,
                source_kind: PinSourceKind::Image,
                text_theme: options.text_theme,
                text_size: options.text_size,
                copy_kind: PinCopyKind::Image,
                logical_width: 1.0,
                logical_height: 1.0,
                window_width: 1.0,
                window_height: 1.0,
            },
            options,
            pin_count: 0,
            color_picker_active: false,
            ocr_active: false,
            has_closed_pins: false,
            drag_out: DragOutState::default(),
            requested_size: None,
            dirty: true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn load(
        &mut self,
        target_label: String,
        state: PinState,
        options: PinOptions,
        pin_count: usize,
        color_picker_active: bool,
        ocr_active: bool,
        has_closed_pins: bool,
    ) {
        self.target_label = target_label;
        self.state = state;
        self.options = options;
        self.pin_count = pin_count;
        self.color_picker_active = color_picker_active;
        self.ocr_active = ocr_active;
        self.has_closed_pins = has_closed_pins;
        self.drag_out = DragOutState::default();
        self.requested_size = None;
        self.dirty = true;
    }

    pub fn set_options(&mut self, options: PinOptions) {
        self.options = options;
        self.dirty = true;
    }

    pub fn take_size_request(&mut self) -> Option<Vec2> {
        self.requested_size.take()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn effective_nearest(&self) -> bool {
        if let Some(override_nearest) = self.state.pixel_grid {
            return override_nearest;
        }
        match self.options.pixel_mode {
            PinPixelMode::Nearest => true,
            PinPixelMode::Smooth => false,
            PinPixelMode::Auto => {
                (self.state.window_width / self.state.logical_width.max(f64::EPSILON) * 100.0)
                    >= 199.5
            }
        }
    }

    fn is_default_zoom(&self) -> bool {
        !self.state.collapsed
            && ((self.state.window_width / self.state.logical_width.max(f64::EPSILON) * 100.0)
                - 100.0)
                .abs()
                < 1.0
    }

    fn click_through_blocked(&self) -> bool {
        !self.options.enhance
            || !self.options.click_through_supported
            || !self.options.tray_available
    }

    fn click_through_disabled_reason(&self) -> Option<String> {
        self.options.click_through_reason.clone().or_else(|| {
            (!self.options.tray_available).then(|| i18n::t("pin.click_through.no_tray"))
        })
    }
}

/// 菜单渲染共用上下文：内嵌菜单（大贴图）与独立浮层（`PinMenuView`）复用同一套菜单项定义。
struct MenuContext<'a> {
    state: &'a PinState,
    pin_count: usize,
    color_picker_active: bool,
    ocr_active: bool,
    has_closed_pins: bool,
    is_default_zoom: bool,
    effective_nearest: bool,
    click_through_blocked: bool,
    click_through_disabled_reason: Option<String>,
}

impl<'a> MenuContext<'a> {
    fn from_pin(view: &'a PinView) -> Self {
        Self {
            state: &view.state,
            pin_count: view.pin_count,
            color_picker_active: view.color_picker_active,
            ocr_active: view.ocr_active,
            has_closed_pins: view.has_closed_pins,
            is_default_zoom: view.is_default_zoom(),
            effective_nearest: view.effective_nearest(),
            click_through_blocked: view.click_through_blocked(),
            click_through_disabled_reason: view.click_through_disabled_reason(),
        }
    }

    fn from_menu(view: &'a PinMenuView) -> Self {
        Self {
            state: &view.state,
            pin_count: view.pin_count,
            color_picker_active: view.color_picker_active,
            ocr_active: view.ocr_active,
            has_closed_pins: view.has_closed_pins,
            is_default_zoom: view.is_default_zoom(),
            effective_nearest: view.effective_nearest(),
            click_through_blocked: view.click_through_blocked(),
            click_through_disabled_reason: view.click_through_disabled_reason(),
        }
    }
}

/// 独立小贴图右键菜单浮层 UI（`WindowKey::PinMenu`）。
pub fn pin_menu_ui(root: &mut Ui, view: &mut PinMenuView) -> PinMenuOutcome {
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        view.drag_out = DragOutState::default();
        return PinMenuOutcome::Close;
    }
    let palette = Palette::from_ui(root);
    let mut commands = Vec::new();
    let mut content_height = 0.0f32;
    let mut drag_out = view.drag_out;
    egui::CentralPanel::default()
        .frame(
            Frame::new()
                .fill(palette.elevated)
                .stroke(Stroke::new(1.0, palette.line_strong))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(6)),
        )
        .show(root, |ui| {
            ui.set_width((EXTERNAL_MENU_WIDTH - 12.0).max(160.0));
            ui.spacing_mut().item_spacing.y = 2.0;
            let ctx = MenuContext::from_menu(view);
            let inner = ui.vertical(|ui| {
                output_actions(ui, &ctx, &mut drag_out, &mut commands, 25.0);
                ui.separator();
                transform_actions(ui, &ctx, &mut commands, 25.0);
                if ctx.state.source_kind == PinSourceKind::Text {
                    text_style_choices_ui(ui, &ctx, &mut commands);
                }
                opacity_choices_ui(ui, &ctx, true, &mut commands);
                ui.separator();
                window_actions(ui, &ctx, &mut commands, 25.0);
            });
            content_height = inner.response.rect.height() + 14.0;
        });
    view.drag_out = drag_out;

    let target_h = content_height.clamp(120.0, 720.0);
    let current_h = root.ctx().content_rect().height();
    if (current_h - target_h).abs() > 2.0 {
        view.requested_size = Some(Vec2::new(EXTERNAL_MENU_WIDTH, target_h));
    }

    if let Some(command) = commands.into_iter().next() {
        view.drag_out = DragOutState::default();
        PinMenuOutcome::Command {
            target_label: view.target_label.clone(),
            command,
        }
    } else {
        PinMenuOutcome::None
    }
}

/// 计算缩略图 64×64 折叠态的居中裁切（cover）UV 矩形，防止非方形原图被压扁变形。
fn thumbnail_cover_uv(tex_size: Vec2) -> Rect {
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 {
        return Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    }
    let aspect = tex_size.x / tex_size.y;
    if aspect > 1.0 {
        let pad = (1.0 - 1.0 / aspect) * 0.5;
        Rect::from_min_max(Pos2::new(pad, 0.0), Pos2::new(1.0 - pad, 1.0))
    } else {
        let pad = (1.0 - aspect) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, pad), Pos2::new(1.0, 1.0 - pad))
    }
}

/// 在贴图内映射画布逻辑坐标到源帧物理像素坐标并采样 RGBA。
fn sample_pin_pixel(
    frame: &CaptureFrame,
    rect: Rect,
    pointer: Pos2,
) -> Option<((i32, i32), [u8; 4])> {
    if frame.width == 0 || frame.height == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return None;
    }
    let u = ((pointer.x - rect.left()) / rect.width()).clamp(0.0, 0.999999);
    let v = ((pointer.y - rect.top()) / rect.height()).clamp(0.0, 0.999999);
    let px = (u * frame.width as f32).floor() as i32;
    let py = (v * frame.height as f32).floor() as i32;
    let pixel = composer::sample_pixel(frame, px, py);
    Some(((px, py), pixel))
}

/// 画一整个贴图窗口：全窗口画布 + 双层细描边 + 悬停胶囊工具条 + 右键菜单 + 取色浮标 + 临时浮标。
pub fn pin_ui(root: &mut Ui, view: &mut PinView) -> PinOutcome {
    view.upload_pending(root.ctx());
    let mut commands = Vec::new();
    let screen = root.ctx().content_rect();
    let mut opened_menu = false;

    // 键盘快捷键：与工具条/同类贴图神器（Snipaste/PixPin）对齐，Esc 先关菜单/取色再关贴图。
    if root.input_mut(|input| {
        input.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::T)
    }) {
        commands.push(PinCommand::RestoreLastClosed);
    }
    if view.ocr_active
        && root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::A))
    {
        if let Some(doc) = view.ocr_doc.as_ref() {
            view.ocr_selected_indices = (0..doc.spans.len()).collect();
            view.dirty = true;
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::C)) {
        // 贴图处于原地取字模式时，Ctrl/Cmd+C 复制选中文字（未选时复制全文），不误覆盖为整张贴图。
        if view.ocr_active {
            if let Some(doc) = view.ocr_doc.as_ref() {
                let text = if !view.ocr_selected_indices.is_empty() {
                    crate::ocr::hit::join_spans(&doc.spans, &view.ocr_selected_indices)
                } else {
                    doc.full_text.clone()
                };
                if !text.trim().is_empty() {
                    commands.push(PinCommand::CopyOcrText(text));
                }
            }
        } else {
            commands.push(PinCommand::Copy);
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::S)) {
        commands.push(PinCommand::QuickSave);
    } else if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)) {
        commands.push(PinCommand::Save);
    }
    if !view.state.collapsed && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::C)) {
        view.toggle_color_picker();
    }
    if !view.state.collapsed && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::T)) {
        if view.ocr_active {
            view.exit_in_place_ocr();
        } else {
            commands.push(PinCommand::Ocr);
        }
    }
    if view.color_picker_active
        && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F))
    {
        view.color_format = view.color_format.next();
        view.dirty = true;
    }
    if root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::R)) {
        commands.push(PinCommand::RotateCcw);
    } else if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::R)) {
        commands.push(PinCommand::Rotate);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::L)) {
        commands.push(PinCommand::ToggleLock);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::G)) {
        commands.push(PinCommand::TogglePixelGrid);
    }
    // 方向键微调贴图位置：1px，按住 Shift 为 10px（锁定或打开菜单时忽略）。
    if !view.state.locked && !view.menu_open {
        let mut nudge = Vec2::ZERO;
        for (mods, step) in [(Modifiers::SHIFT, 10.0f32), (Modifiers::NONE, 1.0f32)] {
            if root.input_mut(|input| input.consume_key(mods, Key::ArrowUp)) {
                nudge.y -= step;
            }
            if root.input_mut(|input| input.consume_key(mods, Key::ArrowDown)) {
                nudge.y += step;
            }
            if root.input_mut(|input| input.consume_key(mods, Key::ArrowLeft)) {
                nudge.x -= step;
            }
            if root.input_mut(|input| input.consume_key(mods, Key::ArrowRight)) {
                nudge.x += step;
            }
        }
        if nudge != Vec2::ZERO {
            commands.push(PinCommand::Nudge {
                dx: nudge.x,
                dy: nudge.y,
            });
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::H)) {
        commands.push(PinCommand::FlipHorizontal);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::V)) {
        commands.push(PinCommand::FlipVertical);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::O)) {
        let next = next_opacity(view.state.opacity);
        view.show_opacity_badge(next);
        commands.push(PinCommand::SetOpacity(next));
    }
    if !view.state.collapsed
        && !view.state.locked
        && (root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Plus))
            || root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Equals)))
    {
        let next = (view.zoom_percent() * ZOOM_STEP_FACTOR).round() as i32;
        view.show_zoom_badge(next);
        commands.push(PinCommand::Zoom {
            zoom_in: true,
            anchor: screen.size() * 0.5,
        });
    }
    if !view.state.collapsed
        && !view.state.locked
        && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Minus))
    {
        let next = (view.zoom_percent() / ZOOM_STEP_FACTOR).round() as i32;
        view.show_zoom_badge(next);
        commands.push(PinCommand::Zoom {
            zoom_in: false,
            anchor: screen.size() * 0.5,
        });
    }
    if !view.state.locked
        && root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Num0))
    {
        view.show_zoom_badge(100);
        commands.push(PinCommand::ResetZoom);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::F10)) {
        if needs_external_menu(screen) {
            commands.push(PinCommand::OpenExternalMenu {
                local_pos: screen.center(),
            });
        } else {
            view.open_menu();
            view.menu_pos = None;
            opened_menu = true;
        }
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        if view.menu_open {
            view.menu_open = false;
            view.drag_out = DragOutState::default();
            view.dirty = true;
        } else if view.ocr_active {
            view.exit_in_place_ocr();
        } else if view.color_picker_active {
            view.color_picker_active = false;
            view.dirty = true;
        } else {
            commands.push(PinCommand::Close);
        }
    }

    let mut toolbar_rect = Rect::NOTHING;
    let mut menu_rect = Rect::NOTHING;

    egui::CentralPanel::default()
        .frame(Frame::NONE)
        .show(root, |ui| {
            let palette = Palette::from_ui(ui);
            let rect = ui.max_rect();
            // 右下角缩放手柄：无边框窗口在 macOS 上没有系统缩放手势，这里
            // 提供一个跨平台一致的拖拽入口（缩略图折叠态、锁定态、取色态与原地取字态禁用）。
            let handle_enabled = !view.state.collapsed
                && !view.color_picker_active
                && !view.ocr_active
                && !view.state.locked;
            let handle = Rect::from_min_max(
                Pos2::new(
                    (rect.right() - RESIZE_HANDLE).max(rect.left()),
                    (rect.bottom() - RESIZE_HANDLE).max(rect.top()),
                ),
                rect.max,
            );
            let response = ui.allocate_rect(rect, Sense::click_and_drag());

            let surface_opacity = if view.surface_alpha {
                view.state.opacity.clamp(crate::pin::MIN_OPACITY, 1.0)
            } else {
                1.0
            };
            if let Some(texture) = &view.texture {
                let uv = if view.state.collapsed {
                    thumbnail_cover_uv(texture.resolution_vec2())
                } else {
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0))
                };
                let tint = Color32::from_white_alpha(
                    (surface_opacity * 255.0).round().clamp(1.0, 255.0) as u8,
                );
                ui.painter().image(texture.id(), rect, uv, tint);
                if view.effective_nearest() && !view.state.collapsed {
                    if let Some(frame) = view.source_frame.as_ref() {
                        paint_pixel_grid(ui, rect, frame, surface_opacity);
                    }
                }
            }
            paint_pin_border(ui, rect, palette, &view.state, surface_opacity);
            if view.state.collapsed {
                paint_collapsed_indicator(ui, rect, palette);
            }

            let pointer_hover = ui.input(|input| input.pointer.hover_pos());
            let press_on_handle = handle_enabled
                && ui
                    .input(|input| input.pointer.press_origin())
                    .is_some_and(|origin| handle.contains(origin));

            // 持久追踪角柄缩放态：窗口随拖拽放大或缩小时手柄矩形会移动，
            // 不能在后续帧再用固定的 press_origin 判交，否则拖动超出 ~14px 或向内缩小时会中途断拖。
            if !handle_enabled || !response.dragged_by(egui::PointerButton::Primary) {
                view.resizing_handle = false;
            } else if press_on_handle && response.drag_started_by(egui::PointerButton::Primary) {
                view.resizing_handle = true;
            }
            let handle_claimed = view.resizing_handle || press_on_handle;

            if view.ocr_active && !view.state.collapsed {
                if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Text);
                }
                let frame_dims = view
                    .source_frame
                    .as_ref()
                    .map(|f| (f.width.max(1) as f64, f.height.max(1) as f64));
                if let (Some(doc), Some((fw, fh))) = (view.ocr_doc.as_ref(), frame_dims) {
                    let screen_to_img = |pos: Pos2| -> (f64, f64) {
                        let nx = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
                        let ny = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
                        (f64::from(nx) * fw, f64::from(ny) * fh)
                    };
                    let img_to_screen = |x: f64, y: f64, w: f64, h: f64| -> Rect {
                        let min = Pos2::new(
                            rect.left() + (x / fw) as f32 * rect.width(),
                            rect.top() + (y / fh) as f32 * rect.height(),
                        );
                        let max = Pos2::new(
                            rect.left() + ((x + w) / fw) as f32 * rect.width(),
                            rect.top() + ((y + h) / fh) as f32 * rect.height(),
                        );
                        Rect::from_min_max(min, max)
                    };

                    if response.drag_started_by(egui::PointerButton::Primary) {
                        if let Some(pos) =
                            ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()))
                        {
                            view.ocr_drag_start = Some(pos);
                            view.ocr_drag_current = Some(pos);
                        }
                    }
                    if response.dragged_by(egui::PointerButton::Primary) {
                        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                            view.ocr_drag_current = Some(pos);
                        }
                    }

                    let drag_marquee_indices: Vec<usize> =
                        if let (Some(a), Some(b)) = (view.ocr_drag_start, view.ocr_drag_current) {
                            let ia = screen_to_img(a);
                            let ib = screen_to_img(b);
                            crate::ocr::hit::hit_rect(
                                &doc.spans,
                                crate::ocr::hit::Rect {
                                    x: ia.0.min(ib.0),
                                    y: ia.1.min(ib.1),
                                    width: (ib.0 - ia.0).abs(),
                                    height: (ib.1 - ia.1).abs(),
                                },
                            )
                        } else {
                            Vec::new()
                        };

                    let hovered_idx = pointer_hover
                        .filter(|pos| rect.contains(*pos))
                        .and_then(|pos| {
                            let (ix, iy) = screen_to_img(pos);
                            crate::ocr::hit::hit_point(&doc.spans, ix, iy)
                        });

                    for (idx, span) in doc.spans.iter().enumerate() {
                        let span_rect = img_to_screen(span.x, span.y, span.width, span.height);
                        let is_selected = drag_marquee_indices.contains(&idx)
                            || view.ocr_selected_indices.contains(&idx);
                        let is_hovered = hovered_idx == Some(idx);
                        let fill = if is_selected {
                            palette.accent.gamma_multiply(0.38)
                        } else if is_hovered {
                            palette.accent.gamma_multiply(0.28)
                        } else {
                            palette.accent.gamma_multiply(0.14)
                        };
                        let stroke_color = if is_selected || is_hovered {
                            palette.accent
                        } else {
                            palette.accent.gamma_multiply(0.65)
                        };
                        ui.painter().rect(
                            span_rect,
                            CornerRadius::same(3),
                            fill,
                            Stroke::new(1.0, stroke_color),
                            StrokeKind::Inside,
                        );
                    }

                    if let (Some(a), Some(b)) = (view.ocr_drag_start, view.ocr_drag_current) {
                        let marquee = Rect::from_two_pos(a, b);
                        ui.painter().rect(
                            marquee,
                            CornerRadius::same(2),
                            palette.accent.gamma_multiply(0.18),
                            Stroke::new(1.5, palette.accent),
                            StrokeKind::Inside,
                        );
                    }

                    if response.drag_stopped_by(egui::PointerButton::Primary) {
                        if let (Some(a), Some(b)) =
                            (view.ocr_drag_start.take(), view.ocr_drag_current.take())
                        {
                            let ia = screen_to_img(a);
                            let ib = screen_to_img(b);
                            let hits = crate::ocr::hit::hit_rect(
                                &doc.spans,
                                crate::ocr::hit::Rect {
                                    x: ia.0.min(ib.0),
                                    y: ia.1.min(ib.1),
                                    width: (ib.0 - ia.0).abs(),
                                    height: (ib.1 - ia.1).abs(),
                                },
                            );
                            if !hits.is_empty() {
                                let text = crate::ocr::hit::join_spans(&doc.spans, &hits);
                                if !text.trim().is_empty() {
                                    view.ocr_selected_indices = hits;
                                    commands.push(PinCommand::CopyOcrText(text));
                                }
                            }
                        }
                    } else if response.clicked() {
                        view.ocr_drag_start = None;
                        view.ocr_drag_current = None;
                        if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                            let (ix, iy) = screen_to_img(pos);
                            if let Some(idx) = crate::ocr::hit::hit_point(&doc.spans, ix, iy) {
                                let text = doc.spans[idx].text.clone();
                                if !text.trim().is_empty() {
                                    view.ocr_selected_indices = vec![idx];
                                    commands.push(PinCommand::CopyOcrText(text));
                                }
                            }
                        }
                    }
                }

                // 顶部轻量提示胶囊（识别中 / 划词复制提示 + 退出取字按钮）
                let banner_text = if view.ocr_loading {
                    i18n::t("pin.ocr.running")
                } else {
                    i18n::t("pin.ocr.hint")
                };
                egui::Area::new(Id::unique(("pin-ocr-banner", view.state.label.as_str())))
                    .order(Order::Foreground)
                    .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -EDGE_MARGIN))
                    .show(ui.ctx(), |ui| {
                        design::floating_island(ui)
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(Margin::symmetric(10, 5))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(
                                        RichText::new(banner_text)
                                            .size(11.5)
                                            .color(palette.ink),
                                    );
                                    if !view.ocr_loading {
                                        if let Some(full) = view
                                            .ocr_doc
                                            .as_ref()
                                            .map(|d| d.full_text.clone())
                                            .filter(|t| !t.trim().is_empty())
                                        {
                                            if ui
                                                .small_button(i18n::t("preview.ocr_panel.copy_all"))
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                commands.push(PinCommand::CopyOcrText(full));
                                            }
                                        }
                                    }
                                    if ui
                                        .small_button(i18n::t("pin.menu.ocr_exit"))
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        view.exit_in_place_ocr();
                                    }
                                });
                            });
                    });
            } else if view.color_picker_active && !view.state.collapsed {
                if response.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
                }
                let sampled = pointer_hover
                    .filter(|pos| rect.contains(*pos))
                    .and_then(|pos| {
                        view.source_frame
                            .as_ref()
                            .and_then(|frame| sample_pin_pixel(frame, rect, pos))
                            .map(|(coord, pixel)| (pos, coord, pixel))
                    });
                if let Some((pos, coord, pixel)) = sampled {
                    let formatted = composer::format_color(pixel, view.color_format);
                    if let Some(frame) = view.source_frame.as_ref() {
                        paint_color_picker_hud(
                            ui,
                            rect,
                            frame,
                            pos,
                            coord,
                            pixel,
                            view.color_format,
                            &formatted,
                            palette,
                        );
                    }
                    if response.clicked() {
                        view.color_picker_active = false;
                        view.last_picked_color = Some(formatted.clone());
                        view.dirty = true;
                        commands.push(PinCommand::CopyColor(formatted));
                    }
                } else if response.clicked() {
                    // 未采样到像素时兜底从交互点尝试采样。
                    let fallback = ui
                        .input(|input| input.pointer.interact_pos())
                        .and_then(|pos| {
                            view.source_frame
                                .as_ref()
                                .and_then(|frame| sample_pin_pixel(frame, rect, pos))
                        });
                    if let Some((_, pixel)) = fallback {
                        let formatted = composer::format_color(pixel, view.color_format);
                        view.color_picker_active = false;
                        view.last_picked_color = Some(formatted.clone());
                        view.dirty = true;
                        commands.push(PinCommand::CopyColor(formatted));
                    }
                }
            } else if !view.state.locked {
                // Alt+拖动直接向外部应用发起系统原生文件拖出（无需点开右键菜单）。
                // 普通拖动则等 egui 判定为拖动后再交给系统移动循环，保留双击交互。
                if !handle_claimed && response.drag_started_by(egui::PointerButton::Primary) {
                    if ui.input(|input| input.modifiers.alt) {
                        commands.push(PinCommand::DragOut);
                    } else {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                }
                if response.double_clicked() && !handle_claimed {
                    if ui.input(|input| input.modifiers.shift) {
                        commands.push(PinCommand::ToggleThumbnail);
                    } else {
                        let action = match view.options.double_click_action {
                            PinDoubleClickAction::Close => PinCommand::Close,
                            PinDoubleClickAction::ToggleThumbnail => PinCommand::ToggleThumbnail,
                            PinDoubleClickAction::Copy => PinCommand::Copy,
                            PinDoubleClickAction::Annotate => PinCommand::Annotate,
                        };
                        commands.push(action);
                    }
                }
                if response.hovered() && !handle_claimed {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                }
            }

            if response.secondary_clicked() {
                view.color_picker_active = false;
                let click_pos = ui
                    .input(|input| input.pointer.interact_pos())
                    .unwrap_or(rect.center());
                if needs_external_menu(rect) {
                    view.menu_open = false;
                    commands.push(PinCommand::OpenExternalMenu {
                        local_pos: click_pos,
                    });
                } else {
                    view.menu_open = true;
                    view.menu_pos = Some(click_pos);
                    opened_menu = true;
                    view.dirty = true;
                }
            }

            if handle_enabled {
                let hover_on_handle = pointer_hover.is_some_and(|pos| handle.contains(pos));
                let dragging_handle = view.resizing_handle;
                if hover_on_handle || dragging_handle {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
                }
                if dragging_handle {
                    let delta = ui.input(|input| input.pointer.delta());
                    if delta.length_sq() > 0.0 {
                        let (target_w, target_h) = crate::pin::aspect_locked_size(
                            view.state.logical_width,
                            view.state.logical_height,
                            view.state.window_width,
                            view.state.window_height,
                            (view.state.window_width + f64::from(delta.x)).max(1.0),
                            (view.state.window_height + f64::from(delta.y)).max(1.0),
                        );
                        let next_pct = (target_w
                            / view.state.logical_width.max(f64::EPSILON)
                            * 100.0)
                            .round() as i32;
                        view.show_zoom_badge(next_pct);
                        commands.push(PinCommand::Resize {
                            size: Vec2::new(target_w as f32, target_h as f32),
                        });
                    }
                }
            }

            // 滚轮缩放（向上放大、向下缩小）与平滑透明度调节（Ctrl/Cmd + 滚轮，对齐 Snipaste/PixPin）。
            if let Some(pointer) = pointer_hover {
                if rect.contains(pointer) && !view.menu_open {
                    if view
                        .wheel_at
                        .is_some_and(|seen| seen.elapsed() > WHEEL_IDLE)
                    {
                        view.wheel = 0.0;
                        view.wheel_at = None;
                    }
                    let delta = ui.input(|input| input.smooth_scroll_delta.y);
                    let opacity_mod =
                        ui.input(|input| input.modifiers.command || input.modifiers.ctrl);
                    if delta != 0.0 {
                        view.wheel += delta;
                        view.wheel_at = Some(Instant::now());
                        if opacity_mod {
                            let mut projected_opacity = view.state.opacity;
                            while view.wheel.abs() >= WHEEL_STEP {
                                let increase = view.wheel > 0.0;
                                view.wheel -= view.wheel.signum() * WHEEL_STEP;
                                let step = if increase { 0.05 } else { -0.05 };
                                projected_opacity = ((projected_opacity + step) * 20.0).round()
                                    / 20.0;
                                projected_opacity =
                                    projected_opacity.clamp(crate::pin::MIN_OPACITY, 1.0);
                                view.show_opacity_badge(projected_opacity);
                                commands.push(PinCommand::SetOpacity(projected_opacity));
                            }
                        } else if !view.state.collapsed && !view.state.locked {
                            let mut projected_zoom = view.zoom_percent() / 100.0;
                            while view.wheel.abs() >= WHEEL_STEP {
                                // R4: 统一为向上滚动（delta > 0）放大、向下滚动（delta < 0）缩小。
                                let zoom_in = view.wheel > 0.0;
                                view.wheel -= view.wheel.signum() * WHEEL_STEP;
                                projected_zoom = if zoom_in {
                                    projected_zoom * ZOOM_STEP_FACTOR
                                } else {
                                    projected_zoom / ZOOM_STEP_FACTOR
                                }
                                .clamp(crate::pin::MIN_ZOOM, crate::pin::MAX_ZOOM);
                                view.show_zoom_badge((projected_zoom * 100.0).round() as i32);
                                commands.push(PinCommand::Zoom {
                                    zoom_in,
                                    anchor: pointer - rect.min,
                                });
                            }
                        } else {
                            view.wheel = 0.0;
                        }
                    }
                }
            }

            // 悬停渐显/移出隐去的胶囊工具条；折叠态与取色态隐藏，键盘聚焦工具条时保持可见。
            let pointer_inside = pointer_hover.is_some_and(|pos| rect.contains(pos));
            let want_toolbar = !view.menu_open
                && !view.state.collapsed
                && !view.color_picker_active
                && (pointer_inside || view.hover_pinned || view.toolbar_focused);
            let toolbar_alpha = ui.ctx().animate_bool_with_time(
                Id::unique(("pin-toolbar-alpha", view.state.label.as_str())),
                want_toolbar,
                0.14,
            );

            if toolbar_alpha > 0.01 && rect.width() >= 48.0 && rect.height() >= 42.0 {
                if !view.state.locked {
                    paint_resize_cue(ui, rect, palette, toolbar_alpha);
                }
                let (tb_rect, tb_focused) = toolbar_ui(ui, view, toolbar_alpha, &mut commands);
                toolbar_rect = tb_rect;
                view.toolbar_focused = tb_focused;
            } else {
                view.toolbar_focused = false;
            }

            state_badges_ui(ui, view, toolbar_alpha);

            if view.menu_open {
                menu_rect = menu_ui(ui, view, &mut commands);
            }
            badge_ui(ui, view);
            notice_ui(ui, view);
            view.focused = ui.ctx().memory(|memory| memory.focused());
        });

    // 点击菜单与工具条之外关闭菜单；打开菜单的当帧不判外点，避免刚打开
    // 就被同一次点击关掉。
    if view.menu_open && !opened_menu {
        let pressed = root.input(|input| input.pointer.any_pressed());
        let pointer = root.input(|input| input.pointer.interact_pos());
        if pressed
            && pointer.is_some_and(|position| {
                !menu_rect.contains(position) && !toolbar_rect.contains(position)
            })
        {
            view.menu_open = false;
            view.drag_out = DragOutState::default();
            view.dirty = true;
        }
    }
    // 小窗里菜单可能超出屏幕：夹回可见区域，避免按钮点不到。
    if let Some(position) = view.menu_pos {
        if !screen.contains(position) {
            view.menu_pos = Some(Pos2::new(
                position
                    .x
                    .clamp(screen.left() + EDGE_MARGIN, screen.right() - EDGE_MARGIN),
                position
                    .y
                    .clamp(screen.top() + EDGE_MARGIN, screen.bottom() - EDGE_MARGIN),
            ));
        }
    }

    if commands.is_empty() {
        PinOutcome::None
    } else {
        PinOutcome::Commands(commands)
    }
}

/// 像素清晰模式高倍率（单像素 >= 4px）下绘制克制像素网格线，仅绘制可见裁切范围内的线条。
fn paint_pixel_grid(ui: &Ui, rect: Rect, frame: &CaptureFrame, opacity: f32) {
    if frame.width == 0 || frame.height == 0 {
        return;
    }
    let cell_w = rect.width() / frame.width as f32;
    let cell_h = rect.height() / frame.height as f32;
    if cell_w < 4.0 || cell_h < 4.0 {
        return;
    }
    let vis = ui.clip_rect().intersect(rect);
    if !vis.is_positive() {
        return;
    }
    let col_start = (((vis.left() - rect.left()) / cell_w).floor() as i64).clamp(1, frame.width as i64) as u32;
    let col_end = (((vis.right() - rect.left()) / cell_w).ceil() as i64).clamp(1, frame.width as i64) as u32;
    let row_start = (((vis.top() - rect.top()) / cell_h).floor() as i64).clamp(1, frame.height as i64) as u32;
    let row_end = (((vis.bottom() - rect.top()) / cell_h).ceil() as i64).clamp(1, frame.height as i64) as u32;
    let alpha = (36.0 * opacity).round().clamp(6.0, 48.0) as u8;
    let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(128, 128, 128, alpha));
    let painter = ui.painter().with_clip_rect(vis);
    for col in col_start..col_end {
        let x = rect.left() + col as f32 * cell_w;
        painter.line_segment([Pos2::new(x, vis.top()), Pos2::new(x, vis.bottom())], stroke);
    }
    for row in row_start..row_end {
        let y = rect.top() + row as f32 * cell_h;
        painter.line_segment([Pos2::new(vis.left(), y), Pos2::new(vis.right(), y)], stroke);
    }
}

/// 自适应双层细描边：外层半透明暗线 + 内层半透明亮线（编组/穿透/锁定用语义色区分），
/// 保证亮/暗贴图在任意壁纸下都有清晰边界，并随透明表面同步缩放边框不透明度。
fn paint_pin_border(ui: &Ui, rect: Rect, palette: Palette, state: &PinState, opacity: f32) {
    let outer = if state.click_through {
        palette.warning.gamma_multiply(0.9 * opacity)
    } else if state.locked {
        palette.muted.gamma_multiply(0.9 * opacity)
    } else if state.grouped {
        palette.accent.gamma_multiply(0.9 * opacity)
    } else {
        Color32::from_black_alpha(
            (f32::from(if palette.is_dark { 150u8 } else { 115u8 }) * opacity).round() as u8,
        )
    };
    ui.painter()
        .rect_stroke(rect, 0.0, Stroke::new(1.0, outer), StrokeKind::Inside);
    if rect.width() > 3.0 && rect.height() > 3.0 {
        let inner = if state.click_through {
            palette.warning_soft.gamma_multiply(0.75 * opacity)
        } else if state.grouped {
            palette.accent_soft.gamma_multiply(0.75 * opacity)
        } else {
            Color32::from_white_alpha(
                (f32::from(if palette.is_dark { 75u8 } else { 115u8 }) * opacity).round() as u8,
            )
        };
        ui.painter().rect_stroke(
            rect.shrink(1.0),
            0.0,
            Stroke::new(1.0, inner),
            StrokeKind::Inside,
        );
    }
}

/// 缩略图折叠态角落微标：表明当前为 64×64 缩略图，可 `Shift+双击` 还原。
fn paint_collapsed_indicator(ui: &Ui, rect: Rect, palette: Palette) {
    let badge = Rect::from_min_max(
        Pos2::new(rect.right() - 18.0, rect.bottom() - 18.0),
        Pos2::new(rect.right() - 4.0, rect.bottom() - 4.0),
    );
    ui.painter().rect(
        badge,
        CornerRadius::same(4),
        palette.elevated.gamma_multiply(0.92),
        Stroke::new(1.0, palette.accent.gamma_multiply(0.85)),
        StrokeKind::Inside,
    );
    design::paint(ui, "full", badge.center(), Vec2::splat(10.0), palette.accent);
}

/// 贴图取色浮标与局部像素放大镜（R5）：展示 11×11 像素网格放大镜、中心像素准星、
/// 色块、当前格式色值（HEX/RGB/HSL）、像素坐标与快捷提示。
#[allow(clippy::too_many_arguments)]
fn paint_color_picker_hud(
    ui: &Ui,
    rect: Rect,
    frame: &CaptureFrame,
    pointer: Pos2,
    coord: (i32, i32),
    pixel: [u8; 4],
    format: ColorFormat,
    formatted: &str,
    palette: Palette,
) {
    let swatch = Color32::from_rgb(pixel[0], pixel[1], pixel[2]);
    // 在指针处画克制的十字准星，便于对准单个像素。
    let cross_outer = Color32::from_black_alpha(180);
    let cross_inner = Color32::from_white_alpha(230);
    for (stroke_w, color) in [(3.0, cross_outer), (1.2, cross_inner)] {
        ui.painter().line_segment(
            [pointer + Vec2::new(-7.0, 0.0), pointer + Vec2::new(-2.0, 0.0)],
            Stroke::new(stroke_w, color),
        );
        ui.painter().line_segment(
            [pointer + Vec2::new(2.0, 0.0), pointer + Vec2::new(7.0, 0.0)],
            Stroke::new(stroke_w, color),
        );
        ui.painter().line_segment(
            [pointer + Vec2::new(0.0, -7.0), pointer + Vec2::new(0.0, -2.0)],
            Stroke::new(stroke_w, color),
        );
        ui.painter().line_segment(
            [pointer + Vec2::new(0.0, 2.0), pointer + Vec2::new(0.0, 7.0)],
            Stroke::new(stroke_w, color),
        );
    }

    // 局部像素放大镜（11×11 采样格，每格 9px = 99×99）：自动避开边界。
    const LOUPE_RADIUS: i32 = 5;
    const LOUPE_CELLS: i32 = LOUPE_RADIUS * 2 + 1;
    const CELL_PX: f32 = 9.0;
    let loupe_side = LOUPE_CELLS as f32 * CELL_PX;
    if rect.width() >= loupe_side + 24.0 && rect.height() >= loupe_side + 56.0 {
        let gap = 16.0;
        let lx = if pointer.x + gap + loupe_side <= rect.right() - EDGE_MARGIN {
            pointer.x + gap
        } else {
            (pointer.x - gap - loupe_side).max(rect.left() + EDGE_MARGIN)
        };
        let ly = if pointer.y + gap + loupe_side <= rect.bottom() - 48.0 {
            pointer.y + gap
        } else {
            (pointer.y - gap - loupe_side).max(rect.top() + EDGE_MARGIN)
        };
        let loupe_rect = Rect::from_min_size(Pos2::new(lx, ly), Vec2::splat(loupe_side));
        let painter = ui.painter();
        painter.rect_filled(
            loupe_rect.expand(2.0),
            CornerRadius::same(8),
            palette.elevated.gamma_multiply(0.95),
        );
        for dy in -LOUPE_RADIUS..=LOUPE_RADIUS {
            for dx in -LOUPE_RADIUS..=LOUPE_RADIUS {
                let sx = coord.0 + dx;
                let sy = coord.1 + dy;
                let cell_color = if sx >= 0
                    && sy >= 0
                    && sx < frame.width as i32
                    && sy < frame.height as i32
                {
                    let px = composer::sample_pixel(frame, sx, sy);
                    Color32::from_rgb(px[0], px[1], px[2])
                } else {
                    palette.panel
                };
                let cell_min = Pos2::new(
                    loupe_rect.left() + (dx + LOUPE_RADIUS) as f32 * CELL_PX,
                    loupe_rect.top() + (dy + LOUPE_RADIUS) as f32 * CELL_PX,
                );
                let cell_rect = Rect::from_min_size(cell_min, Vec2::splat(CELL_PX));
                painter.rect_filled(cell_rect, 0.0, cell_color);
                painter.rect_stroke(
                    cell_rect,
                    0.0,
                    Stroke::new(0.5, Color32::from_black_alpha(36)),
                    StrokeKind::Inside,
                );
            }
        }
        // 高亮中心采样像素格
        let center_min = Pos2::new(
            loupe_rect.left() + LOUPE_RADIUS as f32 * CELL_PX,
            loupe_rect.top() + LOUPE_RADIUS as f32 * CELL_PX,
        );
        let center_cell = Rect::from_min_size(center_min, Vec2::splat(CELL_PX));
        painter.rect_stroke(
            center_cell,
            0.0,
            Stroke::new(2.0, Color32::WHITE),
            StrokeKind::Outside,
        );
        painter.rect_stroke(
            center_cell,
            0.0,
            Stroke::new(1.0, palette.accent),
            StrokeKind::Inside,
        );
        painter.rect_stroke(
            loupe_rect.expand(2.0),
            CornerRadius::same(8),
            Stroke::new(1.2, palette.accent.gamma_multiply(0.8)),
            StrokeKind::Inside,
        );
    }

    // 浮标优先置于贴图底边或顶边（避开指针所在半区）。
    let place_top = pointer.y > rect.center().y;
    let anchor = if place_top {
        Align2::CENTER_TOP
    } else {
        Align2::CENTER_BOTTOM
    };
    let offset = if place_top {
        Vec2::new(0.0, EDGE_MARGIN)
    } else {
        Vec2::new(0.0, -EDGE_MARGIN)
    };
    let max_w = (rect.width() - EDGE_MARGIN * 2.0).max(96.0);
    let readout = format!("{formatted}  ({}, {})", coord.0, coord.1);
    let fmt_tag = format.label();
    let show_hint = rect.width() >= 210.0 && rect.height() >= 90.0;
    egui::Area::new(Id::unique(("pin-color-hud", format as u8)))
        .anchor(anchor, offset)
        .order(Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            Frame::new()
                .fill(palette.elevated.gamma_multiply(0.95))
                .stroke(Stroke::new(1.0, palette.accent.gamma_multiply(0.6)))
                .corner_radius(CornerRadius::same(10))
                .shadow(palette.floating_shadow())
                .inner_margin(Margin::symmetric(8, 5))
                .show(ui, |ui| {
                    ui.set_max_width(max_w);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let (swatch_rect, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
                        ui.painter().rect(
                            swatch_rect,
                            CornerRadius::same(4),
                            swatch,
                            Stroke::new(1.0, palette.line_strong),
                            StrokeKind::Inside,
                        );
                        ui.label(
                            RichText::new(readout)
                                .font(FontId::monospace(11.5))
                                .strong()
                                .color(palette.ink),
                        );
                        ui.label(
                            RichText::new(fmt_tag)
                                .font(FontId::monospace(10.5))
                                .color(palette.accent),
                        );
                    });
                    if show_hint {
                        ui.label(
                            RichText::new(i18n::t("pin.color_picker.hint"))
                                .size(10.5)
                                .color(palette.muted),
                        );
                    }
                });
        });
}

/// 悬停时在右下角绘制克制的缩放手柄斜线提示。
fn paint_resize_cue(ui: &Ui, rect: Rect, palette: Palette, alpha: f32) {
    let color = palette.ink.gamma_multiply(0.45 * alpha);
    let shadow = Color32::from_black_alpha((90.0 * alpha).round() as u8);
    for offset in [4.0f32, 8.0] {
        let p1 = Pos2::new(rect.right() - offset - 3.0, rect.bottom() - 3.0);
        let p2 = Pos2::new(rect.right() - 3.0, rect.bottom() - offset - 3.0);
        ui.painter().line_segment(
            [p1 + Vec2::splat(0.7), p2 + Vec2::splat(0.7)],
            Stroke::new(1.2, shadow),
        );
        ui.painter().line_segment([p1, p2], Stroke::new(1.2, color));
    }
}

/// 左上角状态标识：仅点击穿透保留强警示角标（穿透窗收不到悬停），锁定与编组在悬停/菜单时以极简无框文本提示，避免多枚胶囊堆砌。
fn state_badges_ui(ui: &mut Ui, view: &PinView, toolbar_alpha: f32) {
    let show_click_through = view.state.click_through;
    let show_locked = view.state.locked && (toolbar_alpha > 0.01 || view.menu_open);
    let show_grouped = view.state.grouped && (toolbar_alpha > 0.01 || view.menu_open);
    if !show_click_through && !show_locked && !show_grouped {
        return;
    }
    let screen = ui.ctx().content_rect();
    if screen.width() < 96.0 || screen.height() < 48.0 {
        return;
    }
    egui::Area::new(Id::unique(("pin-state-badges", view.state.label.as_str())))
        .anchor(Align2::LEFT_TOP, Vec2::new(EDGE_MARGIN, EDGE_MARGIN))
        .order(Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if show_click_through {
                    design::status_badge(
                        ui,
                        &i18n::t("pin.badge.click_through"),
                        BadgeTone::Warning,
                    );
                }
                if show_locked || show_grouped {
                    let alpha = if view.menu_open { 1.0 } else { toolbar_alpha };
                    ui.multiply_opacity(alpha);
                    let palette = Palette::from_ui(ui);
                    Frame::new()
                        .fill(palette.elevated.gamma_multiply(0.84))
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(7, 3))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                if show_locked {
                                    ui.label(
                                        RichText::new(i18n::t("pin.badge.locked"))
                                            .size(11.0)
                                            .color(palette.muted),
                                    );
                                }
                                if show_locked && show_grouped {
                                    ui.label(
                                        RichText::new("·").size(11.0).color(palette.muted),
                                    );
                                }
                                if show_grouped {
                                    let text = match view.state.group_number {
                                        Some(num) => {
                                            format!("{} #{num}", i18n::t("pin.badge.grouped"))
                                        }
                                        None => i18n::t("pin.badge.grouped"),
                                    };
                                    ui.label(
                                        RichText::new(text).size(11.0).color(palette.accent),
                                    );
                                }
                            });
                        });
                }
            });
        });
}

fn toolbar_ui(
    ui: &mut Ui,
    view: &mut PinView,
    alpha: f32,
    commands: &mut Vec<PinCommand>,
) -> (Rect, bool) {
    let screen = ui.ctx().content_rect();
    let max_width = (screen.width() - EDGE_MARGIN * 2.0).max(36.0);
    let palette = Palette::from_ui(ui);
    let mut rect = Rect::NOTHING;
    let mut any_focused = false;
    let mut track = |response: &egui::Response| {
        if response.has_focus() {
            any_focused = true;
        }
    };
    egui::Area::new(Id::unique(("pin-toolbar", view.state.label.as_str())))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE_MARGIN, EDGE_MARGIN))
        .order(Order::Foreground)
        .show(ui.ctx(), |ui| {
            ui.multiply_opacity(alpha);
            let capsule = Frame::new()
                .fill(palette.elevated.gamma_multiply(0.94))
                .stroke(Stroke::new(1.0, palette.line_strong))
                .corner_radius(CornerRadius::same(18))
                .shadow(palette.floating_shadow())
                .inner_margin(Margin::symmetric(6, 4));
            capsule.show(ui, |ui| {
                ui.set_max_width(max_width);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                    let copy_tip = if view.state.copy_kind == PinCopyKind::Text {
                        "pin.toolbar.copy_text_title"
                    } else {
                        "pin.toolbar.copy_title"
                    };

                    // 悬停胶囊精简为复制 / 保存 / 标注 / 更多 / 关闭 5 项高频动作，窄贴图按宽逐步收拢。
                    if max_width >= 184.0 {
                        let copy = design::icon_button_with_tip(
                            ui,
                            "copy",
                            &i18n::t("pin.toolbar.copy"),
                            &i18n::t(copy_tip),
                        );
                        track(&copy);
                        if copy.clicked() {
                            commands.push(PinCommand::Copy);
                        }

                        let save = design::icon_button_with_tip(
                            ui,
                            "save",
                            &i18n::t("pin.toolbar.save"),
                            &i18n::t("pin.toolbar.save_title"),
                        );
                        track(&save);
                        if save.clicked() {
                            commands.push(PinCommand::Save);
                        }

                        let annotate = design::icon_button_with_tip(
                            ui,
                            "edit",
                            &i18n::t("pin.toolbar.annotate"),
                            &i18n::t("pin.toolbar.annotate_title"),
                        );
                        track(&annotate);
                        if annotate.clicked() {
                            commands.push(PinCommand::Annotate);
                        }
                    } else if max_width >= 120.0 {
                        let copy = design::icon_button_with_tip(
                            ui,
                            "copy",
                            &i18n::t("pin.toolbar.copy"),
                            &i18n::t(copy_tip),
                        );
                        track(&copy);
                        if copy.clicked() {
                            commands.push(PinCommand::Copy);
                        }
                    }

                    let more = design::icon_button_with_tip(
                        ui,
                        "more",
                        &i18n::t("pin.toolbar.more"),
                        &i18n::t("pin.menu_label"),
                    );
                    track(&more);
                    if more.clicked() {
                        if needs_external_menu(screen) {
                            commands.push(PinCommand::OpenExternalMenu {
                                local_pos: more.rect.left_bottom(),
                            });
                        } else {
                            view.open_menu();
                            view.menu_pos = None;
                        }
                    }

                    if max_width >= 84.0 {
                        // R6: 工具栏关闭按钮默认仅关闭当前单张贴图，防止误关整组。
                        let close_tip = i18n::t("pin.toolbar.close_title");
                        let close = design::icon_button_with_tip(
                            ui,
                            "close",
                            &i18n::t("pin.toolbar.close"),
                            &close_tip,
                        );
                        track(&close);
                        if close.clicked() {
                            commands.push(PinCommand::Close);
                        }
                    }
                });
            });
            rect = ui.min_rect();
        });
    (rect, any_focused)
}

fn menu_ui(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) -> Rect {
    let screen = ui.ctx().content_rect();
    let columns = screen.height() < 640.0 && screen.width() >= 300.0;
    let width = (screen.width() - EDGE_MARGIN * 2.0 - 14.0)
        .clamp(70.0, if columns { 476.0 } else { 244.0 });
    let position = view.menu_pos.unwrap_or_else(|| {
        Pos2::new(
            screen.right() - width - 14.0 - EDGE_MARGIN,
            screen.top() + EDGE_MARGIN,
        )
    });
    view.menu_pos = Some(position);
    let mut rect = Rect::NOTHING;
    let before = commands.len();
    let mut drag_out = view.drag_out;
    let menu_ctx = MenuContext::from_pin(view);
    let show_opacity_header = screen.height() >= 340.0;
    egui::Area::new(Id::unique(("pin-menu", view.state.label.as_str())))
        .order(Order::Foreground)
        .fixed_pos(position)
        .show(ui.ctx(), |ui| {
            design::floating_island(ui).inner_margin(6).show(ui, |ui| {
                ui.set_width(width);
                let compact_cols = columns && screen.height() < 420.0;
                let col_row_h = if compact_cols { 20.0 } else { 23.0 };
                ui.spacing_mut().item_spacing.y = if compact_cols { 1.0 } else { 2.0 };
                egui::ScrollArea::vertical()
                    .max_height((screen.height() - EDGE_MARGIN * 2.0 - 14.0).max(40.0))
                    .show(ui, |ui| {
                        if columns {
                            ui.columns(2, |cols| {
                                output_actions(
                                    &mut cols[0],
                                    &menu_ctx,
                                    &mut drag_out,
                                    commands,
                                    col_row_h,
                                );
                                cols[0].separator();
                                transform_actions(&mut cols[0], &menu_ctx, commands, col_row_h);
                                if menu_ctx.state.source_kind == PinSourceKind::Text {
                                    text_style_choices_ui(&mut cols[0], &menu_ctx, commands);
                                }
                                window_actions(&mut cols[1], &menu_ctx, commands, col_row_h);
                                opacity_choices_ui(
                                    &mut cols[1],
                                    &menu_ctx,
                                    show_opacity_header,
                                    commands,
                                );
                            });
                        } else {
                            output_actions(ui, &menu_ctx, &mut drag_out, commands, 25.0);
                            ui.separator();
                            transform_actions(ui, &menu_ctx, commands, 25.0);
                            if menu_ctx.state.source_kind == PinSourceKind::Text {
                                text_style_choices_ui(ui, &menu_ctx, commands);
                            }
                            opacity_choices_ui(ui, &menu_ctx, show_opacity_header, commands);
                            ui.separator();
                            window_actions(ui, &menu_ctx, commands, 25.0);
                        }
                    });
            });
            rect = ui.min_rect();
        });
    view.drag_out = drag_out;
    // 菜单超出窗口时整体往回挪；下一帧按新位置绘制。
    let overflow_x = (rect.right() - screen.right() + EDGE_MARGIN).max(0.0);
    let overflow_y = (rect.bottom() - screen.bottom() + EDGE_MARGIN).max(0.0);
    if overflow_x > 0.0 || overflow_y > 0.0 {
        view.menu_pos = Some(Pos2::new(
            (position.x - overflow_x).max(screen.left() + EDGE_MARGIN),
            (position.y - overflow_y).max(screen.top() + EDGE_MARGIN),
        ));
        view.dirty = true;
    }
    // 选中任意菜单项后关闭菜单；命令由运行时执行。
    if commands.len() > before {
        for cmd in &commands[before..] {
            match cmd {
                PinCommand::ResetZoom => view.show_zoom_badge(100),
                PinCommand::SetOpacity(step) => view.show_opacity_badge(*step),
                _ => {}
            }
        }
        view.menu_open = false;
        view.drag_out = DragOutState::default();
        view.dirty = true;
    }
    rect
}

/// 分组 1：输出、离线识别、取色与再标注。
fn output_actions(
    ui: &mut Ui,
    ctx: &MenuContext<'_>,
    drag_out: &mut DragOutState,
    commands: &mut Vec<PinCommand>,
    row_height: f32,
) {
    let copy_text = ctx.state.copy_kind == PinCopyKind::Text;
    menu_button(
        ui,
        &i18n::t(if copy_text {
            "pin.menu.copy_text"
        } else {
            "pin.menu.copy"
        }),
        true,
        None,
        row_height,
        PinCommand::Copy,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.copy_file"),
        true,
        None,
        row_height,
        PinCommand::CopyFile,
        commands,
    );
    menu_drag_out_button(ui, row_height, drag_out, commands);
    menu_button(
        ui,
        &i18n::t("pin.menu.save"),
        true,
        None,
        row_height,
        PinCommand::Save,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.quick_save"),
        true,
        None,
        row_height,
        PinCommand::QuickSave,
        commands,
    );
    let ocr_label = i18n::t(if ctx.ocr_active {
        "pin.menu.ocr_exit"
    } else {
        "pin.menu.ocr"
    });
    menu_button(
        ui,
        &ocr_label,
        !ctx.state.collapsed,
        None,
        row_height,
        PinCommand::Ocr,
        commands,
    );
    let picker_label = i18n::t(if ctx.color_picker_active {
        "pin.menu.color_picker_off"
    } else {
        "pin.menu.color_picker"
    });
    menu_button(
        ui,
        &picker_label,
        !ctx.state.collapsed,
        None,
        row_height,
        PinCommand::ToggleColorPicker,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.annotate"),
        true,
        None,
        row_height,
        PinCommand::Annotate,
        commands,
    );
}

/// 分组 2：变换、像素清晰模式、缩略图折叠与缩放重置。
fn transform_actions(
    ui: &mut Ui,
    ctx: &MenuContext<'_>,
    commands: &mut Vec<PinCommand>,
    row_height: f32,
) {
    menu_button(
        ui,
        &i18n::t("pin.menu.rotate"),
        true,
        None,
        row_height,
        PinCommand::Rotate,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.rotate_ccw"),
        true,
        None,
        row_height,
        PinCommand::RotateCcw,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.flip_h"),
        true,
        None,
        row_height,
        PinCommand::FlipHorizontal,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.flip_v"),
        true,
        None,
        row_height,
        PinCommand::FlipVertical,
        commands,
    );
    let pixel_label = i18n::t(if ctx.effective_nearest {
        "pin.menu.pixel_grid_off"
    } else {
        "pin.menu.pixel_grid_on"
    });
    menu_button(
        ui,
        &pixel_label,
        !ctx.state.collapsed,
        None,
        row_height,
        PinCommand::TogglePixelGrid,
        commands,
    );
    let thumb_label = i18n::t(if ctx.state.collapsed {
        "pin.menu.expand"
    } else {
        "pin.menu.collapse"
    });
    menu_button(
        ui,
        &thumb_label,
        true,
        None,
        row_height,
        PinCommand::ToggleThumbnail,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.reset"),
        !ctx.is_default_zoom && !ctx.state.locked,
        None,
        row_height,
        PinCommand::ResetZoom,
        commands,
    );
}

/// 文本贴图卡片样式切换（浅色/深色主题 + 紧凑/标准/大号字号）。
fn text_style_choices_ui(
    ui: &mut Ui,
    ctx: &MenuContext<'_>,
    commands: &mut Vec<PinCommand>,
) {
    let palette = Palette::from_ui(ui);
    ui.separator();
    ui.label(
        RichText::new(i18n::t("pin.menu.text_style"))
            .small()
            .color(palette.muted),
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        for (theme, key) in [
            (PinTextTheme::Light, "pin.text_theme.light"),
            (PinTextTheme::Dark, "pin.text_theme.dark"),
        ] {
            let active = ctx.state.text_theme == theme;
            let btn = ui
                .add(
                    egui::Button::new(
                        RichText::new(i18n::t(key))
                            .size(11.5)
                            .color(if active { palette.accent } else { palette.ink }),
                    )
                    .fill(if active {
                        palette.accent_soft
                    } else {
                        Color32::TRANSPARENT
                    })
                    .corner_radius(CornerRadius::same(10))
                    .min_size(Vec2::new(42.0, 22.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            if btn.clicked() && !active {
                commands.push(PinCommand::SetTextTheme(theme));
            }
        }
        for (size, key) in [
            (PinTextSize::Compact, "pin.text_size.compact"),
            (PinTextSize::Normal, "pin.text_size.normal"),
            (PinTextSize::Large, "pin.text_size.large"),
        ] {
            let active = ctx.state.text_size == size;
            let btn = ui
                .add(
                    egui::Button::new(
                        RichText::new(i18n::t(key))
                            .size(11.5)
                            .color(if active { palette.accent } else { palette.ink }),
                    )
                    .fill(if active {
                        palette.accent_soft
                    } else {
                        Color32::TRANSPARENT
                    })
                    .corner_radius(CornerRadius::same(10))
                    .min_size(Vec2::new(36.0, 22.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            if btn.clicked() && !active {
                commands.push(PinCommand::SetTextSize(size));
            }
        }
    });
}

/// 分组 3：透明度档位胶囊（4 档紧凑单行排布，避免 25% 孤立折行）。
fn opacity_choices_ui(
    ui: &mut Ui,
    ctx: &MenuContext<'_>,
    show_header: bool,
    commands: &mut Vec<PinCommand>,
) {
    let palette = Palette::from_ui(ui);
    ui.separator();
    if show_header {
        ui.label(
            RichText::new(i18n::t("pin.menu.opacity"))
                .small()
                .color(palette.muted),
        );
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        for step in OPACITY_STEPS {
            let percent = (step * 100.0).round() as i32;
            let current = (ctx.state.opacity - step).abs() < 0.001;
            let label = format!("{percent}%");
            let fg = if current { palette.accent } else { palette.ink };
            let fill = if current {
                palette.accent_soft
            } else {
                Color32::TRANSPARENT
            };
            let response = ui
                .add(
                    egui::Button::new(RichText::new(&label).size(12.0).color(fg))
                        .fill(fill)
                        .corner_radius(CornerRadius::same(12))
                        .min_size(Vec2::new(44.0, 24.0)),
                )
                .on_hover_cursor(CursorIcon::PointingHand);
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::accesskit::Role::RadioButton,
                    ui.is_enabled(),
                    current,
                    label.clone(),
                )
            });
            if response.clicked() {
                commands.push(PinCommand::SetOpacity(step));
            }
        }
    });
}

/// 分组 4：锁定、点击穿透、灵活多组编组、恢复与关闭。
fn window_actions(
    ui: &mut Ui,
    ctx: &MenuContext<'_>,
    commands: &mut Vec<PinCommand>,
    row_height: f32,
) {
    let lock_label = i18n::t(if ctx.state.locked {
        "pin.menu.unlock"
    } else {
        "pin.menu.lock"
    });
    menu_button(
        ui,
        &lock_label,
        true,
        None,
        row_height,
        PinCommand::ToggleLock,
        commands,
    );

    let click_through_label = i18n::t(if ctx.state.click_through {
        "pin.menu.click_through_off"
    } else {
        "pin.menu.click_through"
    });
    menu_button(
        ui,
        &click_through_label,
        !ctx.click_through_blocked,
        ctx.click_through_disabled_reason.as_deref(),
        row_height,
        PinCommand::SetClickThrough(!ctx.state.click_through),
        commands,
    );

    if ctx.state.grouped {
        menu_button(
            ui,
            &i18n::t("pin.menu.hide_group"),
            true,
            None,
            row_height,
            PinCommand::ToggleGroupVisibility,
            commands,
        );
        menu_button(
            ui,
            &i18n::t("pin.menu.ungroup"),
            true,
            None,
            row_height,
            PinCommand::Ungroup,
            commands,
        );
    } else {
        let reason = (ctx.pin_count < 2).then(|| i18n::t("pin.error.group_need_two"));
        menu_button(
            ui,
            &i18n::t("pin.menu.group"),
            ctx.pin_count >= 2,
            reason.as_deref(),
            row_height,
            PinCommand::GroupAll,
            commands,
        );
    }

    // 选择性多组编组快捷胶囊（G1..G4）：可自由将不同贴图加入独立分组。
    if ctx.pin_count >= 2 || ctx.state.group.is_some() {
        let palette = Palette::from_ui(ui);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
            for num in 1..=4u32 {
                let active = ctx.state.group_number == Some(num);
                let label = format!("G{num}");
                let btn = ui
                    .add(
                        egui::Button::new(
                            RichText::new(&label)
                                .size(11.0)
                                .color(if active { palette.accent } else { palette.ink }),
                        )
                        .fill(if active {
                            palette.accent_soft
                        } else {
                            Color32::TRANSPARENT
                        })
                        .corner_radius(CornerRadius::same(10))
                        .min_size(Vec2::new(34.0, 22.0)),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text(i18n::tp(
                        "pin.menu.join_group",
                        &[("group", &num.to_string())],
                    ));
                if btn.clicked() {
                    commands.push(PinCommand::JoinGroup(num));
                }
            }
        });
    }

    if ctx.has_closed_pins {
        menu_button(
            ui,
            &i18n::t("pin.menu.restore_closed"),
            true,
            None,
            row_height,
            PinCommand::RestoreLastClosed,
            commands,
        );
    }

    // R6: 关闭已编组贴图默认仅关闭当前焦点单张，并额外提供独立的「关闭整组」菜单项。
    menu_button(
        ui,
        &i18n::t("pin.menu.close"),
        true,
        None,
        row_height,
        PinCommand::Close,
        commands,
    );
    if ctx.state.grouped {
        menu_button(
            ui,
            &i18n::t("pin.menu.close_group"),
            true,
            None,
            row_height,
            PinCommand::CloseGroup,
            commands,
        );
    }
}

/// 菜单内「拖出文件」行：视觉与 `design::nav_with_shortcut` 对齐，保留键盘焦点环与
/// AccessKit 按钮语义；使用 `Sense::click_and_drag()`，仅在主鼠标键按住拖动距离 >= 6px 时
/// 立即发射 `PinCommand::DragOut`（不响应松手后的 `clicked()`），确保跨平台原生文件拖放生效。
fn menu_drag_out_button(
    ui: &mut Ui,
    row_height: f32,
    drag_out: &mut DragOutState,
    commands: &mut Vec<PinCommand>,
) {
    const DRAG_OUT_THRESHOLD: f32 = 6.0;
    let label = i18n::t("pin.toolbar.drag_out");
    let (r, mut response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), row_height),
        Sense::click_and_drag(),
    );
    let enabled = ui.is_enabled();
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::accesskit::Role::Button, enabled, false, label.clone())
    });
    let palette = Palette::from_ui(ui);
    let dragging = enabled && response.dragged_by(egui::PointerButton::Primary);
    let hover_t = ui.ctx().animate_bool(
        response.id.with("hover"),
        enabled && (response.hovered() || dragging),
    );
    let fill = if hover_t > 0.0 {
        Color32::TRANSPARENT.lerp_to_gamma(palette.hover, hover_t)
    } else {
        Color32::TRANSPARENT
    };
    let stroke = if enabled && response.has_focus() {
        Stroke::new(1.5, palette.accent)
    } else {
        Stroke::NONE
    };
    ui.painter().rect(r, 9, fill, stroke, StrokeKind::Inside);
    let text = if !enabled {
        palette.muted.gamma_multiply(0.65)
    } else {
        palette.ink
    };
    let active = enabled && (response.hovered() || dragging);
    if r.width() < 70.0 {
        design::paint(ui, "export", r.center(), Vec2::splat(19.0), text);
    } else {
        design::paint(
            ui,
            "export",
            r.left_center() + Vec2::new(21.0, 0.0),
            Vec2::splat(18.0),
            if !enabled {
                palette.muted.gamma_multiply(0.55)
            } else if active {
                text
            } else {
                palette.muted
            },
        );
        let mut layout =
            egui::text::LayoutJob::simple_singleline(label, FontId::proportional(14.0), text);
        layout.wrap =
            egui::text::TextWrapping::truncate_at_width((r.width() - 40.0 - 6.0).max(1.0));
        let galley = ui.painter().layout_job(layout);
        ui.painter().galley(
            r.left_center() + Vec2::new(40.0, -galley.size().y * 0.5),
            galley,
            text,
        );
    }

    if enabled {
        if dragging {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        response = response
            .on_hover_cursor(if dragging {
                CursorIcon::Grabbing
            } else {
                CursorIcon::Grab
            })
            .on_hover_text(i18n::t("pin.toolbar.drag_out_title"));
        if response.drag_started_by(egui::PointerButton::Primary) {
            drag_out.origin = ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()));
            drag_out.triggered = false;
        }
        if dragging && ui.input(|i| i.pointer.primary_down()) && !drag_out.triggered {
            if let (Some(origin), Some(curr)) =
                (drag_out.origin, ui.input(|i| i.pointer.interact_pos()))
            {
                if origin.distance(curr) >= DRAG_OUT_THRESHOLD {
                    drag_out.triggered = true;
                    commands.push(PinCommand::DragOut);
                }
            }
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            drag_out.origin = None;
            drag_out.triggered = false;
        }
    }
}

fn menu_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    disabled_reason: Option<&str>,
    row_height: f32,
    command: PinCommand,
    commands: &mut Vec<PinCommand>,
) {
    let (icon, shortcut) = match command {
        PinCommand::Copy => (
            "copy",
            Some(if cfg!(target_os = "macos") {
                "⌘C"
            } else {
                "Ctrl+C"
            }),
        ),
        PinCommand::CopyFile => ("folder", None),
        PinCommand::Save => (
            "save",
            Some(if cfg!(target_os = "macos") {
                "⌘S"
            } else {
                "Ctrl+S"
            }),
        ),
        PinCommand::QuickSave => (
            "down",
            Some(if cfg!(target_os = "macos") {
                "⌘Shift+S"
            } else {
                "Ctrl+Shift+S"
            }),
        ),
        PinCommand::Ocr => ("ocr", Some("T")),
        PinCommand::ToggleColorPicker => ("eyedropper", Some("C")),
        PinCommand::ToggleThumbnail => ("crop", None),
        PinCommand::TogglePixelGrid => ("mosaic", Some("G")),
        PinCommand::ToggleLock => ("pin", Some("L")),
        PinCommand::RestoreLastClosed => ("undo", None),
        PinCommand::Rotate => ("right", Some("R")),
        PinCommand::RotateCcw => ("left", Some("Shift+R")),
        PinCommand::FlipHorizontal => ("flip-x", Some("H")),
        PinCommand::FlipVertical => ("flip-y", Some("V")),
        PinCommand::SetClickThrough(_) => ("cursor", None),
        PinCommand::GroupAll | PinCommand::Ungroup | PinCommand::ToggleGroupVisibility => {
            ("group", None)
        }
        PinCommand::Annotate => ("edit", None),
        PinCommand::ResetZoom => ("magnifier", Some("0")),
        PinCommand::Close => ("close", Some("Esc")),
        PinCommand::CloseGroup => ("close", None),
        _ => unreachable!("not a menu action"),
    };
    let mut response = ui
        .add_enabled_ui(enabled, |ui| {
            design::nav_with_shortcut(ui, icon, label, shortcut, false, row_height)
        })
        .inner;
    if let Some(reason) = disabled_reason {
        response = response.on_disabled_hover_text(reason);
    }
    if response.clicked() {
        // 菜单在闭包里拿不到 view，交给调用方下一帧收尾：这里先把命令
        // 记入列表，`pin_ui` 在菜单命中命令后关闭菜单。
        commands.push(command);
    }
}

/// 滚轮缩放与透明度变更时的短暂胶囊浮标（自动渐隐消失）。
fn badge_ui(ui: &mut Ui, view: &mut PinView) {
    let now = Instant::now();
    let Some(badge) = view.badge.as_ref() else {
        return;
    };
    if now >= badge.until {
        view.badge = None;
        view.dirty = true;
        return;
    }
    let remaining = badge.until.saturating_duration_since(now);
    let alpha = if remaining < BADGE_FADE {
        (remaining.as_secs_f32() / BADGE_FADE.as_secs_f32()).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let repaint = if remaining <= BADGE_FADE {
        Duration::from_millis(16).min(remaining)
    } else {
        remaining.saturating_sub(BADGE_FADE)
    };
    ui.ctx()
        .request_repaint_after(repaint.max(Duration::from_millis(1)));

    let palette = Palette::from_ui(ui);
    let text = badge.text.clone();
    egui::Area::new(Id::unique(("pin-hud-badge", view.state.label.as_str())))
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            ui.multiply_opacity(alpha);
            Frame::new()
                .fill(palette.elevated.gamma_multiply(0.92))
                .stroke(Stroke::new(1.0, palette.line_strong))
                .corner_radius(CornerRadius::same(16))
                .shadow(palette.floating_shadow())
                .inner_margin(Margin::symmetric(12, 6))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(text)
                            .font(FontId::monospace(13.0))
                            .strong()
                            .color(palette.ink),
                    );
                });
        });
}

fn notice_ui(ui: &mut Ui, view: &mut PinView) {
    let now = Instant::now();
    if let Some(notice) = view.notice.as_ref() {
        if notice.until.is_some_and(|until| now >= until) {
            view.notice = None;
            view.dirty = true;
        } else if let Some(until) = notice.until {
            ui.ctx().request_repaint_after(until.duration_since(now));
        }
    }
    let Some(notice) = view.notice.as_ref() else {
        return;
    };
    let screen = ui.ctx().content_rect();
    let palette = Palette::from_ui(ui);
    let text_color = if notice.is_error {
        palette.danger
    } else {
        palette.ink
    };
    let border_color = if notice.is_error {
        palette.danger.gamma_multiply(0.5)
    } else {
        palette.line_strong
    };
    egui::Area::new(Id::unique(("pin-notice", view.state.label.as_str())))
        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -EDGE_MARGIN))
        .order(Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            Frame::new()
                .fill(palette.elevated.gamma_multiply(0.94))
                .stroke(Stroke::new(1.0, border_color))
                .corner_radius(CornerRadius::same(12))
                .shadow(palette.floating_shadow())
                .inner_margin(Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_max_width((screen.width() - EDGE_MARGIN * 4.0).max(96.0));
                    ui.label(RichText::new(&notice.text).small().color(text_color));
                });
        });
}

fn next_opacity(current: f32) -> f32 {
    let index = OPACITY_STEPS
        .iter()
        .position(|step| (step - current).abs() < 0.001);
    match index {
        Some(index) => OPACITY_STEPS[(index + 1) % OPACITY_STEPS.len()],
        None => OPACITY_STEPS[0],
    }
}
