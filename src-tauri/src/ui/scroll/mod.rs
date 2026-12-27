//! R9 长截图控制窗。
//!
//! 抓取、拼接与方向锁定仍由 [`crate::capture::scroll`] 的状态机负责；本模块
//! 只把 `ScrollStatus` 快照画成一张紧凑控制卡，并把用户动作转成
//! [`ScrollCommand`]。视图不直接调用命令函数，因此可以用 `egui_kittest`
//! 无头覆盖方向单选、开始/回退/完成/取消、状态、进度与错误文案。

use egui::{CornerRadius, CursorIcon, FontId, Frame, Id, Margin, RichText, Sense, Stroke, Ui, Vec2};

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crate::capture::scroll::{
    self, AutoScrollSpeed, CaptureAxis, ScrollPreviewThumbnail, ScrollStatus,
};
use crate::i18n;

use super::design;
use super::theme::Palette;



/// 控制窗发给运行时的动作。失败文案由运行时按服务端错误或 i18n 回填。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollCommand {
    Start,
    Pause,
    Resume,
    Undo,
    Finish,
    FinishCopy,
    FinishQuickSave,
    Cancel,
    SetAxis(CaptureAxis),
    SetAutoScroll(bool),
    SetAutoScrollSpeed(AutoScrollSpeed),
    SetAutoFinish(bool),
    /// 用户拖动长截图控制卡标题区移动窗口位置。
    StartDrag,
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
static MANUAL_POSITION: Mutex<Option<(f64, f64)>> = Mutex::new(None);

fn placement_lock() -> MutexGuard<'static, Option<ScrollPlacement>> {
    PLACEMENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn manual_position_lock() -> MutexGuard<'static, Option<(f64, f64)>> {
    MANUAL_POSITION
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn set_placement(placement: ScrollPlacement) {
    *placement_lock() = Some(placement);
    *manual_position_lock() = None;
}

pub fn placement() -> Option<ScrollPlacement> {
    *placement_lock()
}

pub fn set_manual_position(pos: Option<(f64, f64)>) {
    *manual_position_lock() = pos;
}

pub fn manual_position() -> Option<(f64, f64)> {
    *manual_position_lock()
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
    auto_scroll: bool,
    auto_scroll_speed: AutoScrollSpeed,
    auto_scroll_supported: bool,
    auto_scroll_notice: Option<&'static str>,
    auto_finish: bool,
    preview_expanded: bool,
    notice: Option<ScrollNotice>,
    /// 实时降采样拼接缩略图快照。
    preview: Option<ScrollPreviewThumbnail>,
    /// 对应的 GPU 纹理缓存 `(revision, TextureHandle)`。
    preview_texture: Option<(u64, egui::TextureHandle)>,
    /// 控制窗首次拿到状态后通知核心开始自动滚动计时；只发一次。
    ready_signal: bool,
    /// 期望窗口高度发生变化（预览首帧到达/消失或手动展开/收起），提醒宿主重算安全外框。
    height_dirty: bool,
    focused: Option<Id>,
    dirty: bool,
}

impl Default for ScrollView {
    fn default() -> Self {
        Self {
            status: None,
            axis: CaptureAxis::Vertical,
            auto_scroll: scroll::auto_scroll_enabled(),
            auto_scroll_speed: scroll::auto_scroll_speed(),
            auto_scroll_supported: scroll::auto_scroll_supported(),
            auto_scroll_notice: scroll::auto_scroll_fallback_notice(),
            auto_finish: scroll::auto_finish_enabled(),
            preview_expanded: false,
            notice: None,
            preview: None,
            preview_texture: None,
            ready_signal: false,
            height_dirty: false,
            focused: None,
            dirty: true,
        }
    }
}

impl ScrollView {
    pub fn new() -> Self {
        Self::default()
    }

    fn t(&self, key: &str) -> String {
        i18n::t(key)
    }

    fn tp(&self, key: &str, params: &[(&str, &str)]) -> String {
        i18n::tp(key, params)
    }

    /// 核心状态快照（运行时按事件驱动灌入；测试可显式设置）。
    pub fn apply_status(&mut self, status: Option<ScrollStatus>) {
        if let Some(status) = status.as_ref() {
            self.axis = status.axis;
            self.auto_scroll = scroll::auto_scroll_enabled();
            self.auto_scroll_speed = scroll::auto_scroll_speed();
            self.auto_scroll_supported = scroll::auto_scroll_supported();
            self.auto_scroll_notice = scroll::auto_scroll_fallback_notice();
            self.auto_finish = scroll::auto_finish_enabled();
            // 首次拿到状态即说明控制窗已经能显示方向与动作，允许核心开始计时。
            if self.status.is_none() {
                self.ready_signal = true;
            }
        } else {
            if self.preview.is_some() || self.preview_expanded {
                self.height_dirty = true;
            }
            self.preview = None;
            self.preview_texture = None;
            self.preview_expanded = false;
        }
        if self.status != status {
            self.status = status;
            self.dirty = true;
        }
    }

    pub fn set_auto_scroll(&mut self, enabled: bool) {
        if self.auto_scroll != enabled {
            self.auto_scroll = enabled;
            self.dirty = true;
        }
    }

    pub fn set_auto_scroll_speed(&mut self, speed: AutoScrollSpeed) {
        if self.auto_scroll_speed != speed {
            self.auto_scroll_speed = speed;
            self.dirty = true;
        }
    }

    pub fn auto_scroll_speed(&self) -> AutoScrollSpeed {
        self.auto_scroll_speed
    }

    pub fn preview_expanded(&self) -> bool {
        self.preview_expanded
    }

    /// 供宿主按实时预览展开状态动态调整控制窗高度（保持清晰尾部视口）。
    pub fn desired_window_height(&self) -> f32 {
        if self.preview.is_some() {
            if self.preview_expanded {
                396.0
            } else {
                308.0
            }
        } else {
            232.0
        }
    }

    /// 取出本帧产生的窗口高度变更请求（展开/收起按钮点击或预览出现/消失时触发）。
    pub fn take_height_request(&mut self) -> Option<f32> {
        if std::mem::take(&mut self.height_dirty) {
            Some(self.desired_window_height())
        } else {
            None
        }
    }

    pub fn set_auto_finish(&mut self, enabled: bool) {
        if self.auto_finish != enabled {
            self.auto_finish = enabled;
            self.dirty = true;
        }
    }

    /// 应用新的实时拼接缩略图（仅版本号变化时更新并触发重绘）。
    pub fn apply_preview(&mut self, preview: Option<ScrollPreviewThumbnail>) {
        let incoming_rev = preview.as_ref().map(|item| item.revision);
        let current_rev = self.preview.as_ref().map(|item| item.revision);
        if incoming_rev == current_rev && preview.is_some() == self.preview.is_some() {
            return;
        }
        let had_preview = self.preview.is_some();
        if preview.is_none() {
            self.preview_texture = None;
        }
        self.preview = preview;
        if had_preview != self.preview.is_some() {
            self.height_dirty = true;
        }
        self.dirty = true;
    }

    pub fn preview_revision(&self) -> u64 {
        self.preview.as_ref().map(|item| item.revision).unwrap_or(0)
    }

    pub fn preview(&self) -> Option<&ScrollPreviewThumbnail> {
        self.preview.as_ref()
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
            "ready" => self.t("scroll.status.ready"),
            "paused" => self.t("scroll.status.paused"),
            "running" if status.axis == CaptureAxis::Horizontal => {
                self.t("scroll.status.running.horizontal")
            }
            "running" => self.t("scroll.status.running"),
            "unchanged" if status.axis == CaptureAxis::Horizontal => {
                self.t("scroll.status.unchanged.horizontal")
            }
            "unchanged" => self.t("scroll.status.unchanged"),
            "bottom_reached" => self.t("scroll.status.bottom_reached"),
            "fast" => self.t("scroll.status.fast"),
            "no_match" => self.t("scroll.status.no_match"),
            "limit" if status.axis == CaptureAxis::Horizontal => {
                self.t("scroll.status.limit.horizontal")
            }
            "limit" => self.t("scroll.status.limit"),
            "finishing" => self.tp(
                "scroll.status.finishing_segments",
                &[("count", &status.segment_count.to_string())],
            ),
            "failed" => self.t("scroll.status.failed"),
            _ => self.t("scroll.status.running"),
        };
        let attention = matches!(
            status.state.as_str(),
            "unchanged" | "bottom_reached" | "paused" | "fast" | "no_match" | "failed"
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

/// 控制窗的重绘周期：长截图控制卡已全面升级为 `UiCommand::ScrollStatusChanged`
/// 事件驱动刷新，静态态（ready/limit/failed/unchanged）与运行态均零轮询空转。
pub(crate) fn repaint_interval(_view: &ScrollView) -> Option<Duration> {
    None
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
    let paused = view
        .status
        .as_ref()
        .is_some_and(|status| status.state == "paused");
    let has_content = view
        .status
        .as_ref()
        .is_some_and(|status| status.appended > 0);
    let can_undo = view.status.as_ref().is_some_and(|status| status.can_undo);

    ui.spacing_mut().item_spacing.y = 6.0;
    ui.horizontal(|ui| {
        // 顶部抓手：按住拖动即可自由移动长截图控制卡。
        let (grip_rect, grip_resp) =
            ui.allocate_exact_size(Vec2::new(14.0, 20.0), Sense::drag());
        let grip_color = if grip_resp.hovered() || grip_resp.dragged() {
            palette.ink
        } else {
            palette.muted
        };
        for row in 0..3 {
            for col in 0..2 {
                let cx = grip_rect.left() + 4.5 + col as f32 * 5.0;
                let cy = grip_rect.top() + 5.0 + row as f32 * 5.0;
                ui.painter()
                    .circle_filled(egui::pos2(cx, cy), 1.25, grip_color);
            }
        }
        if grip_resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
        if grip_resp.drag_started() {
            commands.push(ScrollCommand::StartDrag);
        }
        grip_resp.on_hover_text(view.t("scroll.drag_hint"));

        design::panel_title(ui, "long", view.t("scroll.title"));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(status) = &view.status {
                if status.appended > 0 {
                    let key = if status.axis == CaptureAxis::Horizontal {
                        "scroll.appended.horizontal"
                    } else {
                        "scroll.appended"
                    };
                    ui.label(
                        RichText::new(view.tp(key, &[("count", &status.appended.to_string())]))
                            .font(FontId::monospace(11.5))
                            .color(palette.accent),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("{} × {}", status.width, status.height))
                            .font(FontId::monospace(11.5))
                            .color(palette.muted),
                    );
                }
            }
        });
    });

    let height = (ui.available_height() - 36.0).max(40.0);
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .max_height(height)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let locked_tip = view.t("scroll.axis.locked");
                for (axis, key) in [
                    (CaptureAxis::Vertical, "scroll.axis.vertical"),
                    (CaptureAxis::Horizontal, "scroll.axis.horizontal"),
                ] {
                    let response = ui
                        .add_enabled_ui(!locked && !finishing, |ui| {
                            design::choice(ui, &view.t(key), axis == view.axis, None)
                        })
                        .inner
                        .on_disabled_hover_text(&locked_tip);
                    if response.clicked() && axis != view.axis {
                        view.axis = axis;
                        view.dirty = true;
                        commands.push(ScrollCommand::SetAxis(axis));
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let options_btn = ui
                        .add_enabled(
                            !finishing,
                            egui::Button::new(
                                RichText::new(view.t("scroll.options"))
                                    .size(12.5)
                                    .color(palette.ink),
                            )
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(48.0, 26.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand);
                    egui::Popup::menu(&options_btn)
                        .id(Id::unique("cropmark-scroll-options-menu"))
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .show(|ui| {
                            ui.set_min_width(156.0);
                            let auto_tip = view
                                .auto_scroll_notice
                                .map(|key| view.t(key))
                                .unwrap_or_else(|| view.t("scroll.auto_scroll_hint"));
                            let mut auto_scroll = view.auto_scroll && view.auto_scroll_supported;
                            let auto_resp = ui
                                .add_enabled(
                                    !finishing && view.auto_scroll_supported,
                                    egui::Checkbox::new(&mut auto_scroll, view.t("scroll.auto_scroll")),
                                )
                                .on_hover_text(&auto_tip)
                                .on_disabled_hover_text(&auto_tip);
                            if auto_resp.changed() {
                                view.auto_scroll = auto_scroll;
                                view.dirty = true;
                                commands.push(ScrollCommand::SetAutoScroll(view.auto_scroll));
                            }
                            if view.auto_scroll_supported {
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new(view.t("scroll.speed.label"))
                                        .small()
                                        .color(palette.muted),
                                );
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for candidate in AutoScrollSpeed::ALL {
                                        let selected = view.auto_scroll_speed == candidate;
                                        let resp = ui
                                            .add_enabled_ui(!finishing && view.auto_scroll, |ui| {
                                                design::choice(
                                                    ui,
                                                    &view.t(candidate.i18n_key()),
                                                    selected,
                                                    None,
                                                )
                                            })
                                            .inner;
                                        if resp.clicked() && !selected {
                                            view.auto_scroll_speed = candidate;
                                            view.dirty = true;
                                            commands.push(ScrollCommand::SetAutoScrollSpeed(
                                                candidate,
                                            ));
                                        }
                                    }
                                });
                                ui.add_space(2.0);
                            }
                            let mut auto_finish = view.auto_finish;
                            let finish_resp = ui
                                .add_enabled(
                                    !finishing,
                                    egui::Checkbox::new(&mut auto_finish, view.t("scroll.auto_finish")),
                                )
                                .on_hover_text(view.t("scroll.auto_finish_hint"));
                            if finish_resp.changed() {
                                view.auto_finish = auto_finish;
                                view.dirty = true;
                                commands.push(ScrollCommand::SetAutoFinish(view.auto_finish));
                            }
                        });
                });
            });

            let (status_text, attention) = view.status_text();
            let state_name = view
                .status
                .as_ref()
                .map(|status| status.state.clone())
                .unwrap_or_default();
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

            Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::NONE)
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
                        let hint_key = if view.axis == CaptureAxis::Horizontal {
                            "scroll.hint.horizontal"
                        } else {
                            "scroll.hint"
                        };
                        let status_tip = if let Some(status) = &view.status {
                            format!(
                                "{}\n{}",
                                view.t(hint_key),
                                view.tp(
                                    "scroll.watching",
                                    &[
                                        ("width", &status.width.to_string()),
                                        ("height", &status.height.to_string()),
                                    ],
                                )
                            )
                        } else {
                            view.t(hint_key)
                        };
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let (dot, _) =
                                ui.allocate_exact_size(Vec2::new(10.0, 15.0), egui::Sense::hover());
                            ui.painter().circle_filled(
                                dot.center(),
                                5.0,
                                dot_color.gamma_multiply(0.22),
                            );
                            ui.painter().circle_filled(dot.center(), 3.0, dot_color);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(status_text).size(13.0).color(color),
                                )
                                .wrap_mode(egui::TextWrapMode::Wrap),
                            )
                            .on_hover_text(status_tip);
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

                    if let Some(thumb) = view.preview.clone() {
                        if thumb.width > 0
                            && thumb.height > 0
                            && thumb.rgba.len() >= (thumb.width as usize * thumb.height as usize * 4)
                        {
                            let needs_upload = view
                                .preview_texture
                                .as_ref()
                                .is_none_or(|(rev, _)| *rev != thumb.revision);
                            if needs_upload {
                                let image = egui::ColorImage::from_rgba_unmultiplied(
                                    [thumb.width as usize, thumb.height as usize],
                                    &thumb.rgba[..thumb.width as usize * thumb.height as usize * 4],
                                );
                                let handle = ui.ctx().load_texture(
                                    "cropmark-scroll-preview",
                                    image,
                                    egui::TextureOptions::LINEAR,
                                );
                                view.preview_texture = Some((thumb.revision, handle));
                            }
                            if let Some(handle) =
                                view.preview_texture.as_ref().map(|(_, h)| h.clone())
                            {
                                // R8: 固定合理宽度的尾部切片视口，彻底告别 72px 压扁细线；支持展开/收起预览高度。
                                let viewport_h: f32 = if view.preview_expanded { 200.0 } else { 118.0 };
                                let aspect = (thumb.width as f32 / thumb.height as f32).max(0.05);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(view.t("scroll.preview.title"))
                                            .small()
                                            .color(palette.muted),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            let toggle_key = if view.preview_expanded {
                                                "scroll.preview.collapse"
                                            } else {
                                                "scroll.preview.expand"
                                            };
                                            if ui
                                                .small_button(view.t(toggle_key))
                                                .on_hover_cursor(CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                view.preview_expanded = !view.preview_expanded;
                                                view.height_dirty = true;
                                                view.dirty = true;
                                            }
                                        },
                                    );
                                });
                                if view.axis == CaptureAxis::Horizontal {
                                    let draw_h = (viewport_h - 8.0).max(56.0);
                                    let draw_w = (draw_h * aspect).max(64.0);
                                    egui::ScrollArea::horizontal()
                                        .id_salt("cropmark-scroll-preview-h")
                                        .max_height(viewport_h)
                                        .stick_to_right(true)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Image::from_texture(&handle)
                                                    .fit_to_exact_size(Vec2::new(draw_w, draw_h))
                                                    .corner_radius(CornerRadius::same(6)),
                                            );
                                        });
                                } else {
                                    let draw_w = ui.available_width().max(120.0);
                                    let draw_h = (draw_w / aspect).max(36.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt("cropmark-scroll-preview-v")
                                        .max_height(viewport_h)
                                        .stick_to_bottom(true)
                                        .show(ui, |ui| {
                                            ui.add(
                                                egui::Image::from_texture(&handle)
                                                    .fit_to_exact_size(Vec2::new(draw_w, draw_h))
                                                    .corner_radius(CornerRadius::same(6)),
                                            );
                                        });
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
                        ui.add(
                            egui::Label::new(RichText::new(&notice.text).small().color(color))
                                .wrap(),
                        );
                    } else if let Some(notice_key) = view.auto_scroll_notice {
                        if !attention && !finishing {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(view.t(notice_key))
                                        .small()
                                        .color(palette.warning),
                                )
                                .wrap(),
                            );
                        }
                    }
                });

            if let Some(interval) = repaint_interval(view) {
                ui.ctx().request_repaint_after(interval);
            }
        });

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let undo = ui
            .add_enabled_ui(can_undo && !finishing, |ui| {
                design::icon_button(ui, "undo", &view.t("scroll.undo"))
            })
            .inner;
        if undo
            .on_disabled_hover_text(view.t("scroll.undo.empty"))
            .clicked()
        {
            commands.push(ScrollCommand::Undo);
        }
        if locked && !finishing {
            let (icon, label, cmd) = if paused {
                ("play", view.t("scroll.resume"), ScrollCommand::Resume)
            } else {
                ("pause", view.t("scroll.pause"), ScrollCommand::Pause)
            };
            if design::icon_button(ui, icon, &label).clicked() {
                commands.push(cmd);
            }
        }
        if has_content && !finishing {
            if design::icon_button(ui, "copy", &view.t("scroll.copy_direct")).clicked() {
                commands.push(ScrollCommand::FinishCopy);
            }
            if design::icon_button(ui, "save", &view.t("scroll.quick_save_direct")).clicked() {
                commands.push(ScrollCommand::FinishQuickSave);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ready && design::action(ui, "play", &view.t("scroll.start"), true).clicked() {
                commands.push(ScrollCommand::Start);
            }
            let finish = ui
                .add_enabled_ui(view.status.is_some() && !finishing, |ui| {
                    design::action(ui, "check", &view.t("scroll.finish"), !ready)
                })
                .inner;
            if finish.clicked() {
                commands.push(ScrollCommand::Finish);
            }
            let cancel = ui.add_enabled(
                !finishing,
                egui::Button::new(RichText::new(view.t("scroll.cancel")).color(palette.ink))
                    .corner_radius(CornerRadius::same(9))
                    .min_size(Vec2::new(50.0, 30.0)),
            );
            if cancel
                .on_hover_text(view.t("scroll.cancel_title"))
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
