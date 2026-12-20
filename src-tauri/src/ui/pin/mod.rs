//! 原生贴图窗口（R7）。
//!
//! 状态、几何、变换、编组与磁盘落盘都由 [`crate::pin`] 核心维护；本模块只
//! 负责把当前快照画成 egui 画面，并把用户动作转成 [`PinCommand`]。窗口移动、
//! 缩放、剪贴板、导出与再标注由 `ui::runtime` 执行，视图不直接接触 winit 或
//! 文件系统，因此可以用 `egui_kittest` 无头验证工具条、菜单与禁用状态。
//!
//! 与旧 WebView 版一致：画面铺满窗口、工具条浮在右上、右键/菜单键打开操作
//! 菜单、滚轮以光标为中心缩放、Esc 或双击关闭、编组后移动/缩放/关闭联动。

use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CursorIcon, Id, Key, Modifiers, Order, Pos2, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, Vec2,
};

use crate::capture::buffer::Frame;
use crate::i18n;
use crate::pin::{PinCopyKind, PinOptions, PinState};

#[cfg(test)]
mod tests;

/// 结果提示自动隐藏时长，与设置/历史/覆盖层共享（ADR-2）。
const NOTICE_HIDE: Duration = Duration::from_millis(3_600);
/// 工具条/提示与窗口边缘的留白。
const EDGE_MARGIN: f32 = 6.0;
/// 右下角缩放手柄边长。
const RESIZE_HANDLE: f32 = 14.0;
/// 贴图最小窗口尺寸；比这更小既看不清内容也点不中工具条。
const MIN_PIN_SIZE: (f64, f64) = (80.0, 60.0);
/// 滚轮累计阈值与空闲清零时间：一格滚轮（±100）恰好一步缩放。
const WHEEL_STEP: f32 = 100.0;
const WHEEL_IDLE: Duration = Duration::from_millis(250);
/// 透明度档位，与旧壳 1 → 0.75 → 0.5 → 0.25 循环一致。
pub const OPACITY_STEPS: [f32; 4] = [1.0, 0.75, 0.5, 0.25];

/// 视图发给运行时的副作用。运行时负责窗口、剪贴板、导出与再标注。
#[derive(Debug, Clone, PartialEq)]
pub enum PinCommand {
    Copy,
    Save,
    Rotate,
    FlipHorizontal,
    FlipVertical,
    SetOpacity(f32),
    SetClickThrough(bool),
    GroupAll,
    Ungroup,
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
    Close,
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

/// 贴图窗口的结果提示。错误常驻到下一次提示覆盖，普通提示自动隐藏。
#[derive(Debug, Clone)]
pub struct PinNotice {
    pub text: String,
    pub is_error: bool,
    pub until: Option<Instant>,
}

/// 一张贴图窗口的展示状态。真实状态由运行时光标处从核心快照灌入。
pub struct PinView {
    pub state: PinState,
    pub options: PinOptions,
    /// 当前打开的贴图数量（编组入口需要 ≥ 2）。
    pub pin_count: usize,
    pub menu_open: bool,
    pub menu_pos: Option<Pos2>,
    pub notice: Option<PinNotice>,
    pub focused: Option<Id>,
    texture: Option<egui::TextureHandle>,
    pending_frame: Option<Frame>,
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
            menu_open: false,
            menu_pos: None,
            notice: None,
            focused: None,
            texture: None,
            pending_frame: None,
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
                click_through: false,
                copy_kind: PinCopyKind::Image,
                logical_width: 1.0,
                logical_height: 1.0,
                window_width: 1.0,
                window_height: 1.0,
            },
            options,
        )
    }

    pub fn state(&self) -> &PinState {
        &self.state
    }

    /// 核心状态变化（旋转/缩放/编组/穿透）后同步显示。
    pub fn set_state(&mut self, state: PinState) {
        self.state = state;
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

    /// 换图：下一次绘制时上传为纹理。旋转/翻转/透明度/回写都走这里。
    pub fn set_frame(&mut self, frame: Frame) {
        self.pending_frame = Some(frame);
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
        self.dirty = true;
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn upload_pending(&mut self, ctx: &egui::Context) {
        let Some(frame) = self.pending_frame.take() else {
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
        self.texture = Some(ctx.load_texture(
            format!("pin-image-{}", self.state.label),
            image,
            egui::TextureOptions::LINEAR,
        ));
    }

    fn zoom_percent(&self) -> f64 {
        self.state.window_width / self.state.logical_width.max(f64::EPSILON) * 100.0
    }

    fn is_default_zoom(&self) -> bool {
        (self.zoom_percent() - 100.0).abs() < 1.0
    }
}

/// 画一整个贴图窗口：全窗口画布 + 右上工具条 + 右键菜单 + 底部提示。
pub fn pin_ui(root: &mut Ui, view: &mut PinView) -> PinOutcome {
    view.upload_pending(root.ctx());
    let mut commands = Vec::new();
    let screen = root.ctx().content_rect();
    let mut opened_menu = false;

    // 键盘快捷键：与工具条等价，Esc 先关菜单再关贴图。
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::C)) {
        commands.push(PinCommand::Copy);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::S)) {
        commands.push(PinCommand::Save);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::R)) {
        commands.push(PinCommand::Rotate);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Num0)) {
        commands.push(PinCommand::ResetZoom);
    }
    if root.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::F10)) {
        view.open_menu();
        view.menu_pos = None;
        opened_menu = true;
    }
    if root.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
        if view.menu_open {
            view.menu_open = false;
            view.dirty = true;
        } else {
            commands.push(PinCommand::Close);
        }
    }

    let mut toolbar_rect = Rect::NOTHING;
    let mut menu_rect = Rect::NOTHING;

    egui::CentralPanel::default()
        .frame(egui::Frame::NONE)
        .show(root, |ui| {
            let rect = ui.max_rect();
            // 右下角缩放手柄：无边框窗口在 macOS 上没有系统缩放手势，这里
            // 提供一个跨平台一致的拖拽入口。
            let handle = Rect::from_min_max(
                Pos2::new(
                    (rect.right() - RESIZE_HANDLE).max(rect.left()),
                    (rect.bottom() - RESIZE_HANDLE).max(rect.top()),
                ),
                rect.max,
            );
            let response = ui.allocate_rect(rect, Sense::click_and_drag());

            if let Some(texture) = &view.texture {
                ui.painter().image(
                    texture.id(),
                    rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            ui.painter().rect_stroke(
                rect,
                0.0,
                Stroke::new(
                    1.0,
                    ui.visuals()
                        .widgets
                        .noninteractive
                        .bg_stroke
                        .color
                        .gamma_multiply(0.8),
                ),
                StrokeKind::Inside,
            );

            // 拖动窗口：等 egui 判定为拖动后再交给系统移动循环。按下即
            // `StartDrag` 会在 Windows/macOS 吞掉 release 事件，双击关闭
            // 就再也收不到；判定拖动后交接既保留双击，也与旧壳手感一致。
            let press_on_handle = ui
                .input(|input| input.pointer.press_origin())
                .is_some_and(|origin| handle.contains(origin));
            if !press_on_handle && response.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if response.double_clicked() && !press_on_handle {
                commands.push(PinCommand::Close);
            }
            if response.secondary_clicked() {
                view.menu_open = true;
                view.menu_pos = ui.input(|input| input.pointer.interact_pos());
                opened_menu = true;
                view.dirty = true;
            }
            if response.hovered() && !press_on_handle {
                ui.ctx().set_cursor_icon(CursorIcon::Grab);
            }

            let handle_response = ui.allocate_rect(handle, Sense::drag());
            if handle_response.hovered() || handle_response.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
            }
            if handle_response.dragged() {
                let delta = ui.input(|input| input.pointer.delta());
                if delta.length_sq() > 0.0 {
                    commands.push(PinCommand::Resize {
                        size: Vec2::new(
                            ((view.state.window_width + f64::from(delta.x)) as f32)
                                .max(MIN_PIN_SIZE.0 as f32),
                            ((view.state.window_height + f64::from(delta.y)) as f32)
                                .max(MIN_PIN_SIZE.1 as f32),
                        ),
                    });
                }
            }

            // 滚轮缩放：光标所在点保持不动，按累计阈值每 100 点走一步。
            if let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) {
                if rect.contains(pointer) && !view.menu_open {
                    if view
                        .wheel_at
                        .is_some_and(|seen| seen.elapsed() > WHEEL_IDLE)
                    {
                        view.wheel = 0.0;
                        view.wheel_at = None;
                    }
                    let delta = ui.input(|input| input.smooth_scroll_delta.y);
                    if delta != 0.0 {
                        view.wheel += delta;
                        view.wheel_at = Some(Instant::now());
                        while view.wheel.abs() >= WHEEL_STEP {
                            let zoom_in = view.wheel < 0.0;
                            view.wheel -= view.wheel.signum() * WHEEL_STEP;
                            commands.push(PinCommand::Zoom {
                                zoom_in,
                                anchor: pointer - rect.min,
                            });
                        }
                    }
                }
            }

            if !view.menu_open {
                toolbar_rect = toolbar_ui(ui, view, &mut commands);
            }
            if view.menu_open {
                menu_rect = menu_ui(ui, view, &mut commands);
            }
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

fn toolbar_ui(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) -> Rect {
    let screen = ui.ctx().content_rect();
    let max_width = (screen.width() - EDGE_MARGIN * 2.0).max(64.0);
    let mut rect = Rect::NOTHING;
    egui::Area::new(Id::unique(("pin-toolbar", view.state.label.as_str())))
        .anchor(Align2::RIGHT_TOP, Vec2::new(-EDGE_MARGIN, EDGE_MARGIN))
        .order(Order::Foreground)
        .show(ui.ctx(), |ui| {
            super::design::sheet(ui).inner_margin(4).show(ui, |ui| {
                ui.set_max_width(max_width);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(2.0);
                    let tool = |ui: &mut Ui, icon: &str, key: &str, tip: &str| {
                        super::design::icon_button_with_tip(ui, icon, &i18n::t(key), &i18n::t(tip))
                            .clicked()
                    };
                    if max_width >= 248.0 {
                        let copy_tip = if view.state.copy_kind == PinCopyKind::Text {
                            "pin.toolbar.copy_text_title"
                        } else {
                            "pin.toolbar.copy_title"
                        };
                        if tool(ui, "copy", "pin.toolbar.copy", copy_tip) {
                            commands.push(PinCommand::Copy);
                        }
                        if tool(ui, "save", "pin.toolbar.save", "pin.toolbar.save_title") {
                            commands.push(PinCommand::Save);
                        }
                        if tool(
                            ui,
                            "right",
                            "pin.toolbar.rotate",
                            "pin.toolbar.rotate_title",
                        ) {
                            commands.push(PinCommand::Rotate);
                        }
                        let percent = (view.state.opacity * 100.0).round() as i32;
                        let next = next_opacity(view.state.opacity);
                        let opacity_tip = i18n::tp(
                            "pin.toolbar.opacity_cycle",
                            &[
                                ("current", &percent.to_string()),
                                ("next", &((next * 100.0).round() as i32).to_string()),
                            ],
                        );
                        if ui
                            .add(
                                egui::Button::new(RichText::new(format!("{percent}%")).size(12.5))
                                    .frame(false),
                            )
                            .on_hover_text(opacity_tip)
                            .clicked()
                        {
                            commands.push(PinCommand::SetOpacity(next));
                        }
                        if tool(
                            ui,
                            "edit",
                            "pin.toolbar.annotate",
                            "pin.toolbar.annotate_title",
                        ) {
                            commands.push(PinCommand::Annotate);
                        }
                    }
                    if super::design::icon_button_with_tip(
                        ui,
                        "more",
                        &menu_button_text(),
                        &i18n::t("pin.menu_label"),
                    )
                    .clicked()
                    {
                        view.open_menu();
                        view.menu_pos = None;
                    }
                    let close_tip = i18n::t(if view.state.grouped {
                        "pin.toolbar.close_group_title"
                    } else {
                        "pin.toolbar.close_title"
                    });
                    if super::design::icon_button_with_tip(
                        ui,
                        "close",
                        &i18n::t("pin.toolbar.close"),
                        &close_tip,
                    )
                    .clicked()
                    {
                        commands.push(PinCommand::Close);
                    }
                });
            });
            rect = ui.min_rect();
        });
    rect
}

fn menu_ui(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) -> Rect {
    let screen = ui.ctx().content_rect();
    let columns = screen.height() < 340.0 && screen.width() >= 300.0;
    let width = (screen.width() - EDGE_MARGIN * 2.0 - 14.0)
        .clamp(70.0, if columns { 430.0 } else { 220.0 });
    let position = view.menu_pos.unwrap_or_else(|| {
        Pos2::new(
            screen.right() - width - 14.0 - EDGE_MARGIN,
            screen.top() + EDGE_MARGIN,
        )
    });
    view.menu_pos = Some(position);
    let mut rect = Rect::NOTHING;
    let before = commands.len();
    egui::Area::new(Id::unique(("pin-menu", view.state.label.as_str())))
        .order(Order::Foreground)
        .fixed_pos(position)
        .show(ui.ctx(), |ui| {
            super::design::sheet(ui).inner_margin(6).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 1.0;
                egui::ScrollArea::vertical()
                    .max_height((screen.height() - EDGE_MARGIN * 2.0 - 14.0).max(40.0))
                    .show(ui, |ui| {
                        if columns {
                            ui.columns(2, |cols| {
                                image_actions(&mut cols[0], view, commands);
                                pin_actions(&mut cols[1], view, commands);
                            });
                            opacity_choices(ui, view, commands);
                        } else {
                            image_actions(ui, view, commands);
                            opacity_choices(ui, view, commands);
                            ui.separator();
                            pin_actions(ui, view, commands);
                        }
                    });
            });
            rect = ui.min_rect();
        });
    // 菜单超出窗口时整体往回挪；下一帧按新位置绘制。
    let overflow_x = (rect.right() - screen.right() + EDGE_MARGIN).max(0.0);
    let overflow_y = (rect.bottom() - screen.bottom() + EDGE_MARGIN).max(0.0);
    if overflow_x > 0.0 || overflow_y > 0.0 {
        view.menu_pos = Some(Pos2::new(position.x - overflow_x, position.y - overflow_y));
        view.dirty = true;
    }
    // 选中任意菜单项后关闭菜单；命令由运行时执行。
    if commands.len() > before {
        view.menu_open = false;
        view.dirty = true;
    }
    rect
}

fn image_actions(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) {
    let copy_text = view.state.copy_kind == PinCopyKind::Text;
    menu_button(
        ui,
        &i18n::t(if copy_text {
            "pin.menu.copy_text"
        } else {
            "pin.menu.copy"
        }),
        true,
        None,
        PinCommand::Copy,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.save"),
        true,
        None,
        PinCommand::Save,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.rotate"),
        true,
        None,
        PinCommand::Rotate,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.flip_h"),
        true,
        None,
        PinCommand::FlipHorizontal,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.flip_v"),
        true,
        None,
        PinCommand::FlipVertical,
        commands,
    );
}

fn opacity_choices(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) {
    ui.separator();
    if ui.ctx().content_rect().height() >= 340.0 {
        ui.label(RichText::new(i18n::t("pin.menu.opacity")).small().weak());
    }
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(2.0, 2.0);
        for step in OPACITY_STEPS {
            let percent = (step * 100.0).round() as i32;
            let current = (view.state.opacity - step).abs() < 0.001;
            let response = ui.selectable_label(current, format!("{percent}%"));
            if response.clicked() {
                close_and_push(view, commands, PinCommand::SetOpacity(step));
            }
        }
    });
}

fn pin_actions(ui: &mut Ui, view: &mut PinView, commands: &mut Vec<PinCommand>) {
    let click_through_blocked = !view.options.enhance
        || !view.options.click_through_supported
        || !view.options.tray_available;
    let click_through_label = i18n::t(if view.state.click_through {
        "pin.menu.click_through_off"
    } else {
        "pin.menu.click_through"
    });
    let reason =
        view.options.click_through_reason.clone().or_else(|| {
            (!view.options.tray_available).then(|| i18n::t("pin.click_through.no_tray"))
        });
    menu_button(
        ui,
        &click_through_label,
        !click_through_blocked,
        reason.as_deref(),
        PinCommand::SetClickThrough(!view.state.click_through),
        commands,
    );

    if view.state.grouped {
        menu_button(
            ui,
            &i18n::t("pin.menu.ungroup"),
            true,
            None,
            PinCommand::Ungroup,
            commands,
        );
    } else {
        let reason = (view.pin_count < 2).then(|| i18n::t("pin.error.group_need_two"));
        menu_button(
            ui,
            &i18n::t("pin.menu.group"),
            view.pin_count >= 2,
            reason.as_deref(),
            PinCommand::GroupAll,
            commands,
        );
    }

    menu_button(
        ui,
        &i18n::t("pin.menu.annotate"),
        true,
        None,
        PinCommand::Annotate,
        commands,
    );
    menu_button(
        ui,
        &i18n::t("pin.menu.reset"),
        !view.is_default_zoom(),
        None,
        PinCommand::ResetZoom,
        commands,
    );
    let close_label = i18n::t(if view.state.grouped {
        "pin.menu.close_group"
    } else {
        "pin.menu.close"
    });
    menu_button(ui, &close_label, true, None, PinCommand::Close, commands);
}

fn menu_button(
    ui: &mut Ui,
    label: &str,
    enabled: bool,
    disabled_reason: Option<&str>,
    command: PinCommand,
    commands: &mut Vec<PinCommand>,
) {
    let icon = match command {
        PinCommand::Copy => "copy",
        PinCommand::Save => "save",
        PinCommand::Rotate => "right",
        PinCommand::FlipHorizontal => "flip-x",
        PinCommand::FlipVertical => "flip-y",
        PinCommand::SetClickThrough(_) => "cursor",
        PinCommand::GroupAll | PinCommand::Ungroup => "group",
        PinCommand::Annotate => "edit",
        PinCommand::ResetZoom => "magnifier",
        PinCommand::Close => "close",
        _ => unreachable!("not a menu action"),
    };
    let mut response = ui
        .add_enabled_ui(enabled, |ui| {
            super::design::nav(ui, icon, label, false, 26.0)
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

fn close_and_push(view: &mut PinView, commands: &mut Vec<PinCommand>, command: PinCommand) {
    view.menu_open = false;
    view.dirty = true;
    commands.push(command);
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
    let text_color = if notice.is_error {
        ui.visuals().error_fg_color
    } else {
        ui.visuals().text_color()
    };
    egui::Area::new(Id::unique(("pin-notice", view.state.label.as_str())))
        .anchor(Align2::CENTER_BOTTOM, Vec2::new(0.0, -EDGE_MARGIN))
        .order(Order::Foreground)
        .interactable(false)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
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

/// 菜单入口按钮的短文案。词条目录没有单独按钮名，按当前语言回退。
fn menu_button_text() -> String {
    if matches!(i18n::current(), crate::i18n::Language::ZhCn) {
        "菜单".to_owned()
    } else {
        "Menu".to_owned()
    }
}
