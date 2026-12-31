//! 截后角落快捷浮窗（Quick Access Overlay，R2）。
//!
//! 可选开关（默认关闭）：截后在光标所在显示器工作区四角之一以不抢焦点的透明浮窗
//! 呈现最多 3 张有序堆叠的缩略图卡片，支持悬停暂停倒计时、直接向外拖拽文件、
//! 一键复制、复制为文件、一键快存、贴图、点击进入预览标注及收起关闭。
//! 再次触发截屏前由 `hide_product_surfaces` 强制隐藏并等待不可见，确保绝不入镜。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{
    Align, CentralPanel, Color32, ColorImage, CornerRadius, Frame as EguiFrame, Id, Layout,
    Margin, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
    WidgetInfo,
};

use crate::capture::buffer::{fit_display, resize_rgba, Frame};
use crate::hotkeys::CaptureMode;
use crate::i18n;
use crate::settings::{QuickAccessCorner, QuickAccessSettings};
use crate::ui::design;
use crate::ui::theme::Palette;
use crate::ui::toast::work_area::WorkArea;

/// 同时堆叠显示的卡片数量上限。
pub const MAX_CARDS: usize = 3;
/// 单张快捷卡片逻辑宽度。
pub const CARD_WIDTH: f32 = 296.0;
/// 单张快捷卡片逻辑高度。
pub const CARD_HEIGHT: f32 = 156.0;
/// 卡片之间的垂直间距。
pub const CARD_GAP: f32 = 10.0;
/// 透明容器窗四周留白（容纳边框与圆角抗锯齿）。
pub const WINDOW_PADDING: f32 = 6.0;
/// 距离显示器工作区边缘的停靠留白。
pub const CORNER_MARGIN: f64 = 24.0;

const THUMB_MAX_EDGE: u32 = 480;
const DRAG_OUT_THRESHOLD: f32 = 8.0;

/// 推送进角落快捷浮窗的一条新成品载荷。
#[derive(Clone)]
pub struct QuickAccessItem {
    pub frame: Frame,
    pub mode: Option<CaptureMode>,
    pub saved_path: Option<PathBuf>,
}

impl std::fmt::Debug for QuickAccessItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuickAccessItem")
            .field("size", &(self.frame.width, self.frame.height))
            .field("mode", &self.mode)
            .field("saved_path", &self.saved_path)
            .finish()
    }
}

/// 浮窗内单张堆叠卡片的状态。
pub struct QuickAccessCard {
    pub id: u64,
    pub frame: Frame,
    pub mode: Option<CaptureMode>,
    pub saved_path: Option<PathBuf>,
    /// R1: 钉住态——开启后暂停该卡片的自动消失倒计时，超上限时优先保留。
    pub pinned: bool,
    remaining: Duration,
    total_duration: Duration,
    texture: Option<TextureHandle>,
    thumb_size: (u32, u32),
}

impl QuickAccessCard {
    pub fn remaining(&self) -> Duration {
        self.remaining
    }

    pub fn progress(&self) -> f32 {
        let total = self.total_duration.as_secs_f32();
        if total <= f32::EPSILON {
            return 0.0;
        }
        (self.remaining.as_secs_f32() / total).clamp(0.0, 1.0)
    }

    fn ensure_texture(&mut self, ctx: &egui::Context) -> Option<&TextureHandle> {
        if self.texture.is_none() && self.frame.width > 0 && self.frame.height > 0 {
            let (tw, th) = fit_display(self.frame.width, self.frame.height, THUMB_MAX_EDGE);
            let pixels = if (tw, th) == (self.frame.width, self.frame.height) {
                self.frame.rgba.clone()
            } else {
                resize_rgba(&self.frame, tw, th)
                    .map(|f| f.rgba)
                    .unwrap_or_else(|_| self.frame.rgba.clone())
            };
            let (w, h) = if pixels.len() == (tw as usize) * (th as usize) * 4 {
                (tw, th)
            } else {
                (self.frame.width, self.frame.height)
            };
            let image = ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &pixels);
            let handle = ctx.load_texture(
                format!("quick-access-card-{}", self.id),
                image,
                TextureOptions::LINEAR,
            );
            self.thumb_size = (w, h);
            self.texture = Some(handle);
        }
        self.texture.as_ref()
    }
}

/// 视图发给运行时的副作用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAccessCommand {
    DragOut { id: u64 },
    Copy { id: u64 },
    CopyFile { id: u64 },
    QuickSave { id: u64 },
    Pin { id: u64 },
    /// R1: 切换卡片「钉住（暂停自动消失倒计时）」状态。
    TogglePin { id: u64 },
    /// R1: 一键「取字（离线 OCR）」，按 R5 `DirectOcrMode` 静默直出或打开预览 OCR。
    Ocr { id: u64 },
    OpenPreview { id: u64 },
    Dismiss { id: u64 },
    DismissAll,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAccessOutcome {
    None,
    Commands(Vec<QuickAccessCommand>),
    /// 全部卡片已过期或关闭，宿主应销毁浮窗释放资源。
    Close,
}

/// 角落快捷浮窗的纯状态机与视图。
pub struct QuickAccessView {
    cards: VecDeque<QuickAccessCard>,
    next_id: u64,
    corner: QuickAccessCorner,
    duration: Duration,
    hovered: bool,
    last_tick: Option<Instant>,
    size: Vec2,
    pending_size: Option<Vec2>,
    dirty: bool,
    drag_origin: Option<(u64, Pos2)>,
    drag_triggered: bool,
}

impl Default for QuickAccessView {
    fn default() -> Self {
        Self::new(QuickAccessSettings::default())
    }
}

impl QuickAccessView {
    pub fn new(settings: QuickAccessSettings) -> Self {
        let settings = settings.sanitized();
        let initial = Self::size_for_count(1);
        Self {
            cards: VecDeque::new(),
            next_id: 1,
            corner: settings.corner,
            duration: settings.duration(),
            hovered: false,
            last_tick: None,
            size: initial,
            pending_size: None,
            dirty: false,
            drag_origin: None,
            drag_triggered: false,
        }
    }

    pub fn sync(&mut self, settings: QuickAccessSettings) {
        let settings = settings.sanitized();
        self.corner = settings.corner;
        self.duration = settings.duration();
        self.dirty = true;
    }

    pub fn corner(&self) -> QuickAccessCorner {
        self.corner
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }

    pub fn is_hovered(&self) -> bool {
        self.hovered
    }

    pub fn card(&self, id: u64) -> Option<&QuickAccessCard> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub fn cards(&self) -> &VecDeque<QuickAccessCard> {
        &self.cards
    }

    /// R1: 截屏隐藏销毁浮窗时仅释放 GPU 纹理，持久化保留卡片队列供连续截屏堆叠或取消后恢复。
    pub fn release_textures(&mut self) {
        for card in &mut self.cards {
            card.texture = None;
        }
        self.hovered = false;
        self.drag_origin = None;
        self.drag_triggered = false;
    }

    /// 托盘彻底空闲时淘汰所有未钉住的暂存卡片以释放原始 RGBA 像素内存。
    pub fn clear_unpinned(&mut self) {
        self.cards.retain(|card| card.pinned);
        if !self.cards.is_empty() {
            self.update_size();
        }
    }

    /// 切换指定卡片的钉住状态（暂停/恢复自动消失倒计时），返回切换后的状态。
    pub fn toggle_pin(&mut self, id: u64) -> Option<bool> {
        let card = self.cards.iter_mut().find(|card| card.id == id)?;
        card.pinned = !card.pinned;
        self.dirty = true;
        Some(card.pinned)
    }

    pub fn set_card_saved_path(&mut self, id: u64, path: PathBuf) {
        if let Some(card) = self.cards.iter_mut().find(|card| card.id == id) {
            card.saved_path = Some(path);
        }
    }

    pub fn size(&self) -> Vec2 {
        self.size
    }

    pub fn take_size_request(&mut self) -> Option<Vec2> {
        self.pending_size.take()
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    /// 推入一张新卡片；先按经过时间扣减既有未钉住卡片倒计时（避免过期旧卡被重置复活），
    /// 超过 [`MAX_CARDS`] 时优先淘汰最早的未钉住卡片；全部钉住时再淘汰最早一张。
    pub fn push(&mut self, item: QuickAccessItem, now: Instant) -> u64 {
        let _ = self.tick(now, self.hovered);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        while self.cards.len() >= MAX_CARDS {
            if let Some(pos) = self.cards.iter().position(|card| !card.pinned) {
                self.cards.remove(pos);
            } else {
                self.cards.pop_front();
            }
        }
        self.cards.push_back(QuickAccessCard {
            id,
            frame: item.frame,
            mode: item.mode,
            saved_path: item.saved_path,
            pinned: false,
            remaining: self.duration,
            total_duration: self.duration,
            texture: None,
            thumb_size: (0, 0),
        });
        self.last_tick = Some(now);
        self.update_size();
        self.dirty = true;
        id
    }

    /// 移除指定卡片；返回移除后队列是否已空。
    pub fn dismiss(&mut self, id: u64) -> bool {
        if let Some(pos) = self.cards.iter().position(|card| card.id == id) {
            self.cards.remove(pos);
            self.update_size();
            self.dirty = true;
        }
        self.cards.is_empty()
    }

    pub fn dismiss_all(&mut self) {
        self.cards.clear();
        self.drag_origin = None;
        self.drag_triggered = false;
        self.dirty = true;
    }

    /// 推进倒计时状态机：悬停期间暂停全部倒计时，非悬停期间仅扣减未钉住卡片并清理到期卡片。
    /// 已钉住卡片永不自动过期。返回 `true` 表示队列已清空。
    pub fn tick(&mut self, now: Instant, hovered: bool) -> bool {
        self.hovered = hovered;
        if let Some(prev) = self.last_tick {
            if !hovered {
                let elapsed = now.saturating_duration_since(prev);
                if !elapsed.is_zero() {
                    let before = self.cards.len();
                    for card in &mut self.cards {
                        if !card.pinned {
                            card.remaining = card.remaining.saturating_sub(elapsed);
                        }
                    }
                    self.cards
                        .retain(|card| card.pinned || !card.remaining.is_zero());
                    if self.cards.len() != before {
                        self.update_size();
                        self.dirty = true;
                    }
                }
            }
        }
        self.last_tick = Some(now);
        self.cards.is_empty()
    }

    pub fn size_for_count(count: usize) -> Vec2 {
        let n = count.clamp(1, MAX_CARDS) as f32;
        let width = CARD_WIDTH + WINDOW_PADDING * 2.0;
        let height = n * CARD_HEIGHT + (n - 1.0) * CARD_GAP + WINDOW_PADDING * 2.0;
        Vec2::new(width.round(), height.ceil())
    }

    fn update_size(&mut self) {
        if self.cards.is_empty() {
            return;
        }
        let target = Self::size_for_count(self.cards.len());
        if self.size != target {
            self.size = target;
            self.pending_size = Some(target);
        }
    }

    /// 绘制透明堆叠浮窗内容。
    pub fn ui(&mut self, root: &mut Ui, now: Instant) -> QuickAccessOutcome {
        if self.cards.is_empty() {
            return QuickAccessOutcome::Close;
        }
        let popup_open = egui::Popup::is_any_open(root.ctx());
        let pointer_inside = root.rect_contains_pointer(root.max_rect()) || popup_open;
        if self.tick(now, pointer_inside) {
            return QuickAccessOutcome::Close;
        }
        if !popup_open
            && root.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.dismiss_all();
            return QuickAccessOutcome::Commands(vec![QuickAccessCommand::DismissAll]);
        }

        let palette = Palette::from_ui(root);
        let mut commands = Vec::new();
        let bottom_anchored = matches!(
            self.corner,
            QuickAccessCorner::BottomLeft | QuickAccessCorner::BottomRight
        );
        let hovered_any = self.hovered;
        // 底部停靠时按最旧在上、最新在下堆叠，新卡片紧贴角落；顶部停靠反之（最新在顶）。
        let order: Vec<usize> = if bottom_anchored {
            (0..self.cards.len()).collect()
        } else {
            (0..self.cards.len()).rev().collect()
        };

        let mut drag_origin = self.drag_origin;
        let mut drag_triggered = self.drag_triggered;

        CentralPanel::default()
            .frame(EguiFrame::NONE.inner_margin(Margin::same(WINDOW_PADDING as i8)))
            .show(root, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(0.0, CARD_GAP);
                for index in order {
                    let card = &mut self.cards[index];
                    render_card(
                        ui,
                        card,
                        palette,
                        hovered_any,
                        &mut drag_origin,
                        &mut drag_triggered,
                        &mut commands,
                    );
                }
            });

        self.drag_origin = drag_origin;
        self.drag_triggered = drag_triggered;
        if !root.input(|input| input.pointer.primary_down()) {
            self.drag_origin = None;
            self.drag_triggered = false;
        }

        if !commands.is_empty() {
            return QuickAccessOutcome::Commands(commands);
        }
        if !self.hovered && self.cards.iter().any(|c| !c.pinned) {
            // 仅存在未钉住卡片时平滑刷新倒计时条，全钉住态零空转。
            let min_rem = self
                .cards
                .iter()
                .filter(|c| !c.pinned)
                .map(|c| c.remaining)
                .min()
                .unwrap_or(Duration::from_millis(80));
            let step = min_rem
                .min(Duration::from_millis(80))
                .max(Duration::from_millis(16));
            root.ctx().request_repaint_after(step);
        }
        QuickAccessOutcome::None
    }
}

fn render_card(
    ui: &mut Ui,
    card: &mut QuickAccessCard,
    palette: Palette,
    paused: bool,
    drag_origin: &mut Option<(u64, Pos2)>,
    drag_triggered: &mut bool,
    commands: &mut Vec<QuickAccessCommand>,
) {
    let card_id = card.id;
    let dims_label = format!("{}×{}", card.frame.width, card.frame.height);
    let progress = card.progress();
    let texture = card.ensure_texture(ui.ctx()).cloned();
    let thumb_aspect = if card.thumb_size.1 > 0 {
        card.thumb_size.0 as f32 / card.thumb_size.1 as f32
    } else if card.frame.height > 0 {
        card.frame.width as f32 / card.frame.height as f32
    } else {
        16.0 / 9.0
    };

    EguiFrame::new()
        .fill(palette.elevated)
        .stroke(Stroke::new(1.0, palette.line_strong))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(8))
        .show(ui, |ui| {
            ui.set_width(CARD_WIDTH - 16.0);
            ui.set_height(CARD_HEIGHT - 16.0);
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);

            // 缩略图区域：点击进入预览标注，按住拖拽超过阈值发起系统原生文件拖出。
            let thumb_area_size = Vec2::new(ui.available_width(), 96.0);
            let (thumb_rect, thumb_resp) =
                ui.allocate_exact_size(thumb_area_size, Sense::click_and_drag());
            thumb_resp.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    i18n::t("quick_access.action.preview"),
                )
            });

            // 绘制缩略图底板与等比图像。
            ui.painter()
                .rect_filled(thumb_rect, CornerRadius::same(9), palette.panel);
            if let Some(ref tex) = texture {
                let avail_w = (thumb_rect.width() - 6.0).max(1.0);
                let avail_h = (thumb_rect.height() - 6.0).max(1.0);
                let (draw_w, draw_h) = if avail_w / avail_h > thumb_aspect {
                    (avail_h * thumb_aspect, avail_h)
                } else {
                    (avail_w, avail_w / thumb_aspect.max(0.05))
                };
                let img_rect =
                    Rect::from_center_size(thumb_rect.center(), Vec2::new(draw_w, draw_h));
                ui.painter().image(
                    tex.id(),
                    img_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            if thumb_resp.has_focus() {
                ui.painter().rect_stroke(
                    thumb_rect,
                    CornerRadius::same(9),
                    Stroke::new(1.5, palette.accent),
                    StrokeKind::Inside,
                );
            }

            // 右上角：钉住开关 + 关闭按钮（在缩略图之上独立命中）。
            let keep_rect = Rect::from_min_size(
                Pos2::new(thumb_rect.right() - 48.0, thumb_rect.top() + 5.0),
                Vec2::splat(20.0),
            );
            let keep_label = i18n::t(if card.pinned {
                "quick_access.action.unkeep"
            } else {
                "quick_access.action.keep"
            });
            let keep_resp = ui.interact(
                keep_rect,
                ui.scope_id().with(("qa-keep", card_id)),
                Sense::click(),
            );
            keep_resp.widget_info(|| {
                WidgetInfo::selected(Role::Button, true, card.pinned, keep_label.clone())
            });
            let keep_bg = if card.pinned {
                palette.accent
            } else if keep_resp.hovered() || keep_resp.has_focus() {
                Color32::from_black_alpha(190)
            } else {
                Color32::from_black_alpha(135)
            };
            ui.painter()
                .circle_filled(keep_rect.center(), 10.0, keep_bg);
            if keep_resp.has_focus() {
                ui.painter().circle_stroke(
                    keep_rect.center(),
                    10.5,
                    Stroke::new(1.5, palette.accent),
                );
            }
            design::paint(
                ui,
                "star",
                keep_rect.center(),
                Vec2::splat(11.0),
                if card.pinned {
                    palette.on_accent
                } else {
                    Color32::WHITE
                },
            );
            let keep_tip = format!("{keep_label} · {}", i18n::t("quick_access.action.keep_title"));
            let keep_clicked = keep_resp
                .on_hover_text(keep_tip)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();

            if card.pinned {
                let badge_text = i18n::t("quick_access.badge.kept");
                let badge_rect = Rect::from_min_size(
                    Pos2::new(thumb_rect.left() + 6.0, thumb_rect.top() + 6.0),
                    Vec2::new(46.0, 18.0),
                );
                ui.painter().rect_filled(
                    badge_rect,
                    CornerRadius::same(9),
                    palette.accent.gamma_multiply(0.9),
                );
                ui.painter().text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    badge_text,
                    egui::FontId::proportional(10.5),
                    palette.on_accent,
                );
            }

            let close_rect = Rect::from_min_size(
                Pos2::new(thumb_rect.right() - 24.0, thumb_rect.top() + 5.0),
                Vec2::splat(20.0),
            );
            let close_resp = ui.interact(
                close_rect,
                ui.scope_id().with(("qa-close", card_id)),
                Sense::click(),
            );
            close_resp.widget_info(|| {
                WidgetInfo::labeled(
                    Role::Button,
                    true,
                    i18n::t("quick_access.action.dismiss"),
                )
            });
            let close_bg = if close_resp.hovered() || close_resp.has_focus() {
                Color32::from_black_alpha(190)
            } else {
                Color32::from_black_alpha(135)
            };
            ui.painter()
                .circle_filled(close_rect.center(), 10.0, close_bg);
            if close_resp.has_focus() {
                ui.painter().circle_stroke(
                    close_rect.center(),
                    10.5,
                    Stroke::new(1.5, palette.accent),
                );
            }
            design::paint(
                ui,
                "close",
                close_rect.center(),
                Vec2::splat(11.0),
                Color32::WHITE,
            );
            let close_clicked = close_resp
                .on_hover_text(i18n::t("quick_access.action.dismiss"))
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked();
            if keep_clicked {
                card.pinned = !card.pinned;
                commands.push(QuickAccessCommand::TogglePin { id: card_id });
            } else if close_clicked {
                commands.push(QuickAccessCommand::Dismiss { id: card_id });
            } else {
                // 处理缩略图拖出与点击进预览。
                if thumb_resp.drag_started() {
                    if let Some(pos) =
                        ui.input(|i| i.pointer.press_origin().or(i.pointer.interact_pos()))
                    {
                        *drag_origin = Some((card_id, pos));
                        *drag_triggered = false;
                    }
                }
                if thumb_resp.dragged() && !*drag_triggered {
                    if let (Some((origin_id, origin)), Some(curr)) =
                        (*drag_origin, ui.input(|i| i.pointer.interact_pos()))
                    {
                        if origin_id == card_id && origin.distance(curr) >= DRAG_OUT_THRESHOLD {
                            *drag_triggered = true;
                            commands.push(QuickAccessCommand::DragOut { id: card_id });
                        }
                    }
                }
                if thumb_resp.clicked() && !*drag_triggered {
                    commands.push(QuickAccessCommand::OpenPreview { id: card_id });
                }
                let thumb_tip = format!("{dims_label} · {}", i18n::t("quick_access.thumb_hint"));
                thumb_resp
                    .on_hover_text(thumb_tip)
                    .on_hover_cursor(egui::CursorIcon::Grab);
            }

            // 极细倒计时进度条（已钉住或悬停时柔和暂停显示）。
            let (bar_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 3.0), Sense::hover());
            ui.painter()
                .rect_filled(bar_rect, CornerRadius::same(2), palette.line);
            let fill_w = if card.pinned {
                bar_rect.width()
            } else {
                (bar_rect.width() * progress).max(0.0)
            };
            if fill_w > 0.5 {
                let fill_rect =
                    Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, bar_rect.height()));
                let bar_color = if card.pinned || paused {
                    palette.accent.gamma_multiply(0.55)
                } else {
                    palette.accent
                };
                ui.painter()
                    .rect_filled(fill_rect, CornerRadius::same(2), bar_color);
            }

            // 底部快捷动作条：复制、取字（R1）、贴图、更多（快存与复制为文件）与编辑主按钮。
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;

                if qa_icon_button(ui, palette, "copy", &i18n::t("quick_access.action.copy"))
                    .clicked()
                {
                    commands.push(QuickAccessCommand::Copy { id: card_id });
                }
                if qa_icon_button(
                    ui,
                    palette,
                    "ocr",
                    &i18n::t("quick_access.action.ocr"),
                )
                .on_hover_text(i18n::t("quick_access.action.ocr_title"))
                .clicked()
                {
                    commands.push(QuickAccessCommand::Ocr { id: card_id });
                }
                if qa_icon_button(ui, palette, "pin", &i18n::t("quick_access.action.pin"))
                    .clicked()
                {
                    commands.push(QuickAccessCommand::Pin { id: card_id });
                }
                let more_resp = qa_icon_button(
                    ui,
                    palette,
                    "more",
                    &i18n::t("quick_access.action.more"),
                );
                egui::Popup::menu(&more_resp)
                    .id(Id::unique(("qa-more-menu", card_id)))
                    .align(egui::RectAlign::TOP_START)
                    .show(|ui| {
                        ui.set_min_width(148.0);
                        if ui
                            .button(i18n::t("quick_access.action.quick_save"))
                            .clicked()
                        {
                            commands.push(QuickAccessCommand::QuickSave { id: card_id });
                            ui.close();
                        }
                        if ui
                            .button(i18n::t("quick_access.action.copy_file"))
                            .clicked()
                        {
                            commands.push(QuickAccessCommand::CopyFile { id: card_id });
                            ui.close();
                        }
                    });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let preview_btn = design::action_sized(
                        ui,
                        "edit",
                        &i18n::t("quick_access.action.edit"),
                        true,
                        Vec2::new(84.0, 26.0),
                    )
                    .on_hover_text(i18n::t("quick_access.action.preview"));
                    if preview_btn.clicked() {
                        commands.push(QuickAccessCommand::OpenPreview { id: card_id });
                    }
                });
            });
        });
}

fn qa_icon_button(ui: &mut Ui, palette: Palette, icon: &str, label: &str) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(30.0, 26.0), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label.to_owned()));
    let active = resp.hovered() || resp.has_focus();
    let bg = if active {
        palette.accent_soft
    } else {
        Color32::TRANSPARENT
    };
    let fg = if active {
        palette.accent
    } else {
        palette.muted
    };
    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(1.5, palette.accent),
            StrokeKind::Inside,
        );
    }
    design::paint(ui, icon, rect.center(), Vec2::splat(16.0), fg);
    resp.on_hover_text(label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 按停靠角落计算快捷浮窗左上角逻辑坐标，始终钳制在目标显示器工作区内。
pub fn quick_access_origin(
    area: Option<WorkArea>,
    size: Vec2,
    corner: QuickAccessCorner,
) -> (f64, f64) {
    let Some(area) = area else {
        return (CORNER_MARGIN, CORNER_MARGIN);
    };
    let (ox, oy) = area.position;
    let (aw, ah) = area.size;
    let w = f64::from(size.x);
    let h = f64::from(size.y);
    let left_x = ox + CORNER_MARGIN;
    let right_x = (ox + aw - w - CORNER_MARGIN).max(left_x);
    let top_y = oy + CORNER_MARGIN;
    let bottom_y = (oy + ah - h - CORNER_MARGIN).max(top_y);
    match corner {
        QuickAccessCorner::TopLeft => (left_x, top_y),
        QuickAccessCorner::TopRight => (right_x, top_y),
        QuickAccessCorner::BottomLeft => (left_x, bottom_y),
        QuickAccessCorner::BottomRight => (right_x, bottom_y),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(width: u32, height: u32) -> QuickAccessItem {
        QuickAccessItem {
            frame: Frame {
                width,
                height,
                rgba: vec![120; (width * height * 4) as usize],
                scale: 1.0,
            },
            mode: Some(CaptureMode::Region),
            saved_path: None,
        }
    }

    #[test]
    fn quick_access_stacking_pin_countdown_pause_eviction_and_texture_release() {
        let settings = QuickAccessSettings {
            enabled: true,
            corner: QuickAccessCorner::BottomRight,
            duration_secs: 5,
        };
        let mut view = QuickAccessView::new(settings);
        let t0 = Instant::now();
        let id1 = view.push(sample_item(100, 80), t0);
        let id2 = view.push(sample_item(120, 80), t0 + Duration::from_secs(1));
        let id3 = view.push(sample_item(140, 80), t0 + Duration::from_secs(2));
        assert_eq!(view.len(), 3);

        // 钉住第 1 张卡片后推进超过 5 秒：第 1 张存活，未钉住的第 2/3 张过期消失。
        assert_eq!(view.toggle_pin(id1), Some(true));
        assert!(!view.tick(t0 + Duration::from_secs(10), false));
        assert_eq!(view.len(), 1);
        assert!(view.card(id1).is_some());
        assert!(view.card(id2).is_none());
        assert!(view.card(id3).is_none());

        // 连续再压入 3 张（总数超 3）：优先淘汰最早未钉住卡片，已钉住的 id1 保留！
        let t1 = t0 + Duration::from_secs(10);
        let id4 = view.push(sample_item(160, 80), t1);
        let id5 = view.push(sample_item(180, 80), t1 + Duration::from_millis(200));
        assert_eq!(view.len(), 3);
        let id6 = view.push(sample_item(200, 80), t1 + Duration::from_millis(400));
        assert_eq!(view.len(), 3);
        assert!(view.card(id1).is_some(), "pinned card must survive eviction");
        assert!(view.card(id4).is_none(), "oldest unpinned card evicted first");
        assert!(view.card(id5).is_some());
        assert!(view.card(id6).is_some());

        // 截屏隐藏释放纹理时保留队列与钉住状态。
        view.release_textures();
        assert_eq!(view.len(), 3);
        assert!(view.card(id1).unwrap().pinned);

        // 取消钉住后恢复自动倒计时退出。
        assert_eq!(view.toggle_pin(id1), Some(false));
        assert!(view.tick(t1 + Duration::from_secs(20), false));
        assert!(view.is_empty());

        // R1 无头 UI 交互：卡片「钉住」与一键「取字」按钮可点击并发出对应命令。
        use egui_kittest::{kittest::Queryable, Harness};
        let mut qa = QuickAccessView::new(settings);
        let card_id = qa.push(sample_item(160, 100), Instant::now());
        let mut harness = Harness::builder()
            .with_size(qa.size())
            .with_context_setup(|ctx| ctx.set_fonts(crate::ui::fonts::font_definitions().0))
            .build_ui_state(
                |ui, st: &mut (QuickAccessView, Vec<QuickAccessCommand>)| {
                    if let QuickAccessOutcome::Commands(cmds) = st.0.ui(ui, Instant::now()) {
                        st.1.extend(cmds);
                    }
                },
                (qa, Vec::new()),
            );
        harness.run();
        harness.get_by_label(&i18n::t("quick_access.action.keep")).click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&QuickAccessCommand::TogglePin { id: card_id }));
        assert!(harness.state().0.card(card_id).unwrap().pinned);

        harness.get_by_label(&i18n::t("quick_access.action.ocr")).click();
        harness.run();
        assert!(harness
            .state()
            .1
            .contains(&QuickAccessCommand::Ocr { id: card_id }));
    }
}
