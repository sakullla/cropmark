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
/// 贴纸点击放置的默认边长（逻辑像素，放置时按冻帧长边放大）。
pub const DEFAULT_STICKER_SIZE: f64 = 96.0;
/// 贴纸尺寸档位（逻辑像素），与 TS `STICKER_SIZES` 一致。
pub const STICKER_SIZES: [f64; 3] = [64.0, 96.0, 144.0];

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

    pub fn to_defaults(&self) -> AnnotationDefaults {
        AnnotationDefaults {
            color: self.color.clone(),
            width: self.width,
            text_size: self.text_size,
            number_start: self
                .number_start
                .clamp(registry::MIN_NUMBER_START, registry::MAX_NUMBER_START),
        }
        .sanitized()
    }
}

/// 选中图元的可拖拽缩放/控制手柄。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
    Start,
    End,
    Tail,
    CurveControl,
}

/// 图元叠放层级调整方向（R3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZOrderOp {
    BringForward,
    SendBackward,
    BringToFront,
    SendToBack,
}

/// 创建图元时读取的当前工具参数。
#[derive(Debug, Clone, PartialEq)]
pub struct DraftSettings {
    pub block: u32,
    pub blur_sigma: f64,
    pub color: String,
    pub stroke_width: Option<f64>,
    pub rect_filled: bool,
    pub shape_dashed: bool,
    pub arrow_bidirectional: bool,
    pub text_size: f64,
    pub spotlight_dim: f64,
    pub magnifier_zoom: f64,
    pub erase_fill: Option<String>,
    pub frame_scale: f64,
}

/// 文字编辑目标：新建文字，或再编辑已放置文字/气泡的文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextTarget {
    NewText,
    Text(usize),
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
    pub background: bool,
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
    Ruler,
}

#[derive(Debug, Clone)]
struct DragDraft {
    kind: DragKind,
    start: (f64, f64),
    current: (f64, f64),
    points: Vec<Point>,
}

/// 拖移已有图元的草稿：保留按下前的图元，松手时一次性写入撤销历史。
#[derive(Debug, Clone)]
struct MoveDraft {
    index: usize,
    before: Annotation,
    grab: (f64, f64),
    moved: bool,
    /// 是否由 Alt/Option+拖拽临时创建的副本（提交前不入撤销栈，取消或未拖动则回滚移除）。
    cloned: bool,
    /// 克隆前的原图元索引（取消或未拖动时恢复选中）。
    source_index: Option<usize>,
    /// 克隆序号标注前的 `next_number`（取消或未拖动时恢复）。
    previous_next_number: Option<u32>,
}

/// 拖拽缩放手柄的草稿：保留按下前图元，松手时一次性计入单步撤销。
#[derive(Debug, Clone)]
struct ResizeDraft {
    index: usize,
    handle: ResizeHandle,
    before: Annotation,
    resized: bool,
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
    /// 贴纸边长（逻辑像素），放置时按冻帧长边放大。
    pub sticker_size: f64,
    pub spotlight_dim: f64,
    pub magnifier_zoom: f64,
    pub erase_fill: Option<String>,
    pub block: u32,
    pub blur_sigma: f64,
    pub rect_filled: bool,
    pub shape_dashed: bool,
    pub arrow_bidirectional: bool,
    pub text_background: bool,
    pub custom_color_open: bool,
    pub custom_color_dragging: bool,
    pub custom_color_input: String,
    pub text: Option<TextDraft>,
    /// 文本输入框上一帧是否持有焦点；用于失焦自动提交。
    pub text_focus: bool,
    pub enabled: Vec<ToolId>,
    /// 悬浮工具岛的「更多工具」弹层是否展开。
    pub more_open: bool,
    drag: Option<DragDraft>,
    move_state: Option<MoveDraft>,
    resize_state: Option<ResizeDraft>,
    /// 选中图元通过滑块连续调节时的拖拽前快照，松手时一次性推入单步撤销。
    style_draft: Option<(usize, Annotation)>,
    selected: Option<usize>,
    next_number: u32,
    frame: (f64, f64),
    /// 冻帧的 DPI 缩放：贴纸/文字基准尺寸按 `max(scale, 长边/1920)` 放大。
    frame_scale: f64,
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
            sticker_size: DEFAULT_STICKER_SIZE,
            erase_fill: None,
            block: 12,
            blur_sigma: 12.0,
            rect_filled: false,
            shape_dashed: false,
            arrow_bidirectional: false,
            text_background: false,
            custom_color_open: false,
            custom_color_dragging: false,
            custom_color_input: style.color.clone(),
            text: None,
            text_focus: false,
            enabled,
            more_open: false,
            style,
            drag: None,
            move_state: None,
            resize_state: None,
            style_draft: None,
            selected: None,
            next_number: registry::MIN_NUMBER_START,
            frame: (1.0, 1.0),
            frame_scale: 1.0,
            dirty: true,
        }
    }

    pub fn set_frame_size(&mut self, width: u32, height: u32) {
        self.frame = (f64::from(width.max(1)), f64::from(height.max(1)));
    }

    /// 设置冻帧 DPI 缩放；非法值按 1.0 处理（与旧前端 `devicePixelRatio` 回退一致）。
    pub fn set_frame_scale(&mut self, scale: f64) {
        self.frame_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
    }

    pub fn frame_size(&self) -> (f64, f64) {
        self.frame
    }

    pub fn next_number(&self) -> u32 {
        self.next_number
    }

    /// 冻帧文字/气泡缩放倍率（与选区覆盖层 `SelectionEngine::resolved_text_size` 统一）：
    /// 取 `max(frame_scale, 1.0, longest / 1920.0)`，确保 HiDPI/4K 截图字号比例一致。
    pub fn text_scale_factor(&self) -> f64 {
        let longest = self.frame.0.max(self.frame.1);
        self.frame_scale.max(1.0).max(longest / 1920.0)
    }

    /// 按冻帧缩放后的实际物理像素字号。
    pub fn resolved_text_size(&self) -> f64 {
        (self.style.text_size_value() * self.text_scale_factor())
            .round()
            .clamp(10.0, 256.0)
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
        self.move_state = None;
        self.resize_state = None;
        self.style_draft = None;
        self.selected = None;
        self.more_open = false;
        self.custom_color_open = false;
        self.custom_color_dragging = false;
        self.text = None;
        self.text_focus = false;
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
        self.commit_style_draft();
        self.revert_active_drafts();
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(std::mem::replace(&mut self.ops, previous));
        self.drag = None;
        self.move_state = None;
        self.resize_state = None;
        self.style_draft = None;
        self.selected = None;
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.text.is_some() {
            return false;
        }
        self.commit_style_draft();
        self.revert_active_drafts();
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(std::mem::replace(&mut self.ops, next));
        self.drag = None;
        self.move_state = None;
        self.resize_state = None;
        self.style_draft = None;
        self.selected = None;
        self.dirty = true;
        true
    }

    /// 回滚未提交的缩放/拖移（含 Alt 克隆副本）草稿，避免残留幽灵副本或篡改未提交状态。
    fn revert_active_drafts(&mut self) {
        if let Some(state) = self.resize_state.take() {
            if state.index < self.ops.len() {
                self.ops[state.index] = state.before;
            }
        }
        if let Some(state) = self.move_state.take() {
            if state.cloned {
                if state.index < self.ops.len() {
                    self.ops.remove(state.index);
                }
                if let Some(prev) = state.previous_next_number {
                    self.next_number = prev;
                }
                self.selected = state.source_index.filter(|idx| *idx < self.ops.len());
            } else if state.index < self.ops.len() {
                self.ops[state.index] = state.before;
            }
        }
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
        self.selected = None;
        self.dirty = true;
        true
    }

    /// 批量追加多个图元并合并为单步可撤销记录（如离线敏感信息一键打码）。
    pub fn push_batch(&mut self, ops: Vec<Annotation>) -> usize {
        let valid: Vec<Annotation> = ops.into_iter().filter(Annotation::is_exportable).collect();
        if valid.is_empty() {
            return 0;
        }
        self.commit_style_draft();
        self.revert_active_drafts();
        self.snapshot();
        let count = valid.len();
        self.ops.extend(valid);
        self.selected = None;
        self.dirty = true;
        count
    }

    /// 删除最后一个图元（Delete/Backspace）。
    pub fn delete_last(&mut self) -> bool {
        if self.ops.is_empty() {
            return false;
        }
        self.snapshot();
        self.ops.pop();
        self.selected = None;
        self.dirty = true;
        true
    }

    /// 删除当前选中的图元；没有选中时返回 `false`。
    pub fn delete_selected(&mut self) -> bool {
        self.commit_style_draft();
        let Some(index) = self.selected else {
            return false;
        };
        if index >= self.ops.len() {
            self.selected = None;
            return false;
        }
        self.snapshot();
        self.ops.remove(index);
        self.selected = None;
        self.dirty = true;
        true
    }

    /// 键盘方向键微调选中图元位置（帧坐标），并推入单步撤销。
    pub fn nudge_selected(&mut self, dx: f64, dy: f64) -> bool {
        if (dx == 0.0 && dy == 0.0) || !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        self.commit_style_draft();
        let Some(index) = self.selected else {
            return false;
        };
        let Some(current) = self.ops.get(index) else {
            self.selected = None;
            return false;
        };
        let moved = translate_op(current, dx, dy);
        if let Some((bx, by, bw, bh)) = bounds_of(&moved) {
            // 防止图元被完全推到画布外不可见。
            if bx + bw < 4.0 || by + bh < 4.0 || bx > self.frame.0 - 4.0 || by > self.frame.1 - 4.0
            {
                return false;
            }
        }
        self.snapshot();
        self.ops[index] = moved;
        self.selected = Some(index);
        self.dirty = true;
        true
    }

    /// 复制一份选中图元并向右下偏移（Cmd/Ctrl+D），选中新副本并推入撤销历史。
    pub fn duplicate_selected(&mut self) -> bool {
        self.commit_style_draft();
        let Some(index) = self.selected else {
            return false;
        };
        let Some(source) = self.ops.get(index).cloned() else {
            self.selected = None;
            return false;
        };
        let offset = (16.0 * self.frame_scale).clamp(12.0, 48.0);
        let mut copy = translate_op(&source, offset, offset);
        if let Some((bx, by, bw, bh)) = bounds_of(&copy) {
            let clamp_dx = if bx + bw > self.frame.0 {
                (self.frame.0 - (bx + bw)).min(0.0)
            } else {
                0.0
            };
            let clamp_dy = if by + bh > self.frame.1 {
                (self.frame.1 - (by + bh)).min(0.0)
            } else {
                0.0
            };
            if clamp_dx != 0.0 || clamp_dy != 0.0 {
                copy = translate_op(&copy, clamp_dx, clamp_dy);
            }
        }
        // 复制序号图元时自动递增编号，符合教程步骤标注习惯。
        if let Annotation::Number { value, .. } = &mut copy {
            let next = self.next_number;
            self.next_number = next_number(self.next_number);
            *value = next;
        }
        self.snapshot();
        self.ops.push(copy);
        self.selected = Some(self.ops.len() - 1);
        self.dirty = true;
        true
    }

    /// 调整当前选中图元的叠放层级（上移/下移/置顶/置底），并推入单步撤销。
    pub fn reorder_selected(&mut self, op: ZOrderOp) -> bool {
        self.commit_style_draft();
        let Some(index) = self.selected_index() else {
            return false;
        };
        let len = self.ops.len();
        if len < 2 {
            return false;
        }
        let target = match op {
            ZOrderOp::BringForward => (index + 1).min(len - 1),
            ZOrderOp::SendBackward => index.saturating_sub(1),
            ZOrderOp::BringToFront => len - 1,
            ZOrderOp::SendToBack => 0,
        };
        if target == index {
            return false;
        }
        self.snapshot();
        let item = self.ops.remove(index);
        self.ops.insert(target, item);
        self.selected = Some(target);
        self.dirty = true;
        true
    }

    pub fn bring_selected_forward(&mut self) -> bool {
        self.reorder_selected(ZOrderOp::BringForward)
    }

    pub fn send_selected_backward(&mut self) -> bool {
        self.reorder_selected(ZOrderOp::SendBackward)
    }

    pub fn bring_selected_to_front(&mut self) -> bool {
        self.reorder_selected(ZOrderOp::BringToFront)
    }

    pub fn send_selected_to_back(&mut self) -> bool {
        self.reorder_selected(ZOrderOp::SendToBack)
    }

    /// 命中测试并删除（右键）：返回是否删除。
    pub fn delete_at(&mut self, x: f64, y: f64) -> bool {
        self.commit_style_draft();
        let Some(index) = self.hit(x, y) else {
            return false;
        };
        self.snapshot();
        self.ops.remove(index);
        self.selected = match self.selected {
            Some(selected) if selected == index => None,
            Some(selected) if selected > index => Some(selected - 1),
            other => other,
        };
        self.dirty = true;
        true
    }

    /// 命中测试（R1/R3）：
    /// - 箭头（含弯曲弧线）/直线/标尺：按点到线段/曲线距离判定；
    /// - 空心矩形、空心椭圆与聚光灯：仅按描边/外框边缘邻近距离命中，允许在内部直接起笔绘制新标注；
    /// - 实心图形、文字、气泡（主体+尾尖）、遮盖类图元：按包围盒/形状命中，面积小者优先。
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        let scale = self.frame_scale.max(1.0);
        self.ops
            .iter()
            .enumerate()
            .filter_map(|(index, op)| match op {
                Annotation::Arrow {
                    from,
                    to,
                    stroke_width,
                    curve_offset,
                    ..
                } => {
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 0.5 + 8.0).max(10.0);
                    let samples =
                        crate::annotate::sample_arrow_points(*from, *to, *curve_offset, 24);
                    let dist = point_polyline_distance((x, y), &samples)?;
                    let len = polyline_span(&samples).max(1.0);
                    (dist <= tol).then_some((index, len * tol))
                }
                Annotation::Line {
                    from,
                    to,
                    stroke_width,
                    ..
                } => {
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 0.5 + 8.0).max(10.0);
                    let dist = point_segment_distance((x, y), *from, *to);
                    let len = (to.x - from.x).hypot(to.y - from.y).max(1.0);
                    (dist <= tol).then_some((index, len * tol))
                }
                Annotation::Ruler { x1, y1, x2, y2, .. } => {
                    let tol = (2.0 * scale + 10.0).max(12.0);
                    let dist = point_segment_distance(
                        (x, y),
                        Point { x: *x1, y: *y1 },
                        Point { x: *x2, y: *y2 },
                    );
                    let len = (x2 - x1).hypot(y2 - y1).max(1.0);
                    (dist <= tol).then_some((index, len * tol))
                }
                Annotation::Rect {
                    x: rx,
                    y: ry,
                    width,
                    height,
                    stroke_width,
                    filled: false,
                    ..
                } => {
                    let (bx, by, bw, bh) = normalized_box(*rx, *ry, *width, *height);
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 0.5 + 8.0).max(10.0);
                    let dist = point_rect_border_distance((x, y), bx, by, bw, bh);
                    (dist <= tol).then_some((index, (bw + bh) * 2.0 * tol))
                }
                Annotation::Ellipse {
                    x: ex,
                    y: ey,
                    width,
                    height,
                    stroke_width,
                    filled: false,
                    ..
                } => {
                    let (bx, by, bw, bh) = normalized_box(*ex, *ey, *width, *height);
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 0.5 + 8.0).max(10.0);
                    let dist = point_ellipse_border_distance((x, y), bx, by, bw, bh);
                    (dist <= tol).then_some((index, (bw + bh) * std::f64::consts::PI * tol))
                }
                Annotation::Spotlight {
                    x: sx,
                    y: sy,
                    width,
                    height,
                    ..
                } => {
                    let (bx, by, bw, bh) = normalized_box(*sx, *sy, *width, *height);
                    let tol = (1.5 * scale + 9.0).max(10.0);
                    let dist = point_rect_border_distance((x, y), bx, by, bw, bh);
                    (dist <= tol).then_some((index, (bw + bh) * 2.0 * tol))
                }
                Annotation::Bubble {
                    x: bx,
                    y: by,
                    width,
                    height,
                    tail,
                    ..
                } => {
                    let geom = crate::annotate::bubble_geometry(*bx, *by, *width, *height, *tail);
                    let in_body = x >= geom.x
                        && x <= geom.x + geom.width
                        && y >= geom.y
                        && y <= geom.y + geom.height;
                    let in_tail = point_in_triangle((x, y), geom.apex, geom.base_a, geom.base_b);
                    (in_body || in_tail).then_some((index, geom.width * geom.height))
                }
                Annotation::Highlighter {
                    points,
                    stroke_width,
                    ..
                } => {
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 1.2 + 8.0).max(12.0);
                    let dist = point_polyline_distance((x, y), points)?;
                    let len = polyline_span(points).max(1.0);
                    (dist <= tol).then_some((index, len * tol))
                }
                Annotation::Pen {
                    points,
                    stroke_width,
                    ..
                } => {
                    let tol = (stroke_width.unwrap_or(3.0) * scale * 0.5 + 8.0).max(10.0);
                    let dist = point_polyline_distance((x, y), points)?;
                    let len = polyline_span(points).max(1.0);
                    (dist <= tol).then_some((index, len * tol))
                }
                _ => {
                    let (bx, by, width, height) = bounds_of(op)?;
                    let inside = x >= bx && x <= bx + width && y >= by && y <= by + height;
                    inside.then_some((index, width * height))
                }
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(index, _)| index)
    }

    /// 命中当前选中图元的缩放手柄（帧坐标容差）。
    pub fn hit_handle(&self, x: f64, y: f64, tolerance_frame: f64) -> Option<ResizeHandle> {
        let op = self.selected_annotation()?;
        let tol = tolerance_frame.max(4.0);
        handle_points(op)
            .into_iter()
            .filter_map(|(handle, (hx, hy))| {
                let dist = (x - hx).hypot(y - hy);
                (dist <= tol).then_some((handle, dist))
            })
            .min_by(|(_, a), (_, b)| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(handle, _)| handle)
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
        // 与旧编辑器一致：切工具先提交进行中的文字并清空选中/拖移。
        self.commit_text();
        self.commit_style_draft();
        self.revert_active_drafts();
        self.tool = tool;
        if let Some(mode) = tool.default_mode() {
            self.mode = mode;
        }
        self.selected = None;
        self.drag = None;
        self.more_open = false;
        self.custom_color_open = false;
        self.dirty = true;
    }

    /// 当前选中的图元下标。
    pub fn selected_index(&self) -> Option<usize> {
        self.selected.filter(|index| *index < self.ops.len())
    }

    /// 当前正在拖拽移动或缩放的已提交图元索引（供预览像素烘焙增量缓存复用，R9）。
    pub fn active_edit_index(&self) -> Option<usize> {
        self.resize_state
            .as_ref()
            .map(|state| state.index)
            .or_else(|| self.move_state.as_ref().map(|state| state.index))
            .filter(|&index| index < self.ops.len())
    }

    /// 当前选中的图元引用。
    pub fn selected_annotation(&self) -> Option<&Annotation> {
        self.selected_index().and_then(|index| self.ops.get(index))
    }

    /// 选中图元对应的逻辑工具类型（用于按需渲染上下文样式胶囊）。
    pub fn selected_tool(&self) -> Option<ToolId> {
        self.selected_annotation().map(|op| match op {
            Annotation::Arrow { .. } | Annotation::Line { .. } => ToolId::Arrow,
            Annotation::Rect { .. } => ToolId::Rect,
            Annotation::Ellipse { .. } => ToolId::Ellipse,
            Annotation::Highlighter { .. } | Annotation::Pen { .. } => ToolId::Highlighter,
            Annotation::Mosaic { .. } | Annotation::Blur { .. } => ToolId::Mosaic,
            Annotation::Text { .. } => ToolId::Text,
            Annotation::Number { .. } => ToolId::Number,
            Annotation::Spotlight { .. } => ToolId::Spotlight,
            Annotation::Magnifier { .. } => ToolId::Magnifier,
            Annotation::Bubble { .. } => ToolId::Bubble,
            Annotation::Sticker { .. } => ToolId::Sticker,
            Annotation::Erase { .. } => ToolId::Erase,
            Annotation::Ruler { .. } => ToolId::Ruler,
        })
    }

    /// 选中图元的近似包围盒（帧坐标）。
    pub fn selected_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        self.selected_index()
            .and_then(|index| self.ops.get(index))
            .and_then(bounds_of)
    }

    /// 选中的是否为可双击再编辑的文字/气泡。
    pub fn selected_textual(&self) -> bool {
        matches!(
            self.selected_index().and_then(|index| self.ops.get(index)),
            Some(Annotation::Text { .. } | Annotation::Bubble { .. })
        )
    }

    pub fn clear_selection(&mut self) {
        self.commit_style_draft();
        self.revert_active_drafts();
        if self.selected.take().is_some() {
            self.dirty = true;
        }
    }

    /// 命中并选中一个图元；返回是否命中。
    pub fn select_at(&mut self, x: f64, y: f64) -> bool {
        self.commit_style_draft();
        match self.hit(x, y) {
            Some(index) => {
                self.selected = Some(index);
                self.dirty = true;
                true
            }
            None => {
                self.clear_selection();
                false
            }
        }
    }

    /// 将选中图元的离散样式变更推入单步撤销，并保留当前选中态。
    fn mutate_selected<F>(&mut self, mutate: F) -> bool
    where
        F: FnOnce(&mut Annotation) -> bool,
    {
        self.commit_style_draft();
        let Some(index) = self.selected_index() else {
            return false;
        };
        let mut next = self.ops[index].clone();
        if !mutate(&mut next) || next == self.ops[index] {
            return false;
        }
        self.snapshot();
        self.ops[index] = next;
        self.selected = Some(index);
        self.dirty = true;
        true
    }

    /// 就地修改选中图元的颜色并推入单步撤销。
    pub fn set_selected_color(&mut self, next_color: &str) -> bool {
        self.mutate_selected(|op| set_annotation_color(op, next_color))
    }

    /// 连续拖动自定义取色器时实时预览选中图元颜色，`commit` 为真时合并提交单步撤销。
    pub fn edit_selected_color_live(&mut self, next_color: &str, commit: bool) -> bool {
        self.edit_selected_slider(true, !commit, commit, |op| {
            set_annotation_color(op, next_color)
        })
    }

    /// 就地修改选中图元的线宽并推入单步撤销。
    pub fn set_selected_stroke_width(&mut self, next_width: f64) -> bool {
        if !next_width.is_finite() || next_width <= 0.0 {
            return false;
        }
        self.mutate_selected(|op| match op {
            Annotation::Arrow { stroke_width, .. }
            | Annotation::Line { stroke_width, .. }
            | Annotation::Rect { stroke_width, .. }
            | Annotation::Ellipse { stroke_width, .. }
            | Annotation::Highlighter { stroke_width, .. }
            | Annotation::Pen { stroke_width, .. } => {
                if stroke_width.is_some_and(|w| (w - next_width).abs() < f64::EPSILON) {
                    false
                } else {
                    *stroke_width = Some(next_width);
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中文字/序号/气泡的字号并推入单步撤销（按冻帧缩放同步放大）。
    pub fn set_selected_text_size(&mut self, next_size: f64) -> bool {
        if !next_size.is_finite() || next_size < 8.0 {
            return false;
        }
        let resolved = (next_size * self.text_scale_factor())
            .round()
            .clamp(10.0, 256.0);
        self.mutate_selected(|op| match op {
            Annotation::Text { size, .. }
            | Annotation::Number { size, .. }
            | Annotation::Bubble { size, .. } => {
                if (*size - resolved).abs() < f64::EPSILON {
                    false
                } else {
                    *size = resolved;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地切换选中矩形/椭圆的实心填充样式并推入单步撤销。
    pub fn set_selected_filled(&mut self, next_filled: bool) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Rect { filled, .. } | Annotation::Ellipse { filled, .. } => {
                if *filled == next_filled {
                    false
                } else {
                    *filled = next_filled;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地切换选中矩形/椭圆/直线的实线/虚线样式并推入单步撤销。
    pub fn set_selected_dashed(&mut self, next_dashed: bool) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Rect { dashed, .. }
            | Annotation::Ellipse { dashed, .. }
            | Annotation::Line { dashed, .. } => {
                if *dashed == next_dashed {
                    false
                } else {
                    *dashed = next_dashed;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地切换选中箭头的单向/双向样式并推入单步撤销。
    pub fn set_selected_bidirectional(&mut self, next_bi: bool) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Arrow { bidirectional, .. } => {
                if *bidirectional == next_bi {
                    false
                } else {
                    *bidirectional = next_bi;
                    true
                }
            }
            _ => false,
        })
    }

    /// 将选中弯曲箭头拉直并推入单步撤销。
    pub fn reset_selected_curve(&mut self) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Arrow { curve_offset, .. } => {
                if curve_offset.is_none() {
                    false
                } else {
                    *curve_offset = None;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地切换选中文字的高对比背景底板并推入单步撤销。
    pub fn set_selected_text_background(&mut self, next_bg: bool) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Text { background, .. } => {
                if *background == next_bg {
                    false
                } else {
                    *background = next_bg;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中擦除图元的填充模式（自动取样或固定色）并推入单步撤销。
    pub fn set_selected_erase_fill(&mut self, fill: Option<String>) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Erase { color, .. } => {
                let same = match (color.as_deref(), fill.as_deref()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
                    _ => false,
                };
                if same {
                    false
                } else {
                    *color = fill;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地切换选中贴纸素材并推入单步撤销。
    pub fn set_selected_sticker(&mut self, next_sticker: &str) -> bool {
        self.mutate_selected(|op| match op {
            Annotation::Sticker { sticker, .. } => {
                if sticker == next_sticker {
                    false
                } else {
                    *sticker = next_sticker.to_owned();
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中聚光灯暗度并推入单步撤销。
    pub fn set_selected_spotlight_dim(&mut self, dim: f64) -> bool {
        let clamped = dim.clamp(0.05, 0.95);
        self.mutate_selected(|op| match op {
            Annotation::Spotlight { dim: cur, .. } => {
                if (*cur - clamped).abs() < f64::EPSILON {
                    false
                } else {
                    *cur = clamped;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中放大镜倍率并推入单步撤销。
    pub fn set_selected_magnifier_zoom(&mut self, zoom: f64) -> bool {
        let clamped = zoom.clamp(
            crate::annotate::MIN_MAGNIFIER_ZOOM,
            crate::annotate::MAX_MAGNIFIER_ZOOM,
        );
        self.mutate_selected(|op| match op {
            Annotation::Magnifier { zoom: cur, .. } => {
                if (*cur - clamped).abs() < f64::EPSILON {
                    false
                } else {
                    *cur = clamped;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中马赛克块大小并推入单步撤销。
    pub fn set_selected_mosaic_block(&mut self, block: u32) -> bool {
        let clamped = block.clamp(2, 48);
        self.mutate_selected(|op| match op {
            Annotation::Mosaic { block: cur, .. } => {
                if *cur == clamped {
                    false
                } else {
                    *cur = clamped;
                    true
                }
            }
            _ => false,
        })
    }

    /// 就地修改选中模糊强度并推入单步撤销。
    pub fn set_selected_blur_sigma(&mut self, sigma: f64) -> bool {
        let clamped = sigma.clamp(
            crate::annotate::MIN_BLUR_SIGMA,
            crate::annotate::MAX_BLUR_SIGMA,
        );
        self.mutate_selected(|op| match op {
            Annotation::Blur { sigma: cur, .. } => {
                if (*cur - clamped).abs() < f64::EPSILON {
                    false
                } else {
                    *cur = clamped;
                    true
                }
            }
            _ => false,
        })
    }

    /// 滑块连续调节选中图元属性：拖拽过程中实时预览，松手或单次点击提交单步撤销。
    pub fn edit_selected_slider<F>(
        &mut self,
        changed: bool,
        dragged: bool,
        drag_stopped: bool,
        mutate: F,
    ) -> bool
    where
        F: FnOnce(&mut Annotation) -> bool,
    {
        let Some(index) = self.selected_index() else {
            self.style_draft = None;
            return false;
        };
        let mut applied = false;
        if changed {
            if dragged || drag_stopped {
                if self
                    .style_draft
                    .as_ref()
                    .is_none_or(|(draft_idx, _)| *draft_idx != index)
                {
                    self.commit_style_draft();
                    self.style_draft = Some((index, self.ops[index].clone()));
                }
                if mutate(&mut self.ops[index]) {
                    self.selected = Some(index);
                    self.dirty = true;
                    applied = true;
                }
            } else {
                return self.mutate_selected(mutate);
            }
        }
        if drag_stopped && self.commit_style_draft() {
            applied = true;
        }
        applied
    }

    pub fn commit_style_draft(&mut self) -> bool {
        let Some((index, before)) = self.style_draft.take() else {
            return false;
        };
        if index >= self.ops.len() || self.ops[index] == before {
            return false;
        }
        let after = self.ops[index].clone();
        self.ops[index] = before;
        self.snapshot();
        self.ops[index] = after;
        self.selected = Some(index);
        self.dirty = true;
        true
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

    /// 当前工具提示词条：编辑中/选中态优先，其次模式专属提示。
    pub fn hint(&self) -> String {
        if self.text.is_some() {
            return crate::i18n::t("preview.note.text_editing");
        }
        if self.selected_index().is_some() {
            return crate::i18n::t(if self.selected_textual() {
                "preview.note.selection_text_hint"
            } else {
                "preview.note.selection_hint"
            });
        }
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
            blur_sigma: self
                .blur_sigma
                .clamp(crate::annotate::MIN_BLUR_SIGMA, crate::annotate::MAX_BLUR_SIGMA),
            color: self.style.color.clone(),
            stroke_width: self.style.width_value(),
            rect_filled: self.rect_filled,
            shape_dashed: self.shape_dashed,
            arrow_bidirectional: self.arrow_bidirectional,
            text_size: self.resolved_text_size(),
            spotlight_dim: self.spotlight_dim.clamp(0.05, 0.95),
            magnifier_zoom: self.magnifier_zoom.clamp(
                crate::annotate::MIN_MAGNIFIER_ZOOM,
                crate::annotate::MAX_MAGNIFIER_ZOOM,
            ),
            erase_fill: self.erase_fill.clone(),
            frame_scale: self.frame_scale,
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
            ToolId::Ruler => DragKind::Ruler,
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

    /// 贴纸放置尺寸：逻辑档位按冻帧 DPI 缩放与长边放大（与 TS `sizeBase` 同规则：
    /// `max(scale, 长边/1920)`）。
    fn sticker_placement_size(&self) -> f64 {
        let longest = self.frame.0.max(self.frame.1);
        let factor = self.frame_scale.max(longest / 1920.0);
        (self.sticker_size * factor).max(24.0)
    }

    /// 指针按下（默认画布缩放 1.0）。
    pub fn pointer_down(&mut self, x: f64, y: f64) -> PointerFlow {
        self.pointer_down_ex(x, y, 1.0, false)
    }

    /// 指针按下（无 Alt 修饰）。
    pub fn pointer_down_with_scale(&mut self, x: f64, y: f64, view_scale: f32) -> PointerFlow {
        self.pointer_down_ex(x, y, view_scale, false)
    }

    /// 指针按下：
    /// - 优先命中选中图元的缩放/尾尖/曲线手柄；
    /// - 命中已有图元时：若按住 `Alt/Option` 则立即克隆副本（序号自增）并拖动副本；否则选中并拖移；
    /// - `Select` 工具点击空白处只清空选中不创建新图元；`Eyedropper` 由画布处理取色；
    /// - 文字工具点击已有文字/气泡先选中，点击空白处新建文本框。
    pub fn pointer_down_ex(
        &mut self,
        x: f64,
        y: f64,
        view_scale: f32,
        alt: bool,
    ) -> PointerFlow {
        if !self.is_editable() {
            return PointerFlow::Ignored;
        }
        if self.tool.kind() == ToolKind::Eyedropper {
            return PointerFlow::Ignored;
        }
        self.commit_style_draft();
        self.revert_active_drafts();
        self.more_open = false;
        let (x, y) = self.clamp_point(x, y);
        let handle_tol = 10.0 / f64::from(view_scale.max(0.1));
        if let (Some(index), Some(handle)) =
            (self.selected_index(), self.hit_handle(x, y, handle_tol))
        {
            self.drag = None;
            self.move_state = None;
            self.resize_state = Some(ResizeDraft {
                index,
                handle,
                before: self.ops[index].clone(),
                resized: false,
            });
            self.dirty = true;
            return PointerFlow::Drafting;
        }
        let begin_move_or_alt_clone = |this: &mut Self, index: usize| -> PointerFlow {
            if alt {
                let mut copy = this.ops[index].clone();
                let mut previous_next_number = None;
                if let Annotation::Number { value, .. } = &mut copy {
                    let next = this.next_number;
                    previous_next_number = Some(next);
                    this.next_number = next_number(this.next_number);
                    *value = next;
                }
                this.ops.push(copy.clone());
                let new_idx = this.ops.len() - 1;
                this.selected = Some(new_idx);
                this.drag = None;
                this.resize_state = None;
                this.move_state = Some(MoveDraft {
                    index: new_idx,
                    before: copy,
                    grab: (x, y),
                    moved: false,
                    cloned: true,
                    source_index: Some(index),
                    previous_next_number,
                });
                this.dirty = true;
                return PointerFlow::Drafting;
            }
            this.selected = Some(index);
            this.drag = None;
            this.resize_state = None;
            this.move_state = Some(MoveDraft {
                index,
                before: this.ops[index].clone(),
                grab: (x, y),
                moved: false,
                cloned: false,
                source_index: None,
                previous_next_number: None,
            });
            this.dirty = true;
            PointerFlow::Drafting
        };

        if self.tool.kind() == ToolKind::Select {
            if let Some(index) = self.hit(x, y) {
                return begin_move_or_alt_clone(self, index);
            }
            self.clear_selection();
            return PointerFlow::Ignored;
        }
        if self.tool.kind() == ToolKind::Text {
            if let Some(index) = self.hit(x, y) {
                if matches!(
                    self.ops.get(index),
                    Some(Annotation::Text { .. } | Annotation::Bubble { .. })
                ) {
                    return begin_move_or_alt_clone(self, index);
                }
            }
            self.begin_text(x, y);
            return PointerFlow::Text;
        }
        if let Some(index) = self.hit(x, y) {
            return begin_move_or_alt_clone(self, index);
        }
        self.selected = None;
        match self.tool.kind() {
            ToolKind::Select | ToolKind::Eyedropper => PointerFlow::Ignored,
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
                    size: self.resolved_text_size(),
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
                let size = self.sticker_placement_size();
                let x = (x - size / 2.0).clamp(0.0, (self.frame.0 - size).max(0.0));
                let y = (y - size / 2.0).clamp(0.0, (self.frame.1 - size).max(0.0));
                let op = Annotation::Sticker {
                    x,
                    y,
                    width: size,
                    height: size,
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

    /// 拖拽中的指针移动（无 Shift 约束）。
    pub fn pointer_move(&mut self, x: f64, y: f64) {
        self.pointer_move_with_shift(x, y, false);
    }

    /// 拖拽中的指针移动：支持缩放手柄拖拽、选中图元平移与 `Shift` 几何约束
    ///（矩形/椭圆锁定 1:1，箭头/直线 45° 步进吸附）。
    pub fn pointer_move_with_shift(&mut self, x: f64, y: f64, shift: bool) {
        let (x, y) = self.clamp_point(x, y);
        if let Some(mut state) = self.resize_state.take() {
            if state.index >= self.ops.len() {
                self.selected = None;
                return;
            }
            if let Some(updated) = resize_op(&state.before, state.handle, (x, y), shift, self.frame)
            {
                if updated != state.before {
                    state.resized = true;
                }
                self.ops[state.index] = updated;
            }
            self.resize_state = Some(state);
            self.dirty = true;
            return;
        }
        if let Some(mut state) = self.move_state.take() {
            if state.index >= self.ops.len() {
                self.selected = None;
                return;
            }
            let (mut dx, mut dy) = (x - state.grab.0, y - state.grab.1);
            if let Some((bx, by, width, height)) = bounds_of(&state.before) {
                let min_x = -bx;
                let max_x = self.frame.0 - (bx + width);
                let min_y = -by;
                let max_y = self.frame.1 - (by + height);
                dx = if min_x > max_x {
                    min_x
                } else {
                    dx.clamp(min_x, max_x)
                };
                dy = if min_y > max_y {
                    min_y
                } else {
                    dy.clamp(min_y, max_y)
                };
            }
            if dx != 0.0 || dy != 0.0 {
                state.moved = true;
            }
            self.ops[state.index] = translate_op(&state.before, dx, dy);
            self.move_state = Some(state);
            self.dirty = true;
            return;
        }
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let target = if shift {
            constrain_drag_point(drag.kind, drag.start, (x, y), self.frame)
        } else {
            (x, y)
        };
        drag.current = target;
        if matches!(drag.kind, DragKind::Highlighter | DragKind::Pen)
            && drag
                .points
                .last()
                .is_none_or(|last| (last.x - target.0).hypot(last.y - target.1) >= 1.0)
        {
            drag.points.push(Point {
                x: target.0,
                y: target.1,
            });
        }
        self.dirty = true;
    }

    /// 指针抬起：完成缩放、拖移或拖拽并发图元。返回是否改变了图元列表。
    pub fn pointer_up(&mut self) -> bool {
        if let Some(state) = self.resize_state.take() {
            if state.resized && state.index < self.ops.len() {
                let after = self.ops[state.index].clone();
                self.ops[state.index] = state.before;
                self.snapshot();
                self.ops[state.index] = after;
                self.selected = Some(state.index);
                self.dirty = true;
                return true;
            }
            self.dirty = true;
            return false;
        }
        if let Some(state) = self.move_state.take() {
            if state.cloned {
                if state.moved && state.index < self.ops.len() {
                    let cloned_op = self.ops.remove(state.index);
                    // 仅压入一次克隆前快照，确保单步 Ctrl+Z 即可完整撤销 Alt+拖拽副本。
                    self.snapshot();
                    self.ops.push(cloned_op);
                    self.selected = Some(self.ops.len() - 1);
                    self.dirty = true;
                    return true;
                }
                // 未发生有效拖动（如 Alt+单击或拖回原点）：回滚临时副本并恢复序号与原选中。
                if state.index < self.ops.len() {
                    self.ops.remove(state.index);
                }
                if let Some(prev) = state.previous_next_number {
                    self.next_number = prev;
                }
                self.selected = state.source_index.filter(|idx| *idx < self.ops.len());
                self.dirty = true;
                return false;
            }
            if state.moved && state.index < self.ops.len() {
                let after = self.ops[state.index].clone();
                // 撤销栈记录按下前状态：先临时还原再快照，随后写回拖移结果。
                self.ops[state.index] = state.before;
                self.snapshot();
                self.ops[state.index] = after;
                self.dirty = true;
                return true;
            }
            self.dirty = true;
            return false;
        }
        let Some(drag) = self.drag.take() else {
            return false;
        };
        let Some(op) = self.annotation_for(&drag) else {
            return false;
        };
        let is_bubble = matches!(op, Annotation::Bubble { .. });
        let pushed = self.push(op);
        if pushed && is_bubble {
            // R1: 拖画新气泡松手后立即进入文本编辑态。
            let idx = self.ops.len() - 1;
            self.begin_text_target(idx);
        }
        pushed
    }

    pub fn cancel_draft(&mut self) {
        self.commit_style_draft();
        self.revert_active_drafts();
        self.drag = None;
        self.more_open = false;
        self.custom_color_dragging = false;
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
                        bidirectional: settings.arrow_bidirectional,
                        curve_offset: None,
                    }
                } else {
                    Annotation::Line {
                        from,
                        to,
                        color: settings.color,
                        stroke_width: settings.stroke_width,
                        dashed: settings.shape_dashed,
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
                filled: settings.rect_filled,
                dashed: settings.shape_dashed,
            },
            DragKind::Ellipse => Annotation::Ellipse {
                x,
                y,
                width,
                height,
                color: settings.color,
                stroke_width: settings.stroke_width,
                filled: settings.rect_filled,
                dashed: settings.shape_dashed,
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
                sigma: settings.blur_sigma,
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
                    tail: None,
                }
            }
            DragKind::Ruler => Annotation::Ruler {
                x1: drag.start.0,
                y1: drag.start.1,
                x2: drag.current.0,
                y2: drag.current.1,
                color: settings.color,
                scale_factor: settings.frame_scale,
            },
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

    /// 开始新建文字输入。
    pub fn begin_text(&mut self, x: f64, y: f64) {
        self.commit_style_draft();
        self.revert_active_drafts();
        self.selected = None;
        self.more_open = false;
        self.text_focus = false;
        self.text = Some(TextDraft {
            target: TextTarget::NewText,
            x,
            y,
            text: String::new(),
            size: self.resolved_text_size(),
            color: self.style.color.clone(),
            background: self.text_background,
            request_focus: true,
        });
        self.dirty = true;
    }

    /// 双击再编辑已放置的文字/气泡；其它图元返回 `false`。
    pub fn begin_text_target(&mut self, index: usize) -> bool {
        self.commit_style_draft();
        self.revert_active_drafts();
        let Some(op) = self.ops.get(index) else {
            return false;
        };
        let (target, x, y, text, size, color, background) = match op {
            Annotation::Text {
                x,
                y,
                text,
                size,
                color,
                background,
            } => (
                TextTarget::Text(index),
                *x,
                *y,
                text.clone(),
                *size,
                color.clone(),
                *background,
            ),
            Annotation::Bubble {
                x,
                y,
                text,
                size,
                color,
                ..
            } => (
                TextTarget::Bubble(index),
                *x,
                *y,
                text.clone(),
                *size,
                color.clone(),
                false,
            ),
            _ => return false,
        };
        self.selected = None;
        self.move_state = None;
        self.resize_state = None;
        self.drag = None;
        self.text_focus = false;
        self.text = Some(TextDraft {
            target,
            x,
            y,
            text,
            size,
            color,
            background,
            request_focus: true,
        });
        self.dirty = true;
        true
    }

    /// 提交文字输入。空白文字被丢弃但不产生错误。
    pub fn commit_text(&mut self) -> bool {
        self.text_focus = false;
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
                    background: text.background,
                };
                if self.push(op) {
                    self.dirty = true;
                    return true;
                }
                false
            }
            TextTarget::Text(index) => {
                let current = match self.ops.get(index) {
                    Some(Annotation::Text { text, .. }) => text.clone(),
                    _ => {
                        self.dirty = true;
                        return false;
                    }
                };
                if trimmed.is_empty() {
                    // 旧编辑器把清空的既有文字视为删除。
                    self.snapshot();
                    self.ops.remove(index);
                    self.selected = None;
                    self.dirty = true;
                    return true;
                }
                if current == trimmed {
                    self.dirty = true;
                    return false;
                }
                self.snapshot();
                if let Some(Annotation::Text { text, .. }) = self.ops.get_mut(index) {
                    *text = trimmed;
                }
                self.selected = None;
                self.dirty = true;
                true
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
                self.selected = None;
                self.dirty = true;
                true
            }
        }
    }

    pub fn cancel_text(&mut self) {
        self.text_focus = false;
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
            TextTarget::Text(index) => match self.ops.get(index) {
                Some(Annotation::Text {
                    x, y, text, size, ..
                }) => {
                    let lines = text.lines().count().max(1) as f64;
                    let widest = text
                        .lines()
                        .map(|line| line.chars().count())
                        .max()
                        .unwrap_or(8) as f64;
                    Some((
                        *x,
                        *y,
                        (widest * size * 0.7).max(160.0),
                        (lines * size * 1.5).max(28.0),
                    ))
                }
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

/// 平移一份图元（帧坐标），与 `crate::annotate::translated` 保持完全一致。
fn translate_op(op: &Annotation, dx: f64, dy: f64) -> Annotation {
    crate::annotate::translated(op, dx, dy)
}

fn next_number(current: u32) -> u32 {
    let next = current.saturating_add(1);
    if next > registry::MAX_NUMBER_START {
        registry::MIN_NUMBER_START
    } else {
        next
    }
}

/// 返回图元可拖拽缩放/控制手柄的帧坐标（四角 + 四边中点、起止端点、气泡尾尖与箭头弯曲控制点），
/// 供命中检测与绘制共用。
pub fn handle_points(op: &Annotation) -> Vec<(ResizeHandle, (f64, f64))> {
    let box_handles = |x: f64, y: f64, width: f64, height: f64| {
        let x0 = x.min(x + width);
        let y0 = y.min(y + height);
        let x1 = x.max(x + width);
        let y1 = y.max(y + height);
        let mx = (x0 + x1) * 0.5;
        let my = (y0 + y1) * 0.5;
        vec![
            (ResizeHandle::Nw, (x0, y0)),
            (ResizeHandle::N, (mx, y0)),
            (ResizeHandle::Ne, (x1, y0)),
            (ResizeHandle::E, (x1, my)),
            (ResizeHandle::Se, (x1, y1)),
            (ResizeHandle::S, (mx, y1)),
            (ResizeHandle::Sw, (x0, y1)),
            (ResizeHandle::W, (x0, my)),
        ]
    };
    match op {
        Annotation::Arrow {
            from,
            to,
            curve_offset,
            ..
        } => {
            let mid = crate::annotate::arrow_curve_midpoint(*from, *to, *curve_offset);
            vec![
                (ResizeHandle::Start, (from.x, from.y)),
                (ResizeHandle::End, (to.x, to.y)),
                (ResizeHandle::CurveControl, (mid.x, mid.y)),
            ]
        }
        Annotation::Line { from, to, .. } => vec![
            (ResizeHandle::Start, (from.x, from.y)),
            (ResizeHandle::End, (to.x, to.y)),
        ],
        Annotation::Ruler { x1, y1, x2, y2, .. } => vec![
            (ResizeHandle::Start, (*x1, *y1)),
            (ResizeHandle::End, (*x2, *y2)),
        ],
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            tail,
            ..
        } => {
            let mut handles = box_handles(*x, *y, *width, *height);
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            handles.push((ResizeHandle::Tail, geom.apex));
            handles
        }
        Annotation::Rect {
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
        | Annotation::Mosaic {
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
        | Annotation::Sticker {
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
        } => box_handles(*x, *y, *width, *height),
        _ => Vec::new(),
    }
}

fn snap_angle_45(anchor: (f64, f64), target: (f64, f64), frame: (f64, f64)) -> (f64, f64) {
    let dx = target.0 - anchor.0;
    let dy = target.1 - anchor.1;
    let len = dx.hypot(dy);
    if len < 1e-6 {
        return target;
    }
    let step = std::f64::consts::FRAC_PI_4;
    let angle = (dy.atan2(dx) / step).round() * step;
    let nx = (anchor.0 + len * angle.cos()).clamp(0.0, frame.0.max(0.0));
    let ny = (anchor.1 + len * angle.sin()).clamp(0.0, frame.1.max(0.0));
    (nx, ny)
}

fn snap_square(anchor: (f64, f64), target: (f64, f64), frame: (f64, f64)) -> (f64, f64) {
    let dx = target.0 - anchor.0;
    let dy = target.1 - anchor.1;
    let sx = if dx < 0.0 { -1.0 } else { 1.0 };
    let sy = if dy < 0.0 { -1.0 } else { 1.0 };
    let max_x = if sx < 0.0 {
        anchor.0
    } else {
        (frame.0 - anchor.0).max(0.0)
    };
    let max_y = if sy < 0.0 {
        anchor.1
    } else {
        (frame.1 - anchor.1).max(0.0)
    };
    let side = dx.abs().max(dy.abs()).min(max_x.min(max_y));
    (anchor.0 + sx * side, anchor.1 + sy * side)
}

fn constrain_drag_point(
    kind: DragKind,
    start: (f64, f64),
    target: (f64, f64),
    frame: (f64, f64),
) -> (f64, f64) {
    match kind {
        DragKind::Rect | DragKind::Ellipse => snap_square(start, target, frame),
        DragKind::Arrow | DragKind::Line | DragKind::Ruler => snap_angle_45(start, target, frame),
        _ => target,
    }
}

fn resize_box(
    bounds: (f64, f64, f64, f64),
    handle: ResizeHandle,
    target: (f64, f64),
    shift: bool,
    frame: (f64, f64),
    min_size: (f64, f64),
) -> Option<(f64, f64, f64, f64)> {
    let (x, y, width, height) = bounds;
    let (min_w, min_h) = min_size;
    let x0 = x.min(x + width);
    let y0 = y.min(y + height);
    let x1 = x.max(x + width);
    let y1 = y.max(y + height);
    let tx = target.0.clamp(0.0, frame.0.max(0.0));
    let ty = target.1.clamp(0.0, frame.1.max(0.0));
    match handle {
        ResizeHandle::N => {
            let ny0 = ty.min(y1 - min_h).max(0.0);
            let nh = (y1 - ny0).max(min_h).min(frame.1.max(min_h));
            return Some((x0, ny0, (x1 - x0).max(min_w), nh));
        }
        ResizeHandle::S => {
            let ny1 = ty.max(y0 + min_h).min(frame.1.max(min_h));
            let nh = (ny1 - y0).max(min_h);
            return Some((x0, y0, (x1 - x0).max(min_w), nh));
        }
        ResizeHandle::W => {
            let nx0 = tx.min(x1 - min_w).max(0.0);
            let nw = (x1 - nx0).max(min_w).min(frame.0.max(min_w));
            return Some((nx0, y0, nw, (y1 - y0).max(min_h)));
        }
        ResizeHandle::E => {
            let nx1 = tx.max(x0 + min_w).min(frame.0.max(min_w));
            let nw = (nx1 - x0).max(min_w);
            return Some((x0, y0, nw, (y1 - y0).max(min_h)));
        }
        _ => {}
    }
    let anchor = match handle {
        ResizeHandle::Nw => (x1, y1),
        ResizeHandle::Ne => (x0, y1),
        ResizeHandle::Se => (x0, y0),
        ResizeHandle::Sw => (x1, y0),
        _ => return None,
    };
    let (tx, ty) = if shift {
        snap_square(anchor, target, frame)
    } else {
        (tx, ty)
    };
    let nx0 = anchor.0.min(tx);
    let ny0 = anchor.1.min(ty);
    let nw = (anchor.0 - tx).abs().max(min_w);
    let nh = (anchor.1 - ty).abs().max(min_h);
    let clamped_x = nx0.clamp(0.0, (frame.0 - nw).max(0.0));
    let clamped_y = ny0.clamp(0.0, (frame.1 - nh).max(0.0));
    Some((
        clamped_x,
        clamped_y,
        nw.min(frame.0.max(min_w)),
        nh.min(frame.1.max(min_h)),
    ))
}

fn resize_op(
    before: &Annotation,
    handle: ResizeHandle,
    target: (f64, f64),
    shift: bool,
    frame: (f64, f64),
) -> Option<Annotation> {
    match before {
        Annotation::Arrow {
            from,
            to,
            color,
            stroke_width,
            bidirectional,
            curve_offset,
        } => match handle {
            ResizeHandle::Start => {
                let pos = if shift {
                    snap_angle_45((to.x, to.y), target, frame)
                } else {
                    target
                };
                Some(Annotation::Arrow {
                    from: Point { x: pos.0, y: pos.1 },
                    to: *to,
                    color: color.clone(),
                    stroke_width: *stroke_width,
                    bidirectional: *bidirectional,
                    curve_offset: *curve_offset,
                })
            }
            ResizeHandle::End => {
                let pos = if shift {
                    snap_angle_45((from.x, from.y), target, frame)
                } else {
                    target
                };
                Some(Annotation::Arrow {
                    from: *from,
                    to: Point { x: pos.0, y: pos.1 },
                    color: color.clone(),
                    stroke_width: *stroke_width,
                    bidirectional: *bidirectional,
                    curve_offset: *curve_offset,
                })
            }
            ResizeHandle::CurveControl => {
                let mid_x = (from.x + to.x) * 0.5;
                let mid_y = (from.y + to.y) * 0.5;
                let dx = (target.0 - mid_x) * 2.0;
                let dy = (target.1 - mid_y) * 2.0;
                // 拖近直线中点时自动吸附拉直。
                let next_offset = if dx.hypot(dy) < 6.0 {
                    None
                } else {
                    Some((dx, dy))
                };
                Some(Annotation::Arrow {
                    from: *from,
                    to: *to,
                    color: color.clone(),
                    stroke_width: *stroke_width,
                    bidirectional: *bidirectional,
                    curve_offset: next_offset,
                })
            }
            _ => None,
        },
        Annotation::Line {
            from,
            to,
            color,
            stroke_width,
            dashed,
        } => {
            let (next_from, next_to) = match handle {
                ResizeHandle::Start => {
                    let pos = if shift {
                        snap_angle_45((to.x, to.y), target, frame)
                    } else {
                        target
                    };
                    (Point { x: pos.0, y: pos.1 }, *to)
                }
                ResizeHandle::End => {
                    let pos = if shift {
                        snap_angle_45((from.x, from.y), target, frame)
                    } else {
                        target
                    };
                    (*from, Point { x: pos.0, y: pos.1 })
                }
                _ => return None,
            };
            Some(Annotation::Line {
                from: next_from,
                to: next_to,
                color: color.clone(),
                stroke_width: *stroke_width,
                dashed: *dashed,
            })
        }
        Annotation::Ruler {
            x1,
            y1,
            x2,
            y2,
            color,
            scale_factor,
        } => match handle {
            ResizeHandle::Start => {
                let pos = if shift {
                    snap_angle_45((*x2, *y2), target, frame)
                } else {
                    target
                };
                Some(Annotation::Ruler {
                    x1: pos.0,
                    y1: pos.1,
                    x2: *x2,
                    y2: *y2,
                    color: color.clone(),
                    scale_factor: *scale_factor,
                })
            }
            ResizeHandle::End => {
                let pos = if shift {
                    snap_angle_45((*x1, *y1), target, frame)
                } else {
                    target
                };
                Some(Annotation::Ruler {
                    x1: *x1,
                    y1: *y1,
                    x2: pos.0,
                    y2: pos.1,
                    color: color.clone(),
                    scale_factor: *scale_factor,
                })
            }
            _ => None,
        },
        Annotation::Rect {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Rect {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                color: color.clone(),
                stroke_width: *stroke_width,
                filled: *filled,
                dashed: *dashed,
            })
        }
        Annotation::Ellipse {
            x,
            y,
            width,
            height,
            color,
            stroke_width,
            filled,
            dashed,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Ellipse {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                color: color.clone(),
                stroke_width: *stroke_width,
                filled: *filled,
                dashed: *dashed,
            })
        }
        Annotation::Mosaic {
            x,
            y,
            width,
            height,
            block,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Mosaic {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                block: *block,
            })
        }
        Annotation::Blur {
            x,
            y,
            width,
            height,
            sigma,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Blur {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                sigma: *sigma,
            })
        }
        Annotation::Spotlight {
            x,
            y,
            width,
            height,
            dim,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Spotlight {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                dim: *dim,
            })
        }
        Annotation::Magnifier {
            x,
            y,
            width,
            height,
            zoom,
            color,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (8.0, 8.0))?;
            Some(Annotation::Magnifier {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                zoom: *zoom,
                color: color.clone(),
            })
        }
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            text,
            size,
            color,
            tail,
        } => {
            if handle == ResizeHandle::Tail {
                let tx = target.0.clamp(0.0, frame.0.max(0.0));
                let ty = target.1.clamp(0.0, frame.1.max(0.0));
                return Some(Annotation::Bubble {
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                    text: text.clone(),
                    size: *size,
                    color: color.clone(),
                    tail: Some((tx, ty)),
                });
            }
            let (nx, ny, nw, nh) = resize_box(
                (*x, *y, *width, *height),
                handle,
                target,
                shift,
                frame,
                (MIN_BUBBLE_WIDTH, MIN_BUBBLE_HEIGHT),
            )?;
            Some(Annotation::Bubble {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                text: text.clone(),
                size: *size,
                color: color.clone(),
                tail: *tail,
            })
        }
        Annotation::Sticker {
            x,
            y,
            width,
            height,
            sticker,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (12.0, 12.0))?;
            Some(Annotation::Sticker {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                sticker: sticker.clone(),
            })
        }
        Annotation::Erase {
            x,
            y,
            width,
            height,
            color,
        } => {
            let (nx, ny, nw, nh) =
                resize_box((*x, *y, *width, *height), handle, target, shift, frame, (4.0, 4.0))?;
            Some(Annotation::Erase {
                x: nx,
                y: ny,
                width: nw,
                height: nh,
                color: color.clone(),
            })
        }
        _ => None,
    }
}

fn normalized_box(x: f64, y: f64, width: f64, height: f64) -> (f64, f64, f64, f64) {
    let (nx, nw) = if width < 0.0 {
        (x + width, -width)
    } else {
        (x, width)
    };
    let (ny, nh) = if height < 0.0 {
        (y + height, -height)
    } else {
        (y, height)
    };
    (nx, ny, nw.max(1.0), nh.max(1.0))
}

fn point_rect_border_distance(p: (f64, f64), x: f64, y: f64, w: f64, h: f64) -> f64 {
    let tl = Point { x, y };
    let tr = Point { x: x + w, y };
    let br = Point { x: x + w, y: y + h };
    let bl = Point { x, y: y + h };
    point_segment_distance(p, tl, tr)
        .min(point_segment_distance(p, tr, br))
        .min(point_segment_distance(p, br, bl))
        .min(point_segment_distance(p, bl, tl))
}

fn point_ellipse_border_distance(p: (f64, f64), x: f64, y: f64, w: f64, h: f64) -> f64 {
    let cx = x + w * 0.5;
    let cy = y + h * 0.5;
    let rx = (w * 0.5).max(0.5);
    let ry = (h * 0.5).max(0.5);
    let nx = (p.0 - cx) / rx;
    let ny = (p.1 - cy) / ry;
    let r = nx.hypot(ny);
    if r <= 1e-6 {
        return rx.min(ry);
    }
    // 将射线投射到椭圆轮廓最近近似点，计算真实像素欧氏距离。
    let ex = cx + (nx / r) * rx;
    let ey = cy + (ny / r) * ry;
    (p.0 - ex).hypot(p.1 - ey)
}

fn point_in_triangle(p: (f64, f64), a: (f64, f64), b: (f64, f64), c: (f64, f64)) -> bool {
    let cross = |u: (f64, f64), v: (f64, f64), q: (f64, f64)| {
        (v.0 - u.0) * (q.1 - u.1) - (v.1 - u.1) * (q.0 - u.0)
    };
    let d1 = cross(a, b, p);
    let d2 = cross(b, c, p);
    let d3 = cross(c, a, p);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

fn point_segment_distance(p: (f64, f64), a: Point, b: Point) -> f64 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-12 {
        return (p.0 - a.x).hypot(p.1 - a.y);
    }
    let t = (((p.0 - a.x) * abx + (p.1 - a.y) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.x + t * abx;
    let proj_y = a.y + t * aby;
    (p.0 - proj_x).hypot(p.1 - proj_y)
}

fn point_polyline_distance(p: (f64, f64), points: &[Point]) -> Option<f64> {
    if points.is_empty() {
        return None;
    }
    if points.len() == 1 {
        return Some((p.0 - points[0].x).hypot(p.1 - points[0].y));
    }
    points
        .windows(2)
        .map(|pair| point_segment_distance(p, pair[0], pair[1]))
        .reduce(f64::min)
}

fn polyline_span(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
        .sum()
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
        Annotation::Arrow {
            from,
            to,
            curve_offset,
            ..
        } => {
            let samples = crate::annotate::sample_arrow_points(*from, *to, *curve_offset, 16);
            polyline(&samples)
        }
        Annotation::Line { from, to, .. } => polyline(&[*from, *to]),
        Annotation::Ruler { x1, y1, x2, y2, .. } => polyline(&[
            Point { x: *x1, y: *y1 },
            Point { x: *x2, y: *y2 },
        ]),
        Annotation::Bubble {
            x,
            y,
            width,
            height,
            tail,
            ..
        } => {
            // R1: 归一化负宽高并纳入尾尖顶点，使气泡包围盒与实际渲染区域完全一致。
            let geom = crate::annotate::bubble_geometry(*x, *y, *width, *height, *tail);
            let min_x = geom.x.min(geom.apex.0);
            let min_y = geom.y.min(geom.apex.1);
            let max_x = (geom.x + geom.width).max(geom.apex.0);
            let max_y = (geom.y + geom.height).max(geom.apex.1);
            Some((
                min_x,
                min_y,
                (max_x - min_x).max(1.0),
                (max_y - min_y).max(1.0),
            ))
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
        } => Some(normalized_box(*x, *y, *width, *height)),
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

fn set_annotation_color(op: &mut Annotation, next_color: &str) -> bool {
    match op {
        Annotation::Arrow { color, .. }
        | Annotation::Line { color, .. }
        | Annotation::Rect { color, .. }
        | Annotation::Ellipse { color, .. }
        | Annotation::Highlighter { color, .. }
        | Annotation::Pen { color, .. }
        | Annotation::Text { color, .. }
        | Annotation::Number { color, .. }
        | Annotation::Bubble { color, .. }
        | Annotation::Magnifier { color, .. }
        | Annotation::Ruler { color, .. } => {
            if color.eq_ignore_ascii_case(next_color) {
                false
            } else {
                *color = next_color.to_owned();
                true
            }
        }
        _ => false,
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
        // 从空白处起笔；命中已有模糊框会进入选中/拖移（与旧版一致）。
        editor.pointer_down(60.0, 50.0);
        editor.pointer_move(100.0, 80.0);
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
        // R1: 拖画气泡松手后自动进入文本编辑态。
        assert_eq!(
            editor.text.as_ref().map(|draft| &draft.target),
            Some(&TextTarget::Bubble(0))
        );
        editor.text.as_mut().unwrap().text = "气泡".into();
        assert!(editor.commit_text());
        match &editor.ops[0] {
            Annotation::Bubble { text, .. } => assert_eq!(text, "气泡"),
            other => panic!("expected bubble, got {other:?}"),
        }
        // 双击再次编辑气泡依然生效。
        assert!(editor.begin_text_target(0));
        editor.text.as_mut().unwrap().text = "改后气泡".into();
        assert!(editor.commit_text());
        match &editor.ops[0] {
            Annotation::Bubble { text, .. } => assert_eq!(text, "改后气泡"),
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
    fn clicking_an_existing_annotation_selects_and_drags_it() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(60.0, 50.0);
        editor.pointer_up();
        editor.select_tool(ToolId::Rect);

        // 命中已有矩形：进入选中+拖移，不新建第二个图元。
        assert_eq!(editor.pointer_down(20.0, 20.0), PointerFlow::Drafting);
        assert_eq!(editor.selected_index(), Some(0));
        editor.pointer_move(50.0, 40.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.len(), 1);
        match &editor.ops[0] {
            Annotation::Rect { x, y, .. } => {
                assert!((*x - 40.0).abs() < f64::EPSILON);
                assert!((*y - 30.0).abs() < f64::EPSILON);
            }
            other => panic!("expected rect, got {other:?}"),
        }

        // 一次拖移只入栈一步：撤销回到按下前位置。
        assert!(editor.undo());
        match &editor.ops[0] {
            Annotation::Rect { x, y, .. } => {
                assert!((*x - 10.0).abs() < f64::EPSILON);
                assert!((*y - 10.0).abs() < f64::EPSILON);
            }
            other => panic!("expected rect, got {other:?}"),
        }
        assert_eq!(editor.selected_index(), None);
    }

    #[test]
    fn moving_is_clamped_to_the_frame() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(60.0, 50.0);
        editor.pointer_up();

        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(9999.0, 9999.0);
        editor.pointer_up();
        match &editor.ops[0] {
            Annotation::Rect {
                x,
                y,
                width,
                height,
                ..
            } => {
                assert!((*x + *width - 400.0).abs() < 0.001);
                assert!((*y + *height - 300.0).abs() < 0.001);
            }
            other => panic!("expected rect, got {other:?}"),
        }
    }

    #[test]
    fn double_click_target_edits_text_and_empty_text_removes_it() {
        let mut editor = editor();
        editor.select_tool(ToolId::Text);
        editor.pointer_down(20.0, 20.0);
        editor.text.as_mut().unwrap().text = "原文".into();
        editor.commit_text();

        assert!(editor.begin_text_target(0));
        assert_eq!(editor.text.as_ref().unwrap().text, "原文");
        editor.text.as_mut().unwrap().text = "改后".into();
        assert!(editor.commit_text());
        match &editor.ops[0] {
            Annotation::Text { text, .. } => assert_eq!(text, "改后"),
            other => panic!("expected text, got {other:?}"),
        }

        assert!(editor.begin_text_target(0));
        editor.text.as_mut().unwrap().text = "   ".into();
        assert!(editor.commit_text());
        assert!(editor.is_empty());
    }

    #[test]
    fn delete_selected_removes_the_selected_annotation_and_clears_selection() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(80.0, 60.0);
        editor.pointer_up();
        assert!(editor.select_at(20.0, 20.0));
        assert!(editor.delete_selected());
        assert!(editor.is_empty());
        assert_eq!(editor.selected_index(), None);
        assert!(!editor.delete_selected());
    }

    #[test]
    fn sticker_placement_is_centered_and_sizeable() {
        let mut editor = editor();
        editor.select_tool(ToolId::Sticker);
        editor.sticker_size = 64.0;
        editor.pointer_down(100.0, 60.0);
        match &editor.ops[0] {
            Annotation::Sticker {
                x,
                y,
                width,
                height,
                ..
            } => {
                assert!((*width - 64.0).abs() < f64::EPSILON);
                assert!((*height - 64.0).abs() < f64::EPSILON);
                assert!((*x - 68.0).abs() < f64::EPSILON);
                assert!((*y - 28.0).abs() < f64::EPSILON);
            }
            other => panic!("expected sticker, got {other:?}"),
        }
    }

    #[test]
    fn sticker_placement_size_uses_frame_scale_and_longest_edge() {
        let mut editor = editor();
        editor.select_tool(ToolId::Sticker);
        editor.sticker_size = 64.0;

        // DPI 缩放大过长边比例时按 DPI 放大。
        editor.set_frame_scale(2.0);
        editor.pointer_down(200.0, 150.0);
        match &editor.ops[0] {
            Annotation::Sticker { width, height, .. } => {
                assert!((*width - 128.0).abs() < f64::EPSILON);
                assert!((*height - 128.0).abs() < f64::EPSILON);
            }
            other => panic!("expected sticker, got {other:?}"),
        }

        // 4K 冻帧在 1x DPI 下按 long/1920 放大。
        let mut large = AnnotationEditor::default();
        large.set_frame_size(3840, 2160);
        large.set_frame_scale(1.0);
        large.select_tool(ToolId::Sticker);
        large.sticker_size = 64.0;
        large.pointer_down(1920.0, 1080.0);
        match &large.ops[0] {
            Annotation::Sticker { width, .. } => {
                assert!((*width - 128.0).abs() < f64::EPSILON);
            }
            other => panic!("expected sticker, got {other:?}"),
        }
    }

    #[test]
    fn selection_hint_mentions_double_click_for_text() {
        let mut editor = editor();
        editor.select_tool(ToolId::Text);
        editor.pointer_down(20.0, 20.0);
        editor.text.as_mut().unwrap().text = "字".into();
        editor.commit_text();
        assert!(editor.select_at(21.0, 21.0));
        assert_eq!(
            editor.hint(),
            crate::i18n::t("preview.note.selection_text_hint")
        );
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

    #[test]
    fn editing_selected_annotation_color_and_width_pushes_single_undo_steps() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(80.0, 60.0);
        assert!(editor.pointer_up());
        assert!(editor.select_at(20.0, 20.0));
        assert_eq!(editor.selected_tool(), Some(ToolId::Rect));

        assert!(editor.set_selected_color("#2563eb"));
        assert_eq!(editor.selected_index(), Some(0));
        // 重复设同色不产生多余撤销步。
        assert!(!editor.set_selected_color("#2563eb"));
        assert!(editor.set_selected_stroke_width(5.0));
        assert_eq!(editor.selected_index(), Some(0));

        match &editor.ops[0] {
            Annotation::Rect {
                color,
                stroke_width,
                ..
            } => {
                assert_eq!(color, "#2563eb");
                assert_eq!(*stroke_width, Some(5.0));
            }
            other => panic!("expected rect, got {other:?}"),
        }

        // 单步撤销线宽，颜色保留。
        assert!(editor.undo());
        match &editor.ops[0] {
            Annotation::Rect {
                color,
                stroke_width,
                ..
            } => {
                assert_eq!(color, "#2563eb");
                assert_eq!(*stroke_width, None);
            }
            other => panic!("expected rect, got {other:?}"),
        }

        // 再撤销颜色回到默认。
        assert!(editor.undo());
        match &editor.ops[0] {
            Annotation::Rect { color, .. } => assert_eq!(color, crate::annotate::DEFAULT_COLOR),
            other => panic!("expected rect, got {other:?}"),
        }

        // 重做恢复颜色与线宽。
        assert!(editor.redo());
        assert!(editor.redo());
        match &editor.ops[0] {
            Annotation::Rect {
                color,
                stroke_width,
                ..
            } => {
                assert_eq!(color, "#2563eb");
                assert_eq!(*stroke_width, Some(5.0));
            }
            other => panic!("expected rect, got {other:?}"),
        }
    }

    #[test]
    fn editing_selected_text_and_slider_properties_coalesces_into_single_undo_step() {
        let mut editor = editor();
        editor.select_tool(ToolId::Text);
        editor.pointer_down(20.0, 20.0);
        editor.text.as_mut().unwrap().text = "标题".into();
        assert!(editor.commit_text());
        assert!(editor.select_at(24.0, 24.0));
        assert!(editor.set_selected_text_size(32.0));
        assert!(editor.set_selected_color("#10b981"));
        match &editor.ops[0] {
            Annotation::Text { size, color, .. } => {
                assert!((*size - 32.0).abs() < f64::EPSILON);
                assert_eq!(color, "#10b981");
            }
            other => panic!("expected text, got {other:?}"),
        }

        // 连续拖动聚光灯暗度滑块，松手时合并为单步撤销（点击外框边线选中聚光灯）。
        editor.select_tool(ToolId::Spotlight);
        editor.pointer_down(100.0, 100.0);
        editor.pointer_move(220.0, 200.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.hit(160.0, 150.0), None, "聚光灯内部不应被命中劫持");
        assert!(editor.select_at(100.0, 150.0));
        let original_dim = match &editor.ops[1] {
            Annotation::Spotlight { dim, .. } => *dim,
            other => panic!("expected spotlight, got {other:?}"),
        };

        for value in [0.4, 0.6, 0.8] {
            assert!(editor.edit_selected_slider(true, true, false, |op| {
                if let Annotation::Spotlight { dim, .. } = op {
                    *dim = value;
                    true
                } else {
                    false
                }
            }));
        }
        assert!(editor.edit_selected_slider(false, false, true, |_| false));
        match &editor.ops[1] {
            Annotation::Spotlight { dim, .. } => assert!((*dim - 0.8).abs() < f64::EPSILON),
            other => panic!("expected spotlight, got {other:?}"),
        }
        // 一次撤销直接回到拖拽前的 original_dim，而不是中间值 0.6。
        assert!(editor.undo());
        match &editor.ops[1] {
            Annotation::Spotlight { dim, .. } => {
                assert!((*dim - original_dim).abs() < f64::EPSILON)
            }
            other => panic!("expected spotlight, got {other:?}"),
        }
    }

    #[test]
    fn resize_handles_scale_rect_and_arrow_with_single_undo_step() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(80.0, 60.0);
        assert!(editor.pointer_up());
        assert!(editor.select_at(20.0, 40.0));
        // 拖拽右下角手柄到 (140, 120)。
        assert_eq!(editor.hit_handle(80.0, 60.0, 10.0), Some(ResizeHandle::Se));
        assert_eq!(editor.pointer_down(80.0, 60.0), PointerFlow::Drafting);
        editor.pointer_move(110.0, 90.0);
        editor.pointer_move(140.0, 120.0);
        assert!(editor.pointer_up());
        match &editor.ops[0] {
            Annotation::Rect {
                x,
                y,
                width,
                height,
                ..
            } => {
                assert!((*x - 20.0).abs() < 0.01);
                assert!((*y - 20.0).abs() < 0.01);
                assert!((*width - 120.0).abs() < 0.01);
                assert!((*height - 100.0).abs() < 0.01);
            }
            other => panic!("expected rect, got {other:?}"),
        }
        // 单步撤销直接回到原始尺寸 (60 x 40)。
        assert!(editor.undo());
        match &editor.ops[0] {
            Annotation::Rect { width, height, .. } => {
                assert!((*width - 60.0).abs() < 0.01);
                assert!((*height - 40.0).abs() < 0.01);
            }
            other => panic!("expected rect, got {other:?}"),
        }

        // 箭头端点拖拽并按 Shift 吸附 45°。
        editor.select_tool(ToolId::Arrow);
        editor.pointer_down(100.0, 100.0);
        editor.pointer_move(200.0, 100.0);
        assert!(editor.pointer_up());
        assert!(editor.select_at(150.0, 100.0));
        assert_eq!(editor.hit_handle(200.0, 100.0, 10.0), Some(ResizeHandle::End));
        assert_eq!(editor.pointer_down(200.0, 100.0), PointerFlow::Drafting);
        editor.pointer_move_with_shift(190.0, 175.0, true);
        assert!(editor.pointer_up());
        match &editor.ops[1] {
            Annotation::Arrow { from, to, .. } => {
                let dx = (to.x - from.x).abs();
                let dy = (to.y - from.y).abs();
                assert!((dx - dy).abs() < 0.5, "Shift resize should snap to 45 deg: dx={dx}, dy={dy}");
            }
            other => panic!("expected arrow, got {other:?}"),
        }
    }

    #[test]
    fn shift_constrains_rect_to_square_and_line_to_45_degrees() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(40.0, 40.0);
        editor.pointer_move_with_shift(140.0, 90.0, true);
        assert!(editor.pointer_up());
        match &editor.ops[0] {
            Annotation::Rect { width, height, .. } => {
                assert!((width - height).abs() < 0.01, "expected square, got {width}x{height}");
            }
            other => panic!("expected rect, got {other:?}"),
        }

        editor.select_tool(ToolId::Arrow);
        editor.set_mode(ToolMode::Line);
        editor.pointer_down(200.0, 150.0);
        editor.pointer_move_with_shift(300.0, 162.0, true);
        assert!(editor.pointer_up());
        match &editor.ops[1] {
            Annotation::Line { from, to, .. } => {
                assert!((to.y - from.y).abs() < 0.01, "expected horizontal snap");
            }
            other => panic!("expected line, got {other:?}"),
        }
    }

    #[test]
    fn diagonal_arrow_and_pen_use_segment_distance_for_hit_testing() {
        let mut editor = editor();
        editor.select_tool(ToolId::Arrow);
        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(220.0, 220.0);
        assert!(editor.pointer_up());

        // 斜线中点应命中，但包围盒远离线段的空角不得截胡点击。
        assert_eq!(editor.hit(120.0, 120.0), Some(0));
        assert_eq!(editor.hit(200.0, 30.0), None);
        assert_eq!(editor.hit(30.0, 200.0), None);
    }

    #[test]
    fn text_tool_clicks_existing_text_to_select_before_creating_new_text() {
        let mut editor = editor();
        editor.select_tool(ToolId::Text);
        assert_eq!(editor.pointer_down(40.0, 40.0), PointerFlow::Text);
        editor.text.as_mut().unwrap().text = "标题".into();
        assert!(editor.commit_text());

        // 点击已有文字应先选中而非叠放新文本框。
        assert_eq!(editor.pointer_down(45.0, 45.0), PointerFlow::Drafting);
        assert_eq!(editor.selected_index(), Some(0));
        assert!(editor.text.is_none());
        editor.pointer_up();

        // 点击空白处新建文字。
        assert_eq!(editor.pointer_down(220.0, 180.0), PointerFlow::Text);
        assert!(editor.text.is_some());
    }

    #[test]
    fn hidpi_and_4k_frames_scale_new_text_size_consistently() {
        let mut editor = editor();
        editor.set_frame_size(3840, 2160);
        editor.set_frame_scale(2.0);
        editor.select_tool(ToolId::Text);
        editor.pointer_down(100.0, 100.0);
        assert!((editor.text.as_ref().unwrap().size - 44.0).abs() < f64::EPSILON);
    }

    #[test]
    fn filled_and_text_background_toggles_push_single_undo_steps() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.rect_filled = true;
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(60.0, 50.0);
        assert!(editor.pointer_up());
        assert!(matches!(editor.ops[0], Annotation::Rect { filled: true, .. }));
        assert!(editor.select_at(20.0, 20.0));
        assert!(editor.set_selected_filled(false));
        assert!(matches!(editor.ops[0], Annotation::Rect { filled: false, .. }));
        assert!(editor.undo());
        assert!(matches!(editor.ops[0], Annotation::Rect { filled: true, .. }));

        editor.select_tool(ToolId::Text);
        editor.text_background = true;
        editor.pointer_down(100.0, 100.0);
        editor.text.as_mut().unwrap().text = "说明".into();
        assert!(editor.commit_text());
        assert!(matches!(editor.ops[1], Annotation::Text { background: true, .. }));
        assert!(editor.select_at(105.0, 105.0));
        assert!(editor.set_selected_text_background(false));
        assert!(matches!(editor.ops[1], Annotation::Text { background: false, .. }));
    }

    #[test]
    fn custom_color_live_drag_coalesces_into_single_undo_step() {
        let mut editor = editor();
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(10.0, 10.0);
        editor.pointer_move(80.0, 60.0);
        assert!(editor.pointer_up());
        let original = match &editor.ops[0] {
            Annotation::Rect { color, .. } => color.clone(),
            other => panic!("expected rect, got {other:?}"),
        };
        assert!(editor.select_at(20.0, 20.0));
        let undo_before = editor.undo.len();

        // 拖动期间连续更新多种颜色，不得每帧推入撤销快照。
        assert!(editor.edit_selected_color_live("#112233", false));
        assert!(editor.edit_selected_color_live("#445566", false));
        assert!(editor.edit_selected_color_live("#778899", false));
        assert_eq!(editor.undo.len(), undo_before);

        // 松手/确认提交单步撤销，撤销一次即还原到初始颜色。
        assert!(editor.commit_style_draft());
        assert_eq!(editor.undo.len(), undo_before + 1);
        assert!(editor.undo());
        match &editor.ops[0] {
            Annotation::Rect { color, .. } => assert_eq!(color, &original),
            other => panic!("expected rect, got {other:?}"),
        }
    }

    #[test]
    fn hollow_rect_ellipse_and_spotlight_allow_drawing_inside_without_hijacking() {
        let mut editor = editor();
        // 空心矩形 (20,20)-(220,180)
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(220.0, 180.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.hit(120.0, 100.0), None);
        assert_eq!(editor.hit(20.0, 100.0), Some(0));

        // 在空心矩形内部起笔绘制箭头，不得误拖走矩形。
        editor.select_tool(ToolId::Arrow);
        assert_eq!(editor.pointer_down(80.0, 80.0), PointerFlow::Drafting);
        editor.pointer_move(160.0, 120.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.len(), 2);
        assert!(matches!(editor.ops[1], Annotation::Arrow { .. }));

        // 空心椭圆 (40,40)-(240,220) 内部同样可继续绘制。
        let mut e2 = self::editor();
        e2.select_tool(ToolId::Ellipse);
        e2.pointer_down(40.0, 40.0);
        e2.pointer_move(240.0, 220.0);
        assert!(e2.pointer_up());
        assert_eq!(e2.hit(140.0, 130.0), None);
        assert_eq!(e2.hit(140.0, 40.0), Some(0));

        // 聚光灯内部同样可直接起笔绘制新标注。
        let mut e3 = self::editor();
        e3.select_tool(ToolId::Spotlight);
        e3.pointer_down(20.0, 20.0);
        e3.pointer_move(260.0, 220.0);
        assert!(e3.pointer_up());
        assert_eq!(e3.hit(140.0, 120.0), None);
        assert_eq!(e3.hit(20.0, 120.0), Some(0));
        e3.select_tool(ToolId::Arrow);
        e3.pointer_down(90.0, 90.0);
        e3.pointer_move(180.0, 140.0);
        assert!(e3.pointer_up());
        assert_eq!(e3.len(), 2);
    }

    #[test]
    fn bubble_bounds_normalizes_negative_size_and_includes_tail() {
        let bubble = Annotation::Bubble {
            x: 100.0,
            y: 80.0,
            width: -60.0,
            height: -40.0,
            text: String::new(),
            size: 18.0,
            color: crate::annotate::DEFAULT_COLOR.into(),
            tail: Some((150.0, 130.0)),
        };
        let (bx, by, bw, bh) = bounds_of(&bubble).expect("bounds");
        assert!((bx - 40.0).abs() < 0.01);
        assert!((by - 40.0).abs() < 0.01);
        assert!((bx + bw - 150.0).abs() < 0.01);
        assert!((by + bh - 130.0).abs() < 0.01);
    }

    #[test]
    fn select_tool_alt_drag_duplicates_and_increments_number_and_edge_handles_resize_one_axis() {
        let mut editor = editor();
        // 放置序号 1
        editor.select_tool(ToolId::Number);
        assert_eq!(editor.pointer_down(60.0, 60.0), PointerFlow::Placed);
        // 切换 Select 工具点击空白不创建新图元
        editor.select_tool(ToolId::Select);
        assert_eq!(editor.pointer_down(300.0, 200.0), PointerFlow::Ignored);
        assert_eq!(editor.len(), 1);
        // Alt+拖拽序号 1 克隆出序号 2 并移动位置
        assert_eq!(
            editor.pointer_down_ex(60.0, 60.0, 1.0, true),
            PointerFlow::Drafting
        );
        editor.pointer_move(140.0, 90.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.len(), 2);
        match (&editor.ops[0], &editor.ops[1]) {
            (
                Annotation::Number { value: v1, x: x1, .. },
                Annotation::Number { value: v2, x: x2, .. },
            ) => {
                assert_eq!((*v1, *v2), (1, 2));
                assert!((*x1 - 60.0).abs() < 0.01 && (*x2 - 140.0).abs() < 0.01);
            }
            other => panic!("expected two numbers, got {other:?}"),
        }

        // 四边中点单向拉伸矩形（拖拽右边中点 E 只拉宽不改高）
        editor.select_tool(ToolId::Rect);
        editor.pointer_down(20.0, 20.0);
        editor.pointer_move(80.0, 60.0);
        assert!(editor.pointer_up());
        let rect_idx = editor.len() - 1;
        assert!(editor.select_at(20.0, 40.0));
        assert_eq!(editor.selected_index(), Some(rect_idx));
        assert_eq!(editor.hit_handle(80.0, 40.0, 8.0), Some(ResizeHandle::E));
        assert_eq!(editor.pointer_down(80.0, 40.0), PointerFlow::Drafting);
        editor.pointer_move(160.0, 90.0);
        assert!(editor.pointer_up());
        match &editor.ops[rect_idx] {
            Annotation::Rect {
                x,
                y,
                width,
                height,
                ..
            } => {
                assert!((*x - 20.0).abs() < 0.01);
                assert!((*y - 20.0).abs() < 0.01);
                assert!((*width - 140.0).abs() < 0.01);
                assert!((*height - 40.0).abs() < 0.01);
            }
            other => panic!("expected rect, got {other:?}"),
        }
    }

    #[test]
    fn z_order_curve_handle_tail_handle_and_ruler_tool_work() {
        let mut editor = editor();
        editor.select_tool(ToolId::Arrow);
        editor.arrow_bidirectional = true;
        editor.pointer_down(20.0, 50.0);
        editor.pointer_move(120.0, 50.0);
        assert!(editor.pointer_up());
        assert!(editor.select_at(70.0, 50.0));
        // 拖拽弯曲控制手柄
        assert_eq!(
            editor.hit_handle(70.0, 50.0, 8.0),
            Some(ResizeHandle::CurveControl)
        );
        assert_eq!(editor.pointer_down(70.0, 50.0), PointerFlow::Drafting);
        editor.pointer_move(70.0, 20.0);
        assert!(editor.pointer_up());
        match &editor.ops[0] {
            Annotation::Arrow {
                bidirectional,
                curve_offset,
                ..
            } => {
                assert!(*bidirectional);
                let (dx, dy) = curve_offset.expect("curved");
                assert!(dx.abs() < 0.01 && (dy - -60.0).abs() < 0.01);
            }
            other => panic!("expected curved arrow, got {other:?}"),
        }

        // 标尺标注与 Z 序调整
        editor.select_tool(ToolId::Ruler);
        editor.pointer_down(10.0, 120.0);
        editor.pointer_move(110.0, 120.0);
        assert!(editor.pointer_up());
        assert!(matches!(editor.ops[1], Annotation::Ruler { .. }));

        // 将索引 0（箭头）置顶到索引 1
        assert!(editor.select_at(70.0, 20.0));
        assert_eq!(editor.selected_index(), Some(0));
        assert!(editor.reorder_selected(ZOrderOp::BringToFront));
        assert_eq!(editor.selected_index(), Some(1));
        assert!(matches!(editor.ops[1], Annotation::Arrow { .. }));
        assert!(editor.reorder_selected(ZOrderOp::SendToBack));
        assert_eq!(editor.selected_index(), Some(0));
        assert!(matches!(editor.ops[0], Annotation::Arrow { .. }));
    }

    #[test]
    fn alt_drag_clone_uses_single_undo_snapshot_and_reverts_on_cancel_or_click() {
        let mut editor = editor();
        // 放置序号 1
        editor.select_tool(ToolId::Number);
        assert_eq!(editor.pointer_down(60.0, 60.0), PointerFlow::Placed);
        assert_eq!(editor.len(), 1);
        assert_eq!(editor.undo.len(), 1);

        // 1. Alt+单击未移动：不产生幽灵副本、不推进 undo、不消耗 next_number，并选中原图元。
        editor.select_tool(ToolId::Select);
        assert_eq!(
            editor.pointer_down_ex(60.0, 60.0, 1.0, true),
            PointerFlow::Drafting
        );
        assert!(!editor.pointer_up());
        assert_eq!(editor.len(), 1);
        assert_eq!(editor.undo.len(), 1);
        assert_eq!(editor.selected_index(), Some(0));
        assert_eq!(editor.next_number, 2);

        // 2. Alt+拖拽中途按 Esc 取消：清理临时副本并恢复 next_number 与原选中。
        assert_eq!(
            editor.pointer_down_ex(60.0, 60.0, 1.0, true),
            PointerFlow::Drafting
        );
        editor.pointer_move(140.0, 110.0);
        assert_eq!(editor.len(), 2);
        editor.cancel_draft();
        assert_eq!(editor.len(), 1);
        assert_eq!(editor.undo.len(), 1);
        assert_eq!(editor.selected_index(), Some(0));
        assert_eq!(editor.next_number, 2);

        // 3. Alt+拖拽并松手提交：只压入 1 次撤销快照，单步 Undo 即可彻底移除副本，Redo 还原新位置。
        assert_eq!(
            editor.pointer_down_ex(60.0, 60.0, 1.0, true),
            PointerFlow::Drafting
        );
        editor.pointer_move(150.0, 100.0);
        assert!(editor.pointer_up());
        assert_eq!(editor.len(), 2);
        assert_eq!(editor.undo.len(), 2);
        assert_eq!(editor.next_number, 3);
        assert!(matches!(
            editor.ops[1],
            Annotation::Number { value: 2, x, y, .. }
                if (x - 150.0).abs() < 0.01 && (y - 100.0).abs() < 0.01
        ));

        assert!(editor.undo());
        assert_eq!(editor.len(), 1);
        assert_eq!(editor.undo.len(), 1);
        assert!(matches!(
            editor.ops[0],
            Annotation::Number { value: 1, x, y, .. }
                if (x - 60.0).abs() < 0.01 && (y - 60.0).abs() < 0.01
        ));

        assert!(editor.redo());
        assert_eq!(editor.len(), 2);
        assert!(matches!(
            editor.ops[1],
            Annotation::Number { value: 2, x, y, .. }
                if (x - 150.0).abs() < 0.01 && (y - 100.0).abs() < 0.01
        ));
    }
}
