//! 原生抓取延时倒计时。
//!
//! 复刻 0.3.48 `src/overlay/delay.ts`：窗口居中、不抢焦点；真实 `delay_ms`
//! 到达前保持“准备截取”；倒计时期间可取消，取消后到期不再触发抓取；
//! 视觉秒数与环形进度按剩余时间收敛，读屏只播报一次状态，不逐秒打扰。
//!
//! 视图不启动后台线程：宿主传入 `now`，deadline 到期返回
//! [`DelayOutcome::Elapsed`]；自动逐秒刷新走 `request_repaint_after`。

use std::time::{Duration, Instant};

use egui::accesskit::{Live, Role};
use egui::{
    Align, CentralPanel, CornerRadius, Frame, Key, Layout, Margin, RichText, Sense, Shape, Stroke,
    Ui, Vec2, WidgetInfo,
};

use super::design;
use super::theme::Palette;

/// 与旧实现一致：小于 1s 的延时按 1s 处理，避免首帧立刻归零。
pub const DELAY_MIN: Duration = Duration::from_millis(1000);
pub const DELAY_WIDTH: f32 = 280.0;
pub const DELAY_HEIGHT: f32 = 88.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DelayRequest {
    pub delay_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayOutcome {
    None,
    /// 用户取消；宿主应关闭倒计时窗并且不开始抓取。
    Cancel,
    /// 倒计时到点；宿主关闭窗口后开始抓取。
    Elapsed,
}

/// 由抓取宿主投递的待显示倒计时。最新请求覆盖旧请求。
#[derive(Debug, Default)]
pub struct DelayView {
    started_at: Option<Instant>,
    duration: Duration,
    cancelled: bool,
    announced: Option<String>,
    dirty: bool,
}

impl DelayView {
    pub fn new() -> Self {
        Self::default()
    }

    fn t(&self, key: &str) -> String {
        crate::i18n::t(key)
    }

    fn tp(&self, key: &str, params: &[(&str, &str)]) -> String {
        crate::i18n::tp(key, params)
    }

    /// 开始倒计时；`delay_ms` 小于 1s 时按旧行为提升到 1s。
    pub fn begin(&mut self, delay_ms: u64, now: Instant) {
        self.started_at = Some(now);
        self.duration = Duration::from_millis(delay_ms).max(DELAY_MIN);
        self.cancelled = false;
        self.announced = None;
        self.dirty = true;
    }

    /// 取消后视图进入终态：到期也不会再返回 [`DelayOutcome::Elapsed`]。
    pub fn cancel(&mut self) {
        self.cancelled = true;
        self.started_at = None;
        self.dirty = true;
    }

    pub fn is_preparing(&self) -> bool {
        self.started_at.is_none() && !self.cancelled
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }

    pub fn is_active(&self) -> bool {
        self.started_at.is_some() && !self.cancelled
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn remaining(&self, now: Instant) -> Duration {
        match self.started_at {
            Some(started) if !self.cancelled => self.duration.saturating_sub(now - started),
            _ => Duration::ZERO,
        }
    }

    /// 视觉秒数按剩余时间向上取整：3s 起步显示 3，剩 0.4s 显示 1。
    pub fn seconds(&self, now: Instant) -> u64 {
        let millis = self.remaining(now).as_millis() as u64;
        millis.div_ceil(1000)
    }

    /// 0.0 = 刚开始，1.0 = 到点；仅用于环形进度。
    pub fn progress(&self, now: Instant) -> f32 {
        if self.duration.is_zero() || self.cancelled {
            return 0.0;
        }
        let remaining = self.remaining(now).as_secs_f32();
        (1.0 - remaining / self.duration.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn visual_text(&self, now: Instant) -> String {
        if self.cancelled {
            return self.t("delay.cancel");
        }
        if self.is_active() {
            self.tp(
                "delay.countdown",
                &[("seconds", &self.seconds(now).to_string())],
            )
        } else {
            self.t("delay.preparing")
        }
    }

    /// 读屏状态：只发布一次当前倒计时，避免逐秒重复播报。
    pub fn status_text(&mut self, now: Instant) -> String {
        if let Some(announced) = &self.announced {
            return announced.clone();
        }
        let text = self.visual_text(now);
        self.announced = Some(text.clone());
        text
    }

    pub fn outcome(&self, now: Instant) -> DelayOutcome {
        if self.cancelled {
            return DelayOutcome::Cancel;
        }
        match self.started_at {
            Some(_) if self.remaining(now).is_zero() => DelayOutcome::Elapsed,
            _ => DelayOutcome::None,
        }
    }

    /// 绘制倒计时窗口。取消按钮或 Esc 返回 [`DelayOutcome::Cancel`]。
    pub fn ui(&mut self, root: &mut Ui, now: Instant) -> DelayOutcome {
        if self.cancelled {
            return DelayOutcome::Cancel;
        }

        let palette = Palette::from_ui(root);
        let mut outcome = self.outcome(now);
        let visual = self.visual_text(now);
        let status = self.status_text(now);
        let hint_text = self.t("delay.hint");
        let cancel_text = self.t("delay.cancel");
        let progress = self.progress(now);
        let active = self.is_active();

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(palette.elevated)
                    .stroke(Stroke::new(1.0, palette.line_strong))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(root, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    let cancel_galley = ui.painter().layout_no_wrap(
                        cancel_text.clone(),
                        egui::FontId::proportional(11.5),
                        palette.ink,
                    );
                    let cancel_width = (cancel_galley.size().x + 18.0).max(52.0);
                    let row_width = ui.available_width();
                    ui.allocate_ui_with_layout(
                        Vec2::new(row_width, 30.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            progress_ring(ui, palette, if active { progress } else { 0.0 });
                            let heading_max_w =
                                (ui.available_width() - cancel_width - 6.0).max(40.0);
                            paint_heading(ui, palette, &visual, heading_max_w);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(&cancel_text)
                                                .size(11.5)
                                                .color(palette.ink),
                                        )
                                        .corner_radius(CornerRadius::same(11))
                                        .min_size(Vec2::new(48.0, 24.0)),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    outcome = DelayOutcome::Cancel;
                                }
                            });
                        },
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(hint_text)
                                .size(11.0)
                                .color(palette.muted),
                        )
                        .wrap(),
                    );
                });
                status_node(ui, &status);
            });

        if outcome == DelayOutcome::Cancel || ui_escape(root) {
            self.cancel();
            return DelayOutcome::Cancel;
        }

        if !active {
            return outcome;
        }
        if outcome == DelayOutcome::Elapsed {
            return outcome;
        }

        // 顺滑推进环形进度，同时在剩余时间不足一个步长时精确对齐 deadline。
        let remaining = self.remaining(now);
        let next = remaining
            .min(Duration::from_millis(50))
            .max(Duration::from_millis(1));
        root.ctx().request_repaint_after(next);
        outcome
    }
}

fn ui_escape(ui: &Ui) -> bool {
    ui.input(|input| input.key_pressed(Key::Escape))
}

/// 视觉倒计时只绘制文本，不进 AccessKit 树；读屏只读一次性的 Status 节点。
fn paint_heading(ui: &mut Ui, palette: Palette, text: &str, max_width: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(
        text.to_owned(),
        egui::FontId::proportional(15.5),
        palette.ink,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width.max(1.0));
    let galley = ui.painter().layout_job(job);
    let (rect, _) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, palette.ink);
}

fn progress_ring(ui: &mut Ui, palette: Palette, progress: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::hover());
    let center = rect.center();
    let radius = 12.5;
    ui.painter()
        .circle_filled(center, radius, palette.accent_soft.gamma_multiply(0.55));
    let clamped = progress.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let start = -std::f32::consts::FRAC_PI_2;
        let sweep = std::f32::consts::TAU * clamped;
        let steps = 64usize;
        let points: Vec<egui::Pos2> = (0..=steps)
            .map(|index| {
                let angle = start + sweep * index as f32 / steps as f32;
                center + Vec2::angled(angle) * radius
            })
            .collect();
        ui.painter()
            .add(Shape::line(points, Stroke::new(2.2, palette.accent)));
    }
    design::paint(ui, "timer", center, Vec2::splat(14.0), palette.accent);
}

/// 仅暴露给读屏的状态节点：视觉上不重复绘制，AccessKit 里是 polite live status。
fn status_node(ui: &mut Ui, status: &str) {
    let (_, response) = ui.allocate_exact_size(Vec2::ZERO, Sense::hover());
    response.widget_info(|| WidgetInfo::labeled(Role::Label, true, status.to_owned()));
    ui.ctx().accesskit_node_builder(response.id, |node| {
        node.set_role(Role::Status);
        node.set_live(Live::Polite);
        node.set_label(status.to_owned());
    });
}

/// 待显示请求队列：抓取宿主通过 `UiHost::run_on_ui` 投递后由 native 事件循环取走。
static PENDING: std::sync::Mutex<Option<DelayRequest>> = std::sync::Mutex::new(None);
static CANCEL_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn request(delay_ms: u64) {
    // 新一次抓取开始时清掉上一轮未消费的取消，避免跨会话误取消。
    let _ = take_cancel();
    *PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(DelayRequest { delay_ms });
}

pub fn take_request() -> Option<DelayRequest> {
    PENDING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

/// 记录一次用户取消，供尚未接入的抓取宿主在下一次调度前消费。
pub fn request_cancel() {
    CANCEL_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn take_cancel() -> bool {
    CANCEL_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

pub fn pending_cancel() -> bool {
    CANCEL_REQUESTED.load(std::sync::atomic::Ordering::SeqCst)
}
