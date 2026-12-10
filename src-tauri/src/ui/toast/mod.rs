//! 原生结果提示（Toast）。
//!
//! 复刻 0.3.48 `src/toast/index.ts` 的语义：工作区右下角无边框置顶窗、不可
//! 交互、三行截断、完整文本可见、`role=status`/polite 读屏语义、约 1.8s
//! 自动隐藏。连续提示按现有行为替换文案；相同文案再次到达时只延长时间，
//! 不重置入场状态。
//!
//! 工作区由 [`work_area`] 按平台查询（macOS `visibleFrame`、Windows
//! `MonitorInfo`、X11 `_NET_WORKAREA`），宿主在每次显示时重新定位。
//!
//! 视图不持有计时线程：自动隐藏由 `hide_at` 与 egui 的
//! `request_repaint_after` 驱动，事件循环在 deadline 到点后重绘并关闭窗口。

pub(crate) mod work_area;

use std::time::{Duration, Instant};

use egui::accesskit::{Live, Role};
use egui::{
    Align2, CentralPanel, Color32, CornerRadius, FontId, Frame, Margin, Rect, Sense, Stroke, Ui,
    Vec2, WidgetInfo,
};

/// 与旧 Rust 侧一致的结果提示停留时长。
pub const TOAST_DURATION: Duration = Duration::from_millis(1800);
/// 旧 Tauri 窗口与 CSS 固化的尺寸（逻辑像素）。
pub const TOAST_WIDTH: f32 = 320.0;
pub const TOAST_HEIGHT: f32 = 62.0;
/// 工作区右下角留白。
pub const TOAST_MARGIN: f32 = 32.0;
/// CSS `-webkit-line-clamp: 3`。
pub const TOAST_MAX_LINES: usize = 3;

const TOAST_BG: Color32 = Color32::from_rgb(0x14, 0x17, 0x20);
const TOAST_INK: Color32 = Color32::from_rgb(0xee, 0xf1, 0xf7);
const TOAST_LINE: Color32 = Color32::from_rgb(0x32, 0x38, 0x46);
/// `Frame::inner_margin(Margin::symmetric(12, 4))` 的上下留白。
const TOAST_FRAME_V_MARGIN: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastOutcome {
    None,
    /// 停留时间已到，宿主应销毁提示窗。
    Hide,
}

/// 提示窗的进程内状态。窗口被销毁后视图随之丢弃，不跨提示保留。
#[derive(Debug)]
pub struct ToastView {
    message: String,
    shown_at: Option<Instant>,
    hide_at: Option<Instant>,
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
            shown_at: None,
            hide_at: None,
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

    pub fn is_visible(&self) -> bool {
        self.shown_at.is_some()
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

    /// 取走一次窗口尺寸调整请求（展开/收起全文）。
    pub fn take_size_request(&mut self) -> Option<Vec2> {
        self.pending_size.take()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 显示/替换一条提示。空白消息与旧实现一样被忽略。
    ///
    /// 返回是否接受了这条消息。相同文案只延长停留时间；新文案重置入场与
    /// 自动隐藏计时，连续提示不会叠加多个窗口。
    pub fn show(&mut self, message: impl AsRef<str>, now: Instant) -> bool {
        let message = message.as_ref().trim();
        if message.is_empty() {
            return false;
        }
        let changed = self.message != message;
        if changed {
            self.message = message.to_owned();
            self.truncated = false;
            self.expanded = false;
            self.full_height = TOAST_HEIGHT;
            self.shown_at = Some(now);
            self.request_size(Vec2::new(TOAST_WIDTH, TOAST_HEIGHT));
        } else if self.shown_at.is_none() {
            self.shown_at = Some(now);
        }
        self.hide_at = Some(now + TOAST_DURATION);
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

    /// 绘制提示内容并在停留结束后返回 [`ToastOutcome::Hide`]。
    ///
    /// `now` 由宿主传入，便于测试时间推进；正常渲染时使用 `Instant::now()`。
    pub fn ui(&mut self, root: &mut Ui, now: Instant) -> ToastOutcome {
        if self.message.is_empty() || !self.is_visible() {
            return ToastOutcome::None;
        }
        // 展开全文时可能在截止帧仍被鼠标按住；留给 `message_ui` 先判断
        // 指针是否还在提示上，只有收起后才真正隐藏。
        if self.expired(now) && !self.expanded {
            return ToastOutcome::Hide;
        }

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(TOAST_BG)
                    .stroke(Stroke::new(1.0, TOAST_LINE))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 4)),
            )
            .show(root, |ui| {
                ui.horizontal_centered(|ui| {
                    let (mark, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
                    ui.painter().rect_filled(
                        mark,
                        CornerRadius::same(6),
                        ui.visuals().selection.bg_fill,
                    );
                    ui.add_space(8.0);
                    self.message_ui(ui, now);
                });
            });

        if self.expired(now) && !self.expanded {
            return ToastOutcome::Hide;
        }

        // 自动隐藏与 tooltip 延迟都依赖 delayed repaint；运行时会把这些
        // deadline 转成 winit 的 WaitUntil，不能只依赖下一次输入。
        if let Some(deadline) = self.hide_at {
            let remaining = deadline.saturating_duration_since(now);
            ui_request_repaint_after(root, remaining);
        }
        ToastOutcome::None
    }

    fn message_ui(&mut self, ui: &mut Ui, now: Instant) {
        let width = ui.available_width().max(1.0);
        let font = FontId::proportional(12.5);
        let galley = ui
            .painter()
            .layout(self.message.clone(), font.clone(), TOAST_INK, width);
        let row_height = galley
            .rows
            .first()
            .map(|row| row.rect().height())
            .unwrap_or(17.0);
        let max_height = row_height * TOAST_MAX_LINES as f32;
        let truncated = galley.rows.len() > TOAST_MAX_LINES;
        self.truncated = truncated;
        self.full_height = galley.size().y.max(row_height);

        let clamped_height = galley.size().y.min(max_height).max(row_height);
        let label_width = width.min(galley.size().x.max(1.0));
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
            // 正在查看全文时不自动消失；移开后重新按 1.8s 计时。
            self.hide_at = Some(now + TOAST_DURATION);
        }

        let height = if expanded {
            self.full_height
        } else {
            clamped_height
        };
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(label_width, height), Sense::hover());
        response.widget_info(|| WidgetInfo::labeled(Role::Label, true, self.message.clone()));
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(Role::Status);
            node.set_live(Live::Polite);
            node.set_label(self.message.clone());
        });
        let painter = ui.painter().with_clip_rect(rect);
        painter.galley(rect.min, galley, TOAST_INK);
        if truncated && !expanded {
            // CSS 用省略号明示截断；鼠标停留时窗口向上展开显示全文。
            painter.text(
                rect.right_bottom(),
                Align2::RIGHT_BOTTOM,
                "…",
                font,
                TOAST_INK,
            );
        }

        let desired = Vec2::new(
            TOAST_WIDTH,
            (height + TOAST_FRAME_V_MARGIN * 2.0).max(TOAST_HEIGHT),
        );
        self.request_size(desired);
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

fn ui_request_repaint_after(ui: &Ui, delay: Duration) {
    ui.ctx()
        .request_repaint_after(delay.max(Duration::from_millis(1)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    fn test_fonts() -> egui::FontDefinitions {
        static FONTS: std::sync::OnceLock<egui::FontDefinitions> = std::sync::OnceLock::new();
        FONTS
            .get_or_init(|| crate::ui::fonts::font_definitions().0)
            .clone()
    }

    struct State {
        view: ToastView,
        now: Instant,
        outcomes: Vec<ToastOutcome>,
    }

    fn harness(now: Instant) -> Harness<'static, State> {
        Harness::builder()
            .with_size(egui::Vec2::new(TOAST_WIDTH, TOAST_HEIGHT))
            .with_context_setup(|context| context.set_fonts(test_fonts()))
            .build_ui_state(
                move |ui, state: &mut State| {
                    let outcome = state.view.ui(ui, state.now);
                    if outcome != ToastOutcome::None {
                        state.outcomes.push(outcome);
                    }
                },
                State {
                    view: ToastView::new(),
                    now,
                    outcomes: Vec::new(),
                },
            )
    }

    #[test]
    fn show_renders_message_and_hides_after_deadline() {
        let start = Instant::now();
        let mut harness = harness(start);
        assert!(harness.state_mut().view.show("已保存", start));
        harness.run();
        assert!(harness.query_by_label("已保存").is_some());
        assert!(harness.state().view.is_visible());
        assert!(!harness.state().view.truncated());

        harness.state_mut().now = start + TOAST_DURATION;
        harness.run();
        assert_eq!(harness.state().outcomes.last(), Some(&ToastOutcome::Hide));
    }

    #[test]
    fn empty_messages_are_ignored_and_visible_flag_stays_false() {
        let mut view = ToastView::new();
        assert!(!view.show("   ", Instant::now()));
        assert!(!view.is_visible());
        assert_eq!(view.outcome(Instant::now()), ToastOutcome::None);
    }

    #[test]
    fn repeated_message_extends_deadline_without_resetting_entrance() {
        let start = Instant::now();
        let mut view = ToastView::new();
        assert!(view.show("识别完成", start));
        let first_shown = view.shown_at;
        assert!(view.show("识别完成", start + Duration::from_millis(900)));
        assert_eq!(view.shown_at, first_shown);
        assert_eq!(
            view.hide_at,
            Some(start + Duration::from_millis(900) + TOAST_DURATION)
        );

        // 新文案替换旧文案并重置停留时间。
        assert!(view.show("已复制", start + Duration::from_millis(1200)));
        assert_eq!(view.message(), "已复制");
        assert_eq!(view.shown_at, Some(start + Duration::from_millis(1200)));
    }

    #[test]
    fn long_message_is_clamped_to_three_lines_until_hovered() {
        let start = Instant::now();
        let long = "very_long_file_name_segment_for_the_toast_clamp_test ".repeat(6);
        let mut harness = harness(start);
        harness.state_mut().view.show(&long, start);
        harness.run();
        assert!(harness.state().view.truncated());
        assert!(!harness.state().view.expanded());
        assert_eq!(harness.state().view.message(), long.trim());
        // 初始窗口保持旧的三行高度，不因长文案自己变大。
        assert_eq!(
            harness.state().view.size(),
            Vec2::new(TOAST_WIDTH, TOAST_HEIGHT)
        );
        assert!(harness.state().view.full_text_height() > TOAST_HEIGHT);
    }

    #[test]
    fn hovering_long_message_expands_surface_to_full_text() {
        let start = Instant::now();
        let long = "very_long_file_name_segment_for_the_toast_clamp_test ".repeat(6);
        let mut harness = harness(start);
        harness.state_mut().view.show(&long, start);
        harness.run();

        // 指针落在三行提示上：请求一个能容纳全文的更高窗口。
        harness.hover_at(egui::pos2(160.0, 31.0));
        harness.run();
        assert!(harness.state().view.expanded());
        let requested = harness
            .state_mut()
            .view
            .take_size_request()
            .expect("hovering truncated toast must request a larger surface");
        assert_eq!(requested.x, TOAST_WIDTH);
        assert!(requested.y > TOAST_HEIGHT);
        assert!(
            requested.y >= harness.state().view.full_text_height() + TOAST_FRAME_V_MARGIN * 2.0,
            "requested height {} must fit full text height {} plus frame margins",
            requested.y,
            harness.state().view.full_text_height()
        );

        // 宿主按请求扩展窗口后，全文仍在同一 surface 内可读。
        harness.set_size(requested);
        harness.state_mut().now = start + TOAST_DURATION / 2;
        harness.run();
        assert!(harness.state().view.expanded());
        assert!(harness.query_by_label(long.trim()).is_some());
        assert_eq!(harness.state().view.size(), requested);

        // 指针离开后收起回三行高度，且重新开始自动隐藏计时。
        harness.remove_cursor();
        harness.run();
        assert!(!harness.state().view.expanded());
        assert_eq!(
            harness.state_mut().view.take_size_request(),
            Some(Vec2::new(TOAST_WIDTH, TOAST_HEIGHT))
        );
    }

    #[test]
    fn hovering_keeps_long_message_from_auto_hiding() {
        let start = Instant::now();
        let long = "very_long_file_name_segment_for_the_toast_clamp_test ".repeat(6);
        let mut harness = harness(start);
        harness.state_mut().view.show(&long, start);
        harness.run();
        harness.hover_at(egui::pos2(160.0, 31.0));
        harness.run();

        // 原截止时间已过，但指针仍在提示上，应继续显示。
        harness.state_mut().now = start + TOAST_DURATION + Duration::from_millis(1);
        harness.run();
        assert!(harness.state().view.is_visible());
        assert_eq!(harness.state().outcomes.last(), None);
    }

    #[test]
    fn status_node_is_exposed_to_accessibility() {
        let start = Instant::now();
        let mut harness = harness(start);
        harness.state_mut().view.show("已保存", start);
        harness.run();
        harness.check_accessibility();
        assert!(harness.query_by_label("已保存").is_some());
    }
}
