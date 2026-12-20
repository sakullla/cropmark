//! R9 长截图控制窗。
//!
//! 抓取、拼接与方向锁定仍由 [`crate::capture::scroll`] 的状态机负责；本模块
//! 只把 `ScrollStatus` 快照画成一张紧凑控制卡，并把用户动作转成
//! [`ScrollCommand`]。视图不直接调用命令函数，因此可以用 `egui_kittest`
//! 无头覆盖方向单选、开始/回退/完成/取消、状态、进度与错误文案。

use egui::{CornerRadius, FontId, Frame, Id, Margin, RichText, Stroke, Ui, Vec2};

use std::sync::{Mutex, MutexGuard};

use crate::capture::scroll::{self, CaptureAxis, ScrollStatus};
use crate::i18n;

use super::design::{self, BadgeTone};
use super::theme::Palette;

#[cfg(test)]
mod tests;

/// 控制窗发给运行时的动作。失败文案由运行时按服务端错误或 i18n 回填。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollCommand {
    Start,
    Undo,
    Finish,
    Cancel,
    SetAxis(CaptureAxis),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum ScrollOutcome {
    #[default]
    None,
    Commands(Vec<ScrollCommand>),
}

/// 位置使用目标显示器的物理坐标，尺寸使用逻辑像素。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollPlacement {
    pub physical_x: f64,
    pub physical_y: f64,
    pub width: f64,
    pub height: f64,
}

static PLACEMENT: Mutex<Option<ScrollPlacement>> = Mutex::new(None);

fn placement_lock() -> MutexGuard<'static, Option<ScrollPlacement>> {
    PLACEMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn set_placement(placement: ScrollPlacement) {
    *placement_lock() = Some(placement);
}

pub fn placement() -> Option<ScrollPlacement> {
    *placement_lock()
}

/// 控制窗结果提示。错误常驻到下一次状态/动作覆盖。
#[derive(Debug, Clone)]
pub struct ScrollNotice {
    pub text: String,
    pub is_error: bool,
}

/// 长截图控制窗的展示状态。
pub struct ScrollView {
    status: Option<ScrollStatus>,
    axis: CaptureAxis,
    notice: Option<ScrollNotice>,
    /// 控制窗首次拿到状态后通知核心开始自动滚动计时；只发一次。
    ready_signal: bool,
    focused: Option<Id>,
    dirty: bool,
}

impl Default for ScrollView {
    fn default() -> Self {
        Self {
            status: None,
            axis: CaptureAxis::Vertical,
            notice: None,
            ready_signal: false,
            focused: None,
            dirty: true,
        }
    }
}

impl ScrollView {
    pub fn new() -> Self {
        Self::default()
    }

    /// 核心状态快照（运行时每帧灌入；测试可显式设置）。
    pub fn apply_status(&mut self, status: Option<ScrollStatus>) {
        if let Some(status) = status.as_ref() {
            self.axis = status.axis;
            // 首次拿到状态即说明控制窗已经能显示方向与动作，允许核心开始计时。
            if self.status.is_none() {
                self.ready_signal = true;
            }
        }
        self.status = status;
        self.dirty = true;
    }

    pub fn status(&self) -> Option<&ScrollStatus> {
        self.status.as_ref()
    }

    pub fn axis(&self) -> CaptureAxis {
        self.axis
    }

    /// 控制窗就绪信号：运行时据此调用 `scroll_control_ready`。
    pub fn take_ready_signal(&mut self) -> bool {
        std::mem::take(&mut self.ready_signal)
    }

    pub fn note(&mut self, text: impl Into<String>, is_error: bool) {
        self.notice = Some(ScrollNotice {
            text: text.into(),
            is_error,
        });
        self.dirty = true;
    }

    pub fn notice_text(&self) -> Option<&str> {
        self.notice.as_ref().map(|notice| notice.text.as_str())
    }

    pub fn clear_notice(&mut self) {
        if self.notice.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn locked(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.state != "ready")
    }

    fn finishing(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.state == "finishing")
    }

    fn status_text(&self) -> (String, bool) {
        let Some(status) = self.status.as_ref() else {
            return (String::new(), false);
        };
        let text = match status.state.as_str() {
            "ready" => i18n::t("scroll.status.ready"),
            "running" if status.axis == CaptureAxis::Horizontal => {
                i18n::t("scroll.status.running.horizontal")
            }
            "running" => i18n::t("scroll.status.running"),
            "unchanged" if status.axis == CaptureAxis::Horizontal => {
                i18n::t("scroll.status.unchanged.horizontal")
            }
            "unchanged" => i18n::t("scroll.status.unchanged"),
            "fast" => i18n::t("scroll.status.fast"),
            "no_match" => i18n::t("scroll.status.no_match"),
            "limit" if status.axis == CaptureAxis::Horizontal => {
                i18n::t("scroll.status.limit.horizontal")
            }
            "limit" => i18n::t("scroll.status.limit"),
            "finishing" => i18n::tp(
                "scroll.status.finishing_segments",
                &[("count", &status.segment_count.to_string())],
            ),
            "failed" => i18n::t("scroll.status.failed"),
            _ => i18n::t("scroll.status.running"),
        };
        let attention = matches!(
            status.state.as_str(),
            "unchanged" | "fast" | "no_match" | "failed"
        );
        (text, attention)
    }

    /// 当前拼接结果相对格式上限的进度。上限与核心拼接器同一口径。
    fn progress(&self) -> Option<f32> {
        let status = self.status.as_ref()?;
        if status.width == 0 || status.height == 0 {
            return None;
        }
        let (current, cap) = match status.axis {
            CaptureAxis::Vertical => (
                status.height,
                scroll::stitch_cap_height(status.width).max(1),
            ),
            CaptureAxis::Horizontal => {
                (status.width, scroll::stitch_cap_width(status.height).max(1))
            }
        };
        Some((current as f32 / cap as f32).clamp(0.0, 1.0))
    }
}

/// 画精简状态胶囊控制卡。返回用户动作；不修改核心状态且不抢占键盘焦点。
pub fn scroll_ui(ui: &mut Ui, view: &mut ScrollView) -> ScrollOutcome {
    let mut commands = Vec::new();
    let palette = Palette::from_ui(ui);
    let locked = view.locked();
    let finishing = view.finishing();
    let ready = view
        .status
        .as_ref()
        .is_some_and(|status| status.state == "ready");
    let can_undo = view.status.as_ref().is_some_and(|status| status.can_undo);

    ui.spacing_mut().item_spacing.y = 8.0;
    ui.horizontal(|ui| {
        design::panel_title(ui, "long", i18n::t("scroll.title"));
        if let Some(status) = &view.status {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if status.appended > 0 {
                    let key = if status.axis == CaptureAxis::Horizontal {
                        "scroll.appended.horizontal"
                    } else {
                        "scroll.appended"
                    };
                    design::status_badge(
                        ui,
                        &i18n::tp(key, &[("count", &status.appended.to_string())]),
                        BadgeTone::Accent,
                    );
                } else {
                    design::status_badge(
                        ui,
                        &format!("{} × {}", status.width, status.height),
                        BadgeTone::Neutral,
                    );
                }
            });
        }
    });

    let height = (ui.available_height() - 42.0).max(40.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 7.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for (axis, key) in [
                    (CaptureAxis::Vertical, "scroll.axis.vertical"),
                    (CaptureAxis::Horizontal, "scroll.axis.horizontal"),
                ] {
                    let response = ui
                        .add_enabled_ui(!locked && !finishing, |ui| {
                            design::pill_filter(ui, &i18n::t(key), axis == view.axis, None)
                        })
                        .inner;
                    if response.clicked() && axis != view.axis {
                        view.axis = axis;
                        view.dirty = true;
                        commands.push(ScrollCommand::SetAxis(axis));
                    }
                }
                if locked {
                    design::status_badge(ui, &i18n::t("scroll.axis.locked"), BadgeTone::Neutral);
                }
            });

            let (status_text, attention) = view.status_text();
            let state_name = view
                .status
                .as_ref()
                .map(|status| status.state.as_str())
                .unwrap_or("");
            let is_failed = state_name == "failed"
                || view.notice.as_ref().is_some_and(|notice| notice.is_error);
            let dot_color = if is_failed {
                palette.danger
            } else if attention {
                palette.warning
            } else if state_name == "limit" {
                palette.success
            } else {
                palette.accent
            };
            let card_border = if is_failed {
                palette.danger.gamma_multiply(0.45)
            } else if attention {
                palette.warning.gamma_multiply(0.45)
            } else {
                palette.line
            };

            Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, card_border))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.y = 5.0;
                    if !status_text.is_empty() {
                        let color = if state_name == "failed" {
                            palette.danger
                        } else if attention {
                            palette.warning
                        } else {
                            palette.ink
                        };
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot, _) =
                                ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                dot.center(),
                                5.0,
                                dot_color.gamma_multiply(0.22),
                            );
                            ui.painter().circle_filled(dot.center(), 3.0, dot_color);
                            ui.label(RichText::new(status_text).color(color));
                        });
                    }

                    if let Some(progress) = view.progress() {
                        if let Some(status) = view.status.as_ref() {
                            if status.appended > 0 || finishing {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} × {}",
                                            status.width, status.height
                                        ))
                                        .font(FontId::monospace(11.5))
                                        .color(palette.muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "{}%",
                                                    (progress * 100.0).round() as u32
                                                ))
                                                .font(FontId::monospace(11.5))
                                                .color(palette.muted),
                                            );
                                        },
                                    );
                                });
                                let bar_w = ui.available_width().max(24.0);
                                let (bar_rect, _) = ui.allocate_exact_size(
                                    Vec2::new(bar_w, 6.0),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    bar_rect,
                                    CornerRadius::same(3),
                                    palette.card,
                                );
                                let fill_w = (bar_rect.width() * progress).clamp(0.0, bar_rect.width());
                                if fill_w > 0.5 {
                                    let fill_rect = egui::Rect::from_min_size(
                                        bar_rect.min,
                                        Vec2::new(fill_w, bar_rect.height()),
                                    );
                                    ui.painter().rect_filled(
                                        fill_rect,
                                        CornerRadius::same(3),
                                        palette.accent,
                                    );
                                }
                            }
                        }
                    }

                    if let Some(notice) = view.notice.as_ref() {
                        let color = if notice.is_error {
                            palette.danger
                        } else {
                            palette.muted
                        };
                        ui.label(RichText::new(&notice.text).small().color(color));
                    } else if let Some(status) = &view.status {
                        if !attention && !finishing {
                            let hint = if view.axis == CaptureAxis::Horizontal {
                                "scroll.hint.horizontal"
                            } else {
                                "scroll.hint"
                            };
                            ui.label(RichText::new(i18n::t(hint)).small().color(palette.muted))
                                .on_hover_text(i18n::tp(
                                    "scroll.watching",
                                    &[
                                        ("width", &status.width.to_string()),
                                        ("height", &status.height.to_string()),
                                    ],
                                ));
                        }
                    }
                });

            if view.status.is_some() {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(100));
            }
        });

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let undo = ui
            .add_enabled_ui(can_undo && !finishing, |ui| {
                design::icon_button(ui, "undo", &i18n::t("scroll.undo"))
            })
            .inner;
        if undo
            .on_disabled_hover_text(i18n::t("scroll.undo.empty"))
            .clicked()
        {
            commands.push(ScrollCommand::Undo);
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ready && design::action(ui, "play", &i18n::t("scroll.start"), true).clicked() {
                commands.push(ScrollCommand::Start);
            }
            let finish = ui
                .add_enabled_ui(view.status.is_some() && !finishing, |ui| {
                    design::action(ui, "check", &i18n::t("scroll.finish"), !ready)
                })
                .inner;
            if finish.clicked() {
                commands.push(ScrollCommand::Finish);
            }
            let cancel = ui.add_enabled(
                !finishing,
                egui::Button::new(RichText::new(i18n::t("scroll.cancel")).color(palette.ink))
                    .fill(palette.panel)
                    .stroke(Stroke::new(1.0, palette.line))
                    .corner_radius(CornerRadius::same(9))
                    .min_size(Vec2::new(56.0, 30.0)),
            );
            if cancel
                .on_hover_text(i18n::t("scroll.cancel_title"))
                .clicked()
            {
                commands.push(ScrollCommand::Cancel);
            }
        });
    });

    view.focused = ui.ctx().memory(|memory| memory.focused());
    if commands.is_empty() {
        ScrollOutcome::None
    } else {
        ScrollOutcome::Commands(commands)
    }
}
