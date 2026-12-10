//! 标注编辑状态（R4/R21）。
//!
//! 图元列表、撤销/重做、拖拽草稿、文字/序号/贴纸创建都在这里；像素输出
//! 仍由 `crate::annotate::rasterize` 完成。视图只把帧坐标交给编辑器，坐标
//! 契约与旧前端一致：全部图元使用冻帧物理像素。

use crate::annotate::{exportable, Annotation, Point};
use crate::settings::AnnotationDefaults;

use super::registry::{self, ToolId, ToolKind, ToolMode};

/// 气泡最小可创建尺寸，与 TS `MIN_BUBBLE_WIDTH/HEIGHT` 对齐。
const MIN_BUBBLE_WIDTH: f64 = 40.0;
const MIN_BUBBLE_HEIGHT: f64 = 28.0;
/// 贴纸点击放置的默认边长（物理像素）。
const STICKER_SIZE: f64 = 64.0;

/// 持久化样式：颜色、线宽、字号与序号起点。
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationStyle {
    pub color: String,
    pub width: Option<f64>,
    pub text_size: Option<f64>,
    pub number_start: u32,
}

impl Default for AnnotationStyle {
    fn default() -> Self {
        Self {
            color: crate::annotate::DEFAULT_COLOR.to_owned(),
            width: None,
            text_size: None,
            number_start: registry::MIN_NUMBER_START,
        }
    }
}

impl AnnotationStyle {
    /// 从设置快照读入；非法值由设置层清洗，这里保持原样。
    pub fn from_defaults(defaults: &AnnotationDefaults) -> Self {
        Self {
            color: defaults.color.clone(),
            width: defaults.width,
            text_size: defaults.text_size,
            number_start: defaults
                .number_start
                .clamp(registry::MIN_NUMBER_START, registry::MAX_NUMBER_START),
        }
    }

    pub fn text_size_value(&self) -> f64 {
        self.text_size
            .filter(|value| value.is_finite() && *value >= 8.0)
            .unwrap_or(registry::DEFAULT_TEXT_SIZE)
    }

    pub fn width_value(&self) -> Option<f64> {
        self.width.filter(|value| value.is_finite() && *value > 0.0)
    }
}

/// 创建图元时读取的当前工具参数。
#[derive(Debug, Clone, PartialEq)]
pub struct DraftSettings {
    pub block: u32,
    pub color: String,
    pub stroke_width: Option<f64>,
    pub text_size: f64,
    pub spotlight_dim: f64,
    pub magnifier_zoom: f64,
    pub erase_fill: Option<String>,
}

/// 文字编辑目标：新建文字，或编辑已放置气泡的文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextTarget {
    NewText,
    Bubble(usize),
}

/// 进行中的文字输入。`request_focus` 用于第一帧把焦点交给输入框。
#[derive(Debug, Clone, PartialEq)]
pub struct TextDraft {
    pub target: TextTarget,
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub size: f64,
    pub color: String,
    pub request_focus: bool,
}

impl TextDraft {
    /// 空白文字提交时不产生图元（与 `Annotation::is_exportable` 一致）。
    pub fn trimmed(&self) -> &str {
        self.text.trim()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DragKind {
    Arrow,
    Line,
    Rect,
    Ellipse,
    Mosaic,
    Blur,
    Spotlight,
    Magnifier,
    Bubble,
    Erase,
    Highlighter,
    Pen,
}

#[derive(Debug, Clone)]
struct DragDraft {
    kind: DragKind,
    start: (f64, f64),
    current: (f64, f64),
    points: Vec<Point>,
}

impl DragDraft {
    fn new(kind: DragKind, start: (f64, f64)) -> Self {
        Self {
            kind,
            start,
            current: start,
            points: vec![Point {
                x: start.0,
                y: start.1,
            }],
        }
    }

    fn rect(&self) -> (f64, f64, f64, f64) {
        let x = self.start.0.min(self.current.0);
        let y = self.start.1.min(self.current.1);
        (
            x,
            y,
            (self.current.0 - self.start.0).abs(),
            (self.current.1 - self.start.1).abs(),
        )
    }
}

/// 一次指针按下产生的结果，宿主据此决定是否需要继续绘制。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerFlow {
    /// 正在拖拽一个图元。
    Drafting,
    /// 已开始文字输入。
    Text,
    /// 点击放置了序号/贴纸。
    Placed,
    /// 当前工具不可编辑（例如已有文字输入未提交）。
    Ignored,
}

/// 预览编辑器状态：图元、撤销/重做与当前工具。
#[derive(Debug, Clone)]
pub struct AnnotationEditor {
    ops: Vec<Annotation>,
    undo: Vec<Vec<Annotation>>,
    redo: Vec<Vec<Annotation>>,
    pub tool: ToolId,
    pub mode: ToolMode,
    pub style: AnnotationStyle,
    pub sticker: usize,
    pub spotlight_dim: f64,
    pub magnifier_zoom: f64,
    pub erase_fill: Option<String>,
    pub block: u32,
    pub text: Option<TextDraft>,
    pub enabled: Vec<ToolId>,
    drag: Option<DragDraft>,
    next_number: u32,
    frame: (f64, f64),
    dirty: bool,
}

impl Default for AnnotationEditor {
    fn default() -> Self {
        Self::new(&AnnotationDefaults::default(), ToolId::ALL.to_vec())
    }
}

impl AnnotationEditor {
    pub fn new(defaults: &AnnotationDefaults, enabled: Vec<ToolId>) -> Self {
        let style = AnnotationStyle::from_defaults(defaults);
        let mut enabled = enabled;
        if enabled.is_empty() {
            enabled = ToolId::ALL.to_vec();
        }
        Self {
            ops: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
            tool: ToolId::Arrow,
            mode: ToolMode::Arrow,
            spotlight_dim: crate::annotate::DEFAULT_SPOTLIGHT_DIM,
            magnifier_zoom: crate::annotate::DEFAULT_MAGNIFIER_ZOOM,
            sticker: 0,
            erase_fill: None,
            block: 12,
            text: None,
            enabled,
            style,
            drag: None,
            next_number: registry::MIN_NUMBER_START,
            frame: (1.0, 1.0),
            dirty: true,
        }
    }

    pub fn set_frame_size(&mut self, width: u32, height: u32) {
        self.frame = (f64::from(width.max(1)), f64::from(height.max(1)));
    }

    pub fn frame_size(&self) -> (f64, f64) {
        self.frame
    }

    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub fn annotations(&self) -> Vec<Annotation> {
        self.ops.clone()
    }

    /// 导出用的非空图元列表（空白文字/退化图元被过滤）。
    pub fn export_list(&self) -> Vec<Annotation> {
        exportable(&self.ops)
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// 替换整份图元列表（载入会话/重基/撤销变换）：历史栈清空。
    pub fn set_annotations(&mut self, ops: Vec<Annotation>) {
        self.next_number = ops
            .iter()
            .filter_map(|op| match op {
                Annotation::Number { value, .. } => Some(*value),
                _ => None,
            })
            .max()
            .map(|value| {
                value
                    .saturating_add(1)
                    .clamp(registry::MIN_NUMBER_START, registry::MAX_NUMBER_START)
            })
            .unwrap_or_else(|| {
                self.style
                    .number_start
                    .clamp(registry::MIN_NUMBER_START, registry::MAX_NUMBER_START)
            });
        self.ops = ops;
        self.undo.clear();
        self.redo.clear();
        self.drag = None;
        self.text = None;
        self.dirty = true;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        if self.text.is_some() {
            return false;
        }
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.ops, previous));
        self.drag = None;
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.text.is_some() {
            return false;
        }
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.ops, next));
        self.drag = None;
        self.dirty = true;
        true
    }

    fn snapshot(&mut self) {
        self.undo.push(self.ops.clone());
        self.redo.clear();
        // 历史上限与旧前端一致：足够回到本次编辑开始。
        const UNDO_LIMIT: usize = 200;
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
        }
    }

    fn push(&mut self, op: Annotation) -> bool {
        if !op.is_exportable() {
            return false;
        }
        self.snapshot();
        self.ops.push(op);
        self.dirty = true;
        true
    }

    /// 删除最后一个图元（Delete/Backspace）。
    pub fn delete_last(&mut self) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        self.snapshot();
        self.ops.pop();
        self.dirty = true;
        true
    }

    /// 命中测试并删除（右键）：返回是否删除。
    pub fn delete_at(&mut self, x: f64, y: f64) -> bool {
        let Some(index) = self.hit(x, y) else {
            return false;
        };
        self.snapshot();
        self.ops.remove(index);
        self.dirty = true;
        true
    }

    /// 命中最小包围盒的图元下标（用于右键删除与选择）。
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        self.ops
            .iter()
            .enumerate()
            .filter_map(|(index, op)| {
                let (bx, by, width, height) = bounds_of(op)?;
                let inside = x >= bx && x <= bx + width && y >= by && y <= by + height;
                inside.then_some((index, width * height))
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(index, _)| index)
    }

    pub fn set_style(&mut self, style: AnnotationStyle) {
        self.style = style;
        self.dirty = true;
    }

    /// 序号起点：同时复位下一次点击使用的序号（与旧样式面板一致）。
    pub fn set_number_start(&mut self, value: u32) {
        let value = value.clamp(registry::MIN_NUMBER_START, registry::MAX_NUMBER_START);
        self.style.number_start = value;
        self.next_number = value;
        self.dirty = true;
    }

    pub fn select_tool(&mut self, tool: ToolId) {
        if !self.enabled.contains(&tool) {
            return;
        }
        self.tool = tool;
        if let Some(mode) = tool.default_mode() {
            self.mode = mode;
        }
        self.dirty = true;
    }

    pub fn set_mode(&mut self, mode: ToolMode) {
        if self.tool.modes().iter().any(|entry| entry.mode == mode) {
            self.mode = mode;
            self.dirty = true;
        }
    }

    pub fn is_editable(&self) -> bool {
        self.text.is_none()
    }

    /// 当前工具提示词条：模式专属提示优先。
    pub fn hint(&self) -> String {
        let key = self
            .tool
            .mode_hint(self.mode)
            .or_else(|| self.tool.hint_key())
            .unwrap_or("preview.note.selection_hint");
        crate::i18n::t(key)
    }

    fn draft_settings(&self) -> DraftSettings {
        DraftSettings {
            block: self.block.max(2),
            color: self.style.color.clone(),
            stroke_width: self.style.width_value(),
            text_size: self.style.text_size_value(),
            spotlight_dim: self.spotlight_dim.clamp(0.05, 0.95),
            magnifier_zoom: self.magnifier_zoom.clamp(
                crate::annotate::MIN_MAGNIFIER_ZOOM,
                crate::annotate::MAX_MAGNIFIER_ZOOM,
            ),
            erase_fill: self.erase_fill.clone(),
        }
    }

    fn drag_kind(&self) -> Option<DragKind> {
        let kind = match self.tool {
            ToolId::Arrow if self.mode == ToolMode::Line => DragKind::Line,
            ToolId::Arrow => DragKind::Arrow,
            ToolId::Rect => DragKind::Rect,
            ToolId::Ellipse => DragKind::Ellipse,
            ToolId::Highlighter if self.mode == ToolMode::Pen => DragKind::Pen,
            ToolId::Highlighter => DragKind::Highlighter,
            ToolId::Mosaic if self.mode == ToolMode::Blur => DragKind::Blur,
            ToolId::Mosaic => DragKind::Mosaic,
            ToolId::Spotlight => DragKind::Spotlight,
            ToolId::Magnifier => DragKind::Magnifier,
            ToolId::Bubble => DragKind::Bubble,
            ToolId::Erase => DragKind::Erase,
            _ => return None,
        };
        Some(kind)
    }

    fn clamp_point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x.clamp(0.0, self.frame.0.max(0.0)),
            y.clamp(0.0, self.frame.1.max(0.0)),
        )
    }

    /// 指针按下：按当前工具开始拖拽、文字输入或点击放置。
    pub fn pointer_down(&mut self, x: f64, y: f64) -> PointerFlow {
        if !self.is_editable() {
            return PointerFlow::Ignored;
        }
        let (x, y) = self.clamp_point(x, y);
        match self.tool.kind() {
            ToolKind::Text => {
                self.begin_text(x, y);
                PointerFlow::Text
            }
            ToolKind::Number => {
                let value = self.next_number;
                let op = Annotation::Number {
                    x,
                    y,
                    value,
                    size: self.style.text_size_value(),
                    color: self.style.color.clone(),
                };
                if self.push(op) {
                    self.next_number = next_number(self.next_number);
                    PointerFlow::Placed
                } else {
                    PointerFlow::Ignored
                }
            }
            ToolKind::Sticker => {
                let sticker = registry::STICKERS
                    .get(self.sticker.min(registry::STICKERS.len() - 1))
                    .copied()
                    .unwrap_or("star");
                let op = Annotation::Sticker {
                    x,
                    y,
                    width: STICKER_SIZE,
                    height: STICKER_SIZE,
                    sticker: sticker.to_owned(),
                };
                if self.push(op) {
                    PointerFlow::Placed
                } else {
                    PointerFlow::Ignored
                }
            }
            ToolKind::Drag | ToolKind::Freehand => {
                let Some(kind) = self.drag_kind() else {
                    return PointerFlow::Ignored;
                };
                self.drag = Some(DragDraft::new(kind, (x, y)));
                PointerFlow::Drafting
            }
        }
    }

    /// 拖拽中的指针移动。
    pub fn pointer_move(&mut self, x: f64, y: f64) {
        let (x, y) = self.clamp_point(x, y);
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        drag.current = (x, y);
        if matches!(drag.kind, DragKind::Highlighter | DragKind::Pen)
            && drag
                .points
                .last()
                .is_none_or(|last| (last.x - x).hypot(last.y - y) >= 1.0)
        {
            drag.points.push(Point { x, y });
        }
        self.dirty = true;
    }

    /// 指针抬起：完成拖拽并发图元。返回是否新增了图元。
    pub fn pointer_up(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        let Some(op) = self.annotation_for(&drag) else {
            return false;
        };
        self.push(op)
    }

    pub fn cancel_draft(&mut self) {
        self.drag = None;
        self.dirty = true;
    }

    pub fn draft_annotation(&self) -> Option<Annotation> {
        self.drag
            .as_ref()
            .and_then(|drag| self.annotation_for(drag))
    }

    fn annotation_for(&self, drag: &DragDraft) -> Option<Annotation> {
        let settings = self.draft_settings();
        let (x, y, width, height) = drag.rect();
        let op = match drag.kind {
            DragKind::Arrow | DragKind::Line => {
                let from = Point {
                    x: drag.start.0,
                    y: drag.start.1,
                };
                let to = Point {
                    x: drag.current.0,
                    y: drag.current.1,
                };
                if matches!(drag.kind, DragKind::Arrow) {
                    Annotation::Arrow {
                        from,
                        to,
                        color: settings.color,
                        stroke_width: settings.stroke_width,
                    }
                } else {
                    Annotation::Line {
                        from,
                        to,
                        color: settings.color,
                        stroke_width: settings.stroke_width,
                    }
                }
            }
            DragKind::Rect => Annotation::Rect {
                x,
                y,
                width,
                height,
                color: settings.color,
                stroke_width: settings.stroke_width,
            },
            DragKind::Ellipse => Annotation::Ellipse {
                x,
                y,
                width,
                height,
                color: settings.color,
                stroke_width: settings.stroke_width,
            },
            DragKind::Mosaic => Annotation::Mosaic {
                x,
                y,
                width,
                height,
                block: settings.block,
            },
            DragKind::Blur => Annotation::Blur {
                x,
                y,
                width,
                height,
                sigma: (width.min(height) / 6.0).clamp(3.0, 48.0),
            },
            DragKind::Spotlight => Annotation::Spotlight {
                x,
                y,
                width,
                height,
                dim: settings.spotlight_dim,
            },
            DragKind::Magnifier => Annotation::Magnifier {
                x,
                y,
                width,
                height,
                zoom: settings.magnifier_zoom,
                color: settings.color,
            },
            DragKind::Bubble => {
                if width < MIN_BUBBLE_WIDTH || height < MIN_BUBBLE_HEIGHT {
                    return None;
                }
                Annotation::Bubble {
                    x,
                    y,
                    width,
                    height,
                    text: String::new(),
                    size: settings.text_size,
                    color: settings.color,
                }
            }
            DragKind::Erase => Annotation::Erase {
                x,
                y,
                width,
                height,
                color: settings.erase_fill,
            },
            DragKind::Highlighter | DragKind::Pen => {
                let mut points = drag.points.clone();
                if points
                    .last()
                    .is_none_or(|last| last.x != drag.current.0 || last.y != drag.current.1)
                {
                    points.push(Point {
                        x: drag.current.0,
                        y: drag.current.1,
                    });
                }
                if points.len() < 2 {
                    return None;
                }
                if matches!(drag.kind, DragKind::Highlighter) {
                    Annotation::Highlighter {
                        points,
                        color: settings.color,
                        stroke_width: settings.stroke_width,
                    }
                } else {
                    Annotation::Pen {
                        points,
                        color: settings.color,
                        stroke_width: settings.stroke_width,
                    }
                }
            }
        };
        if op.is_exportable() {
            Some(op)
        } else {
            None
        }
    }

    /// 开始文字输入；气泡命中时编辑气泡文本，否则新建文字图元。
    pub fn begin_text(&mut self, x: f64, y: f64) {
        if let Some(index) = self.hit(x, y) {
            if let Some(Annotation::Bubble {
                x,
                y,
                text,
                size,
                color,
                ..
            }) = self.ops.get(index)
            {
                self.text = Some(TextDraft {
                    target: TextTarget::Bubble(index),
                    x: *x,
                    y: *y,
                    text: text.clone(),
                    size: *size,
                    color: color.clone(),
                    request_focus: true,
                });
                self.dirty = true;
                return;
            }
        }
        self.text = Some(TextDraft {
            target: TextTarget::NewText,
            x,
            y,
            text: String::new(),
            size: self.style.text_size_value(),
            color: self.style.color.clone(),
            request_focus: true,
        });
        self.dirty = true;
    }

    /// 提交文字输入。空白文字被丢弃但不产生错误。
    pub fn commit_text(&mut self) -> bool {
        let Some(text) = self.text.take() else {
            return false;
        };
        let trimmed = text.trimmed().to_owned();
        match text.target {
            TextTarget::NewText => {
                if trimmed.is_empty() {
                    self.dirty = true;
                    return false;
                }
                let op = Annotation::Text {
                    x: text.x,
                    y: text.y,
                    text: trimmed,
                    size: text.size,
                    color: text.color,
                };
                if self.push(op) {
                    self.dirty = true;
                    return true;
                }
                false
            }
            TextTarget::Bubble(index) => {
                let current = match self.ops.get(index) {
                    Some(Annotation::Bubble { text, .. }) => text.clone(),
                    _ => {
                        self.dirty = true;
                        return false;
                    }
                };
                if current == trimmed {
                    self.dirty = true;
                    return false;
                }
                self.snapshot();
                if let Some(Annotation::Bubble { text, .. }) = self.ops.get_mut(index) {
                    *text = trimmed;
                }
                self.dirty = true;
                true
            }
        }
    }

    pub fn cancel_text(&mut self) {
        if self.text.take().is_some() {
            self.dirty = true;
        }
    }

    /// 文字输入框的位置与尺寸（帧坐标）；气泡编辑返回气泡矩形。
    pub fn text_editor_rect(&self) -> Option<(f64, f64, f64, f64)> {
        let text = self.text.as_ref()?;
        match text.target {
            TextTarget::Bubble(index) => match self.ops.get(index) {
                Some(Annotation::Bubble {
                    x,
                    y,
                    width,
                    height,
                    ..
                }) => Some((*x, *y, (*width).max(60.0), (*height).max(28.0))),
                _ => Some((text.x, text.y, 200.0, 32.0)),
            },
            TextTarget::NewText => Some((text.x, text.y, 220.0, (text.size * 1.6).max(28.0))),
        }
    }

    /// 画布工具点击（工具条）：文字输入未提交时先提交。
    pub fn take_text_focus_request(&mut self) -> bool {
        let Some(text) = self.text.as_mut() else {
            return false;
        };
        std::mem::take(&mut text.request_focus)
    }
}

fn next_number(current: u32) -> u32 {
    let next = current.saturating_add(1);
    if next > registry::MAX_NUMBER_START {
        registry::MIN_NUMBER_START
    } else {
        next
    }
}

/// 图元的近似包围盒（帧坐标）：用于命中测试与选择。
pub fn bounds_of(op: &Annotation) -> Option<(f64, f64, f64, f64)> {
    let polyline = |points: &[Point]| -> Option<(f64, f64, f64, f64)> {
        let first = points.first()?;
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x;
        let mut max_y = first.y;
        for point in points {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
        Some((
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        ))
    };
    match op {
        Annotation::Arrow { from, to, .. } | Annotation::Line { from, to, .. } => {
            polyline(&[*from, *to])
        }
        Annotation::Rect {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Mosaic {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Ellipse {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Blur {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Spotlight {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Magnifier {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Bubble {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Erase {
            x,
            y,
            width,
            height,
            ..
        }
        | Annotation::Sticker {
            x,
            y,
            width,
            height,
            ..
        } => Some((*x, *y, (*width).abs().max(1.0), (*height).abs().max(1.0))),
        Annotation::Text {
            x, y, text, size, ..
        } => {
            let lines = text.lines().count().max(1) as f64;
            let widest = text
                .lines()
                .map(|line| line.chars().count())
                .max()
                .unwrap_or(1) as f64;
            Some((
                *x,
                *y,
                (widest * size * 0.7).max(1.0),
                (lines * size * 1.2).max(1.0),
            ))
        }
        Annotation::Number { x, y, size, .. } => {
            Some((*x - size / 2.0, *y - size / 2.0, *size, *size))
        }
        Annotation::Highlighter { points, .. } | Annotation::Pen { points, .. } => polyline(points),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> AnnotationEditor {
        let mut editor = AnnotationEditor::default();
        editor.set_frame_size(400, 300);
        editor
    }

    #[test]
    fn drag_rect_creates_annotation_and_supports_undo_redo() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        assert_eq!(editor.pointer_down(10.0, 20.0), PointerFlow::Drafting);
        editor.pointer_move(60.0, 80.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.len(), 1);
        assert!(matches!(editor.ops[0], Annotation::Rect { .. }));
        assert!(editor.can_undo());

        assert!(editor.undo());
        assert_eq!(editor.len(), 0);
        assert!(editor.can_redo());
        assert!(editor.redo());
        assert_eq!(editor.len(), 1);
    }

    #[test]
    fn tiny_drag_is_discarded() {
        let mut editor = editor();
        editor.select_tool(ToolId::Arrow);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(10.2, 10.2);
        assert!(!editor.pointer_up());
        assert!(editor.is_empty());
        assert!(!editor.can_undo());
    }

    #[test]
    fn freehand_collects_points_and_filters_single_click() {
        let mut editor = editor();
        editor.select_tool(ToolId::Highlighter);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(20.0, 12.0);
        editor.pointer_move(30.0, 16.0);
        assert!(editor.pointer_up());
        match &editor.ops[0] {
            Annotation::Highlighter { points, .. } => assert!(points.len() >= 3),
            other => panic!("expected highlighter, got {other:?}"),
        }
    }

    #[test]
    fn merged_tool_modes_create_retained_variants() {
        let mut editor = editor();
        editor.select_tool(ToolId::Mosaic);
        editor.set_mode(ToolMode::Blur);
        editor.pointer_down(0.0, 0.0);
        editor.pointer_move(40.0, 30.0);
        assert!(editor.pointer_up());
        assert!(matches!(editor.ops[0], Annotation::Blur { .. }));

        editor.select_tool(ToolId::Highlighter);
        editor.set_mode(ToolMode::Pen);
        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(60.0, 40.0);
        assert!(editor.pointer_up());
        assert!(matches!(editor.ops[1], Annotation::Pen { .. }));
    }

    #[test]
    fn number_tool_increments_and_wraps() {
        let mut editor = editor();
        editor.select_tool(ToolId::Number);
        editor.style.number_start = 998;
        editor.next_number = 998;
        assert_eq!(editor.pointer_down(30.0, 30.0), PointerFlow::Placed);
        assert_eq!(editor.pointer_down(60.0, 30.0), PointerFlow::Placed);
        let values: Vec<u32> = editor
            .ops
            .iter()
            .filter_map(|op| match op {
                Annotation::Number { value, .. } => Some(*value),
                _ => None,
            })
            .collect();
        assert_eq!(values, vec![998, 999]);
    }

    #[test]
    fn text_commit_and_cancel_follow_export_rules() {
        let mut editor = editor();
        editor.select_tool(ToolId::Text);
        assert_eq!(editor.pointer_down(40.0, 40.0), PointerFlow::Text);
        editor.text.as_mut().unwrap().text = "你好".into();
        assert!(editor.commit_text());
        assert!(matches!(editor.ops[0], Annotation::Text { .. }));

        assert_eq!(editor.pointer_down(80.0, 40.0), PointerFlow::Text);
        editor.text.as_mut().unwrap().text = "   ".into();
        assert!(!editor.commit_text());
        assert_eq!(editor.len(), 1);

        assert_eq!(editor.pointer_down(120.0, 40.0), PointerFlow::Text);
        editor.cancel_text();
        assert_eq!(editor.len(), 1);
    }

    #[test]
    fn bubble_edit_updates_existing_annotation_text() {
        let mut editor = editor();
        editor.select_tool(ToolId::Bubble);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(120.0, 80.0);
        assert!(editor.pointer_up());
        assert!(matches!(editor.ops[0], Annotation::Bubble { .. }));

        editor.begin_text(20.0, 20.0);
        editor.text.as_mut().unwrap().text = "气泡".into();
        assert!(editor.commit_text());
        match &editor.ops[0] {
            Annotation::Bubble { text, .. } => assert_eq!(text, "气泡"),
            other => panic!("expected bubble, got {other:?}"),
        }
    }

    #[test]
    fn delete_at_removes_the_hit_annotation() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(80.0, 60.0);
        editor.pointer_up();
        assert!(editor.delete_at(20.0, 20.0));
        assert!(editor.is_empty());
        assert!(!editor.delete_at(20.0, 20.0));
    }

    #[test]
    fn disabled_tools_are_ignored_by_selection() {
        let mut editor = AnnotationEditor::new(
            &AnnotationDefaults::default(),
            vec![ToolId::Arrow, ToolId::Text],
        );
        editor.select_tool(ToolId::Rect);
        assert_eq!(editor.tool, ToolId::Arrow);
        editor.select_tool(ToolId::Text);
        assert_eq!(editor.tool, ToolId::Text);
    }
}
