//! 原生结果提示（Toast）。
//!
//! 语义分级、可操作、悬停暂停、点击关闭：工作区右下角无边框置顶窗、
//! 显式 [`ToastTone`] 与可选 [`ToastAction`]、Warning/Danger 停留时长显著长于
//! Success/Info、三行精确截断无省略号压字、`role=status`/polite 读屏语义。
//!
//! 工作区由 [`work_area`] 按平台查询（macOS `visibleFrame`、Windows
//! `MonitorInfo`、X11 `_NET_WORKAREA`），宿主在每次显示时重新定位。
//!
//! 视图不持有计时线程：自动隐藏由 `hide_at` 与 egui 的
//! `request_repaint_after` 驱动，事件循环在 deadline 到点后重绘并关闭窗口。

pub(crate) mod work_area;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::accesskit::{Live, Role};
use egui::{
    Align, CentralPanel, CornerRadius, FontId, Frame, Layout, Margin, Rect, RichText, Sense,
    Stroke, Ui, Vec2, WidgetInfo,
};

use super::design;
use super::theme::Palette;

/// 普通成功/提示类 Toast 停留时长。
pub const TOAST_DURATION: Duration = Duration::from_millis(2200);
/// 警告类 Toast 停留时长（显著长于普通成功提示）。
pub const TOAST_WARNING_DURATION: Duration = Duration::from_millis(4200);
/// 错误类 Toast 停留时长（确保用户有充足时间阅读）。
pub const TOAST_DANGER_DURATION: Duration = Duration::from_millis(5000);
/// 带快捷操作按钮的 Toast 最低停留时长。
pub const TOAST_ACTION_MIN_DURATION: Duration = Duration::from_millis(4500);
/// 默认提示窗尺寸（逻辑像素）。
pub const TOAST_WIDTH: f32 = 320.0;
/// 含操作按钮时的提示窗宽度（逻辑像素）。
pub const TOAST_ACTION_WIDTH: f32 = 384.0;
pub const TOAST_HEIGHT: f32 = 62.0;
/// 工作区右下角留白。
pub const TOAST_MARGIN: f32 = 32.0;
/// 三行截断上限。
pub const TOAST_MAX_LINES: usize = 3;

/// `Frame::inner_margin(Margin::symmetric(14, 4))` 的上下留白。
const TOAST_FRAME_V_MARGIN: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastTone {
    Success,
    Warning,
    Danger,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastAction {
    /// 在系统文件管理器中定位并选中刚保存的文件。
    RevealFile(PathBuf),
    /// 静默直接区域 OCR 完成后，点击进入预览 OCR 检视器微调（R6）。
    OpenOcrInspector,
}

/// 由调用方显式构造的提示载荷：不再只依赖文案关键词猜测语气。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastPayload {
    pub message: String,
    pub tone: ToastTone,
    pub action: Option<ToastAction>,
}

impl ToastPayload {
    pub fn new(message: impl Into<String>, tone: ToastTone) -> Self {
        Self {
            message: message.into(),
            tone,
            action: None,
        }
    }

    pub fn with_action(
        message: impl Into<String>,
        tone: ToastTone,
        action: ToastAction,
    ) -> Self {
        Self {
            message: message.into(),
            tone,
            action: Some(action),
        }
    }

    /// 兼容旧字符串入口：未显式指定语义时按关键词回退推导语气。
    pub fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let tone = classify_tone(&message);
        Self {
            message,
            tone,
            action: None,
        }
    }
}

/// 按语义级别与是否包含动作按钮计算停留时长。
pub fn duration_for(tone: ToastTone, has_action: bool) -> Duration {
    let base = match tone {
        ToastTone::Success | ToastTone::Info => TOAST_DURATION,
        ToastTone::Warning => TOAST_WARNING_DURATION,
        ToastTone::Danger => TOAST_DANGER_DURATION,
    };
    if has_action {
        base.max(TOAST_ACTION_MIN_DURATION)
    } else {
        base
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastOutcome {
    None,
    /// 停留时间已到或用户点击关闭，宿主应销毁提示窗。
    Hide,
    /// 用户点击了快捷动作按钮，宿主执行动作后关闭提示窗。
    Action(ToastAction),
}

/// 提示窗的进程内状态。窗口被销毁后视图随之丢弃，不跨提示保留。
#[derive(Debug)]
pub struct ToastView {
    message: String,
    tone: ToastTone,
    action: Option<ToastAction>,
    duration: Duration,
    shown_at: Option<Instant>,
    hide_at: Option<Instant>,
    hovered: bool,
    truncated: bool,
    /// 鼠标停在截断提示上时为 true：窗口向上展开到全文高度。
    expanded: bool,
    /// 当前文案完整排版后的高度（逻辑像素）。
    full_height: f32,
    /// 已经向宿主申请/假定的窗口内尺寸。
    size: Vec2,
    /// 需要宿主调整窗口大小的待处理请求。
    pending_size: Option<Vec2>,
    dirty: bool,
}

impl Default for ToastView {
    fn default() -> Self {
        let size = Vec2::new(TOAST_WIDTH, TOAST_HEIGHT);
        Self {
            message: String::new(),
            tone: ToastTone::Info,
            action: None,
            duration: TOAST_DURATION,
            shown_at: None,
            hide_at: None,
            hovered: false,
            truncated: false,
            expanded: false,
            full_height: TOAST_HEIGHT,
            size,
            pending_size: None,
            dirty: false,
        }
    }
}

impl ToastView {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn tone(&self) -> ToastTone {
        self.tone
    }

    pub fn action(&self) -> Option<&ToastAction> {
        self.action.as_ref()
    }

    pub fn is_visible(&self) -> bool {
        self.shown_at.is_some()
    }

    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    pub fn hide_at(&self) -> Option<Instant> {
        self.hide_at
    }

    /// 三行仍放不下时为 true；UI 据此保留截断省略号并允许展开全文。
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// 正在展开显示全文。
    pub fn expanded(&self) -> bool {
        self.expanded
    }

    /// 完整排版后文本需要的高度；宿主可据此验证窗口足够高。
    pub fn full_text_height(&self) -> f32 {
        self.full_height
    }

    /// 当前请求的窗口内尺寸（逻辑像素）。
    pub fn size(&self) -> Vec2 {
        self.size
    }

    /// 取走一次窗口尺寸调整请求（展开/收起全文或含动作按钮增宽）。
    pub fn take_size_request(&mut self) -> Option<Vec2> {
        self.pending_size.take()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 兼容旧入口：按关键词推导语气后显示提示。
    pub fn show(&mut self, message: impl AsRef<str>, now: Instant) -> bool {
        self.show_payload(ToastPayload::from_message(message.as_ref()), now)
    }

    /// 显示/替换一条显式语义与动作的提示。空白消息被忽略。
    ///
    /// 相同文案、语义与动作再次到达时只延长停留时间；内容变化时重置入场与
    /// 自动隐藏计时，连续提示不会叠加多个窗口。
    pub fn show_payload(&mut self, payload: ToastPayload, now: Instant) -> bool {
        let message = payload.message.trim();
        if message.is_empty() {
            return false;
        }
        let duration = duration_for(payload.tone, payload.action.is_some());
        let base_width = if payload.action.is_some() {
            TOAST_ACTION_WIDTH
        } else {
            TOAST_WIDTH
        };
        let changed = self.message != message
            || self.tone != payload.tone
            || self.action != payload.action;
        if changed {
            self.message = message.to_owned();
            self.tone = payload.tone;
            self.action = payload.action;
            self.truncated = false;
            self.expanded = false;
            self.hovered = false;
            self.full_height = TOAST_HEIGHT;
            self.shown_at = Some(now);
            self.request_size(Vec2::new(base_width, TOAST_HEIGHT));
        } else if self.shown_at.is_none() {
            self.shown_at = Some(now);
        }
        self.duration = duration;
        self.hide_at = Some(now + duration);
        self.dirty = true;
        true
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.hide_at.is_some_and(|deadline| now >= deadline)
    }

    pub fn outcome(&self, now: Instant) -> ToastOutcome {
        if self.expired(now) {
            ToastOutcome::Hide
        } else {
            ToastOutcome::None
        }
    }

    /// 绘制提示内容：支持任意提示悬停暂停、点击关闭、三行无压字截断与一键动作。
    ///
    /// `now` 由宿主传入，便于测试时间推进；正常渲染时使用 `Instant::now()`。
    pub fn ui(&mut self, root: &mut Ui, now: Instant) -> ToastOutcome {
        if self.message.is_empty() || !self.is_visible() {
            return ToastOutcome::None;
        }
        let pointer_inside = root.rect_contains_pointer(root.max_rect());
        if self.expired(now) && !self.expanded && !self.hovered && !pointer_inside {
            return ToastOutcome::Hide;
        }

        let palette = Palette::from_ui(root);
        let tone = self.tone();
        let (icon, icon_fg, icon_bg, border) = match tone {
            ToastTone::Success => (
                "check",
                palette.success,
                palette.success_soft,
                palette.line_strong,
            ),
            ToastTone::Warning => (
                "alert",
                palette.warning,
                palette.warning_soft,
                palette.warning.gamma_multiply(0.45),
            ),
            ToastTone::Danger => (
                "alert",
                palette.danger,
                palette.danger_soft,
                palette.danger.gamma_multiply(0.5),
            ),
            ToastTone::Info => (
                "about",
                palette.accent,
                palette.accent_soft,
                palette.line_strong,
            ),
        };

        let mut triggered_action: Option<ToastAction> = None;
        let mut clicked_dismiss = false;
        let mut card_hovered = pointer_inside;
        let action_snapshot = self.action.clone();

        let card_rect = root.max_rect();
        let panel_resp = CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.elevated)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::symmetric(14, TOAST_FRAME_V_MARGIN as i8)),
            )
            .show(root, |ui| {
                let bg_resp = ui.interact(
                    card_rect,
                    ui.scope_id().with("toast-dismiss"),
                    Sense::click(),
                );
                if bg_resp.hovered() || ui.rect_contains_pointer(card_rect) {
                    card_hovered = true;
                }
                if bg_resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    clicked_dismiss = true;
                }
                let action_label = action_snapshot.as_ref().map(|action| match action {
                    ToastAction::RevealFile(_) => crate::i18n::t("toast.reveal_file"),
                    ToastAction::OpenOcrInspector => crate::i18n::t("toast.open_ocr_inspector"),
                });
                let action_reserve = action_label.as_deref().map_or(0.0, |label| {
                    let galley = ui.painter().layout_no_wrap(
                        label.to_owned(),
                        FontId::proportional(12.0),
                        palette.accent,
                    );
                    (galley.size().x + 20.0).max(64.0) + 10.0
                });

                ui.horizontal_centered(|ui| {
                    let (mark, mark_resp) =
                        ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
                    ui.painter().circle_filled(mark.center(), 13.5, icon_bg);
                    design::paint(ui, icon, mark.center(), Vec2::splat(16.0), icon_fg);
                    if mark_resp.hovered() {
                        card_hovered = true;
                    }
                    if mark_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        clicked_dismiss = true;
                    }
                    ui.add_space(6.0);

                    let msg_clicked = self.message_ui(ui, palette, now, action_reserve);
                    if msg_clicked {
                        clicked_dismiss = true;
                    }

                    if let (Some(action), Some(label)) = (action_snapshot, action_label) {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let button = ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(label)
                                            .size(12.0)
                                            .strong()
                                            .color(palette.accent),
                                    )
                                    .fill(palette.accent_soft)
                                    .corner_radius(CornerRadius::same(8))
                                    .min_size(Vec2::new(60.0, 26.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if button.hovered() {
                                card_hovered = true;
                            }
                            if button.clicked() {
                                triggered_action = Some(action);
                            }
                        });
                    }
                });
            });

        if panel_resp.response.hovered() {
            card_hovered = true;
        }
        if card_hovered != self.hovered {
            self.hovered = card_hovered;
            self.dirty = true;
        }
        if self.hovered || self.expanded {
            // 任意提示悬停即暂停倒计时，移开后重新按当前语义时长计时。
            self.hide_at = Some(now + self.duration);
        }

        if let Some(action) = triggered_action {
            return ToastOutcome::Action(action);
        }
        if clicked_dismiss {
            return ToastOutcome::Hide;
        }
        if self.expired(now) && !self.expanded && !self.hovered {
            return ToastOutcome::Hide;
        }

        // 自动隐藏依赖 delayed repaint；运行时会把这些 deadline 转成
        // winit 的 WaitUntil，不能只依赖下一次输入。
        if let Some(deadline) = self.hide_at {
            let remaining = deadline.saturating_duration_since(now);
            ui_request_repaint_after(root, remaining);
        }
        ToastOutcome::None
    }

    fn message_ui(
        &mut self,
        ui: &mut Ui,
        palette: Palette,
        now: Instant,
        action_reserve: f32,
    ) -> bool {
        let width = (ui.available_width() - action_reserve).max(1.0);
        let font = FontId::proportional(12.5);
        let full_galley = ui
            .painter()
            .layout(self.message.clone(), font.clone(), palette.ink, width);
        let mut clamped_job = egui::text::LayoutJob::simple(
            self.message.clone(),
            font,
            palette.ink,
            width,
        );
        let mut wrap = egui::text::TextWrapping::truncate_at_width(width);
        wrap.max_rows = TOAST_MAX_LINES;
        wrap.break_anywhere = false;
        clamped_job.wrap = wrap;
        let clamped_galley = ui.painter().layout_job(clamped_job);

        let row_height = full_galley
            .rows
            .first()
            .map(|row| row.rect().height())
            .unwrap_or(17.0);
        let max_height = row_height * TOAST_MAX_LINES as f32;
        let truncated = full_galley.rows.len() > TOAST_MAX_LINES || clamped_galley.elided;
        self.truncated = truncated;
        self.full_height = full_galley.size().y.max(row_height);

        let clamped_height = clamped_galley.size().y.min(max_height).max(row_height);
        let label_width = width.min(full_galley.size().x.max(1.0));
        // 用「当前已展开的高度」探测指针，避免窗口扩展后指针落在下半部分
        // 被误判为离开而反复收缩。未展开时只探测三行可视区。
        let probe_height = if self.expanded {
            self.full_height
        } else {
            clamped_height
        };
        let probe = Rect::from_min_size(ui.cursor().min, Vec2::new(label_width, probe_height));
        let expanded = truncated && ui.rect_contains_pointer(probe);
        if expanded != self.expanded {
            self.expanded = expanded;
            self.dirty = true;
        }
        if expanded {
            self.hide_at = Some(now + self.duration);
        }

        let height = if expanded {
            self.full_height
        } else {
            clamped_height
        };
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(label_width, height), Sense::click());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, self.message.clone()));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(Role::Status);
            node.set_live(Live::Polite);
            node.set_label(self.message.clone());
        });
        let painter = ui.painter().with_clip_rect(rect);
        if expanded {
            painter.galley(rect.min, full_galley, palette.ink);
        } else {
            // 由 epaint TextWrapping(max_rows=3, overflow_character='…') 精准截断，
            // 省略号自然位于第三行末尾，不再叠绘压字。
            painter.galley(rect.min, clamped_galley, palette.ink);
        }

        let target_width = if self.action.is_some() {
            TOAST_ACTION_WIDTH
        } else {
            TOAST_WIDTH
        };
        let desired = Vec2::new(
            target_width,
            (height + TOAST_FRAME_V_MARGIN * 2.0).max(TOAST_HEIGHT),
        );
        self.request_size(desired);
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }

    fn request_size(&mut self, size: Vec2) {
        // 向上取整，避免亚像素行高把最后一行裁掉。
        let size = Vec2::new(size.x.round(), size.y.ceil());
        if self.size != size {
            self.size = size;
            self.pending_size = Some(size);
        }
    }
}

pub(crate) fn classify_tone(message: &str) -> ToastTone {
    let lower = message.to_ascii_lowercase();
    if message.contains("失败")
        || message.contains("错误")
        || message.contains("过期")
        || message.contains("无法读取")
        || message.contains("无法写入")
        || message.contains("无法打开")
        || lower.contains("failed")
        || lower.contains("error")
        || lower.contains("expired")
        || lower.contains("could not")
    {
        return ToastTone::Danger;
    }
    if message.contains("上限")
        || message.contains("丢弃")
        || message.contains("取消")
        || message.contains("没有滚动")
        || message.contains("截断")
        || message.contains("等待")
        || message.contains("进行中")
        || message.contains("为空")
        || message.contains("不含指针")
        || lower.contains("limit")
        || lower.contains("discarded")
        || lower.contains("cancelled")
        || lower.contains("no scroll")
        || lower.contains("truncated")
        || lower.contains("waiting")
        || lower.contains("in progress")
        || lower.contains("empty")
        || lower.contains("cannot capture")
    {
        return ToastTone::Warning;
    }
    if message.contains("已保存")
        || message.contains("已复制")
        || message.contains("完成")
        || message.contains("已开始")
        || lower.contains("saved")
        || lower.contains("copied")
        || lower.contains("completed")
        || lower.contains("started")
    {
        return ToastTone::Success;
    }
    ToastTone::Info
}

fn ui_request_repaint_after(ui: &Ui, delay: Duration) {
    ui.ctx()
        .request_repaint_after(delay.max(Duration::from_millis(1)));
}
